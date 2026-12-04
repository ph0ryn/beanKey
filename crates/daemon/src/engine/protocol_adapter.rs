use beankey_converter::{
    Candidate as ConverterCandidate, ComposingCount as ConverterComposingCount,
    InputStyle as ConverterInputStyle, InputTableId, InputTableRegistry, KeyboardLanguage,
    LmTypoCandidate,
};

use super::session::{InputLanguage, InputMode, SessionState};
use crate::PROTOCOL_VERSION;
use crate::protocol;
use crate::protocol::composing_count::Count;
use crate::protocol::envelope::Payload;
use crate::protocol::protocol_error::Code;

pub(super) fn input_style(
    value: i32,
    custom_table: &str,
    tables: &InputTableRegistry,
) -> Option<ConverterInputStyle> {
    match protocol::InputStyle::try_from(value).ok()? {
        protocol::InputStyle::Unspecified => None,
        protocol::InputStyle::Direct => Some(ConverterInputStyle::Direct),
        protocol::InputStyle::RomanToKana => Some(ConverterInputStyle::RomanToKana),
        protocol::InputStyle::Azik => Some(ConverterInputStyle::Mapped(InputTableId::DefaultAzik)),
        protocol::InputStyle::KanaJis => {
            Some(ConverterInputStyle::Mapped(InputTableId::DefaultKanaJis))
        }
        protocol::InputStyle::KanaUs => {
            Some(ConverterInputStyle::Mapped(InputTableId::DefaultKanaUs))
        }
        protocol::InputStyle::Custom => tables
            .contains(custom_table)
            .then(|| ConverterInputStyle::Mapped(InputTableId::Named(custom_table.into()))),
    }
}

pub(super) fn keyboard_language(value: i32) -> Option<KeyboardLanguage> {
    match protocol::KeyboardLanguage::try_from(value).ok()? {
        protocol::KeyboardLanguage::Unspecified => None,
        protocol::KeyboardLanguage::Japanese => Some(KeyboardLanguage::Japanese),
        protocol::KeyboardLanguage::EnglishUs => Some(KeyboardLanguage::EnglishUs),
        protocol::KeyboardLanguage::Greek => Some(KeyboardLanguage::Greek),
    }
}

pub(super) fn make_state(
    session: &SessionState,
    consumed: bool,
    commit: String,
    reset: bool,
) -> protocol::StateResponse {
    let (preedit, highlighted_preedit_length) = match session.input_mode {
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
    };
    let preedit_cursor = preedit.chars().count().min(u32::MAX as usize) as u32;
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
        } as i32,
        candidate_window: candidate_window as i32,
        highlighted_preedit_length,
        prediction: (session.input_mode == InputMode::Composing)
            .then_some(session.prediction.as_ref())
            .flatten()
            .map(|prediction| protocol::Prediction {
                display_text: prediction.display_text.clone(),
                append_text: prediction.append_text.clone(),
                delete_count: prediction.delete_count.min(u32::MAX as usize) as u32,
            }),
        input_language: match session.input_language {
            InputLanguage::Japanese => protocol::InputLanguage::Japanese,
            InputLanguage::English => protocol::InputLanguage::English,
        } as i32,
    }
}

fn candidate_to_protocol(
    index: usize,
    candidate: &ConverterCandidate,
    annotation: &str,
) -> protocol::Candidate {
    protocol::Candidate {
        text: candidate.text.clone(),
        value: candidate.value,
        composing_count: Some(composing_count_to_protocol(&candidate.composing_count)),
        annotation: annotation.to_owned(),
        index: index.min(u32::MAX as usize) as u32,
    }
}

fn composing_count_to_protocol(count: &ConverterComposingCount) -> protocol::ComposingCount {
    let count = match count {
        ConverterComposingCount::Input(count) => {
            Count::Input((*count).min(u32::MAX as usize) as u32)
        }
        ConverterComposingCount::Surface(count) => {
            Count::Surface((*count).min(u32::MAX as usize) as u32)
        }
        ConverterComposingCount::Composite(left, right) => {
            Count::Composite(Box::new(protocol::CompositeComposingCount {
                left: Some(Box::new(composing_count_to_protocol(left))),
                right: Some(Box::new(composing_count_to_protocol(right))),
            }))
        }
    };
    protocol::ComposingCount { count: Some(count) }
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
        payload: Some(Payload::StateResponse(response)),
        trace: Vec::new(),
    }
}

pub(super) fn make_typo_response(
    request_id: u64,
    session_id: String,
    candidates: Vec<LmTypoCandidate>,
) -> protocol::Envelope {
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id,
        session_id,
        payload: Some(Payload::TypoCorrectionResponse(
            protocol::TypoCorrectionResponse {
                candidates: candidates
                    .into_iter()
                    .map(|candidate| protocol::TypoCorrectionCandidate {
                        corrected_input: candidate.corrected_input,
                        converted_text: candidate.converted_text,
                        score: candidate.score,
                        language_model_score: candidate.lm_score,
                        channel_cost: candidate.channel_cost,
                        prominence: candidate.prominence,
                    })
                    .collect(),
            },
        )),
        trace: Vec::new(),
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
        payload: Some(Payload::ProtocolError(protocol::ProtocolError {
            code: code as i32,
            message: message.into(),
        })),
        trace: Vec::new(),
    }
}
