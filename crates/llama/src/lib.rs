use std::error::Error;
use std::ffi::{CString, c_char, c_int, c_void};
use std::fmt;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};

use llama_cpp_sys_2 as sys;

/// Fixed inference profile shared with the daemon configuration schema.
pub const FIXED_CONTEXT_SIZE: usize = 512;
pub const FIXED_BATCH_SIZE: usize = 512;
pub const FIXED_MICRO_BATCH_SIZE: usize = 64;
pub const FIXED_FLASH_ATTENTION: bool = true;

pub const CONTEXT_TOKEN_LIMIT: usize = FIXED_CONTEXT_SIZE;

static BACKEND_INIT: Once = Once::new();

struct Model(NonNull<sys::llama_model>);

impl Drop for Model {
    fn drop(&mut self) {
        // SAFETY: This model is uniquely owned and outlives its inference context.
        unsafe { sys::llama_model_free(self.0.as_ptr()) };
    }
}

struct Context(NonNull<sys::llama_context>);

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: This context is uniquely owned and freed before its model.
        unsafe { sys::llama_free(self.0.as_ptr()) };
    }
}

/// Fixed-capacity decode batch buffers owned by Rust.
///
/// `llama_batch_init` allocates its per-token sequence-ID pointers with
/// unchecked `malloc` in C++, so a failed allocation leaves null inner pointers
/// that decoding would dereference. Allocating every buffer in Rust keeps the
/// capacity fixed, guarantees non-null pointers, and lets `Drop` release them
/// without calling `llama_batch_free`.
struct BatchStorage {
    n_tokens: i32,
    token: Box<[sys::llama_token]>,
    pos: Box<[sys::llama_pos]>,
    n_seq_id: Box<[i32]>,
    seq_id_storage: Box<[sys::llama_seq_id]>,
    seq_id_ptrs: Box<[*mut sys::llama_seq_id]>,
    logits: Box<[i8]>,
}

impl BatchStorage {
    fn new(capacity: usize) -> Self {
        let mut seq_id_storage = vec![0; capacity].into_boxed_slice();
        // Each row points at its own slot in the Rust-owned sequence-ID buffer,
        // so the pointer array itself also stays fixed and non-null.
        let seq_id_ptrs = seq_id_storage
            .iter_mut()
            .map(|id| id as *mut sys::llama_seq_id)
            .collect();
        Self {
            n_tokens: 0,
            token: vec![0; capacity].into_boxed_slice(),
            pos: vec![0; capacity].into_boxed_slice(),
            n_seq_id: vec![0; capacity].into_boxed_slice(),
            seq_id_storage,
            seq_id_ptrs,
            logits: vec![0; capacity].into_boxed_slice(),
        }
    }

    /// Borrowed C view over the fixed buffers for one `llama_decode` call.
    fn as_batch(&mut self) -> sys::llama_batch {
        sys::llama_batch {
            n_tokens: self.n_tokens,
            token: self.token.as_mut_ptr(),
            embd: std::ptr::null_mut(),
            pos: self.pos.as_mut_ptr(),
            n_seq_id: self.n_seq_id.as_mut_ptr(),
            seq_id: self.seq_id_ptrs.as_mut_ptr(),
            logits: self.logits.as_mut_ptr(),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum LlamaError {
    InvalidPath,
    Load(String),
    InputTooLong(usize),
    InvalidLogitsRange {
        start_index: usize,
        token_count: usize,
    },
    InvalidToken(i32),
    CapacityExhausted,
    Aborted,
    Tokenization,
    TokenPiece(c_int),
    Decode(c_int),
}

impl fmt::Display for LlamaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => write!(formatter, "model path cannot be represented by llama.cpp"),
            Self::Load(message) => write!(formatter, "model loading failed: {message}"),
            Self::InputTooLong(count) => {
                write!(
                    formatter,
                    "inference requires {count} tokens, exceeding {CONTEXT_TOKEN_LIMIT}"
                )
            }
            Self::InvalidLogitsRange {
                start_index,
                token_count,
            } => write!(
                formatter,
                "logits start index {start_index} is outside {token_count} input tokens"
            ),
            Self::InvalidToken(token) => {
                write!(formatter, "token {token} is outside the model vocabulary")
            }
            Self::CapacityExhausted => {
                write!(
                    formatter,
                    "llama.cpp could not find a KV slot for the batch"
                )
            }
            Self::Aborted => write!(formatter, "llama.cpp decode was aborted"),
            Self::Tokenization => write!(formatter, "llama.cpp tokenization failed"),
            Self::TokenPiece(token) => write!(formatter, "could not decode token {token}"),
            Self::Decode(code) => write!(formatter, "llama.cpp decode failed with code {code}"),
        }
    }
}

impl Error for LlamaError {}

/// Cooperative cancellation handle for an inference context.
///
/// Clones share the same flag, so another thread can request cancellation while
/// the owning context is busy decoding.
#[derive(Clone, Debug)]
pub struct CancellationFlag(Arc<AtomicBool>);

impl CancellationFlag {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    fn data(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn reset(&self) {
        self.0.store(false, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// llama.cpp abort callback: it must never panic or unwind across the FFI boundary.
unsafe extern "C" fn abort_callback(data: *mut c_void) -> bool {
    // SAFETY: llama.cpp passes back the context-owned flag pointer that was configured with the
    // callback; the flag outlives the context. A null pointer is treated as "do not abort".
    unsafe { !data.is_null() && (*data.cast::<AtomicBool>()).load(Ordering::Acquire) }
}

pub struct LlamaContext {
    // Fields are dropped in declaration order: batch buffers, context, model, then the
    // cancellation flag. The flag must outlive `context` because llama.cpp keeps its
    // pointer until `llama_free`.
    batch: BatchStorage,
    context: Context,
    _model: Model,
    vocabulary: NonNull<sys::llama_vocab>,
    vocabulary_size: usize,
    sequence_tokens: [Vec<i32>; 2],
    cancellation: CancellationFlag,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LlamaSequence {
    Evaluation,
    InputPrediction,
}

impl LlamaSequence {
    const fn index(self) -> usize {
        match self {
            Self::Evaluation => 0,
            Self::InputPrediction => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SequencePlan {
    source_sequence_id: i32,
    cached_prefix_count: usize,
}

// SAFETY: LlamaContext uniquely owns its model, context and batch. Moving that ownership to another
// thread is safe; its mutable inference methods still require exclusive Rust access.
unsafe impl Send for LlamaContext {}

impl LlamaContext {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, LlamaError> {
        let path = model_path(path.as_ref())?;
        BACKEND_INIT.call_once(|| {
            // SAFETY: Backend initialization is process-wide and runs exactly once. Backends remain
            // initialized while any model/context may exist; no context frees the global backend.
            unsafe { sys::llama_backend_init() };
        });

        // SAFETY: The default parameters contain valid values supplied by this exact sys binding.
        let mut model_params = unsafe { sys::llama_model_default_params() };
        // SAFETY: This C record contains only integer tags, byte arrays and a scalar/byte-array union.
        // A zeroed key terminates the override list, matching llama.cpp's API contract.
        let mut overrides: [sys::llama_model_kv_override; 2] = unsafe { std::mem::zeroed() };
        overrides[0].tag = sys::LLAMA_KV_OVERRIDE_TYPE_STR;
        // SAFETY: Both constant strings, including their terminators, fit their 128-byte arrays.
        unsafe {
            std::ptr::copy_nonoverlapping(
                c"tokenizer.ggml.pre".as_ptr(),
                overrides[0].key.as_mut_ptr(),
                c"tokenizer.ggml.pre".to_bytes_with_nul().len(),
            );
            std::ptr::copy_nonoverlapping(
                c"gpt-2".as_ptr(),
                overrides[0].__bindgen_anon_1.val_str.as_mut_ptr(),
                c"gpt-2".to_bytes_with_nul().len(),
            );
        }
        model_params.kv_overrides = overrides.as_ptr();
        // Keep the default GPU offload policy: macOS uses the bundled Metal backend.
        // SAFETY: The path and sentinel-terminated override array remain valid through model loading.
        let model = Model(
            NonNull::new(unsafe { sys::llama_model_load_from_file(path.as_ptr(), model_params) })
                .ok_or_else(|| LlamaError::Load("llama.cpp could not load the model".into()))?,
        );
        // SAFETY: The live model owns its vocabulary. It is only accessed immutably through C APIs.
        let vocabulary =
            NonNull::new(unsafe { sys::llama_model_get_vocab(model.0.as_ptr()) }.cast_mut())
                .ok_or_else(|| LlamaError::Load("model has no vocabulary".into()))?;
        // SAFETY: The vocabulary remains valid until the model is dropped.
        let vocabulary_size = unsafe { sys::llama_vocab_n_tokens(vocabulary.as_ptr()) };
        let vocabulary_size = usize::try_from(vocabulary_size)
            .ok()
            .filter(|size| *size > 0)
            .ok_or_else(|| LlamaError::Load("invalid vocabulary size".into()))?;

        let threads = inference_thread_count(
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
        )
        .min(c_int::MAX as usize) as c_int;
        // The flag is created before the context so its pointer is valid for `llama_free`.
        let cancellation = CancellationFlag::new();
        // SAFETY: The default parameters are valid for this exact bundled llama.cpp revision.
        let mut context_params = unsafe { sys::llama_context_default_params() };
        context_params.n_ctx = FIXED_CONTEXT_SIZE as u32;
        context_params.n_batch = FIXED_BATCH_SIZE as u32;
        context_params.n_ubatch = FIXED_MICRO_BATCH_SIZE as u32;
        context_params.n_seq_max = 2;
        context_params.kv_unified = true;
        context_params.flash_attn_type = if FIXED_FLASH_ATTENTION {
            sys::LLAMA_FLASH_ATTN_TYPE_ENABLED
        } else {
            sys::LLAMA_FLASH_ATTN_TYPE_DISABLED
        };
        context_params.n_threads = threads;
        context_params.n_threads_batch = threads;
        context_params.no_perf = true;
        // CPU backends invoke the callback between compute calls; Metal only observes the flag in
        // the inter-call checks inside `logits`.
        context_params.abort_callback = Some(abort_callback);
        context_params.abort_callback_data = cancellation.data();
        // SAFETY: The model remains owned until after the context is freed.
        let context = Context(
            NonNull::new(unsafe { sys::llama_init_from_model(model.0.as_ptr(), context_params) })
                .ok_or_else(|| {
                LlamaError::Load("llama.cpp could not create the inference context".into())
            })?,
        );
        // Fixed Rust-owned batch storage: one token, position, sequence-ID count,
        // sequence ID and logit slot per batch token.
        let batch = BatchStorage::new(FIXED_BATCH_SIZE);
        Ok(Self {
            batch,
            context,
            _model: model,
            vocabulary,
            vocabulary_size,
            sequence_tokens: std::array::from_fn(|_| Vec::new()),
            cancellation,
        })
    }

    /// Returns a shareable handle for cooperatively cancelling in-flight decoding.
    pub fn cancellation_flag(&self) -> CancellationFlag {
        self.cancellation.clone()
    }

    pub fn vocabulary_size(&self) -> usize {
        self.vocabulary_size
    }

    pub fn eos_token(&self) -> i32 {
        // SAFETY: The model owns this vocabulary for the lifetime of self.
        unsafe { sys::llama_vocab_eos(self.vocabulary.as_ptr()) }
    }

    pub fn tokenize(&self, text: &str, add_special: bool) -> Result<Vec<i32>, LlamaError> {
        let text_length = c_int::try_from(text.len()).map_err(|_| LlamaError::Tokenization)?;
        let initial_capacity = text.len().saturating_add(2).max(1);
        let mut tokens = vec![0; initial_capacity];
        // SAFETY: All buffers remain valid and their exact lengths are supplied.
        let mut count = unsafe {
            sys::llama_tokenize(
                self.vocabulary.as_ptr(),
                text.as_ptr().cast(),
                text_length,
                tokens.as_mut_ptr(),
                c_int::try_from(tokens.len()).map_err(|_| LlamaError::Tokenization)?,
                add_special,
                false,
            )
        };
        if count < 0 {
            let required = count.checked_neg().ok_or(LlamaError::Tokenization)?;
            tokens.resize(
                usize::try_from(required).map_err(|_| LlamaError::Tokenization)?,
                0,
            );
            // SAFETY: The resized token buffer has the capacity requested by llama.cpp.
            count = unsafe {
                sys::llama_tokenize(
                    self.vocabulary.as_ptr(),
                    text.as_ptr().cast(),
                    text_length,
                    tokens.as_mut_ptr(),
                    required,
                    add_special,
                    false,
                )
            };
        }
        let count = usize::try_from(count).map_err(|_| LlamaError::Tokenization)?;
        tokens.truncate(count);
        Ok(tokens)
    }

    pub fn token_to_piece(&self, token: i32) -> Result<Vec<u8>, LlamaError> {
        if token < 0 || token as usize >= self.vocabulary_size {
            return Err(LlamaError::TokenPiece(token));
        }
        let mut buffer = vec![0 as c_char; 8];
        // SAFETY: The writable buffer remains valid for this call.
        let mut count = unsafe {
            sys::llama_token_to_piece(
                self.vocabulary.as_ptr(),
                token,
                buffer.as_mut_ptr(),
                c_int::try_from(buffer.len()).expect("small fixed buffer"),
                0,
                false,
            )
        };
        if count < 0 {
            let required = count.checked_neg().ok_or(LlamaError::TokenPiece(token))?;
            buffer.resize(
                usize::try_from(required).map_err(|_| LlamaError::TokenPiece(token))?,
                0,
            );
            // SAFETY: The resized piece buffer has the capacity requested by llama.cpp.
            count = unsafe {
                sys::llama_token_to_piece(
                    self.vocabulary.as_ptr(),
                    token,
                    buffer.as_mut_ptr(),
                    required,
                    0,
                    false,
                )
            };
        }
        let count = usize::try_from(count).map_err(|_| LlamaError::TokenPiece(token))?;
        Ok(buffer[..count]
            .iter()
            .map(|byte| byte.to_ne_bytes()[0])
            .collect())
    }

    pub fn next_logits(&mut self, tokens: &[i32]) -> Result<Vec<f32>, LlamaError> {
        let start_index = tokens
            .len()
            .checked_sub(1)
            .ok_or(LlamaError::InvalidLogitsRange {
                start_index: 0,
                token_count: 0,
            })?;
        self.logits(tokens, start_index, LlamaSequence::InputPrediction)
    }

    pub fn logits(
        &mut self,
        tokens: &[i32],
        start_index: usize,
        sequence: LlamaSequence,
    ) -> Result<Vec<f32>, LlamaError> {
        if tokens.len() > CONTEXT_TOKEN_LIMIT {
            return Err(LlamaError::InputTooLong(tokens.len()));
        }
        if start_index >= tokens.len() {
            return Err(LlamaError::InvalidLogitsRange {
                start_index,
                token_count: tokens.len(),
            });
        }
        // Reject out-of-vocabulary tokens before any KV mutation or native decode.
        if let Some(token) = tokens
            .iter()
            .copied()
            .find(|token| *token < 0 || (*token as usize) >= self.vocabulary_size)
        {
            return Err(LlamaError::InvalidToken(token));
        }
        let row_count = tokens.len() - start_index;
        let logits_count = row_count
            .checked_mul(self.vocabulary_size)
            .ok_or(LlamaError::Decode(-1))?;
        let mut logits = vec![0.0; logits_count];
        let plan = self.sequence_plan(tokens, start_index, sequence);
        let sequence_id = sequence.index() as i32;
        // SAFETY: This live decoder context owns its KV memory.
        let memory = NonNull::new(unsafe { sys::llama_get_memory(self.context.0.as_ptr()) })
            .ok_or(LlamaError::Decode(-1))?;
        // SAFETY: The context uniquely owns its memory and batch. Token positions and batch indices
        // are bounded by CONTEXT_TOKEN_LIMIT; each fixed batch row holds one sequence ID in
        // Rust-owned storage. The destination logit slice has exactly the requested rows times the
        // validated vocabulary size.
        unsafe {
            if self.cancellation.is_cancelled() {
                self.remove_sequence(memory, sequence.index());
                return Err(LlamaError::Aborted);
            }
            if plan.source_sequence_id >= 0 {
                sys::llama_memory_seq_rm(memory.as_ptr(), sequence_id, 0, -1);
                sys::llama_memory_seq_cp(
                    memory.as_ptr(),
                    plan.source_sequence_id,
                    sequence_id,
                    0,
                    plan.cached_prefix_count as i32,
                );
            }
            if !sys::llama_memory_seq_rm(
                memory.as_ptr(),
                sequence_id,
                plan.cached_prefix_count as i32,
                -1,
            ) {
                // The context could not trim the target sequence, so neither cached prefix can be
                // trusted. Discard both sequences instead of decoding onto stale positions.
                self.clear_sequences(memory);
                return Err(LlamaError::Decode(-1));
            }
            if self.cancellation.is_cancelled() {
                self.remove_sequence(memory, sequence.index());
                return Err(LlamaError::Aborted);
            }
            self.fill_batch(tokens, start_index, sequence_id, plan.cached_prefix_count);
            let mut decode_result =
                sys::llama_decode(self.context.0.as_ptr(), self.batch.as_batch());
            if decode_result == 1 {
                // Unified KV memory is shared by both sequences, so a full cache can reject a batch
                // that would fit on its own. Drop both sequences and retry once from token zero.
                self.clear_sequences(memory);
                self.fill_batch(tokens, start_index, sequence_id, 0);
                if self.cancellation.is_cancelled() {
                    self.remove_sequence(memory, sequence.index());
                    return Err(LlamaError::Aborted);
                }
                decode_result = sys::llama_decode(self.context.0.as_ptr(), self.batch.as_batch());
            }
            if decode_result == 2 || self.cancellation.is_cancelled() {
                // Metal cannot stop mid-decode, so the inter-call flag check turns a completed decode
                // into a cancellation; only the target sequence is discarded.
                self.remove_sequence(memory, sequence.index());
                return Err(LlamaError::Aborted);
            }
            match decode_result {
                0 => {}
                1 => {
                    // Even a cold prefill of at most CONTEXT_TOKEN_LIMIT tokens did not fit, so the
                    // context cannot make progress; leave it without the target sequence.
                    self.remove_sequence(memory, sequence.index());
                    return Err(LlamaError::CapacityExhausted);
                }
                code if code < 0 => {
                    // Processed ubatches of a fatal decode remain in memory and cannot be attributed
                    // to one sequence, so discard both sequences to avoid leaking partial state.
                    self.clear_sequences(memory);
                    return Err(LlamaError::Decode(code));
                }
                code => {
                    // llama_decode only returns 0, 1, 2 or a negative code; never treat another
                    // positive code as a successful decode with usable logits.
                    self.remove_sequence(memory, sequence.index());
                    return Err(LlamaError::Decode(code));
                }
            }
            let model_logits = sys::llama_get_logits(self.context.0.as_ptr());
            if model_logits.is_null() {
                self.remove_sequence(memory, sequence.index());
                return Err(LlamaError::Decode(-1));
            }
            // llama_get_logits stores every requested output row contiguously, including rows from
            // multiple ubatches; `_ith` would synchronize and copy row by row instead.
            std::ptr::copy_nonoverlapping(model_logits, logits.as_mut_ptr(), logits.len());
        }
        self.sequence_tokens[sequence.index()].clear();
        self.sequence_tokens[sequence.index()].extend_from_slice(tokens);
        Ok(logits)
    }

    /// Fills the fixed-capacity Rust batch for the requested token range.
    ///
    /// `tokens.len()` is already bounded by [`CONTEXT_TOKEN_LIMIT`].
    fn fill_batch(
        &mut self,
        tokens: &[i32],
        start_index: usize,
        sequence_id: i32,
        cached_prefix_count: usize,
    ) {
        let batch = &mut self.batch;
        batch.n_tokens = 0;
        for (index, token) in tokens.iter().enumerate().skip(cached_prefix_count) {
            let batch_index = batch.n_tokens as usize;
            batch.token[batch_index] = *token;
            batch.pos[batch_index] = index as sys::llama_pos;
            batch.n_seq_id[batch_index] = 1;
            // The pointer array is fixed at construction and every row points at
            // its own slot in this Rust-owned buffer.
            batch.seq_id_storage[batch_index] = sequence_id;
            batch.logits[batch_index] = i8::from(index >= start_index);
            batch.n_tokens += 1;
        }
    }

    /// Removes one sequence from the KV memory and forgets its cached tokens.
    ///
    /// # Safety
    ///
    /// `memory` must belong to the live context.
    unsafe fn remove_sequence(
        &mut self,
        memory: NonNull<sys::llama_memory_i>,
        sequence_index: usize,
    ) {
        // SAFETY: Removing a whole sequence never fails and the sequence belongs to this context.
        unsafe { sys::llama_memory_seq_rm(memory.as_ptr(), sequence_index as i32, 0, -1) };
        self.sequence_tokens[sequence_index].clear();
    }

    /// # Safety
    ///
    /// `memory` must belong to the live context.
    unsafe fn clear_sequences(&mut self, memory: NonNull<sys::llama_memory_i>) {
        // SAFETY: The caller guarantees that `memory` belongs to this live context.
        unsafe {
            self.remove_sequence(memory, 0);
            self.remove_sequence(memory, 1);
        }
    }

    fn sequence_plan(
        &self,
        tokens: &[i32],
        start_index: usize,
        sequence: LlamaSequence,
    ) -> SequencePlan {
        let sequence_index = sequence.index();
        let current_prefix = common_prefix_count(&self.sequence_tokens[sequence_index], tokens);
        let other_index = 1 - sequence_index;
        let other_prefix = common_prefix_count(&self.sequence_tokens[other_index], tokens);
        if other_prefix > current_prefix {
            let copied_prefix = other_prefix.min(start_index);
            if copied_prefix > 0 {
                return SequencePlan {
                    source_sequence_id: i32::try_from(other_index).expect("sequence ID fits i32"),
                    cached_prefix_count: copied_prefix,
                };
            }
        }
        SequencePlan {
            source_sequence_id: -1,
            cached_prefix_count: current_prefix.min(start_index),
        }
    }
}

fn common_prefix_count(left: &[i32], right: &[i32]) -> usize {
    left.iter()
        .zip(right)
        .take_while(|(left, right)| left == right)
        .count()
}

fn inference_thread_count(available: usize) -> usize {
    let available = available.max(1);
    let reserved = if available >= 8 {
        2
    } else if available >= 4 {
        1
    } else {
        0
    };
    available.saturating_sub(reserved).clamp(1, 8)
}

fn model_path(path: &Path) -> Result<CString, LlamaError> {
    // llama.cpp opens Windows paths as UTF-8, not Rust's potentially non-Unicode OS encoding.
    #[cfg(windows)]
    let bytes = path.to_str().ok_or(LlamaError::InvalidPath)?.as_bytes();
    #[cfg(not(windows))]
    let bytes = path.as_os_str().as_encoded_bytes();
    CString::new(bytes).map_err(|_| LlamaError::InvalidPath)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserves_capacity_for_interactive_work() {
        assert_eq!(inference_thread_count(1), 1);
        assert_eq!(inference_thread_count(3), 3);
        assert_eq!(inference_thread_count(6), 5);
        assert_eq!(inference_thread_count(8), 6);
        assert_eq!(inference_thread_count(32), 8);
    }

    #[cfg(unix)]
    #[test]
    fn model_paths_preserve_native_byte_encoding() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let bytes = b"model-\xff.gguf";
        let path = OsString::from_vec(bytes.to_vec());
        assert_eq!(model_path(Path::new(&path)).unwrap().to_bytes(), bytes);
    }

    #[test]
    fn counts_only_the_shared_token_prefix() {
        assert_eq!(common_prefix_count(&[1, 2, 3], &[1, 2, 4]), 2);
        assert_eq!(common_prefix_count(&[1, 2], &[1, 2, 3]), 2);
        assert_eq!(common_prefix_count(&[1], &[2]), 0);
    }

    #[test]
    fn batch_storage_exposes_non_null_fixed_buffers() {
        let mut storage = BatchStorage::new(CONTEXT_TOKEN_LIMIT);
        let batch = storage.as_batch();
        assert_eq!(batch.n_tokens, 0);
        assert!(batch.embd.is_null());
        assert!(!batch.token.is_null());
        assert!(!batch.pos.is_null());
        assert!(!batch.n_seq_id.is_null());
        assert!(!batch.seq_id.is_null());
        assert!(!batch.logits.is_null());
        for index in 0..CONTEXT_TOKEN_LIMIT {
            // SAFETY: `seq_id` holds exactly CONTEXT_TOKEN_LIMIT pointers.
            assert!(!unsafe { *batch.seq_id.add(index) }.is_null());
        }
    }
}
