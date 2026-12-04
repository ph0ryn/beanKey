use beankey_converter::{
    Candidate as ConverterCandidate, ConversionResult, ConversionSession, InputModifier,
    InputStyle as ConverterInputStyle, InputTableRegistry, LmTypoCandidate, PredictionMode,
    RequestOptions, ZenzConversionCache, to_hiragana,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::protocol;
use crate::protocol::protocol_error::Code;

pub(super) type SessionRequestResult<T> = Result<T, (Code, String)>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum InputMode {
    #[default]
    None,
    Composing,
    Previewing,
    Selecting,
    Unicode,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum InputLanguage {
    #[default]
    Japanese,
    English,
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
    pub(super) selected_candidate: usize,
    pub(super) input_mode: InputMode,
    pub(super) display_candidates: Vec<DisplayCandidate>,
    pub(super) preview_candidate_index: Option<usize>,
    pub(super) additional_candidate_count: usize,
    pub(super) segment_surface_count: Option<usize>,
    pub(super) last_was_backspace: bool,
    pub(super) prediction: Option<InputPrediction>,
    /// Display text and target reading retained across consecutive deletions.
    pub(super) backspace_correction: Option<(String, String)>,
    pub(super) live_conversion_enabled: bool,
    pub(super) surrounding: SurroundingContext,
    pub(super) request_options: RequestOptions,
    pub(super) live_candidate: Option<ConverterCandidate>,
    pub(super) typo_corrections: Vec<LmTypoCandidate>,
    pub(super) lm_typo_available: bool,
    pub(super) learning_available: bool,
    pub(super) learning_writable: bool,
    pub(super) zenz_cache: ZenzConversionCache,
    pub(super) unicode_input: String,
    pub(super) input_language: InputLanguage,
}

impl SessionState {
    pub(super) fn clear_presentation(&mut self) {
        self.selected_candidate = 0;
        self.display_candidates.clear();
        self.preview_candidate_index = None;
        self.additional_candidate_count = 0;
        self.prediction = None;
        self.live_candidate = None;
    }

    pub(super) fn reset(&mut self) {
        self.conversion.reset();
        self.input_mode = InputMode::None;
        self.segment_surface_count = None;
        self.last_was_backspace = false;
        self.backspace_correction = None;
        self.clear_presentation();
        self.typo_corrections.clear();
        self.zenz_cache = ZenzConversionCache::default();
        self.unicode_input.clear();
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
    tables: &InputTableRegistry,
) {
    if session.input_language == InputLanguage::English {
        let input = if event.input.is_empty() {
            event.text.as_str()
        } else {
            event.input.as_str()
        };
        session
            .conversion
            .insert_str(input, ConverterInputStyle::Direct, tables);
        return;
    }
    if matches!(session.input_style, ConverterInputStyle::Mapped(_))
        && (!event.input.is_empty() || !event.intention.is_empty())
    {
        let input = if event.input.is_empty() {
            event.text.clone()
        } else {
            event.input.clone()
        };
        session.conversion.insert_key(
            (!event.intention.is_empty()).then(|| event.intention.clone()),
            input,
            event.shift.then_some(InputModifier::Shift),
            session.input_style.clone(),
            tables,
        );
    } else {
        session
            .conversion
            .insert_str(&event.text, session.input_style.clone(), tables);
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
    if session.input_mode == InputMode::Previewing {
        return session
            .preview_candidate_index
            .and_then(|index| session.display_candidates.get(index))
            .map_or_else(
                || session.conversion.composing().surface(),
                |candidate| candidate.candidate.text.clone(),
            );
    }
    if session.input_mode == InputMode::Selecting
        && let Some(candidate) = session.display_candidates.get(session.selected_candidate)
    {
        return format!("{}{}", candidate.candidate.text, candidate.remainder);
    }
    session.live_candidate.as_ref().map_or_else(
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
    result: &ConversionResult,
) -> Option<InputPrediction> {
    if let Some((display, target)) = &session.backspace_correction
        && let Some(prediction) =
            suffix_edit_prediction(&session.conversion.composing().surface(), target, display)
    {
        return Some(prediction);
    }
    if session.request_options.japanese_prediction != PredictionMode::Manual {
        return None;
    }
    let surface = session.conversion.composing().surface();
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

pub(super) fn page_candidates(session: &mut SessionState, page: protocol::PageCandidates) -> bool {
    let count = active_candidate_count(session);
    if page.page_size == 0 {
        return false;
    }
    if count == 0 {
        return true;
    }
    let page_size = page.page_size as usize;
    session.selected_candidate =
        match protocol::page_candidates::Direction::try_from(page.direction) {
            Ok(protocol::page_candidates::Direction::Previous) => {
                session.selected_candidate.saturating_sub(page_size)
            }
            Ok(protocol::page_candidates::Direction::Next) => {
                (session.selected_candidate + page_size).min(count - 1)
            }
            _ => return false,
        };
    true
}

pub(super) fn active_candidate_count(session: &SessionState) -> usize {
    session.display_candidates.len()
}

/// Exposes desktop representation candidates progressively above the first one.
pub(super) fn reveal_additional_candidate(session: &mut SessionState, tables: &InputTableRegistry) {
    let base_start = session.additional_candidate_count;
    let selected = session
        .display_candidates
        .get(base_start)
        .map(|candidate| &candidate.candidate);
    let additional = session
        .conversion
        .desktop_additional_candidates(selected, tables);
    let shown = (session.additional_candidate_count + 1).min(additional.len());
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
    candidates.extend(session.display_candidates[base_start..].iter().cloned());
    session.display_candidates = candidates;
    session.additional_candidate_count = shown;
    session.selected_candidate = 0;
}
