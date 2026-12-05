mod dictionary;
mod error;
mod foreign;
mod input;
mod kana;
mod lattice;
mod learning;
mod lm_typo;
mod ngram;
mod post_prediction;
mod session;
mod shortcut;
mod special;
mod template;
mod text_replacer;
mod typo;
mod zenz;

pub use dictionary::{
    CharacterIdMap, DictionaryBinaryError, DictionaryEntry, DictionaryError, DictionaryMatch,
    DictionaryMetadata, DictionaryStore, Louds, LoudsError, MeaningMatrix, UserDictionary,
    escaped_identifier, parse_connection_cost_line, parse_entry_shard,
};
pub use error::ConversionError;
pub use foreign::{
    ForeignCompletionProvider, ForeignLanguage, HunspellCompleter, HunspellError, KeyboardLanguage,
};
pub use input::{
    ComposingCount, ComposingText, DifferenceSuffix, FormatError, FormatErrorKind, FormatReport,
    FormatSide, InputElement, InputModifier, InputPiece, InputStyle, InputTable,
    InputTableExportError, InputTableId, InputTableRegistry, KeyElement, ValueElement,
};
pub use kana::{to_hiragana, to_katakana};
pub use lattice::{Candidate, ConversionContext, NormalConverter};
pub use learning::{LearningError, LearningMemory, LearningMode};
pub use lm_typo::{
    LmTypoCandidate, LmTypoConfig, experimental_typo_correction,
    experimental_typo_correction_with_reference,
};
pub use ngram::{EfficientNGram, NGramError, NGramLanguageModel, ZenzTokenizer};
pub use post_prediction::{
    PostCompositionPrediction, PostCompositionPredictor, PostPredictionKind,
};
pub use session::{
    ConversionEnvironment, ConversionResult, ConversionSession, PredictionMode, RequestOptions,
    SelectionError, TextTransform, TypoCorrectionMode,
};
pub use shortcut::{
    DESKTOP_GENERAL_MEANING_ID, DESKTOP_PROPER_NOUN_ID, DESKTOP_USER_DICTIONARY_VALUE,
    default_user_dictionary, dynamic_shortcuts, user_dictionary_entry,
};
pub use special::{special_candidates, typographical_candidates};
pub use template::expand_templates;
pub use text_replacer::{ReplacementCandidate, TextReplacer, TextReplacerError, TextSearchResult};
pub use zenz::{
    DEFAULT_INFERENCE_LIMIT, FixedPrefix, PrefixConstraint, ReferenceLanguageModel,
    TokenProbabilityModel, ZenzConversionCache, ZenzConversionError, ZenzConversionOptions,
    ZenzConversionOutcome, ZenzEvaluator, ZenzInferenceError, ZenzInferenceSequence,
    ZenzInputGenerationRequest, ZenzLanguageModel, ZenzPersonalization, ZenzV2Config, ZenzV3Config,
    ZenzVersionConfig, convert,
};

pub fn to_full_width(value: &str) -> String {
    lattice::to_full_width(value)
}
