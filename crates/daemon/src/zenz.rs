use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use beankey_converter::{
    EfficientNGram, NGramError, ZenzInferenceError, ZenzInferenceSequence, ZenzLanguageModel,
    ZenzPersonalization,
};
use beankey_llama::{CancellationFlag, LlamaContext, LlamaError, LlamaSequence};

pub use beankey_converter::{DEFAULT_INFERENCE_LIMIT, ZenzConversionError};

const PERSONALIZATION_N: usize = 5;
const PERSONALIZATION_DISCOUNT: f64 = 0.75;

pub(crate) struct ZenzPersonalizationModels {
    alpha: f32,
    base: EfficientNGram,
    personal: EfficientNGram,
}

impl ZenzPersonalizationModels {
    pub(crate) fn load(
        base: impl AsRef<Path>,
        personal: impl AsRef<Path>,
        alpha: f32,
    ) -> Result<Self, NGramError> {
        Ok(Self {
            alpha,
            base: EfficientNGram::open(base, PERSONALIZATION_N, PERSONALIZATION_DISCOUNT)?,
            personal: EfficientNGram::open(personal, PERSONALIZATION_N, PERSONALIZATION_DISCOUNT)?,
        })
    }

    pub(crate) fn request(&self) -> ZenzPersonalization<'_> {
        ZenzPersonalization {
            alpha: self.alpha,
            base: &self.base,
            personal: &self.personal,
        }
    }
}

/// Connection-local handle to the single model context.
///
/// Immutable metadata is cached outside the mutex so it stays available even
/// while another connection is decoding. A scoped burst guard acquires the
/// mutex once for a whole inference burst instead of once per model call.
#[derive(Clone)]
pub(crate) struct SharedZenzModel {
    model: Arc<Mutex<Box<dyn ZenzLanguageModel + Send>>>,
    vocabulary_size: usize,
    eos_token: i32,
    cancelled: Arc<AtomicBool>,
    llama_cancellation: Option<CancellationFlag>,
}

impl SharedZenzModel {
    pub(crate) fn new(model: Box<dyn ZenzLanguageModel + Send>) -> Self {
        Self::with_cancellation(model, None)
    }

    pub(crate) fn from_llama(model: LlamaModel) -> Self {
        let cancellation = model.cancellation_flag();
        Self::with_cancellation(Box::new(model), Some(cancellation))
    }

    fn with_cancellation(
        model: Box<dyn ZenzLanguageModel + Send>,
        llama_cancellation: Option<CancellationFlag>,
    ) -> Self {
        let vocabulary_size = model.vocabulary_size();
        let eos_token = model.eos_token();
        Self {
            model: Arc::new(Mutex::new(model)),
            vocabulary_size,
            eos_token,
            cancelled: Arc::new(AtomicBool::new(false)),
            llama_cancellation,
        }
    }

    /// Requests cooperative cancellation of in-flight inference.
    ///
    /// This never takes the model lock, so a deadline or session reset can stop
    /// a decode that another thread is currently running.
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(cancellation) = &self.llama_cancellation {
            cancellation.cancel();
        }
    }

    pub(crate) fn reset_cancellation(&self) {
        self.cancelled.store(false, Ordering::Release);
        if let Some(cancellation) = &self.llama_cancellation {
            cancellation.reset();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self
                .llama_cancellation
                .as_ref()
                .is_some_and(CancellationFlag::is_cancelled)
    }

    fn check_cancelled(&self) -> Result<(), ZenzInferenceError> {
        if self.is_cancelled() {
            Err(ZenzInferenceError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn lock(
        &self,
    ) -> Result<MutexGuard<'_, Box<dyn ZenzLanguageModel + Send>>, ZenzInferenceError> {
        self.check_cancelled()?;
        self.model.lock().map_err(|_| ZenzInferenceError::Poisoned)
    }

    /// Holds the model mutex for a whole inference burst.
    ///
    /// Callers must drop the guard before session state changes or IPC so the
    /// shared model is not serialized behind unrelated work.
    pub(crate) fn lock_scoped(&self) -> Result<ZenzModelBurst<'_>, ZenzInferenceError> {
        let model = self
            .model
            .lock()
            .map_err(|_| ZenzInferenceError::Poisoned)?;
        // A cancellation requested before this burst belongs to older work, so
        // clear it once this burst owns the model exclusively. Clearing before
        // the lock would let a queued request erase a cancellation that the
        // active burst is about to observe.
        self.reset_cancellation();
        Ok(ZenzModelBurst {
            shared: self,
            model,
        })
    }
}

impl ZenzLanguageModel for SharedZenzModel {
    fn vocabulary_size(&self) -> usize {
        self.vocabulary_size
    }

    fn eos_token(&self) -> i32 {
        self.eos_token
    }

    fn tokenize(&mut self, text: &str, add_special: bool) -> Result<Vec<i32>, ZenzInferenceError> {
        self.lock()?.tokenize(text, add_special)
    }

    fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        self.lock()?.token_to_piece(token)
    }

    fn next_logits(&mut self, tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        self.lock()?.next_logits(tokens)
    }

    fn logits_for_suffix(
        &mut self,
        tokens: &[i32],
        start_index: usize,
        sequence: ZenzInferenceSequence,
    ) -> Result<Vec<f32>, ZenzInferenceError> {
        self.lock()?
            .logits_for_suffix(tokens, start_index, sequence)
    }
}

/// Exclusive model guard for a single inference burst.
pub(crate) struct ZenzModelBurst<'a> {
    shared: &'a SharedZenzModel,
    model: MutexGuard<'a, Box<dyn ZenzLanguageModel + Send>>,
}

impl ZenzLanguageModel for ZenzModelBurst<'_> {
    fn vocabulary_size(&self) -> usize {
        self.shared.vocabulary_size
    }

    fn eos_token(&self) -> i32 {
        self.shared.eos_token
    }

    fn tokenize(&mut self, text: &str, add_special: bool) -> Result<Vec<i32>, ZenzInferenceError> {
        self.shared.check_cancelled()?;
        self.model.tokenize(text, add_special)
    }

    fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        self.shared.check_cancelled()?;
        self.model.token_to_piece(token)
    }

    fn next_logits(&mut self, tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        self.shared.check_cancelled()?;
        self.model.next_logits(tokens)
    }

    fn logits_for_suffix(
        &mut self,
        tokens: &[i32],
        start_index: usize,
        sequence: ZenzInferenceSequence,
    ) -> Result<Vec<f32>, ZenzInferenceError> {
        self.shared.check_cancelled()?;
        self.model.logits_for_suffix(tokens, start_index, sequence)
    }
}

pub struct LlamaModel {
    context: LlamaContext,
    cancellation: CancellationFlag,
}

impl LlamaModel {
    pub fn load(model_path: impl AsRef<Path>) -> Result<Self, LlamaError> {
        let context = LlamaContext::load(model_path)?;
        let cancellation = context.cancellation_flag();
        Ok(Self {
            context,
            cancellation,
        })
    }

    fn cancellation_flag(&self) -> CancellationFlag {
        self.cancellation.clone()
    }
}

impl ZenzLanguageModel for LlamaModel {
    fn vocabulary_size(&self) -> usize {
        self.context.vocabulary_size()
    }

    fn eos_token(&self) -> i32 {
        self.context.eos_token()
    }

    fn tokenize(&mut self, text: &str, add_special: bool) -> Result<Vec<i32>, ZenzInferenceError> {
        self.context
            .tokenize(text, add_special)
            .map_err(inference_error)
    }

    fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        self.context.token_to_piece(token).map_err(inference_error)
    }

    fn next_logits(&mut self, tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        self.context.next_logits(tokens).map_err(inference_error)
    }

    fn logits_for_suffix(
        &mut self,
        tokens: &[i32],
        start_index: usize,
        sequence: ZenzInferenceSequence,
    ) -> Result<Vec<f32>, ZenzInferenceError> {
        let sequence = match sequence {
            ZenzInferenceSequence::Evaluation => LlamaSequence::Evaluation,
            ZenzInferenceSequence::InputPrediction => LlamaSequence::InputPrediction,
        };
        self.context
            .logits(tokens, start_index, sequence)
            .map_err(inference_error)
    }
}

fn inference_error(error: LlamaError) -> ZenzInferenceError {
    match error {
        LlamaError::InputTooLong(tokens) => ZenzInferenceError::ContextCapacity {
            tokens,
            capacity: beankey_llama::CONTEXT_TOKEN_LIMIT,
        },
        LlamaError::CapacityExhausted => ZenzInferenceError::ContextCapacity {
            tokens: beankey_llama::CONTEXT_TOKEN_LIMIT,
            capacity: beankey_llama::CONTEXT_TOKEN_LIMIT,
        },
        LlamaError::Aborted => ZenzInferenceError::Cancelled,
        error => ZenzInferenceError::Message(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use beankey_converter::{ZenzInferenceError, ZenzLanguageModel};
    use beankey_llama::LlamaError;

    use super::{SharedZenzModel, inference_error};

    #[derive(Clone, Default)]
    struct CountingModel {
        calls: Arc<AtomicUsize>,
    }

    impl ZenzLanguageModel for CountingModel {
        fn vocabulary_size(&self) -> usize {
            8
        }

        fn eos_token(&self) -> i32 {
            2
        }

        fn tokenize(
            &mut self,
            _text: &str,
            _add_special: bool,
        ) -> Result<Vec<i32>, ZenzInferenceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![1])
        }

        fn token_to_piece(&mut self, _token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(b"x".to_vec())
        }

        fn next_logits(&mut self, _tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0.0; 8])
        }
    }

    fn poison(model: &SharedZenzModel) {
        let inner = Arc::clone(&model.model);
        let result = std::thread::spawn(move || {
            let _guard = inner.lock().expect("the fixture lock is fresh");
            panic!("poison the shared model mutex");
        })
        .join();
        assert!(result.is_err());
    }

    #[test]
    fn caches_metadata_without_taking_the_poisoned_model_lock() {
        let model = SharedZenzModel::new(Box::new(CountingModel::default()));
        poison(&model);

        assert_eq!(model.vocabulary_size(), 8);
        assert_eq!(model.eos_token(), 2);
    }

    #[test]
    fn poisoned_lock_returns_an_error_instead_of_panicking() {
        let mut model = SharedZenzModel::new(Box::new(CountingModel::default()));
        poison(&model);

        assert_eq!(
            model.tokenize("x", false).unwrap_err(),
            ZenzInferenceError::Poisoned
        );
        assert_eq!(
            model.lock_scoped().err(),
            Some(ZenzInferenceError::Poisoned)
        );
    }

    #[test]
    fn scoped_burst_holds_one_lock_across_model_calls() {
        let model = SharedZenzModel::new(Box::new(CountingModel::default()));
        let mut burst = model.lock_scoped().unwrap();
        assert!(model.model.try_lock().is_err());

        assert_eq!(burst.tokenize("x", false).unwrap(), vec![1]);
        assert_eq!(burst.next_logits(&[1]).unwrap(), vec![0.0; 8]);
        assert!(model.model.try_lock().is_err());

        drop(burst);
        assert!(model.model.try_lock().is_ok());
    }

    #[test]
    fn queued_burst_does_not_clear_the_active_burst_cancellation() {
        let model = SharedZenzModel::new(Box::new(CountingModel::default()));
        let queued_model = model.clone();
        let mut active = model.lock_scoped().unwrap();
        // The active burst is cancelled while it still owns the model lock.
        model.cancel();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let queued = scope.spawn(move || {
                entered_tx.send(()).unwrap();
                // Blocks on the mutex until the active burst releases it.
                queued_model.lock_scoped().map(|_| ())
            });
            entered_rx.recv().unwrap();
            // Give a caller that clears the flag before locking time to reach
            // that point; the fix must not clear it until it owns the lock.
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert_eq!(
                active.tokenize("x", false).unwrap_err(),
                ZenzInferenceError::Cancelled,
                "a queued request must not clear the active request's cancellation"
            );

            drop(active);
            assert!(
                queued.join().unwrap().is_ok(),
                "the queued burst must start fresh once it owns the model"
            );
        });
    }

    #[test]
    fn cancellation_stops_the_burst_and_later_calls_without_retrying() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut model = SharedZenzModel::new(Box::new(CountingModel {
            calls: Arc::clone(&calls),
        }));
        let mut burst = model.lock_scoped().unwrap();
        burst.tokenize("x", false).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Cancellation must not wait for the model mutex held by this burst.
        model.cancel();
        assert_eq!(
            burst.tokenize("x", false).unwrap_err(),
            ZenzInferenceError::Cancelled
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        drop(burst);

        assert_eq!(
            model.next_logits(&[1]).unwrap_err(),
            ZenzInferenceError::Cancelled
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        model.reset_cancellation();
        assert_eq!(model.next_logits(&[1]).unwrap(), vec![0.0; 8]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn aborted_llama_decode_maps_to_cancellation() {
        let error = inference_error(LlamaError::Aborted);
        assert_eq!(error, ZenzInferenceError::Cancelled);
        assert!(error.is_cancelled());
    }

    #[test]
    fn exhausted_kv_capacity_stays_a_context_capacity_error() {
        assert!(inference_error(LlamaError::CapacityExhausted).is_context_capacity_exceeded());
    }
}
