use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use beankey_llama::{
    FIXED_BATCH_SIZE, FIXED_CONTEXT_SIZE, FIXED_FLASH_ATTENTION, FIXED_MICRO_BATCH_SIZE,
};
const MAX_CONVERSION_N_BEST: usize = 100;
const MAX_LM_TYPO_N_BEST: usize = 64;
const MAX_LM_TYPO_BEAM_SIZE: usize = 256;
const MAX_LM_TYPO_TOP_K: usize = 256;
const MAX_LM_TYPO_STEPS: usize = 128;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    pub conversion: ConversionConfig,
    pub learning: LearningConfig,
    pub zenz: ZenzConfig,
    pub lm_typo: LmTypoCorrectionConfig,
    pub inference: InferenceConfig,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ConversionConfig {
    pub input_style: InputStyleConfig,
    pub custom_input_table: Option<String>,
    pub keyboard_language: KeyboardLanguageConfig,
    pub n_best: usize,
    pub japanese_prediction: PredictionConfig,
    pub foreign_prediction: PredictionConfig,
    pub full_width_roman: bool,
    pub half_width_kana: bool,
    pub typography: bool,
    pub typo_correction: TypoCorrectionConfig,
    pub live_conversion: bool,
    pub type_backslash: bool,
    pub type_half_space: bool,
    pub option_direct_full_width_input: bool,
    pub punctuation_style: PunctuationStyleConfig,
    pub user_dictionary: Option<PathBuf>,
    pub user_dictionary_directory: Option<PathBuf>,
    pub custom_input_tables: BTreeMap<String, PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LearningConfig {
    pub mode: LearningModeConfig,
    pub max_count: usize,
}

impl Default for LearningConfig {
    fn default() -> Self {
        Self {
            mode: LearningModeConfig::InputAndOutput,
            max_count: 65_536,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum LearningModeConfig {
    #[default]
    InputAndOutput,
    OnlyOutput,
    Nothing,
}

impl Default for ConversionConfig {
    fn default() -> Self {
        Self {
            input_style: InputStyleConfig::RomanToKana,
            custom_input_table: None,
            keyboard_language: KeyboardLanguageConfig::Japanese,
            n_best: 10,
            japanese_prediction: PredictionConfig::Disabled,
            foreign_prediction: PredictionConfig::Disabled,
            full_width_roman: true,
            half_width_kana: false,
            typography: false,
            typo_correction: TypoCorrectionConfig::Automatic,
            live_conversion: true,
            type_backslash: false,
            type_half_space: false,
            option_direct_full_width_input: false,
            punctuation_style: PunctuationStyleConfig::KutenAndToten,
            user_dictionary: None,
            user_dictionary_directory: None,
            custom_input_tables: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardLanguageConfig {
    None,
    #[default]
    Japanese,
    EnglishUs,
    Greek,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum InputStyleConfig {
    Direct,
    #[default]
    RomanToKana,
    Azik,
    KanaJis,
    KanaUs,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PredictionConfig {
    #[default]
    Automatic,
    Manual,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TypoCorrectionConfig {
    Enabled,
    #[default]
    Automatic,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PunctuationStyleConfig {
    #[default]
    KutenAndToten,
    KutenAndComma,
    PeriodAndToten,
    PeriodAndComma,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ZenzConfig {
    pub inference_limit: usize,
    pub rich_candidates: bool,
    pub predictive_input: bool,
    pub profile: Option<String>,
    pub topic: Option<String>,
    pub style: Option<String>,
    pub preference: Option<String>,
    pub enable_alignment_separator: bool,
    pub personalization: Option<PersonalizationConfig>,
}

impl Default for ZenzConfig {
    fn default() -> Self {
        Self {
            inference_limit: 5,
            rich_candidates: false,
            predictive_input: false,
            profile: None,
            topic: None,
            style: None,
            preference: None,
            enable_alignment_separator: true,
            personalization: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PersonalizationConfig {
    pub base_ngram: PathBuf,
    pub personal_ngram: PathBuf,
    pub alpha: f32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LmTypoCorrectionConfig {
    pub enabled: bool,
    pub ngram: Option<TypoNGramConfig>,
    pub beam_size: usize,
    pub top_k: usize,
    pub n_best: usize,
    pub max_steps: Option<usize>,
    pub substitution_cost: f32,
    pub deletion_cost: f32,
    pub transposition_cost: f32,
}

impl Default for LmTypoCorrectionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ngram: None,
            beam_size: 16,
            top_k: 32,
            n_best: 3,
            max_steps: None,
            substitution_cost: 2.0,
            deletion_cost: 3.0,
            transposition_cost: 2.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TypoNGramConfig {
    pub prefix: PathBuf,
    pub tokenizer: PathBuf,
    pub n: usize,
    pub discount: f64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct InferenceConfig {
    pub context_size: usize,
    pub batch_size: usize,
    pub micro_batch_size: usize,
    pub flash_attention: bool,
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            context_size: FIXED_CONTEXT_SIZE,
            batch_size: FIXED_BATCH_SIZE,
            micro_batch_size: FIXED_MICRO_BATCH_SIZE,
            flash_attention: FIXED_FLASH_ATTENTION,
        }
    }
}

#[derive(Debug)]
pub enum DaemonConfigError {
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    Parse(toml::de::Error),
    InvalidConversionCandidateCount,
    InvalidDefaultInputTable,
    InvalidPersonalizationAlpha,
    InvalidValue {
        field: &'static str,
        reason: &'static str,
    },
    UnsupportedInferenceProfile(InferenceConfig),
}

impl fmt::Display for DaemonConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(
                formatter,
                "could not read daemon configuration at {}: {source}",
                path.display()
            ),
            Self::Parse(error) => write!(formatter, "invalid daemon configuration: {error}"),
            Self::InvalidConversionCandidateCount => write!(
                formatter,
                "conversion.n_best must be between 1 and {MAX_CONVERSION_N_BEST}"
            ),
            Self::InvalidDefaultInputTable => {
                write!(formatter, "conversion.custom_input_table is not registered")
            }
            Self::InvalidPersonalizationAlpha => {
                write!(
                    formatter,
                    "zenz.personalization.alpha must be finite and nonnegative"
                )
            }
            Self::InvalidValue { field, reason } => write!(formatter, "{field} {reason}"),
            Self::UnsupportedInferenceProfile(profile) => write!(
                formatter,
                "unsupported inference profile: context={}, batch={}, microbatch={}, flash_attention={}",
                profile.context_size,
                profile.batch_size,
                profile.micro_batch_size,
                profile.flash_attention
            ),
        }
    }
}

impl Error for DaemonConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Parse(error) => Some(error),
            Self::InvalidConversionCandidateCount
            | Self::InvalidDefaultInputTable
            | Self::InvalidPersonalizationAlpha
            | Self::InvalidValue { .. }
            | Self::UnsupportedInferenceProfile(_) => None,
        }
    }
}

impl DaemonConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, DaemonConfigError> {
        let path = path.as_ref();
        let source = fs::read_to_string(path).map_err(|source| DaemonConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&source)
    }

    pub fn parse(source: &str) -> Result<Self, DaemonConfigError> {
        let config: Self = toml::from_str(source).map_err(DaemonConfigError::Parse)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), DaemonConfigError> {
        if self.inference.context_size != FIXED_CONTEXT_SIZE
            || self.inference.batch_size != FIXED_BATCH_SIZE
            || self.inference.micro_batch_size != FIXED_MICRO_BATCH_SIZE
            || self.inference.flash_attention != FIXED_FLASH_ATTENTION
        {
            return Err(DaemonConfigError::UnsupportedInferenceProfile(
                self.inference.clone(),
            ));
        }
        if !(1..=MAX_CONVERSION_N_BEST).contains(&self.conversion.n_best) {
            return Err(DaemonConfigError::InvalidConversionCandidateCount);
        }
        if self.conversion.input_style == InputStyleConfig::Custom
            && self
                .conversion
                .custom_input_table
                .as_ref()
                .is_none_or(|name| !self.conversion.custom_input_tables.contains_key(name))
        {
            return Err(DaemonConfigError::InvalidDefaultInputTable);
        }
        if self.learning.max_count == 0 && self.learning.mode != LearningModeConfig::Nothing {
            return Err(DaemonConfigError::InvalidValue {
                field: "learning.max_count",
                reason: "must be greater than zero unless learning.mode is \"nothing\"",
            });
        }
        if self
            .zenz
            .personalization
            .as_ref()
            .is_some_and(|config| !config.alpha.is_finite() || config.alpha < 0.0)
        {
            return Err(DaemonConfigError::InvalidPersonalizationAlpha);
        }
        self.validate_lm_typo()
    }

    fn validate_lm_typo(&self) -> Result<(), DaemonConfigError> {
        let typo = &self.lm_typo;
        if !(1..=MAX_LM_TYPO_BEAM_SIZE).contains(&typo.beam_size) {
            return Err(DaemonConfigError::InvalidValue {
                field: "lm_typo.beam_size",
                reason: "must be between 1 and 256",
            });
        }
        if !(1..=MAX_LM_TYPO_TOP_K).contains(&typo.top_k) {
            return Err(DaemonConfigError::InvalidValue {
                field: "lm_typo.top_k",
                reason: "must be between 1 and 256",
            });
        }
        if !(1..=MAX_LM_TYPO_N_BEST).contains(&typo.n_best) {
            return Err(DaemonConfigError::InvalidValue {
                field: "lm_typo.n_best",
                reason: "must be between 1 and 64",
            });
        }
        if typo
            .max_steps
            .is_some_and(|steps| steps > MAX_LM_TYPO_STEPS)
        {
            return Err(DaemonConfigError::InvalidValue {
                field: "lm_typo.max_steps",
                reason: "must not exceed 128",
            });
        }
        for (field, cost) in [
            ("lm_typo.substitution_cost", typo.substitution_cost),
            ("lm_typo.deletion_cost", typo.deletion_cost),
            ("lm_typo.transposition_cost", typo.transposition_cost),
        ] {
            if !cost.is_finite() || cost < 0.0 {
                return Err(DaemonConfigError::InvalidValue {
                    field,
                    reason: "must be finite and nonnegative",
                });
            }
        }
        if let Some(ngram) = &typo.ngram {
            if ngram.n < 2 {
                return Err(DaemonConfigError::InvalidValue {
                    field: "lm_typo.ngram.n",
                    reason: "must be at least 2",
                });
            }
            if !ngram.discount.is_finite() || !(0.0..1.0).contains(&ngram.discount) {
                return Err(DaemonConfigError::InvalidValue {
                    field: "lm_typo.ngram.discount",
                    reason: "must be finite and in [0.0, 1.0)",
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
[conversion]
input_style = "roman_to_kana"
keyboard_language = "japanese"
n_best = 10
japanese_prediction = "automatic"
foreign_prediction = "automatic"
full_width_roman = false
half_width_kana = false
typography = false
typo_correction = "automatic"
live_conversion = false
type_backslash = true
type_half_space = true
option_direct_full_width_input = true
punctuation_style = "period_and_comma"
custom_input_tables = {}

[learning]
mode = "input_and_output"
max_count = 65536

[zenz]
inference_limit = 10
rich_candidates = false
predictive_input = false
enable_alignment_separator = false

[lm_typo]
enabled = false
beam_size = 16
top_k = 32
n_best = 3
substitution_cost = 2.0
deletion_cost = 3.0
transposition_cost = 2.0

[inference]
context_size = 512
batch_size = 512
micro_batch_size = 64
flash_attention = true
"#;

    #[test]
    fn parses_the_internal_nixos_configuration() {
        let config = DaemonConfig::parse(CONFIG).unwrap();
        assert_eq!(config.inference.context_size, 512);
        assert_eq!(config.zenz.inference_limit, 10);
        assert_eq!(
            config.conversion.keyboard_language,
            KeyboardLanguageConfig::Japanese
        );
        assert_eq!(config.learning, LearningConfig::default());
        assert!(config.conversion.type_backslash);
        assert!(config.conversion.type_half_space);
        assert!(config.conversion.option_direct_full_width_input);
        assert_eq!(
            config.conversion.punctuation_style,
            PunctuationStyleConfig::PeriodAndComma
        );
    }

    #[test]
    fn rejects_noncanonical_inference_profiles() {
        let profile = CONFIG.replace("context_size = 512", "context_size = 1024");
        assert!(matches!(
            DaemonConfig::parse(&profile),
            Err(DaemonConfigError::UnsupportedInferenceProfile(_))
        ));
        let flash_attention = CONFIG.replace("flash_attention = true", "flash_attention = false");
        assert!(matches!(
            DaemonConfig::parse(&flash_attention),
            Err(DaemonConfigError::UnsupportedInferenceProfile(_))
        ));
    }

    #[test]
    fn defaults_follow_the_shared_llama_inference_profile() {
        let inference = InferenceConfig::default();
        assert_eq!(inference.context_size, FIXED_CONTEXT_SIZE);
        assert_eq!(inference.batch_size, FIXED_BATCH_SIZE);
        assert_eq!(inference.micro_batch_size, FIXED_MICRO_BATCH_SIZE);
        assert_eq!(inference.flash_attention, FIXED_FLASH_ATTENTION);
    }

    #[test]
    fn rejects_unknown_internal_settings() {
        let unknown = format!("{CONFIG}\nunexpected = true\n");
        assert!(matches!(
            DaemonConfig::parse(&unknown),
            Err(DaemonConfigError::Parse(_))
        ));
    }

    #[test]
    fn rejects_an_empty_candidate_search() {
        let config = CONFIG.replace("n_best = 10", "n_best = 0");
        assert!(matches!(
            DaemonConfig::parse(&config),
            Err(DaemonConfigError::InvalidConversionCandidateCount)
        ));
    }

    #[test]
    fn rejects_an_invalid_personalization_strength() {
        let config = format!(
            "{CONFIG}\n[zenz.personalization]\nbase_ngram = \"/base\"\npersonal_ngram = \"/personal\"\nalpha = -1.0\n"
        );
        assert!(matches!(
            DaemonConfig::parse(&config),
            Err(DaemonConfigError::InvalidPersonalizationAlpha)
        ));
    }

    #[test]
    fn enabled_ngram_typo_correction_uses_bundled_assets_by_default() {
        let source = CONFIG.replace("enabled = false", "enabled = true");
        let config = DaemonConfig::parse(&source).unwrap();
        assert!(config.lm_typo.enabled);
        assert!(config.lm_typo.ngram.is_none());
    }

    #[test]
    fn requires_a_registered_default_custom_input_table() {
        let config = CONFIG.replace(
            "input_style = \"roman_to_kana\"",
            "input_style = \"custom\"\ncustom_input_table = \"missing\"",
        );
        assert!(matches!(
            DaemonConfig::parse(&config),
            Err(DaemonConfigError::InvalidDefaultInputTable)
        ));
    }
}
