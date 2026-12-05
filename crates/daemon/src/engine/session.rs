use beankey_converter::{
    Candidate as ConverterCandidate, ConversionResult, ConversionSession, InputModifier,
    InputStyle as ConverterInputStyle, InputTableRegistry, LmTypoCandidate, PredictionMode,
    RequestOptions, ZenzConversionCache, to_hiragana,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::protocol;
use crate::protocol::protocol_error::Code;

/// A session-scoped failure.
///
/// Validation failures are raised before the editing state is touched, so the
/// session keeps its composition and the frontend can retry. Processing
/// failures leave the state ambiguous and reset the session, as the protocol
/// specifies for session-scoped errors.
#[derive(Clone, Debug)]
pub(super) struct SessionRequestError {
    pub(super) code: Code,
    pub(super) message: String,
    /// Whether the editing state is still intact after this failure.
    pub(super) preserve_session: bool,
}

impl SessionRequestError {
    pub(super) fn processing(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            preserve_session: false,
        }
    }

    pub(super) fn validation(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            preserve_session: true,
        }
    }
}

pub(super) type SessionRequestResult<T> = Result<T, SessionRequestError>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum InputLanguage {
    #[default]
    Japanese,
    English,
}

/// Live preview data owned by the Composing mode.
#[derive(Clone, Debug, Default)]
pub(super) struct Composing {
    pub(super) live_candidate: Option<ConverterCandidate>,
    pub(super) prediction: Option<InputPrediction>,
}

/// The highlighted row of the candidate window and how many representation
/// rows have been revealed above the base candidates.
#[derive(Clone, Debug, Default)]
pub(super) struct Selecting {
    pub(super) selected: usize,
    pub(super) additional_count: usize,
}

/// Hexadecimal code point entry.
#[derive(Clone, Debug, Default)]
pub(super) struct UnicodeInput {
    pub(super) text: String,
}

/// The input state machine. Each variant owns the data that is meaningful in
/// that state, so an index cannot outlive the mode that gives it meaning.
#[derive(Clone, Debug, Default)]
pub(super) enum InputMode {
    #[default]
    None,
    Composing(Box<Composing>),
    Previewing,
    Selecting(Selecting),
    Unicode(UnicodeInput),
}

/// Mode tag for branching without borrowing the mode-owned data.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ModeKind {
    #[default]
    None,
    Composing,
    Previewing,
    Selecting,
    Unicode,
}

impl InputMode {
    pub(super) fn kind(&self) -> ModeKind {
        match self {
            Self::None => ModeKind::None,
            Self::Composing(_) => ModeKind::Composing,
            Self::Previewing => ModeKind::Previewing,
            Self::Selecting(_) => ModeKind::Selecting,
            Self::Unicode(_) => ModeKind::Unicode,
        }
    }
}

/// Typo corrections are a modal overlay: they temporarily replace the
/// presentation and candidate list while the underlying mode keeps its data.
#[derive(Clone, Debug)]
pub(super) struct TypoCorrectionOverlay {
    pub(super) candidates: Vec<LmTypoCandidate>,
    pub(super) selection: usize,
}

#[derive(Clone, Debug)]
pub(super) struct InputPrediction {
    pub(super) display_text: String,
    pub(super) append_text: String,
    pub(super) delete_count: usize,
    pub(super) candidate: Option<ConverterCandidate>,
}

/// A candidate together with the wire-level presentation derived for it.
#[derive(Clone, Debug)]
pub(super) struct DisplayCandidate {
    pub(super) candidate: ConverterCandidate,
    pub(super) remainder: String,
    pub(super) annotation: String,
}

#[derive(Clone)]
pub(super) struct SessionState {
    pub(super) conversion: ConversionSession,
    pub(super) input_style: ConverterInputStyle,
    pub(super) last_request_id: u64,
    pub(super) input_mode: InputMode,
    pub(super) display_candidates: Vec<DisplayCandidate>,
    /// Candidate that covers the whole composition; the Preview window shows it
    /// first both while composing and while previewing.
    pub(super) preview_candidate_index: Option<usize>,
    pub(super) segment_surface_count: Option<usize>,
    pub(super) last_was_backspace: bool,
    /// Display text and target reading retained across consecutive deletions.
    pub(super) backspace_correction: Option<(String, String)>,
    pub(super) surrounding: SurroundingContext,
    pub(super) request_options: RequestOptions,
    pub(super) typo_overlay: Option<TypoCorrectionOverlay>,
    pub(super) zenz_cache: ZenzConversionCache,
    pub(super) input_language: InputLanguage,
}

impl SessionState {
    pub(super) fn new(
        conversion: ConversionSession,
        input_style: ConverterInputStyle,
        request_options: RequestOptions,
        surrounding: SurroundingContext,
        last_request_id: u64,
    ) -> Self {
        Self {
            conversion,
            input_style,
            last_request_id,
            input_mode: InputMode::None,
            display_candidates: Vec::new(),
            preview_candidate_index: None,
            segment_surface_count: None,
            last_was_backspace: false,
            backspace_correction: None,
            surrounding,
            request_options,
            typo_overlay: None,
            zenz_cache: ZenzConversionCache::default(),
            input_language: InputLanguage::Japanese,
        }
    }

    pub(super) fn mode(&self) -> ModeKind {
        self.input_mode.kind()
    }

    pub(super) fn is_active(&self) -> bool {
        self.mode() != ModeKind::None
    }

    pub(super) fn composing(&self) -> Option<&Composing> {
        match &self.input_mode {
            InputMode::Composing(composing) => Some(composing),
            _ => None,
        }
    }

    pub(super) fn composing_mut(&mut self) -> Option<&mut Composing> {
        match &mut self.input_mode {
            InputMode::Composing(composing) => Some(composing),
            _ => None,
        }
    }

    pub(super) fn selecting(&self) -> Option<&Selecting> {
        match &self.input_mode {
            InputMode::Selecting(selecting) => Some(selecting),
            _ => None,
        }
    }

    pub(super) fn selecting_mut(&mut self) -> Option<&mut Selecting> {
        match &mut self.input_mode {
            InputMode::Selecting(selecting) => Some(selecting),
            _ => None,
        }
    }

    pub(super) fn unicode_mut(&mut self) -> Option<&mut UnicodeInput> {
        match &mut self.input_mode {
            InputMode::Unicode(unicode) => Some(unicode),
            _ => None,
        }
    }

    pub(super) fn live_candidate(&self) -> Option<&ConverterCandidate> {
        self.composing()?.live_candidate.as_ref()
    }

    pub(super) fn prediction(&self) -> Option<&InputPrediction> {
        self.composing()?.prediction.as_ref()
    }

    /// Stores a prediction only where it can be presented; other modes drop it
    /// when they replace the composition.
    pub(super) fn set_prediction(&mut self, prediction: Option<InputPrediction>) {
        if let Some(composing) = self.composing_mut() {
            composing.prediction = prediction;
        }
    }

    pub(super) fn set_live_candidate(&mut self, candidate: Option<ConverterCandidate>) {
        if let Some(composing) = self.composing_mut() {
            composing.live_candidate = candidate;
        }
    }

    pub(super) fn selected_candidate(&self) -> Option<usize> {
        self.selecting().map(|selecting| selecting.selected)
    }

    pub(super) fn set_selected_candidate(&mut self, index: usize) {
        if let Some(selecting) = self.selecting_mut() {
            selecting.selected = index;
        }
    }

    pub(super) fn begin_typo_correction(&mut self, candidates: Vec<LmTypoCandidate>) {
        self.typo_overlay = Some(TypoCorrectionOverlay {
            candidates,
            selection: 0,
        });
    }

    pub(super) fn exit_typo_correction(&mut self) {
        self.typo_overlay = None;
    }

    /// Moves within the typo list without wrapping, clamping at either end.
    pub(super) fn move_typo_selection(&mut self, delta: isize) {
        let Some(overlay) = &mut self.typo_overlay else {
            return;
        };
        if overlay.candidates.is_empty() {
            overlay.selection = 0;
            return;
        }
        overlay.selection = if delta >= 0 {
            (overlay.selection + delta as usize).min(overlay.candidates.len() - 1)
        } else {
            overlay.selection.saturating_sub(delta.unsigned_abs())
        };
    }

    pub(super) fn clear_presentation(&mut self) {
        self.display_candidates.clear();
        self.preview_candidate_index = None;
        match &mut self.input_mode {
            InputMode::Composing(composing) => {
                composing.live_candidate = None;
                composing.prediction = None;
            }
            InputMode::Selecting(selecting) => {
                selecting.selected = 0;
                selecting.additional_count = 0;
            }
            InputMode::None | InputMode::Previewing | InputMode::Unicode(_) => {}
        }
    }

    pub(super) fn reset(&mut self) {
        self.conversion.reset();
        self.input_mode = InputMode::None;
        self.segment_surface_count = None;
        self.last_was_backspace = false;
        self.backspace_correction = None;
        self.clear_presentation();
        self.typo_overlay = None;
        self.zenz_cache = ZenzConversionCache::default();
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SurroundingContext {
    pub(super) left: Option<String>,
    pub(super) right: Option<String>,
}

pub(super) fn insert_event(
    session: &mut SessionState,
    event: &protocol::KeyEvent,
    text: &str,
    logical: &str,
    tables: &InputTableRegistry,
) {
    if session.input_language == InputLanguage::English {
        let input = if event.input.is_empty() {
            text
        } else {
            event.input.as_str()
        };
        session
            .conversion
            .insert_str(input, ConverterInputStyle::Direct, tables);
        return;
    }
    if matches!(session.input_style, ConverterInputStyle::Mapped(_)) && !logical.is_empty() {
        let input = if event.input.is_empty() {
            text
        } else {
            event.input.as_str()
        };
        session.conversion.insert_key(
            (!logical.is_empty()).then(|| logical.to_owned()),
            input,
            event.shift.then_some(InputModifier::Shift),
            session.input_style.clone(),
            tables,
        );
    } else {
        session
            .conversion
            .insert_str(text, session.input_style.clone(), tables);
    }
}

pub(super) fn selection_number(text: &str) -> Option<usize> {
    (text.chars().count() == 1)
        .then(|| text.chars().next())
        .flatten()
        .and_then(|character| character.to_digit(10))
        .map(|number| number as usize)
}

pub(super) fn current_marked_text(session: &SessionState, _tables: &InputTableRegistry) -> String {
    if session.mode() == ModeKind::Previewing {
        return session
            .preview_candidate_index
            .and_then(|index| session.display_candidates.get(index))
            .map_or_else(
                || session.conversion.composing().surface(),
                |candidate| candidate.candidate.text.clone(),
            );
    }
    if let Some(selecting) = session.selecting()
        && let Some(candidate) = session.display_candidates.get(selecting.selected)
    {
        return format!("{}{}", candidate.candidate.text, candidate.remainder);
    }
    session.live_candidate().map_or_else(
        || session.conversion.composing().surface(),
        |candidate| candidate.text.clone(),
    )
}

pub(super) fn suffix_edit_prediction(
    current: &str,
    target: &str,
    display: &str,
) -> Option<InputPrediction> {
    let current: Vec<_> = current.graphemes(true).collect();
    let target: Vec<_> = target.graphemes(true).collect();
    let shared = current
        .iter()
        .zip(&target)
        .take_while(|(a, b)| a == b)
        .count();
    let delete_count = current.len() - shared;
    let append_text = target[shared..].concat();
    (delete_count > 0 || !append_text.is_empty()).then(|| InputPrediction {
        display_text: display.to_owned(),
        append_text,
        delete_count,
        candidate: None,
    })
}

pub(super) fn input_prediction(
    session: &SessionState,
    conversion: &ConversionSession,
    result: &ConversionResult,
) -> Option<InputPrediction> {
    if let Some((display, target)) = &session.backspace_correction
        && let Some(prediction) =
            suffix_edit_prediction(&conversion.composing().surface(), target, display)
    {
        return Some(prediction);
    }
    if session.request_options.japanese_prediction != PredictionMode::Manual {
        return None;
    }
    let surface = conversion.composing().surface();
    let mut target = surface.as_str();
    let mut delete_count = 0;
    if surface
        .chars()
        .last()
        .is_some_and(|character| character.is_ascii_alphabetic())
    {
        let last = surface.char_indices().next_back()?.0;
        target = &surface[..last];
        delete_count = 1;
    }
    if target.chars().count() < 2 {
        return None;
    }
    let target = to_hiragana(target);
    result.prediction_results.iter().find_map(|candidate| {
        let reading = candidate
            .entries
            .iter()
            .map(|entry| entry.ruby.as_str())
            .collect::<String>();
        let reading = to_hiragana(&reading);
        let append_text = reading.strip_prefix(&target)?;
        (!append_text.is_empty()).then(|| InputPrediction {
            display_text: candidate.text.clone(),
            append_text: append_text.to_owned(),
            delete_count,
            candidate: Some(candidate.clone()),
        })
    })
}

/// Exposes desktop representation candidates progressively above the first one.
pub(super) fn reveal_additional_candidate(session: &mut SessionState, tables: &InputTableRegistry) {
    let Some(base_start) = session
        .selecting()
        .map(|selecting| selecting.additional_count)
    else {
        return;
    };
    let selected = session
        .display_candidates
        .get(base_start)
        .map(|candidate| &candidate.candidate);
    let additional = session
        .conversion
        .desktop_additional_candidates(selected, tables);
    let shown = (base_start + 1).min(additional.len());
    let mut candidates = additional[additional.len() - shown..]
        .iter()
        .map(|(candidate, annotation)| DisplayCandidate {
            remainder: session
                .conversion
                .remaining_after_candidate(candidate, tables),
            candidate: candidate.clone(),
            annotation: (*annotation).to_owned(),
        })
        .collect::<Vec<_>>();
    candidates.extend(
        session
            .display_candidates
            .get(base_start..)
            .unwrap_or_default()
            .iter()
            .cloned(),
    );
    session.display_candidates = candidates;
    if let Some(selecting) = session.selecting_mut() {
        selecting.selected = 0;
        selecting.additional_count = shown;
    }
}
