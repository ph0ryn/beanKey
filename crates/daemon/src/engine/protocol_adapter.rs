use beankey_converter::Candidate as ConverterCandidate;

use super::resources::SharedResources;
use super::session::{InputLanguage, InputMode, ModeKind, SessionState};
use crate::PROTOCOL_VERSION;
use crate::protocol;
use crate::protocol::envelope::Body;
use crate::protocol::protocol_error::Code;
use crate::protocol::response::Payload;

pub(super) fn make_state(
    session: &SessionState,
    resources: &SharedResources,
    consumed: bool,
    commit: String,
    reset: bool,
) -> protocol::StateResponse {
    let (preedit, highlighted_preedit_length) = presentation(session);
    let preedit_cursor = saturating_u32(preedit.chars().count());
    if let Some(overlay) = &session.typo_overlay {
        return protocol::StateResponse {
            consumed,
            preedit,
            preedit_cursor,
            candidates: overlay
                .candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| protocol::Candidate {
                    text: candidate.converted_text.clone(),
                    annotation: candidate.corrected_input.clone(),
                    index: saturating_u32(index),
                    is_regular: false,
                })
                .collect(),
            selected_candidate: saturating_i32(overlay.selection),
            commit,
            reset,
            lm_typo_available: resources.lm_typo_enabled,
            learning_available: resources.learning_available,
            learning_writable: resources.learning_writable,
            input_state: protocol::InputState::TypoCorrection as i32,
            candidate_window: protocol::CandidateWindow::TypoCorrection as i32,
            highlighted_preedit_length,
            prediction: None,
            input_language: input_language(session),
        };
    }
    let candidate_window = match session.mode() {
        ModeKind::Selecting => protocol::CandidateWindow::Selecting,
        ModeKind::Composing
            if session.input_language == InputLanguage::Japanese && !resources.live_conversion =>
        {
            protocol::CandidateWindow::Preview
        }
        _ => protocol::CandidateWindow::Hidden,
    };
    let candidate_indices: Vec<usize> = match candidate_window {
        protocol::CandidateWindow::Selecting => (0..session.display_candidates.len()).collect(),
        protocol::CandidateWindow::Preview => session
            .preview_candidate_index
            .into_iter()
            .chain(
                (0..session.display_candidates.len())
                    .filter(|index| Some(*index) != session.preview_candidate_index),
            )
            .collect(),
        // Hidden candidates are not rendered; omitting them keeps every
        // keystroke response free of a list the frontend cannot use.
        _ => Vec::new(),
    };
    let candidates = candidate_indices
        .into_iter()
        .filter_map(|index| {
            session.display_candidates.get(index).map(|candidate| {
                candidate_to_protocol(index, &candidate.candidate, &candidate.annotation)
            })
        })
        .collect();
    protocol::StateResponse {
        consumed,
        preedit,
        preedit_cursor,
        candidates,
        selected_candidate: selected_candidate(session),
        commit,
        reset,
        lm_typo_available: resources.lm_typo_enabled,
        learning_available: resources.learning_available,
        learning_writable: resources.learning_writable,
        input_state: match session.mode() {
            ModeKind::None => protocol::InputState::None,
            ModeKind::Composing => protocol::InputState::Composing,
            ModeKind::Previewing => protocol::InputState::Previewing,
            ModeKind::Selecting => protocol::InputState::Selecting,
            ModeKind::Unicode => protocol::InputState::Unicode,
        } as i32,
        candidate_window: candidate_window as i32,
        highlighted_preedit_length,
        prediction: session.prediction().map(|prediction| protocol::Prediction {
            display_text: prediction.display_text.clone(),
        }),
        input_language: input_language(session),
    }
}

/// The preedit and its highlighted prefix for the current presentation mode.
pub(super) fn presentation(session: &SessionState) -> (String, u32) {
    match &session.input_mode {
        InputMode::Previewing => session
            .preview_candidate_index
            .and_then(|index| session.display_candidates.get(index))
            .map_or_else(
                || (session.conversion.composing().surface(), 0),
                |candidate| (candidate.candidate.text.clone(), 0),
            ),
        InputMode::Selecting(selecting) => session
            .display_candidates
            .get(selecting.selected)
            .map_or_else(
                || (session.conversion.composing().surface(), 0),
                |candidate| {
                    let highlighted = saturating_u32(candidate.candidate.text.chars().count());
                    (
                        format!("{}{}", candidate.candidate.text, candidate.remainder),
                        highlighted,
                    )
                },
            ),
        InputMode::Composing(composing) => composing.live_candidate.as_ref().map_or_else(
            || (session.conversion.composing().surface(), 0),
            |candidate| (candidate.text.clone(), 0),
        ),
        InputMode::None => (String::new(), 0),
        InputMode::Unicode(unicode) => (format!("U+{}", unicode.text), 0),
    }
}

/// A stale selection after the candidate list shrank must not address a row
/// that no longer exists; an empty list has no selected row at all.
fn selected_candidate(session: &SessionState) -> i32 {
    let Some(selecting) = session.selecting() else {
        return -1;
    };
    if session.display_candidates.is_empty() {
        return -1;
    }
    saturating_i32(selecting.selected.min(session.display_candidates.len() - 1))
}

fn saturating_u32(value: usize) -> u32 {
    value.min(u32::MAX as usize) as u32
}

fn saturating_i32(value: usize) -> i32 {
    value.min(i32::MAX as usize) as i32
}

fn input_language(session: &SessionState) -> i32 {
    (match session.input_language {
        InputLanguage::Japanese => protocol::InputLanguage::Japanese,
        InputLanguage::English => protocol::InputLanguage::English,
    }) as i32
}

fn candidate_to_protocol(
    index: usize,
    candidate: &ConverterCandidate,
    annotation: &str,
) -> protocol::Candidate {
    protocol::Candidate {
        text: candidate.text.clone(),
        annotation: annotation.to_owned(),
        index: saturating_u32(index),
        is_regular: true,
    }
}

/// The response that starts a fresh session or resets the current one.
///
/// It intentionally leaves `input_language` unspecified, as the lifecycle
/// response did before the state machine refactor.
pub(super) fn reset_state(resources: &SharedResources) -> protocol::StateResponse {
    protocol::StateResponse {
        reset: true,
        input_state: protocol::InputState::None as i32,
        candidate_window: protocol::CandidateWindow::Hidden as i32,
        lm_typo_available: resources.lm_typo_enabled,
        learning_available: resources.learning_available,
        learning_writable: resources.learning_writable,
        ..Default::default()
    }
}

pub(super) fn state_envelope(
    request_id: u64,
    session_id: String,
    response: protocol::StateResponse,
) -> protocol::Envelope {
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id,
        session_id,
        body: Some(Body::Response(protocol::Response {
            payload: Some(Payload::StateResponse(response)),
        })),
    }
}

pub(super) fn protocol_error(
    request_id: u64,
    session_id: String,
    code: Code,
    message: impl Into<String>,
) -> protocol::Envelope {
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id,
        session_id,
        body: Some(Body::Response(protocol::Response {
            payload: Some(Payload::ProtocolError(protocol::ProtocolError {
                code: code as i32,
                message: message.into(),
            })),
        })),
    }
}
