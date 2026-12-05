mod composing;
mod custom;
mod roman;
mod table;

pub use composing::{
    ComposingCount, ComposingText, DifferenceSuffix, InputElement, InputStyle, InputTableId,
    InputTableRegistry,
};
pub use custom::{FormatError, FormatErrorKind, FormatReport, FormatSide, InputTableExportError};
pub use table::{InputModifier, InputPiece, InputTable, KeyElement, ValueElement};

/// Pending ASCII alphabetic input at the end of a composition surface.
///
/// Both Zenzai input prediction and dictionary prediction need to split the
/// unconfirmed Roman suffix from the converted base, so they share this split.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TrailingRomanSuffix<'a> {
    pub(crate) base: &'a str,
    pub(crate) suffix: &'a str,
    pub(crate) count: usize,
}

pub(crate) fn trailing_roman_suffix(surface: &str) -> Option<TrailingRomanSuffix<'_>> {
    let count = surface
        .chars()
        .rev()
        .take_while(|character| character.is_ascii_alphabetic())
        .count();
    if count == 0 {
        return None;
    }
    let split = surface.len() - count;
    Some(TrailingRomanSuffix {
        base: &surface[..split],
        suffix: &surface[split..],
        count,
    })
}
