use std::error::Error;
use std::fmt;

use crate::dictionary::DictionaryError;
use crate::learning::LearningError;

/// Failure from a conversion request.
///
/// Conversion touches both the dictionary and the learning memory, while
/// [`DictionaryError`] deliberately knows nothing about learning. This type is
/// the boundary where both sources are combined.
#[derive(Debug)]
pub enum ConversionError {
    Dictionary(DictionaryError),
    Learning(LearningError),
}

impl fmt::Display for ConversionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dictionary(error) => error.fmt(formatter),
            Self::Learning(error) => error.fmt(formatter),
        }
    }
}

impl Error for ConversionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Dictionary(error) => Some(error),
            Self::Learning(error) => Some(error),
        }
    }
}

impl From<DictionaryError> for ConversionError {
    fn from(value: DictionaryError) -> Self {
        Self::Dictionary(value)
    }
}

impl From<LearningError> for ConversionError {
    fn from(value: LearningError) -> Self {
        Self::Learning(value)
    }
}
