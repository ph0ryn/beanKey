use std::sync::OnceLock;

use beankey_llama::{
    CONTEXT_TOKEN_LIMIT, FIXED_MICRO_BATCH_SIZE, LlamaContext, LlamaError, LlamaSequence,
};

const PROMPTS: [&str; 4] = [
    "\u{ee00}テスト\u{ee01}候補",
    "\u{ee00}ハシ\u{ee01}箸",
    "\u{ee02}前文脈\u{ee00}カンジ\u{ee01}漢字",
    "\u{ee00}これはテストです\u{ee01}",
];

/// Isolated single-sequence reference logits for one prompt.
///
/// Every comparison against a pristine decode reuses these instead of loading
/// another model and running the same reference prefill again.
struct ReferenceLogits {
    tokens: Vec<i32>,
    batched: Vec<f32>,
    cached: Vec<f32>,
}

/// Reference logits for [`PROMPTS`], computed once per model load.
///
/// Each prompt gets its own fresh context so it stays the same isolated
/// baseline no matter which test or traversal asks for it first.
fn reference_logits() -> &'static [ReferenceLogits] {
    static REFERENCE_LOGITS: OnceLock<Vec<ReferenceLogits>> = OnceLock::new();
    REFERENCE_LOGITS.get_or_init(|| {
        PROMPTS
            .iter()
            .map(|prompt| {
                let mut reference = fixed_context();
                let tokens = reference.tokenize(prompt, true).unwrap();
                // Match decode batch sizes, but use one sequence in the reference
                // so it reuses its own prefix instead of sharing it from another
                // sequence.
                let batched = reference
                    .logits(&tokens, 0, LlamaSequence::InputPrediction)
                    .unwrap();
                let cached = reference.next_logits(&tokens).unwrap();
                ReferenceLogits {
                    tokens,
                    batched,
                    cached,
                }
            })
            .collect()
    })
}

fn fixed_context() -> LlamaContext {
    LlamaContext::load(crate::model_assets::fixed_model()).unwrap()
}

fn long_tokens(context: &LlamaContext, prompt: &str) -> Vec<i32> {
    let mut tokens = context.tokenize(prompt, true).unwrap();
    let continuation = context.tokenize(prompt, false).unwrap();
    assert!(!continuation.is_empty());
    // Two such sequences do not fit together in the unified KV cache.
    while tokens.len() <= CONTEXT_TOKEN_LIMIT / 2 {
        tokens.extend_from_slice(&continuation);
    }
    assert!(tokens.len() <= CONTEXT_TOKEN_LIMIT);
    tokens
}

fn top_token(values: &[f32]) -> usize {
    values
        .iter()
        .enumerate()
        .max_by(|(_, left), (_, right)| left.total_cmp(right))
        .unwrap()
        .0
}

fn probabilities(values: &[f32]) -> Vec<f64> {
    let maximum = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let weights: Vec<_> = values
        .iter()
        .map(|value| (f64::from(*value) - f64::from(maximum)).exp())
        .collect();
    let sum: f64 = weights.iter().sum();
    weights.into_iter().map(|value| value / sum).collect()
}

fn assert_token_predictions(
    label: &str,
    actual: &[f32],
    expected: &[f32],
    vocabulary_size: usize,
) -> f64 {
    assert_eq!(actual.len(), expected.len(), "{label}: logit count changed");
    assert!(!actual.is_empty(), "{label}: no logits returned");
    assert_eq!(actual.len() % vocabulary_size, 0);
    let mut maximum_variation = 0.0_f64;
    for (row, (actual, expected)) in actual
        .chunks_exact(vocabulary_size)
        .zip(expected.chunks_exact(vocabulary_size))
        .enumerate()
    {
        assert!(
            actual.iter().chain(expected).all(|value| value.is_finite()),
            "{label}: non-finite logit in row {row}"
        );
        assert_eq!(
            top_token(actual),
            top_token(expected),
            "{label}: token changed in row {row}"
        );
        let variation = probabilities(actual)
            .iter()
            .zip(probabilities(expected))
            .map(|(left, right)| (left - right).abs())
            .sum::<f64>()
            / 2.0;
        maximum_variation = maximum_variation.max(variation);
    }
    maximum_variation
}

fn compare_shared_prefix(context: &mut LlamaContext, prompt_index: usize, history: &str) -> f64 {
    let prompt = PROMPTS[prompt_index];
    let reference = &reference_logits()[prompt_index];
    let tokens = context.tokenize(prompt, true).unwrap();
    assert_eq!(
        tokens, reference.tokens,
        "{history}: tokenization diverged for {prompt:?}"
    );
    let vocabulary_size = context.vocabulary_size();
    let batched = context
        .logits(&tokens, 0, LlamaSequence::Evaluation)
        .unwrap();
    let cached = context.next_logits(&tokens).unwrap();
    assert_eq!(batched.len(), tokens.len() * vocabulary_size);
    assert_eq!(cached.len(), vocabulary_size);
    assert_token_predictions(
        &format!("{history}: batched versus cached for {prompt:?}"),
        &batched[batched.len() - vocabulary_size..],
        &cached,
        vocabulary_size,
    );

    let mut maximum_variation = 0.0_f64;
    for (mode, actual, expected) in [
        ("batched", &batched, &reference.batched),
        ("cached", &cached, &reference.cached),
    ] {
        let variation = assert_token_predictions(
            &format!("{history}: {mode} for {prompt:?}"),
            actual,
            expected,
            vocabulary_size,
        );
        eprintln!("{history}: {mode} for {prompt:?}: maximum row total variation = {variation}");
        maximum_variation = maximum_variation.max(variation);
    }
    maximum_variation
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn isolated_prefix_sharing_preserves_logits() {
    for (prompt_index, prompt) in PROMPTS.iter().enumerate() {
        // No previous prompt history affects allocation. Retain the numerical
        // bound for this isolated prefix-copy baseline and its same-sequence
        // reference, including their matching prefill batches.
        let variation = compare_shared_prefix(&mut fixed_context(), prompt_index, "isolated");
        assert!(
            variation < 0.01,
            "isolated prefix sharing changed the distribution by {variation} for {prompt:?}"
        );
    }
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn oversized_requests_preserve_the_context_for_shorter_input() {
    let mut context = fixed_context();
    let tokens = context.tokenize(PROMPTS[0], true).unwrap();
    let oversized = vec![tokens[0]; CONTEXT_TOKEN_LIMIT + 1];
    let vocabulary_size = context.vocabulary_size();
    for sequence in [LlamaSequence::Evaluation, LlamaSequence::InputPrediction] {
        let before = context.logits(&tokens, 0, sequence).unwrap();
        assert!(matches!(
            context.logits(&oversized, 0, sequence),
            Err(LlamaError::InputTooLong(count)) if count == oversized.len()
        ));
        let recovered = context.logits(&tokens, 0, sequence).unwrap();
        assert_token_predictions(
            "short input after a capacity rejection",
            &recovered,
            &before,
            vocabulary_size,
        );
    }
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn invalid_tokens_are_rejected_before_kv_mutation() {
    for (sequence, other_sequence) in [
        (LlamaSequence::Evaluation, LlamaSequence::InputPrediction),
        (LlamaSequence::InputPrediction, LlamaSequence::Evaluation),
    ] {
        let mut context = fixed_context();
        let vocabulary_size = context.vocabulary_size();
        let tokens = context.tokenize(PROMPTS[0], true).unwrap();
        let other_tokens = context.tokenize(PROMPTS[1], true).unwrap();
        let before = context.logits(&tokens, 0, sequence).unwrap();
        let other_before = context.logits(&other_tokens, 0, other_sequence).unwrap();
        let last_index = other_tokens.len() - 1;

        for invalid_token in [-1, vocabulary_size as i32, i32::MAX] {
            // Validation must reject before any KV removal or prefix copy.
            let mut invalid_tokens = other_tokens.clone();
            invalid_tokens[last_index] = invalid_token;
            assert_eq!(
                context.logits(&invalid_tokens, last_index, sequence),
                Err(LlamaError::InvalidToken(invalid_token))
            );

            // Both sequences keep their intact KV state, including their cached prefixes.
            let other_after = context
                .logits(&other_tokens, last_index, other_sequence)
                .unwrap();
            assert_token_predictions(
                "unaffected sequence after invalid token rejection",
                &other_after,
                &other_before[last_index * vocabulary_size..],
                vocabulary_size,
            );
            let recovered = context.logits(&tokens, 0, sequence).unwrap();
            assert_token_predictions(
                "target sequence after invalid token rejection",
                &recovered,
                &before,
                vocabulary_size,
            );
        }
    }
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn cooperative_cancellation_aborts_only_the_target_sequence() {
    let mut context = fixed_context();
    let vocabulary_size = context.vocabulary_size();
    let tokens = context.tokenize(PROMPTS[0], true).unwrap();
    let other_tokens = context.tokenize(PROMPTS[1], true).unwrap();
    let before = context
        .logits(&tokens, 0, LlamaSequence::Evaluation)
        .unwrap();
    let other_before = context
        .logits(&other_tokens, 0, LlamaSequence::InputPrediction)
        .unwrap();

    let cancellation = context.cancellation_flag();
    cancellation.cancel();
    assert_eq!(
        context.logits(&tokens, 0, LlamaSequence::Evaluation),
        Err(LlamaError::Aborted)
    );
    cancellation.reset();

    // Cancelling one request must leave the other sequence's cached KV reusable.
    let last_index = other_tokens.len() - 1;
    let other_after = context
        .logits(&other_tokens, last_index, LlamaSequence::InputPrediction)
        .unwrap();
    assert_token_predictions(
        "unaffected sequence after cooperative cancellation",
        &other_after,
        &other_before[last_index * vocabulary_size..],
        vocabulary_size,
    );
    let recovered = context
        .logits(&tokens, 0, LlamaSequence::Evaluation)
        .unwrap();
    assert_token_predictions(
        "target sequence after cooperative cancellation",
        &recovered,
        &before,
        vocabulary_size,
    );
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn prefix_cached_decoding_matches_cold_decode_across_ubatches() {
    let mut context = fixed_context();
    let vocabulary_size = context.vocabulary_size();
    let start_index = FIXED_MICRO_BATCH_SIZE;
    let requested_rows = FIXED_MICRO_BATCH_SIZE + 1; // one more row than one ubatch
    let mut tokens = long_tokens(&context, PROMPTS[2]);
    // Align the cached prefix to the ubatch boundary so cached and cold decode
    // split the requested suffix into identical ubatches (64 + 1) across backends.
    tokens.truncate(start_index + requested_rows);
    assert_eq!(tokens.len(), start_index + requested_rows);

    // Warm the sequence's own KV prefix, then request output rows that span two ubatches.
    context
        .logits(&tokens, tokens.len() - 1, LlamaSequence::Evaluation)
        .unwrap();
    let cached = context
        .logits(&tokens, start_index, LlamaSequence::Evaluation)
        .unwrap();
    assert_eq!(cached.len(), requested_rows * vocabulary_size);

    let mut reference = fixed_context();
    let cold = reference
        .logits(&tokens, start_index, LlamaSequence::Evaluation)
        .unwrap();
    let variation = assert_token_predictions(
        "prefix-cached multi-ubatch decoding",
        &cached,
        &cold,
        vocabulary_size,
    );
    assert!(
        variation < 0.05,
        "prefix-cached multi-ubatch decoding changed the distribution by {variation}"
    );
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn unified_kv_eviction_cold_retries_and_keeps_decoding() {
    let mut context = fixed_context();
    let vocabulary_size = context.vocabulary_size();
    let first = long_tokens(&context, PROMPTS[0]);
    let second = long_tokens(&context, PROMPTS[1]);
    assert_ne!(first, second);
    assert!(
        first.len() + second.len() > CONTEXT_TOKEN_LIMIT,
        "the two sequences must not fit in the unified KV cache together"
    );

    // The first sequence occupies more than half of the unified cache.
    let first_last_index = first.len() - 1;
    context
        .logits(&first, first_last_index, LlamaSequence::Evaluation)
        .unwrap();

    // The second prefill has no KV slot left, so the context evicts both sequences and retries cold.
    let second_last_index = second.len() - 1;
    let evicted = context
        .logits(&second, second_last_index, LlamaSequence::InputPrediction)
        .unwrap();
    let mut reference = fixed_context();
    let expected = reference
        .logits(&second, second_last_index, LlamaSequence::InputPrediction)
        .unwrap();
    assert_token_predictions(
        "cold retry after unified KV eviction",
        &evicted,
        &expected,
        vocabulary_size,
    );

    // Both evicted sequences were forgotten, so a fresh prompt decodes from a clean cache.
    let tokens = context.tokenize(PROMPTS[2], true).unwrap();
    let recovered = context
        .logits(&tokens, 0, LlamaSequence::Evaluation)
        .unwrap();
    let mut fresh = fixed_context();
    let expected = fresh.logits(&tokens, 0, LlamaSequence::Evaluation).unwrap();
    assert_token_predictions(
        "fresh decode after unified KV eviction",
        &recovered,
        &expected,
        vocabulary_size,
    );
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn prompt_history_preserves_token_predictions() {
    let forward: Vec<usize> = (0..PROMPTS.len()).collect();
    let mut reversed = forward.clone();
    reversed.reverse();
    for (history, prompt_order) in [("forward", forward), ("reverse", reversed)] {
        let mut context = fixed_context();
        for prompt_index in prompt_order {
            // Retained sequences can change physical KV order and floating-point
            // accumulation even on the same CPU. Keep TV as a diagnostic (visible
            // with --nocapture), not a fixed bound across different KV layouts.
            compare_shared_prefix(&mut context, prompt_index, history);
        }
    }
}
