use beankey_converter::Candidate as ConverterCandidate;

use super::session::{InputLanguage, InputMode, SessionState};
use crate::PROTOCOL_VERSION;
use crate::protocol;
use crate::protocol::envelope::Body;
use crate::protocol::protocol_error::Code;
use crate::protocol::response::Payload;

pub(super) fn make_state(
    session: &SessionState,
    consumed: bool,
    commit: String,
    reset: bool,
) -> protocol::StateResponse {
    let (preedit, highlighted_preedit_length) = presentation(session, session.input_mode);
    let preedit_cursor = preedit.chars().count().min(u32::MAX as usize) as u32;
    if session.input_mode == InputMode::TypoCorrection {
        return protocol::StateResponse {
            consumed,
            preedit,
            preedit_cursor,
            candidates: session
                .typo_corrections
                .iter()
                .enumerate()
                .map(|(index, candidate)| protocol::Candidate {
                    text: candidate.converted_text.clone(),
                    annotation: candidate.corrected_input.clone(),
                    index: index.min(u32::MAX as usize) as u32,
                    is_regular: false,
                })
                .collect(),
            selected_candidate: session.typo_selection.min(i32::MAX as usize) as i32,
            commit,
            reset,
            lm_typo_available: session.lm_typo_available,
            learning_available: session.learning_available,
            learning_writable: session.learning_writable,
            input_state: protocol::InputState::TypoCorrection as i32,
            candidate_window: protocol::CandidateWindow::TypoCorrection as i32,
            highlighted_preedit_length,
            prediction: None,
            input_language: input_language(session),
        };
    }
    let candidate_window = match session.input_mode {
        InputMode::Selecting => protocol::CandidateWindow::Selecting,
        InputMode::Composing
            if session.input_language == InputLanguage::Japanese
                && !session.live_conversion_enabled =>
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
        _ => (0..session.display_candidates.len()).collect(),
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
        selected_candidate: if session.input_mode == InputMode::Selecting {
            session.selected_candidate as i32
        } else {
            -1
        },
        commit,
        reset,
        lm_typo_available: session.lm_typo_available,
        learning_available: session.learning_available,
        learning_writable: session.learning_writable,
        input_state: match session.input_mode {
            InputMode::None => protocol::InputState::None,
            InputMode::Composing => protocol::InputState::Composing,
            InputMode::Previewing => protocol::InputState::Previewing,
            InputMode::Selecting => protocol::InputState::Selecting,
            InputMode::Unicode => protocol::InputState::Unicode,
            InputMode::TypoCorrection => protocol::InputState::TypoCorrection,
        } as i32,
        candidate_window: candidate_window as i32,
        highlighted_preedit_length,
        prediction: (session.input_mode == InputMode::Composing)
            .then_some(session.prediction.as_ref())
            .flatten()
            .map(|prediction| protocol::Prediction {
                display_text: prediction.display_text.clone(),
            }),
        input_language: input_language(session),
    }
}

/// The preedit and its highlighted prefix for the given presentation mode.
pub(super) fn presentation(session: &SessionState, mode: InputMode) -> (String, u32) {
    match mode {
        InputMode::Previewing => session
            .preview_candidate_index
            .and_then(|index| session.display_candidates.get(index))
            .map_or_else(
                || (session.conversion.composing().surface(), 0),
                |candidate| (candidate.candidate.text.clone(), 0),
            ),
        InputMode::Selecting => session
            .display_candidates
            .get(session.selected_candidate)
            .map_or_else(
                || (session.conversion.composing().surface(), 0),
                |candidate| {
                    let highlighted = candidate
                        .candidate
                        .text
                        .chars()
                        .count()
                        .min(u32::MAX as usize) as u32;
                    (
                        format!("{}{}", candidate.candidate.text, candidate.remainder),
                        highlighted,
                    )
                },
            ),
        InputMode::Composing => session.live_candidate.as_ref().map_or_else(
            || (session.conversion.composing().surface(), 0),
            |candidate| (candidate.text.clone(), 0),
        ),
        InputMode::None => (String::new(), 0),
        InputMode::Unicode => (format!("U+{}", session.unicode_input), 0),
        InputMode::TypoCorrection => presentation(session, session.typo_return_mode),
    }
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
        index: index.min(u32::MAX as usize) as u32,
        is_regular: true,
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
