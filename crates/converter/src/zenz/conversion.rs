use std::error::Error;
use std::fmt;

use crate::kana::to_katakana;
use crate::zenz::{AlternativeConstraint, CandidateEvaluation, ZenzEvaluationRequest};
use crate::{
    Candidate, ComposingText, ConversionError, ConversionSession, DictionaryMetadata,
    InputTableRegistry, NormalConverter, PrefixConstraint, ZenzEvaluator, ZenzInferenceError,
    ZenzLanguageModel, ZenzPersonalization, ZenzVersionConfig,
};

pub const DEFAULT_INFERENCE_LIMIT: usize = 10;

pub struct ZenzConversionOptions<'a> {
    pub version: &'a ZenzVersionConfig,
    pub request_rich_candidates: bool,
    pub inference_limit: usize,
    pub personalization: Option<ZenzPersonalization<'a>>,
}

#[derive(Clone, Debug, Default)]
pub struct ZenzConversionCache {
    input: String,
    constraint: PrefixConstraint,
    satisfying_candidate: Option<Candidate>,
    evaluated_satisfying_candidate: Option<Candidate>,
}

impl ZenzConversionCache {
    fn constraint_for(&self, input: &str) -> PrefixConstraint {
        if let Some(candidate) = &self.satisfying_candidate {
            let mut remaining = input;
            let mut bytes = Vec::new();
            for entry in &candidate.entries {
                let Some(next) = remaining.strip_prefix(&entry.ruby) else {
                    break;
                };
                bytes.extend_from_slice(entry.word.as_bytes());
                remaining = next;
            }
            return PrefixConstraint::new(bytes);
        }
        if input.starts_with(&self.input) {
            return PrefixConstraint {
                bytes: self.constraint.bytes.clone(),
                has_eos: false,
                ignore_memory_and_user_dictionary: self
                    .constraint
                    .ignore_memory_and_user_dictionary,
                ..PrefixConstraint::default()
            };
        }
        PrefixConstraint::default()
    }

    fn update(
        &mut self,
        input: String,
        constraint: PrefixConstraint,
        satisfying_candidate: Option<Candidate>,
        evaluated_satisfying_candidate: Option<Candidate>,
    ) {
        self.input = input;
        self.constraint = constraint;
        self.satisfying_candidate = satisfying_candidate;
        self.evaluated_satisfying_candidate = evaluated_satisfying_candidate;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZenzConversionOutcome {
    pub evaluated: Option<Candidate>,
    pub candidates: Vec<Candidate>,
}

#[derive(Debug)]
pub enum ZenzConversionError {
    Conversion(ConversionError),
    Inference(ZenzInferenceError),
}

impl fmt::Display for ZenzConversionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conversion(error) => error.fmt(formatter),
            Self::Inference(error) => error.fmt(formatter),
        }
    }
}

impl Error for ZenzConversionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Conversion(error) => Some(error),
            Self::Inference(error) => Some(error),
        }
    }
}

impl From<ConversionError> for ZenzConversionError {
    fn from(value: ConversionError) -> Self {
        Self::Conversion(value)
    }
}

impl From<ZenzInferenceError> for ZenzConversionError {
    fn from(value: ZenzInferenceError) -> Self {
        Self::Inference(value)
    }
}

pub fn convert(
    session: &ConversionSession,
    converter: &NormalConverter<'_>,
    tables: &InputTableRegistry,
    model: &mut dyn ZenzLanguageModel,
    evaluator: &mut ZenzEvaluator,
    cache: &mut ZenzConversionCache,
    options: ZenzConversionOptions<'_>,
) -> Result<ZenzConversionOutcome, ZenzConversionError> {
    convert_composing(
        session,
        session.composing(),
        session.zenz_model_composing(),
        converter,
        tables,
        model,
        evaluator,
        cache,
        options,
    )
}

/// Runs the re-search loop against an explicit conversion target. Prediction
/// supplies its predicted composition without cloning the whole session.
#[allow(clippy::too_many_arguments)]
pub(crate) fn convert_composing(
    session: &ConversionSession,
    composing: &ComposingText,
    model_composing: &ComposingText,
    converter: &NormalConverter<'_>,
    tables: &InputTableRegistry,
    model: &mut dyn ZenzLanguageModel,
    evaluator: &mut ZenzEvaluator,
    cache: &mut ZenzConversionCache,
    options: ZenzConversionOptions<'_>,
) -> Result<ZenzConversionOutcome, ZenzConversionError> {
    let lattice_input = to_katakana(&composing.surface());
    let model_input = to_katakana(&model_composing.surface());
    let input_cursor_position = Some(model_composing.cursor());
    let defers_evaluation_for_pending_input = !options.request_rich_candidates
        && options.personalization.is_none()
        && session.pending_zenz_suffix_count(model_composing, tables) > 0;
    let mut constraint =
        session.constrain_zenz_prefix_for(composing, cache.constraint_for(&lattice_input));
    let mut constructed_candidates = Vec::<Candidate>::new();
    let mut inserted_candidates = Vec::<Candidate>::new();
    let mut remaining_inferences = options.inference_limit;

    loop {
        let draft = session
            .zenz_draft(
                composing,
                converter,
                tables,
                if constraint.is_empty() {
                    2
                } else if options.request_rich_candidates {
                    3
                } else {
                    1
                },
                &constraint,
            )?
            .to_vec();
        constructed_candidates.extend(draft.iter().cloned());
        let Some((mut candidate_index, mut candidate)) = best_candidate(&draft) else {
            cache.update(lattice_input, PrefixConstraint::default(), None, None);
            return Ok(ZenzConversionOutcome {
                evaluated: None,
                candidates: inserted_candidates,
            });
        };
        'review: loop {
            inserted_candidates.insert(0, candidate.clone());
            if remaining_inferences == 0 {
                cache.update(lattice_input, constraint, Some(candidate), None);
                return Ok(ZenzConversionOutcome {
                    evaluated: None,
                    candidates: inserted_candidates,
                });
            }
            if defers_evaluation_for_pending_input {
                let evaluated = (!constraint.is_empty())
                    .then(|| cache.evaluated_satisfying_candidate.clone())
                    .flatten();
                cache.update(lattice_input, constraint, evaluated.clone(), evaluated);
                return Ok(ZenzConversionOutcome {
                    evaluated: None,
                    candidates: inserted_candidates,
                });
            }

            let evaluation = evaluator.evaluate(
                model,
                ZenzEvaluationRequest {
                    input: &model_input,
                    input_cursor_position,
                    candidate: &candidate,
                    request_rich_candidates: options.request_rich_candidates,
                    prefix_constraint: &constraint,
                    personalization: options.personalization,
                    version: options.version,
                },
            )?;
            remaining_inferences -= 1;
            match evaluation {
                CandidateEvaluation::Pass { alternatives, .. } => {
                    if options.request_rich_candidates {
                        insert_rich_candidates(
                            session,
                            composing,
                            converter,
                            tables,
                            &mut inserted_candidates,
                            &constructed_candidates,
                            alternatives,
                        )?;
                    }
                    cache.update(
                        lattice_input,
                        constraint,
                        Some(candidate.clone()),
                        Some(candidate.clone()),
                    );
                    return Ok(ZenzConversionOutcome {
                        evaluated: Some(candidate),
                        candidates: inserted_candidates,
                    });
                }
                CandidateEvaluation::FixRequired(bytes) => {
                    let mut next = PrefixConstraint::normalized(
                        bytes,
                        false,
                        constraint.ignore_memory_and_user_dictionary,
                    );
                    next.fixed_prefix = constraint.fixed_prefix;
                    match review_rejection(
                        &mut constraint,
                        next,
                        &draft,
                        candidate_index,
                        &candidate,
                    ) {
                        ReviewAction::Fail => {
                            cache.update(lattice_input, PrefixConstraint::default(), None, None);
                            return Ok(ZenzConversionOutcome {
                                evaluated: None,
                                candidates: inserted_candidates,
                            });
                        }
                        ReviewAction::Retry(index) => {
                            candidate_index = index;
                            candidate = draft[index].clone();
                            continue 'review;
                        }
                        ReviewAction::Research => break 'review,
                    }
                }
                CandidateEvaluation::WholeResult(result) => {
                    let mut next = PrefixConstraint::normalized(
                        result.into_bytes(),
                        true,
                        constraint.ignore_memory_and_user_dictionary,
                    );
                    next.fixed_prefix = constraint.fixed_prefix;
                    match review_rejection(
                        &mut constraint,
                        next,
                        &draft,
                        candidate_index,
                        &candidate,
                    ) {
                        ReviewAction::Fail => {
                            cache.update(lattice_input, PrefixConstraint::default(), None, None);
                            return Ok(ZenzConversionOutcome {
                                evaluated: None,
                                candidates: inserted_candidates,
                            });
                        }
                        ReviewAction::Retry(index) => {
                            candidate_index = index;
                            candidate = draft[index].clone();
                            continue 'review;
                        }
                        ReviewAction::Research => break 'review,
                    }
                }
            }
        }
    }
}

fn best_candidate(candidates: &[Candidate]) -> Option<(usize, Candidate)> {
    candidates
        .iter()
        .enumerate()
        .max_by(|(_, left), (_, right)| left.value.total_cmp(&right.value))
        .map(|(index, candidate)| (index, candidate.clone()))
}

enum ReviewAction {
    Fail,
    Retry(usize),
    Research,
}

fn review_rejection(
    constraint: &mut PrefixConstraint,
    next: PrefixConstraint,
    candidates: &[Candidate],
    candidate_index: usize,
    candidate: &Candidate,
) -> ReviewAction {
    if *constraint == next {
        if !constraint.ignore_memory_and_user_dictionary
            && candidate_uses_personal_dictionary(candidate)
        {
            constraint.ignore_memory_and_user_dictionary = true;
            return retry_candidate(candidates, candidate_index, &next)
                .map_or(ReviewAction::Research, ReviewAction::Retry);
        }
        return ReviewAction::Fail;
    }

    let incremental = next.bytes.starts_with(&constraint.bytes);
    *constraint = next;
    if incremental && let Some(index) = retry_candidate(candidates, candidate_index, constraint) {
        return ReviewAction::Retry(index);
    }
    ReviewAction::Research
}

fn retry_candidate(
    candidates: &[Candidate],
    current_index: usize,
    constraint: &PrefixConstraint,
) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .find_map(|(index, candidate)| {
            (index != current_index
                && constraint.is_satisfied_by(candidate.text.as_bytes())
                && heuristic_retry_validation(candidate))
            .then_some(index)
        })
}

fn heuristic_retry_validation(candidate: &Candidate) -> bool {
    !candidate.text.contains(['\u{3099}', '\u{309a}'])
}

fn insert_rich_candidates(
    session: &ConversionSession,
    composing: &ComposingText,
    converter: &NormalConverter<'_>,
    tables: &InputTableRegistry,
    inserted: &mut Vec<Candidate>,
    constructed: &[Candidate],
    alternatives: Vec<AlternativeConstraint>,
) -> Result<(), ConversionError> {
    for alternative in alternatives
        .into_iter()
        .rev()
        .filter(|alternative| alternative.probability_ratio > 0.25)
    {
        let constraint = PrefixConstraint::normalized(alternative.bytes, false, false);
        let existing = constructed
            .iter()
            .filter(|candidate| constraint.is_satisfied_by(candidate.text.as_bytes()))
            .max_by(|left, right| left.value.total_cmp(&right.value))
            .cloned();
        let candidate = if existing.is_some() {
            existing
        } else if alternative.probability_ratio > 0.5 {
            best_candidate(&session.zenz_draft(composing, converter, tables, 3, &constraint)?)
                .map(|(_, candidate)| candidate)
        } else {
            None
        };
        if let Some(candidate) = candidate {
            inserted.insert(1.min(inserted.len()), candidate);
        }
    }
    Ok(())
}

fn candidate_uses_personal_dictionary(candidate: &Candidate) -> bool {
    candidate.entries.iter().any(|entry| {
        entry.metadata.contains(DictionaryMetadata::LEARNED)
            || entry.metadata.contains(DictionaryMetadata::USER_DICTIONARY)
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::{
        ConversionSession, DictionaryStore, InputStyle, InputTableRegistry, NormalConverter,
        PrefixConstraint, ZenzEvaluator, ZenzInferenceError, ZenzLanguageModel, ZenzV3Config,
        ZenzVersionConfig,
    };

    use super::{
        ReviewAction, ZenzConversionCache, ZenzConversionOptions, convert, review_rejection,
    };

    struct PrefixModel {
        evaluations: usize,
        prompts: Vec<String>,
    }

    struct PassModel {
        evaluations: usize,
    }

    impl ZenzLanguageModel for PassModel {
        fn vocabulary_size(&self) -> usize {
            4
        }

        fn eos_token(&self) -> i32 {
            2
        }

        fn tokenize(
            &mut self,
            _text: &str,
            add_special: bool,
        ) -> Result<Vec<i32>, ZenzInferenceError> {
            Ok(vec![if add_special { 1 } else { 3 }])
        }

        fn token_to_piece(&mut self, _token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
            Ok(b"x".to_vec())
        }

        fn next_logits(&mut self, _tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
            self.evaluations += 1;
            Ok(vec![0.0, 0.0, 0.0, 10.0])
        }
    }

    impl ZenzLanguageModel for PrefixModel {
        fn vocabulary_size(&self) -> usize {
            5
        }

        fn eos_token(&self) -> i32 {
            2
        }

        fn tokenize(
            &mut self,
            text: &str,
            add_special: bool,
        ) -> Result<Vec<i32>, ZenzInferenceError> {
            if add_special {
                self.prompts.push(text.to_owned());
            }
            Ok(if add_special {
                vec![1]
            } else if text == "箸" {
                vec![4]
            } else {
                vec![3]
            })
        }

        fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
            Ok(match token {
                4 => "箸".as_bytes().to_vec(),
                _ => b"x".to_vec(),
            })
        }

        fn next_logits(&mut self, _tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
            self.evaluations += 1;
            Ok(vec![0.0, 0.0, 0.0, 1.0, 10.0])
        }
    }

    fn dictionary_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets/dictionary/azookeyKanaKanji/Dictionary")
    }

    fn session() -> (DictionaryStore, InputTableRegistry, ConversionSession) {
        let dictionary = DictionaryStore::open(dictionary_root()).unwrap();
        let tables = InputTableRegistry::new();
        let mut session = ConversionSession::new();
        session.insert_str("はし", InputStyle::Direct, &tables);
        (dictionary, tables, session)
    }

    #[test]
    fn constrains_a_retried_draft_to_the_model_prefix() {
        let (dictionary, tables, session) = session();
        let converter = NormalConverter::new(&dictionary);
        let mut model = PrefixModel {
            evaluations: 0,
            prompts: Vec::new(),
        };
        let mut evaluator = ZenzEvaluator::default();
        let mut cache = ZenzConversionCache::default();

        let outcome = convert(
            &session,
            &converter,
            &tables,
            &mut model,
            &mut evaluator,
            &mut cache,
            ZenzConversionOptions {
                version: &ZenzVersionConfig::default(),
                request_rich_candidates: false,
                inference_limit: 10,
                personalization: None,
            },
        )
        .unwrap();

        assert_eq!(outcome.candidates[0].text, "箸");
        assert_eq!(model.evaluations, 1);
        assert_eq!(cache.constraint_for("ハシデ").bytes, "箸".as_bytes());
    }

    #[test]
    fn convert_returns_candidates_without_mutating_the_session() {
        let (dictionary, tables, mut session) = session();
        let converter = NormalConverter::new(&dictionary);
        let mut model = PassModel { evaluations: 0 };
        let mut evaluator = ZenzEvaluator::default();
        let mut cache = ZenzConversionCache::default();

        let outcome = convert(
            &session,
            &converter,
            &tables,
            &mut model,
            &mut evaluator,
            &mut cache,
            ZenzConversionOptions {
                version: &ZenzVersionConfig::default(),
                request_rich_candidates: false,
                inference_limit: 1,
                personalization: None,
            },
        )
        .unwrap();

        assert!(!outcome.candidates.is_empty());
        assert!(session.candidates().is_empty());
        session.insert_str("ん", InputStyle::Direct, &tables);
        assert!(session.candidates().is_empty());
    }

    #[test]
    fn returns_the_initial_draft_when_the_inference_limit_is_zero() {
        let (dictionary, tables, session) = session();
        let converter = NormalConverter::new(&dictionary);
        let mut model = PrefixModel {
            evaluations: 0,
            prompts: Vec::new(),
        };
        let mut evaluator = ZenzEvaluator::default();
        let mut cache = ZenzConversionCache::default();

        let outcome = convert(
            &session,
            &converter,
            &tables,
            &mut model,
            &mut evaluator,
            &mut cache,
            ZenzConversionOptions {
                version: &ZenzVersionConfig::default(),
                request_rich_candidates: false,
                inference_limit: 0,
                personalization: None,
            },
        )
        .unwrap();
        assert!(!outcome.candidates.is_empty());
        assert_eq!(model.evaluations, 0);
    }

    #[test]
    fn includes_the_internal_composition_cursor_in_the_zenz_prompt() {
        let (dictionary, tables, mut session) = session();
        session.move_cursor(-1);
        let converter = NormalConverter::new(&dictionary);
        let mut model = PrefixModel {
            evaluations: 0,
            prompts: Vec::new(),
        };
        let mut evaluator = ZenzEvaluator::default();
        let mut cache = ZenzConversionCache::default();

        session.with_segment_request(&tables, |segment| {
            convert(
                segment,
                &converter,
                &tables,
                &mut model,
                &mut evaluator,
                &mut cache,
                ZenzConversionOptions {
                    version: &ZenzVersionConfig::V3(ZenzV3Config {
                        enable_alignment_separator: true,
                        ..Default::default()
                    }),
                    request_rich_candidates: false,
                    inference_limit: 1,
                    personalization: None,
                },
            )
            .unwrap();
        });

        assert!(
            model
                .prompts
                .iter()
                .any(|prompt| prompt.contains("\u{ee00}ハ\u{ee08}シ\u{ee01}"))
        );
    }

    #[test]
    fn repeated_model_constraint_is_not_cached_as_satisfied() {
        let (dictionary, tables, mut session) = session();
        let converter = NormalConverter::new(&dictionary);
        let candidates = session
            .request_zenz_draft(&converter, &tables, 2, &PrefixConstraint::default())
            .unwrap();
        let candidate = candidates[0].clone();
        let mut constraint = PrefixConstraint::new(b"x".to_vec());

        let action = review_rejection(
            &mut constraint,
            PrefixConstraint::new(b"x".to_vec()),
            &candidates,
            0,
            &candidate,
        );

        assert!(matches!(action, ReviewAction::Fail));
    }

    #[test]
    fn pending_roman_suffix_does_not_replace_the_last_evaluated_candidate() {
        let (dictionary, tables, mut session) = session();
        let converter = NormalConverter::new(&dictionary);
        let mut model = PassModel { evaluations: 0 };
        let mut evaluator = ZenzEvaluator::default();
        let mut cache = ZenzConversionCache::default();
        let version = ZenzVersionConfig::default();
        let options = || ZenzConversionOptions {
            version: &version,
            request_rich_candidates: false,
            inference_limit: 5,
            personalization: None,
        };

        convert(
            &session,
            &converter,
            &tables,
            &mut model,
            &mut evaluator,
            &mut cache,
            options(),
        )
        .unwrap();
        let evaluated = cache.evaluated_satisfying_candidate.clone().unwrap();
        let evaluations = model.evaluations;

        session.insert_str("n", InputStyle::RomanToKana, &tables);
        assert_eq!(
            session.pending_zenz_suffix_count(session.zenz_model_composing(), &tables),
            1
        );
        let reused = convert(
            &session,
            &converter,
            &tables,
            &mut model,
            &mut evaluator,
            &mut cache,
            options(),
        )
        .unwrap();

        assert_eq!(model.evaluations, evaluations);
        assert!(reused.evaluated.is_none());
        assert_ne!(reused.candidates[0].text, evaluated.text);
        assert_eq!(
            cache
                .evaluated_satisfying_candidate
                .as_ref()
                .map(|candidate| &candidate.text),
            Some(&evaluated.text)
        );
    }
}
