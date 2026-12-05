use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use beankey_converter::{
    ConversionEnvironment, DEFAULT_INFERENCE_LIMIT, DictionaryError, DictionaryStore,
    ForeignCompletionProvider, FormatReport, HunspellCompleter, HunspellError,
    InputStyle as ConverterInputStyle, InputTable, InputTableId, InputTableRegistry,
    KeyboardLanguage, LearningError, LearningMemory, LearningMode, LmTypoConfig, NGramError,
    NGramLanguageModel, PredictionMode, ReferenceLanguageModel, RequestOptions, TextReplacer,
    TextReplacerError, TypoCorrectionMode, ZenzLanguageModel, ZenzV3Config, ZenzVersionConfig,
    default_user_dictionary, dynamic_shortcuts, to_katakana, user_dictionary_entry,
};
use beankey_llama::LlamaError;
use serde::Deserialize;

use crate::LlamaModel;
use crate::config::{
    ConversionConfig, InputStyleConfig, KeyboardLanguageConfig, LearningConfig, LearningModeConfig,
    PredictionConfig, PunctuationStyleConfig, TypoCorrectionConfig,
};
use crate::zenz;

/// Fixed file names of the downloaded input typo-correction n-gram model.
const LM_TYPO_MODEL_FILES: [&str; 5] = [
    "lm_c_abc.marisa",
    "lm_c_bc.marisa",
    "lm_r_xbx.marisa",
    "lm_u_abx.marisa",
    "lm_u_xbc.marisa",
];
const LM_TYPO_MODEL_N: usize = 5;
const LM_TYPO_MODEL_DISCOUNT: f64 = 0.75;

/// Conversion behavior that only depends on the daemon configuration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct InputBehavior {
    pub(super) type_backslash: bool,
    pub(super) type_half_space: bool,
    pub(super) option_direct_full_width_input: bool,
    pub(super) punctuation_style: PunctuationStyleConfig,
}

#[derive(Clone)]
pub(super) struct SharedResources {
    pub(super) dictionary: Arc<DictionaryStore>,
    pub(super) tables: Arc<InputTableRegistry>,
    pub(super) zenz_model: Option<zenz::SharedZenzModel>,
    pub(super) zenz_version: ZenzVersionConfig,
    pub(super) zenz_rich_candidates: bool,
    pub(super) zenz_inference_limit: usize,
    pub(super) zenz_predictive_input: bool,
    pub(super) zenz_personalization: Option<Arc<zenz::ZenzPersonalizationModels>>,
    pub(super) lm_typo_enabled: bool,
    pub(super) lm_typo_config: LmTypoConfig,
    pub(super) lm_typo_ngram: Option<Arc<dyn ReferenceLanguageModel + Send + Sync>>,
    pub(super) conversion_environment: ConversionEnvironment,
    pub(super) learning_memory: Option<LearningMemory>,
    pub(super) learning_available: bool,
    pub(super) learning_writable: bool,
    pub(super) text_replacer: Option<Arc<TextReplacer>>,
    pub(super) request_options: RequestOptions,
    pub(super) live_conversion: bool,
    pub(super) default_input_style: ConverterInputStyle,
    pub(super) default_keyboard_language: KeyboardLanguage,
    pub(super) input_behavior: InputBehavior,
}

#[derive(Debug)]
pub enum EngineOpenError {
    Dictionary(DictionaryError),
    Llama(LlamaError),
    Hunspell(HunspellError),
    Learning(LearningError),
    TextReplacer(TextReplacerError),
    ConversionResource(ConversionResourceError),
    NGram(NGramError),
    ModelAccess {
        path: PathBuf,
        source: std::io::Error,
    },
    IncompleteLmTypoAssets {
        directory: PathBuf,
    },
}

impl fmt::Display for EngineOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dictionary(error) => error.fmt(formatter),
            Self::Llama(error) => error.fmt(formatter),
            Self::Hunspell(error) => error.fmt(formatter),
            Self::Learning(error) => error.fmt(formatter),
            Self::TextReplacer(error) => error.fmt(formatter),
            Self::ConversionResource(error) => error.fmt(formatter),
            Self::NGram(error) => error.fmt(formatter),
            Self::ModelAccess { path, source } => {
                write!(formatter, "could not inspect {}: {source}", path.display())
            }
            Self::IncompleteLmTypoAssets { directory } => write!(
                formatter,
                "input typo-correction models in {} are incomplete; expected all of the fixed .marisa files",
                directory.display()
            ),
        }
    }
}

impl Error for EngineOpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Dictionary(error) => Some(error),
            Self::Llama(error) => Some(error),
            Self::Hunspell(error) => Some(error),
            Self::Learning(error) => Some(error),
            Self::TextReplacer(error) => Some(error),
            Self::ConversionResource(error) => Some(error),
            Self::NGram(error) => Some(error),
            Self::ModelAccess { source, .. } => Some(source),
            Self::IncompleteLmTypoAssets { .. } => None,
        }
    }
}

impl From<DictionaryError> for EngineOpenError {
    fn from(value: DictionaryError) -> Self {
        Self::Dictionary(value)
    }
}

impl From<LlamaError> for EngineOpenError {
    fn from(value: LlamaError) -> Self {
        Self::Llama(value)
    }
}

impl From<HunspellError> for EngineOpenError {
    fn from(value: HunspellError) -> Self {
        Self::Hunspell(value)
    }
}

impl From<LearningError> for EngineOpenError {
    fn from(value: LearningError) -> Self {
        Self::Learning(value)
    }
}

impl From<TextReplacerError> for EngineOpenError {
    fn from(value: TextReplacerError) -> Self {
        Self::TextReplacer(value)
    }
}

impl From<ConversionResourceError> for EngineOpenError {
    fn from(value: ConversionResourceError) -> Self {
        Self::ConversionResource(value)
    }
}

impl From<NGramError> for EngineOpenError {
    fn from(value: NGramError) -> Self {
        Self::NGram(value)
    }
}

#[derive(Debug)]
pub enum ConversionResourceError {
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    UserDictionary(serde_json::Error),
    InvalidInputTable {
        name: String,
    },
    Dictionary(DictionaryError),
}

impl fmt::Display for ConversionResourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => {
                write!(formatter, "failed to read {}: {source}", path.display())
            }
            Self::UserDictionary(error) => write!(formatter, "invalid user dictionary: {error}"),
            Self::InvalidInputTable { name } => write!(formatter, "invalid input table {name}"),
            Self::Dictionary(error) => error.fmt(formatter),
        }
    }
}

impl Error for ConversionResourceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::UserDictionary(error) => Some(error),
            Self::Dictionary(error) => Some(error),
            Self::InvalidInputTable { .. } => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDictionaryItem {
    word: String,
    reading: String,
    #[serde(default)]
    #[serde(rename = "hint")]
    _hint: Option<String>,
}

impl SharedResources {
    pub(super) fn open(dictionary_path: impl AsRef<Path>) -> Result<Self, DictionaryError> {
        Ok(Self {
            dictionary: Arc::new(DictionaryStore::open(
                dictionary_path.as_ref().to_path_buf(),
            )?),
            tables: Arc::new(InputTableRegistry::new()),
            zenz_model: None,
            zenz_version: ZenzVersionConfig::default(),
            zenz_rich_candidates: false,
            zenz_inference_limit: DEFAULT_INFERENCE_LIMIT,
            zenz_predictive_input: false,
            zenz_personalization: None,
            lm_typo_enabled: false,
            lm_typo_config: LmTypoConfig::default(),
            lm_typo_ngram: None,
            conversion_environment: ConversionEnvironment::new()
                .with_user_dictionary(default_user_dictionary(), dynamic_shortcuts()),
            learning_memory: None,
            learning_available: false,
            learning_writable: false,
            text_replacer: None,
            request_options: default_request_options(),
            live_conversion: false,
            default_input_style: ConverterInputStyle::RomanToKana,
            default_keyboard_language: KeyboardLanguage::Japanese,
            input_behavior: InputBehavior::default(),
        })
    }

    pub(super) fn open_with_zenz_model(
        dictionary_path: impl AsRef<Path>,
        model: Box<dyn ZenzLanguageModel + Send>,
    ) -> Result<Self, DictionaryError> {
        let mut resources = Self::open(dictionary_path)?;
        resources.zenz_model = Some(zenz::SharedZenzModel::new(model));
        Ok(resources)
    }

    pub(super) fn open_with_llama(
        dictionary_path: impl AsRef<Path>,
        model_path: impl AsRef<Path>,
    ) -> Result<Self, EngineOpenError> {
        let mut resources = Self::open(dictionary_path)?;
        resources.zenz_model = Some(zenz::SharedZenzModel::from_llama(LlamaModel::load(
            model_path,
        )?));
        Ok(resources)
    }

    /// Loads the downloaded Zenzai model when it is installed.
    ///
    /// A missing download is a normal state: the daemon keeps the dictionary
    /// conversion path. Any other access error, including a corrupt model, is
    /// reported so a broken installation never silently degrades.
    pub(super) fn load_zenz_model(
        &mut self,
        model_path: impl AsRef<Path>,
    ) -> Result<(), EngineOpenError> {
        let model_path = model_path.as_ref();
        match fs::metadata(model_path) {
            Ok(_) => {
                self.zenz_model = Some(zenz::SharedZenzModel::from_llama(LlamaModel::load(
                    model_path,
                )?));
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!(
                    "beankey-daemon: Zenzai model is not installed at {}; continuing with dictionary conversion",
                    model_path.display()
                );
                Ok(())
            }
            Err(source) => Err(EngineOpenError::ModelAccess {
                path: model_path.to_path_buf(),
                source,
            }),
        }
    }

    pub(super) fn load_hunspell(
        &mut self,
        english_dictionary: impl AsRef<Path>,
        greek_dictionary: impl AsRef<Path>,
    ) -> Result<(), HunspellError> {
        self.set_foreign_completion_provider(Arc::new(HunspellCompleter::open(
            english_dictionary,
            greek_dictionary,
        )?));
        Ok(())
    }

    pub(super) fn set_foreign_completion_provider(
        &mut self,
        provider: Arc<dyn ForeignCompletionProvider>,
    ) {
        self.conversion_environment = std::mem::take(&mut self.conversion_environment)
            .with_foreign_completion_provider(provider);
    }

    pub(super) fn load_learning(
        &mut self,
        learning_directory: impl AsRef<Path>,
        config: &LearningConfig,
    ) -> Result<(), LearningError> {
        let mode = match config.mode {
            LearningModeConfig::InputAndOutput => LearningMode::InputAndOutput,
            LearningModeConfig::OnlyOutput => LearningMode::OnlyOutput,
            LearningModeConfig::Nothing => LearningMode::Nothing,
        };
        self.learning_memory = Some(LearningMemory::open(
            learning_directory.as_ref().to_path_buf(),
            mode,
            config.max_count,
            self.dictionary.character_ids().clone(),
        )?);
        self.learning_available = config.mode != LearningModeConfig::Nothing;
        self.learning_writable = config.mode == LearningModeConfig::InputAndOutput;
        Ok(())
    }

    pub(super) fn load_text_replacer(
        &mut self,
        emoji_dictionary: impl AsRef<Path>,
    ) -> Result<(), TextReplacerError> {
        self.text_replacer = Some(Arc::new(TextReplacer::open(emoji_dictionary)?));
        Ok(())
    }

    pub(super) fn load_conversion_resources(
        &mut self,
        conversion: &ConversionConfig,
    ) -> Result<(), ConversionResourceError> {
        if let Some(path) = &conversion.user_dictionary {
            let source =
                fs::read_to_string(path).map_err(|source| ConversionResourceError::Read {
                    path: path.clone(),
                    source,
                })?;
            let items: Vec<UserDictionaryItem> =
                serde_json::from_str(&source).map_err(ConversionResourceError::UserDictionary)?;
            let entries = items
                .into_iter()
                .map(|item| user_dictionary_entry(item.word, to_katakana(&item.reading)))
                .collect();
            self.conversion_environment = std::mem::take(&mut self.conversion_environment)
                .with_additional_user_dictionary(entries);
        }
        if let Some(path) = &conversion.user_dictionary_directory {
            self.conversion_environment = std::mem::take(&mut self.conversion_environment)
                .with_user_dictionary_directory(path.clone())
                .map_err(ConversionResourceError::Dictionary)?;
        }
        for (name, path) in &conversion.custom_input_tables {
            let source =
                fs::read_to_string(path).map_err(|source| ConversionResourceError::Read {
                    path: path.clone(),
                    source,
                })?;
            if name.is_empty()
                || !matches!(
                    InputTable::check_custom_tsv(&source),
                    FormatReport::FullyValid
                )
            {
                return Err(ConversionResourceError::InvalidInputTable { name: name.clone() });
            }
            Arc::make_mut(&mut self.tables)
                .register(name.clone(), InputTable::from_custom_tsv(&source));
        }
        Ok(())
    }

    pub(super) fn apply_conversion_options(
        &mut self,
        conversion: &ConversionConfig,
    ) -> Result<(), ConversionResourceError> {
        self.request_options = RequestOptions {
            n_best: conversion.n_best,
            japanese_prediction: prediction_mode(conversion.japanese_prediction),
            full_width_roman: conversion.full_width_roman,
            half_width_kana: conversion.half_width_kana,
            typo_correction: typo_correction_mode(conversion.typo_correction),
            foreign_prediction: prediction_mode(conversion.foreign_prediction),
            typography: conversion.typography,
            ..default_request_options()
        };
        self.live_conversion = conversion.live_conversion;
        self.default_input_style = match conversion.input_style {
            InputStyleConfig::Direct => ConverterInputStyle::Direct,
            InputStyleConfig::RomanToKana => ConverterInputStyle::RomanToKana,
            InputStyleConfig::Azik => ConverterInputStyle::Mapped(InputTableId::DefaultAzik),
            InputStyleConfig::KanaJis => ConverterInputStyle::Mapped(InputTableId::DefaultKanaJis),
            InputStyleConfig::KanaUs => ConverterInputStyle::Mapped(InputTableId::DefaultKanaUs),
            InputStyleConfig::Custom => {
                let name = conversion
                    .custom_input_table
                    .as_ref()
                    .filter(|name| self.tables.contains(name))
                    .ok_or_else(|| ConversionResourceError::InvalidInputTable {
                        name: conversion.custom_input_table.clone().unwrap_or_default(),
                    })?;
                ConverterInputStyle::Mapped(InputTableId::Named(name.clone()))
            }
        };
        self.default_keyboard_language = match conversion.keyboard_language {
            KeyboardLanguageConfig::None => KeyboardLanguage::None,
            KeyboardLanguageConfig::Japanese => KeyboardLanguage::Japanese,
            KeyboardLanguageConfig::EnglishUs => KeyboardLanguage::EnglishUs,
            KeyboardLanguageConfig::Greek => KeyboardLanguage::Greek,
        };
        self.input_behavior = InputBehavior {
            type_backslash: conversion.type_backslash,
            type_half_space: conversion.type_half_space,
            option_direct_full_width_input: conversion.option_direct_full_width_input,
            punctuation_style: conversion.punctuation_style,
        };
        Ok(())
    }

    pub(super) fn apply_zenz_options(&mut self, config: &crate::config::ZenzConfig) {
        self.zenz_inference_limit = config.inference_limit;
        self.zenz_rich_candidates = config.rich_candidates;
        self.zenz_predictive_input = config.predictive_input;
        self.zenz_version = ZenzVersionConfig::V3(ZenzV3Config {
            profile: config.profile.clone(),
            topic: config.topic.clone(),
            style: config.style.clone(),
            preference: config.preference.clone(),
            enable_alignment_separator: config.enable_alignment_separator,
            ..ZenzV3Config::default()
        });
    }

    pub(super) fn load_zenz_personalization(
        &mut self,
        config: &crate::config::ZenzConfig,
    ) -> Result<(), NGramError> {
        self.zenz_personalization = config
            .personalization
            .as_ref()
            .map(|personalization| {
                zenz::ZenzPersonalizationModels::load(
                    &personalization.base_ngram,
                    &personalization.personal_ngram,
                    personalization.alpha,
                )
            })
            .transpose()?
            .map(Arc::new);
        Ok(())
    }

    pub(super) fn load_lm_typo(
        &mut self,
        config: &crate::config::LmTypoCorrectionConfig,
        assets: &Path,
        models_directory: &Path,
    ) -> Result<(), EngineOpenError> {
        self.lm_typo_config = LmTypoConfig {
            beam_size: config.beam_size,
            top_k: config.top_k,
            n_best: config.n_best,
            max_steps: config.max_steps,
            substitution_cost: config.substitution_cost,
            deletion_cost: config.deletion_cost,
            transposition_cost: config.transposition_cost,
        };
        self.lm_typo_ngram = if config.enabled {
            let directory = models_directory.join("lm-typo");
            let mut installed = 0;
            for name in LM_TYPO_MODEL_FILES {
                let path = directory.join(name);
                match fs::metadata(&path) {
                    Ok(_) => installed += 1,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(source) => {
                        return Err(EngineOpenError::ModelAccess { path, source });
                    }
                }
            }
            if installed == 0 {
                eprintln!(
                    "beankey-daemon: input typo-correction models are not installed at {}; LM typo correction is disabled",
                    directory.display()
                );
                None
            } else if installed < LM_TYPO_MODEL_FILES.len() {
                return Err(EngineOpenError::IncompleteLmTypoAssets { directory });
            } else {
                let model = NGramLanguageModel::open(
                    directory.join("lm_"),
                    assets.join("tokenizer.json"),
                    LM_TYPO_MODEL_N,
                    LM_TYPO_MODEL_DISCOUNT,
                )?;
                Some(Arc::new(model))
            }
        } else {
            None
        };
        self.lm_typo_enabled = self.lm_typo_ngram.is_some();
        Ok(())
    }
}

fn prediction_mode(value: PredictionConfig) -> PredictionMode {
    match value {
        PredictionConfig::Automatic => PredictionMode::Automatic,
        PredictionConfig::Manual => PredictionMode::Manual,
        PredictionConfig::Disabled => PredictionMode::Disabled,
    }
}

fn default_request_options() -> RequestOptions {
    RequestOptions {
        version_string: Some(format!("beanKey {}", env!("CARGO_PKG_VERSION"))),
        ..RequestOptions::default()
    }
}

fn typo_correction_mode(value: TypoCorrectionConfig) -> TypoCorrectionMode {
    match value {
        TypoCorrectionConfig::Enabled => TypoCorrectionMode::Enabled,
        TypoCorrectionConfig::Automatic => TypoCorrectionMode::Automatic,
        TypoCorrectionConfig::Disabled => TypoCorrectionMode::Disabled,
    }
}
