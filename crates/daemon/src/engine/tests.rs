use std::path::{Path, PathBuf};
use std::sync::Arc;

use beankey_converter::{
    DESKTOP_GENERAL_MEANING_ID as DESKTOP_GENERAL_MID,
    DESKTOP_PROPER_NOUN_ID as DESKTOP_PROPER_NOUN_CID, DESKTOP_USER_DICTIONARY_VALUE,
    DictionaryMetadata, ForeignCompletionProvider, ForeignLanguage, NormalConverter,
    PredictionMode, ReferenceLanguageModel, TypoCorrectionMode, ZenzInferenceError,
    ZenzLanguageModel, ZenzV3Config, ZenzVersionConfig, default_user_dictionary, dynamic_shortcuts,
};

use super::resources::SharedResources;
use super::session::{
    DisplayCandidate, InputMode, SessionState, SurroundingContext, suffix_edit_prediction,
};
use super::*;
use crate::protocol::envelope::Body;
use crate::protocol::protocol_error::Code;
use crate::protocol::request::Payload;
use crate::protocol::response::Payload as ResponsePayload;
use crate::{
    ConversionConfig, InputStyleConfig, KeyboardLanguageConfig, LearningConfig, LearningModeConfig,
    PROTOCOL_VERSION, PredictionConfig, protocol,
};

fn as_typo_model(
    model: Option<zenz::SharedZenzModel>,
) -> Option<Arc<dyn ReferenceLanguageModel + Send + Sync>> {
    model.map(|model| Arc::new(model) as Arc<dyn ReferenceLanguageModel + Send + Sync>)
}

fn envelope(request_id: u64, session_id: &str, payload: Payload) -> protocol::Envelope {
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id,
        session_id: session_id.to_owned(),
        body: Some(Body::Request(protocol::Request {
            payload: Some(payload),
        })),
    }
}

fn reply(response: protocol::Envelope) -> Result<protocol::StateResponse, protocol::ProtocolError> {
    match response.body {
        Some(Body::Response(response)) => match response.payload {
            Some(ResponsePayload::StateResponse(state)) => Ok(state),
            Some(ResponsePayload::ProtocolError(error)) => Err(error),
            None => panic!("response without a payload"),
        },
        other => panic!("engine returned a non-response body: {other:?}"),
    }
}

fn resources_mut(engine: &mut Engine) -> &mut SharedResources {
    Arc::get_mut(&mut engine.resources).expect("test engines keep their resources unique")
}

fn request_active_candidates(engine: &mut Engine, session: &mut SessionState) {
    let mut context = SessionContext {
        resources: &engine.resources,
        zenz_evaluator: &mut engine.zenz_evaluator,
        zenz_cancellation: &engine.zenz_cancellation,
    };
    let mut conversion = std::mem::take(&mut session.conversion);
    context
        .request_candidates_for_active_target(&mut conversion, session, false, None)
        .unwrap();
    session.conversion = conversion;
}

fn dictionary_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../converter/assets/dictionary/azookeyKanaKanji/Dictionary")
}

/// Mirrors the fixed `lm-typo` layout that `beankey setup` installs.
fn install_lm_typo_models(models_directory: &Path, source: &Path) {
    let directory = models_directory.join("lm-typo");
    std::fs::create_dir_all(&directory).unwrap();
    for name in [
        "lm_c_abc.marisa",
        "lm_r_xbx.marisa",
        "lm_u_abx.marisa",
        "lm_u_xbc.marisa",
    ] {
        std::fs::copy(source.join(name), directory.join(name)).unwrap();
    }
    // The fixed archive ships lm_c_bc.marisa, which the converter does not
    // open but the installed layout still contains.
    std::fs::copy(
        source.join("lm_c_abc.marisa"),
        directory.join("lm_c_bc.marisa"),
    )
    .unwrap();
}

struct GreekCompleter;

struct BackspaceTypoModel {
    correction: bool,
    failure: Option<ZenzInferenceError>,
    requests: Arc<std::sync::atomic::AtomicUsize>,
}

impl ZenzLanguageModel for BackspaceTypoModel {
    fn vocabulary_size(&self) -> usize {
        5
    }
    fn eos_token(&self) -> i32 {
        0
    }
    fn tokenize(&mut self, text: &str, add_special: bool) -> Result<Vec<i32>, ZenzInferenceError> {
        if add_special || text.contains('\u{ee00}') {
            self.correction = !text.contains('\u{ee01}');
            if self.correction {
                self.requests
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            return Ok(vec![1]);
        }
        Ok(text
            .chars()
            .map(|c| match c {
                'カ' => 2,
                'キ' => 3,
                'ク' => 4,
                _ => 1,
            })
            .collect())
    }
    fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        Ok(match token {
            2 => "カ".as_bytes().to_vec(),
            3 => "キ".as_bytes().to_vec(),
            4 => "ク".as_bytes().to_vec(),
            _ => Vec::new(),
        })
    }
    fn next_logits(&mut self, tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        if !self.correction {
            // Keep conversion on the real dictionary fallback, independently
            // of the deterministic LM used to rank typo corrections.
            return Err(ZenzInferenceError::ContextCapacity {
                tokens: 65,
                capacity: 64,
            });
        }
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        let next = match tokens.len() {
            1 => 3, // キ
            2 => 4, // ク
            3 => 2, // カ
            _ => 0,
        };
        let mut logits = vec![-12.0; 5];
        logits[next] = 12.0;
        Ok(logits)
    }
}

#[test]
fn backspace_typo_prediction_keeps_its_target_and_tab_does_not_commit() {
    for live_conversion in [false, true] {
        for (enabled, input) in [(false, "かくか"), (true, "きくか"), (true, "かくか")] {
            let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut engine = Engine::open_with_zenz_model(
                dictionary_root(),
                Box::new(BackspaceTypoModel {
                    correction: false,
                    failure: None,
                    requests: Arc::clone(&requests),
                }),
            )
            .unwrap();
            let resources = resources_mut(&mut engine);
            resources.default_input_style = beankey_converter::InputStyle::Direct;
            resources.live_conversion = live_conversion;
            resources.lm_typo_enabled = enabled;
            resources.lm_typo_ngram = as_typo_model(resources.zenz_model.clone());
            resources.lm_typo_config.beam_size = 8;
            resources.lm_typo_config.top_k = 8;
            resources.request_options.typo_correction = TypoCorrectionMode::Disabled;
            let mut request_id = 1;
            let start = engine.handle(envelope(
                request_id,
                "backspace-typo",
                Payload::StartSession(protocol::StartSession {
                    ..Default::default()
                }),
            ));
            assert!(reply(start).is_ok());
            let mut send = |engine: &mut Engine, action: protocol::UserAction, text: &str| {
                request_id += 1;
                let response = engine.handle(envelope(
                    request_id,
                    "backspace-typo",
                    Payload::KeyEvent(protocol::KeyEvent {
                        action: action as i32,
                        input: text.into(),
                        ..Default::default()
                    }),
                ));
                reply(response).expect("unexpected response")
            };
            send(&mut engine, protocol::UserAction::Input, input);
            let deleted = send(&mut engine, protocol::UserAction::Backspace, "");
            assert_eq!(
                deleted.preedit,
                if input == "かくか" {
                    "かく"
                } else {
                    "きく"
                }
            );
            if !enabled || input == "きくか" {
                assert!(
                    deleted.prediction.is_none(),
                    "disabled or identical correction must not be offered"
                );
                continue;
            }
            let first = deleted.prediction.unwrap_or_else(|| {
                panic!(
                    "Backspace must offer an LM correction of the pre-delete input (live={live_conversion}, enabled={enabled}, input={input})"
                )
            });
            assert!(!first.display_text.is_empty());
            let repeated = send(&mut engine, protocol::UserAction::Backspace, "");
            let prediction = repeated.prediction.unwrap();
            assert_eq!(prediction.display_text, first.display_text);
            assert_eq!(
                requests.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "continuous deletion reuses the correction target"
            );
            let accepted = send(&mut engine, protocol::UserAction::Tab, "");
            assert!(accepted.consumed && accepted.commit.is_empty());
            assert_eq!(
                accepted.preedit,
                if live_conversion {
                    first.display_text.as_str()
                } else {
                    "きくか"
                }
            );
            let committed = send(&mut engine, protocol::UserAction::Enter, "");
            assert_eq!(committed.commit, accepted.preedit);
            assert!(committed.preedit.is_empty() && committed.prediction.is_none());
            send(&mut engine, protocol::UserAction::Input, "かくか");
            send(&mut engine, protocol::UserAction::Backspace, "");
            assert_eq!(
                requests.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "a new composition cannot reuse an old correction"
            );
            let entered = send(&mut engine, protocol::UserAction::Enter, "");
            assert_eq!(
                entered.commit, "かく",
                "Enter must not accept the correction prediction"
            );
            send(&mut engine, protocol::UserAction::Input, "かくか");
            send(&mut engine, protocol::UserAction::Backspace, "");
            let changed = send(&mut engine, protocol::UserAction::Input, "か");
            assert!(
                changed.prediction.is_none(),
                "typing clears the correction target"
            );
            send(&mut engine, protocol::UserAction::Backspace, "");
            assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 4);
            let selecting = send(&mut engine, protocol::UserAction::Down, "");
            assert!(selecting.prediction.is_none());
            let mut cancelled = selecting;
            for _ in 0..3 {
                cancelled = send(&mut engine, protocol::UserAction::Escape, "");
            }
            assert!(cancelled.prediction.is_none() && cancelled.preedit.is_empty());
            send(&mut engine, protocol::UserAction::Input, "きくかかか");
            let deleted = send(&mut engine, protocol::UserAction::Backspace, "");
            let pure_delete = deleted
                .prediction
                .expect("shorter correction must be offered");
            assert!(!pure_delete.display_text.is_empty());
            let accepted = send(&mut engine, protocol::UserAction::Tab, "");
            assert!(accepted.commit.is_empty());
            assert_eq!(
                accepted.preedit, "きくか",
                "pure deletion keeps raw reading even during live conversion"
            );
        }
    }
}

#[test]
fn backspace_correction_capacity_falls_back_but_other_errors_reset_and_recover() {
    for failure in [
        ZenzInferenceError::ContextCapacity {
            tokens: 65,
            capacity: 64,
        },
        ZenzInferenceError::Message("injected typo failure".into()),
    ] {
        let capacity = failure.is_context_capacity_exceeded();
        let mut engine = Engine::open_with_zenz_model(
            dictionary_root(),
            Box::new(BackspaceTypoModel {
                correction: false,
                failure: Some(failure),
                requests: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
        )
        .unwrap();
        let resources = resources_mut(&mut engine);
        resources.default_input_style = beankey_converter::InputStyle::Direct;
        resources.live_conversion = false;
        resources.lm_typo_enabled = true;
        resources.lm_typo_ngram = as_typo_model(resources.zenz_model.clone());
        resources.request_options.japanese_prediction = PredictionMode::Manual;
        let mut request_id = 0;
        let mut send = |engine: &mut Engine, payload| {
            request_id += 1;
            reply(engine.handle(envelope(request_id, "backspace-error", payload)))
        };
        let _ = send(
            &mut engine,
            Payload::StartSession(protocol::StartSession {
                ..Default::default()
            }),
        );
        let _ = send(
            &mut engine,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: "きょう".into(),
                ..Default::default()
            }),
        );
        let deleted = send(
            &mut engine,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Backspace as i32,
                ..Default::default()
            }),
        );
        if capacity {
            let Ok(state) = deleted else {
                panic!("capacity cannot reset input: {deleted:?}")
            };
            assert_eq!(state.preedit, "きょ");
            assert!(
                state.prediction.is_some(),
                "ordinary prediction survives typo model capacity"
            );
            assert!(state.commit.is_empty());
        } else {
            assert!(matches!(deleted, Err(error)
                if error.code == Code::Internal as i32 && error.message.contains("injected typo failure")));
        }
        let recovered = send(
            &mut engine,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: "あ".into(),
                ..Default::default()
            }),
        );
        let Ok(recovered) = recovered else {
            panic!("input must recover: {recovered:?}")
        };
        assert_eq!(recovered.preedit, if capacity { "きょあ" } else { "あ" });
    }
}

#[test]
fn correction_suffix_edits_count_graphemes_not_scalars() {
    for (current, target, deleted, appended) in [
        ("くだし", "ください", 1, "さい"),
        ("くだ", "ください", 0, "さい"),
        ("か\u{3099}し", "か\u{3099}さい", 1, "さい"),
        ("👩‍💻し", "👩‍💻さい", 1, "さい"),
        ("ください", "くだ", 2, ""),
    ] {
        let prediction = suffix_edit_prediction(current, target, "表示").unwrap();
        assert_eq!(
            (prediction.delete_count, prediction.append_text.as_str()),
            (deleted, appended)
        );
    }
    assert!(suffix_edit_prediction("同じ", "同じ", "表示").is_none());
}

struct PredictionCapacityModel {
    fail_review: bool,
    generated: bool,
    failed: bool,
    generation_calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl ZenzLanguageModel for PredictionCapacityModel {
    fn vocabulary_size(&self) -> usize {
        5
    }
    fn eos_token(&self) -> i32 {
        2
    }
    fn tokenize(&mut self, _text: &str, add_special: bool) -> Result<Vec<i32>, ZenzInferenceError> {
        Ok(vec![if add_special { 1 } else { 3 }])
    }
    fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        Ok(match token {
            3 => "カ".as_bytes().to_vec(),
            4 => "。".as_bytes().to_vec(),
            _ => Vec::new(),
        })
    }
    fn next_logits(&mut self, tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        self.generation_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.generated = true;
        if !self.fail_review && !self.failed {
            self.failed = true;
            return Err(ZenzInferenceError::ContextCapacity {
                tokens: 65,
                capacity: 64,
            });
        }
        Ok(if tokens.contains(&3) {
            vec![-10.0, -10.0, -10.0, 0.0, 10.0]
        } else {
            vec![-10.0, -10.0, -10.0, 10.0, 0.0]
        })
    }
    fn logits_for_suffix(
        &mut self,
        tokens: &[i32],
        start: usize,
        _sequence: beankey_converter::ZenzInferenceSequence,
    ) -> Result<Vec<f32>, ZenzInferenceError> {
        if self.fail_review && self.generated && !self.failed {
            self.failed = true;
            return Err(ZenzInferenceError::ContextCapacity {
                tokens: 65,
                capacity: 64,
            });
        }
        Ok([-10.0, -10.0, -10.0, 10.0, 0.0].repeat(tokens.len() - start))
    }
}

#[test]
fn prediction_capacity_discards_partial_neural_cache_and_retries() {
    for fail_review in [false, true] {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dictionary = dictionary_root();
        let mut engine = Engine::open_with_zenz_model(
            dictionary,
            Box::new(PredictionCapacityModel {
                fail_review,
                generated: false,
                failed: false,
                generation_calls: Arc::clone(&calls),
            }),
        )
        .unwrap();
        let resources = resources_mut(&mut engine);
        resources.zenz_predictive_input = true;
        resources.request_options.japanese_prediction = PredictionMode::Manual;
        engine.handle(envelope(
            1,
            "prediction-capacity",
            Payload::StartSession(protocol::StartSession {
                ..Default::default()
            }),
        ));
        let mut session = engine.sessions.remove("prediction-capacity").unwrap();
        session.conversion.insert_str(
            "ゐゑ🦀",
            ConverterInputStyle::Direct,
            &engine.resources.tables,
        );
        session.input_mode = InputMode::Composing(Default::default());
        assert!(
            session
                .conversion
                .request_predictions(
                    &NormalConverter::new(&engine.resources.dictionary),
                    &engine.resources.tables,
                    5,
                )
                .unwrap()
                .is_empty(),
            "fixture must not short-circuit into dictionary prediction"
        );
        request_active_candidates(&mut engine, &mut session);
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "fixture must reach neural input prediction before checking fallback"
        );
        assert_eq!(session.conversion.composing().surface(), "ゐゑ🦀");
        assert!(
            session
                .display_candidates
                .iter()
                .all(|candidate| candidate.annotation != "Zenzai")
        );
        let before = calls.load(std::sync::atomic::Ordering::SeqCst);
        assert!(before > 0, "fixture must reach neural input prediction");
        // Same input: a retained cache from the failed predicted review would
        // skip generation here. A new request must try the model normally.
        request_active_candidates(&mut engine, &mut session);
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) > before);
        assert_eq!(session.conversion.composing().surface(), "ゐゑ🦀");
        assert!(
            session
                .display_candidates
                .iter()
                .any(|candidate| candidate.annotation == "Zenzai")
        );
    }
}

struct TypoFailureModel {
    failure: Arc<std::sync::atomic::AtomicU8>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl ZenzLanguageModel for TypoFailureModel {
    fn vocabulary_size(&self) -> usize {
        3
    }
    fn eos_token(&self) -> i32 {
        2
    }
    fn tokenize(
        &mut self,
        _text: &str,
        _add_special: bool,
    ) -> Result<Vec<i32>, ZenzInferenceError> {
        Ok(vec![1])
    }
    fn token_to_piece(&mut self, _token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        Ok(b"x".to_vec())
    }
    fn next_logits(&mut self, _tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.failure.load(std::sync::atomic::Ordering::SeqCst) {
            1 => Err(ZenzInferenceError::ContextCapacity {
                tokens: 65,
                capacity: 64,
            }),
            2 => Err(ZenzInferenceError::Message(
                "synthetic decode failure".into(),
            )),
            _ => Ok(vec![0.0, 10.0, 0.0]),
        }
    }
}

#[test]
fn typo_api_does_not_use_the_conversion_model_when_ngram_is_unavailable() {
    let mut engine = Engine::open_with_zenz_model(
        dictionary_root(),
        Box::new(TypoFailureModel {
            failure: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }),
    )
    .unwrap();
    resources_mut(&mut engine).lm_typo_enabled = true;
    let request = |request_id, payload| envelope(request_id, "missing-typo-model", payload);
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession::default()),
    ));
    let response = engine.handle(request(
        2,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    ));
    assert!(matches!(reply(response), Err(error)
        if error.code == Code::Internal as i32
            && error.message.contains("N-gram model is unavailable")));
}

#[test]
fn explicit_typo_capacity_preserves_input_clears_stale_results_and_retries() {
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    let failure = Arc::new(AtomicU8::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::open_with_zenz_model(
        dictionary_root(),
        Box::new(TypoFailureModel {
            failure: Arc::clone(&failure),
            calls: Arc::clone(&calls),
        }),
    )
    .unwrap();
    let resources = resources_mut(&mut engine);
    resources.lm_typo_enabled = true;
    resources.lm_typo_ngram = as_typo_model(resources.zenz_model.clone());
    resources.lm_typo_config.beam_size = 2;
    resources.lm_typo_config.top_k = 2;
    resources.lm_typo_config.max_steps = Some(8);
    let request = |id, payload| envelope(id, "typo-capacity", payload);
    let input = |text: &str| {
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: text.into(),
            ..Default::default()
        })
    };
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession::default()),
    ));
    assert!(reply(engine.handle(request(2, input("kana")))).is_ok());
    engine
        .sessions
        .get_mut("typo-capacity")
        .unwrap()
        .begin_typo_correction(vec![beankey_converter::LmTypoCandidate {
            corrected_input: "stale".into(),
            converted_text: "stale".into(),
            score: 0.0,
            lm_score: 0.0,
            channel_cost: 0.0,
            prominence: 0.0,
        }]);
    // Capacity exhaustion produces an empty correction list, which must leave
    // the normal composition presented exactly as before.
    failure.store(1, Ordering::SeqCst);
    let limited = reply(engine.handle(request(
        3,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    )))
    .expect("capacity must not reset the session");
    assert_eq!(limited.preedit, "かな");
    assert_eq!(limited.input_state, protocol::InputState::Composing as i32);
    assert_ne!(
        limited.candidate_window,
        protocol::CandidateWindow::TypoCorrection as i32
    );
    let session = &engine.sessions["typo-capacity"];
    assert_eq!(session.conversion.composing().surface(), "かな");
    assert!(session.typo_overlay.is_none());
    let before = calls.load(Ordering::SeqCst);
    failure.store(0, Ordering::SeqCst);
    let typo = reply(engine.handle(request(
        4,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    )))
    .expect("typo correction must return a state");
    assert_eq!(
        typo.candidate_window,
        protocol::CandidateWindow::TypoCorrection as i32
    );
    assert_eq!(
        typo.input_state,
        protocol::InputState::TypoCorrection as i32
    );
    assert!(!typo.candidates.is_empty());
    assert_eq!(typo.selected_candidate, 0);
    assert_eq!(typo.candidates[0].index, 0);
    assert!(!typo.candidates[0].is_regular);
    let converted = typo.candidates[0].text.clone();
    assert!(calls.load(Ordering::SeqCst) > before);
    let committed = reply(engine.handle(request(
        5,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Enter as i32,
            ..Default::default()
        }),
    )))
    .expect("Enter must commit the highlighted typo correction");
    assert_eq!(committed.commit, converted);
    assert!(committed.reset);

    assert!(reply(engine.handle(request(6, input("kana")))).is_ok());
    failure.store(2, Ordering::SeqCst);
    let broken = engine.handle(request(
        7,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    ));
    assert!(matches!(reply(broken), Err(error) if error.code == Code::Internal as i32));
    assert!(
        engine.sessions["typo-capacity"]
            .conversion
            .composing()
            .is_empty()
    );
    failure.store(0, Ordering::SeqCst);
    assert!(matches!(reply(engine.handle(request(8, input("ka")))),
        Ok(state) if state.preedit == "か"));
}

struct LivePrefixModel;

impl ZenzLanguageModel for LivePrefixModel {
    fn vocabulary_size(&self) -> usize {
        5
    }

    fn eos_token(&self) -> i32 {
        2
    }

    fn tokenize(&mut self, text: &str, add_special: bool) -> Result<Vec<i32>, ZenzInferenceError> {
        Ok(if add_special {
            vec![1]
        } else if text == "箸" {
            vec![4]
        } else {
            vec![3]
        })
    }

    fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        Ok(if token == 4 {
            "箸".as_bytes().to_vec()
        } else {
            b"x".to_vec()
        })
    }

    fn next_logits(&mut self, _tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        Ok(vec![0.0, 0.0, 0.0, 1.0, 10.0])
    }
}

impl ForeignCompletionProvider for GreekCompleter {
    fn completions(&self, language: ForeignLanguage, input: &str) -> Vec<String> {
        if language == ForeignLanguage::Greek && input == "καλ" {
            vec!["καλά".into()]
        } else {
            Vec::new()
        }
    }
}

#[test]
fn mirrors_the_complete_desktop_dynamic_shortcut_set() {
    let shortcuts = dynamic_shortcuts();

    assert_eq!(shortcuts.len(), 41);
    assert_eq!(
        shortcuts
            .iter()
            .filter(|entry| entry.ruby == "キョウ")
            .count(),
        7
    );
    assert_eq!(
        shortcuts
            .iter()
            .filter(|entry| entry.ruby == "イマ")
            .count(),
        3
    );
    assert!(shortcuts.iter().all(|entry| {
        entry.left_id == DESKTOP_PROPER_NOUN_CID
            && entry.right_id == DESKTOP_PROPER_NOUN_CID
            && entry.meaning_id == DESKTOP_GENERAL_MID
    }));
}

#[test]
fn uses_the_desktop_score_for_built_in_product_names() {
    let entries = default_user_dictionary();

    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| {
        entry.base_value == DESKTOP_USER_DICTIONARY_VALUE
            && entry.metadata.contains(DictionaryMetadata::USER_DICTIONARY)
    }));
}

#[test]
fn tab_keeps_the_accepted_prediction_in_following_zenz_candidates() {
    let dictionary = dictionary_root();
    let mut engine = Engine::open_with_zenz_model(dictionary, Box::new(LivePrefixModel)).unwrap();
    let resources = resources_mut(&mut engine);
    resources.default_input_style = beankey_converter::InputStyle::Direct;
    resources.zenz_inference_limit = 0;
    resources.request_options.japanese_prediction = PredictionMode::Manual;
    let request = |request_id, payload| envelope(request_id, "accepted-prediction", payload);
    let state = |response: protocol::Envelope| {
        let Ok(state) = reply(response) else {
            panic!("prediction acceptance did not return state");
        };
        state
    };
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            ..Default::default()
        }),
    ));
    let composing = state(engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "かみ".into(),
            ..Default::default()
        }),
    )));
    let prediction = composing.prediction.expect("prediction was not exposed");
    let accepted = state(engine.handle(request(
        3,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Tab as i32,
            ..Default::default()
        }),
    )));
    assert!(accepted.consumed);
    assert!(!accepted.candidates.is_empty());
    assert_eq!(accepted.candidates[0].text, prediction.display_text);
    assert!(
        accepted
            .candidates
            .iter()
            .all(|candidate| { candidate.text.starts_with(&prediction.display_text) })
    );
    let extended = state(engine.handle(request(
        4,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "さま".into(),
            ..Default::default()
        }),
    )));
    assert!(!extended.candidates.is_empty());
    assert!(
        extended
            .candidates
            .iter()
            .all(|candidate| { candidate.text.starts_with(&prediction.display_text) })
    );
    let selecting = state(engine.handle(request(
        5,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Space as i32,
            ..Default::default()
        }),
    )));
    assert!(selecting.preedit.starts_with(&prediction.display_text));
    let committed = state(engine.handle(request(
        6,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Enter as i32,
            ..Default::default()
        }),
    )));
    assert!(committed.commit.starts_with(&prediction.display_text));
    assert!(committed.preedit.is_empty());
}

#[test]
fn uses_the_finalized_zenz_result_for_live_conversion() {
    let dictionary = dictionary_root();
    let mut engine = Engine::open_with_zenz_model(dictionary, Box::new(LivePrefixModel)).unwrap();
    let resources = resources_mut(&mut engine);
    resources.default_input_style = beankey_converter::InputStyle::Direct;
    resources.live_conversion = true;
    let request = |request_id, payload| envelope(request_id, "live-zenz", payload);
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));

    let response = engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "はし".into(),
            ..Default::default()
        }),
    ));
    let Ok(state) = reply(response) else {
        panic!("conversion did not return state");
    };

    assert_eq!(state.preedit, "箸");
    assert_eq!(state.highlighted_preedit_length, 0);
}

#[test]
fn learns_a_live_candidate_committed_with_enter() {
    let dictionary = dictionary_root();
    let learning_directory = tempfile::tempdir().unwrap();
    let mut engine = Engine::open_with_zenz_model(dictionary, Box::new(LivePrefixModel)).unwrap();
    resources_mut(&mut engine)
        .load_learning(learning_directory.path(), &LearningConfig::default())
        .unwrap();
    let resources = resources_mut(&mut engine);
    resources.default_input_style = beankey_converter::InputStyle::Direct;
    resources.live_conversion = true;
    let request = |request_id, payload| envelope(request_id, "live-enter-learning", payload);
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));
    engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "はし".into(),
            ..Default::default()
        }),
    ));

    let response = engine.handle(request(
        3,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Enter as i32,
            ..Default::default()
        }),
    ));
    let Ok(state) = reply(response) else {
        panic!("conversion did not return state");
    };

    assert_eq!(state.commit, "箸");
    assert!(!learning_directory.path().join("memory.louds").exists());
    engine.handle(request(
        4,
        Payload::EndSession(protocol::EndSession::default()),
    ));
    assert!(learning_directory.path().join("memory.louds").exists());
}

#[test]
fn commits_staged_learning_when_a_session_never_ends() {
    let state = tempfile::tempdir().unwrap();
    let mut engine = Engine::open_with_learning(dictionary_root(), state.path()).unwrap();
    resources_mut(&mut engine).default_input_style = beankey_converter::InputStyle::Direct;
    let request = |request_id, payload| envelope(request_id, "commit-without-end-session", payload);
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));
    engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "はし".into(),
            ..Default::default()
        }),
    ));
    let Ok(committed) = reply(engine.handle(request(
        3,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Enter as i32,
            ..Default::default()
        }),
    ))) else {
        panic!("conversion did not return state");
    };
    assert!(!committed.commit.is_empty());
    assert!(!state.path().join("memory.louds").exists());

    assert!(engine.commit_learning().unwrap());
    assert!(state.path().join("memory.louds").exists());
    let staged = std::fs::read_dir(state.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".2"))
        .collect::<Vec<_>>();
    assert!(staged.is_empty(), "staged files survived: {staged:?}");
    assert!(!engine.commit_learning().unwrap());
}

struct FailingRemainderModel {
    failure: Arc<std::sync::atomic::AtomicBool>,
}

impl ZenzLanguageModel for FailingRemainderModel {
    fn vocabulary_size(&self) -> usize {
        5
    }
    fn eos_token(&self) -> i32 {
        2
    }
    fn tokenize(&mut self, text: &str, add_special: bool) -> Result<Vec<i32>, ZenzInferenceError> {
        Ok(if add_special {
            vec![1]
        } else if text == "箸" {
            vec![4]
        } else {
            vec![3]
        })
    }
    fn token_to_piece(&mut self, token: i32) -> Result<Vec<u8>, ZenzInferenceError> {
        Ok(if token == 4 {
            "箸".as_bytes().to_vec()
        } else {
            b"x".to_vec()
        })
    }
    fn next_logits(&mut self, _tokens: &[i32]) -> Result<Vec<f32>, ZenzInferenceError> {
        if self.failure.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ZenzInferenceError::Message(
                "synthetic remainder failure".into(),
            ));
        }
        Ok(vec![0.0, 0.0, 0.0, 1.0, 10.0])
    }
}

#[test]
fn keeps_the_committed_text_when_remainder_reconversion_fails() {
    let failure = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut engine = Engine::open_with_zenz_model(
        dictionary_root(),
        Box::new(FailingRemainderModel {
            failure: Arc::clone(&failure),
        }),
    )
    .unwrap();
    resources_mut(&mut engine).default_input_style = beankey_converter::InputStyle::Direct;
    let request = |request_id, payload| envelope(request_id, "commit-remainder-failure", payload);
    let state = |response: protocol::Envelope| reply(response).expect("unexpected response");
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            ..Default::default()
        }),
    ));
    state(engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "はし".into(),
            ..Default::default()
        }),
    )));
    let selecting = state(engine.handle(request(
        3,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Right as i32,
            shift: true,
            ..Default::default()
        }),
    )));
    let remainder = selecting
        .candidates
        .first()
        .expect("segment selection exposes candidates")
        .text
        .clone();

    // The segment selection committed; the remainder cannot be converted.
    failure.store(true, std::sync::atomic::Ordering::SeqCst);
    let committed = state(engine.handle(request(
        4,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Right as i32,
            ..Default::default()
        }),
    )));

    assert_eq!(committed.commit, remainder);
    assert!(committed.preedit.is_empty());
    assert!(committed.reset);
    let session = &engine.sessions["commit-remainder-failure"];
    assert!(session.conversion.composing().is_empty());
    assert_eq!(session.input_mode.kind(), ModeKind::None);
    assert!(session.display_candidates.is_empty());
}

#[test]
fn distinguishes_read_only_learning_management_from_candidate_forgetting() {
    let dictionary = dictionary_root();
    let state = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(dictionary).unwrap();
    resources_mut(&mut engine)
        .load_learning(
            state.path(),
            &LearningConfig {
                mode: LearningModeConfig::OnlyOutput,
                ..Default::default()
            },
        )
        .unwrap();

    let response = engine.handle(envelope(
        1,
        "read-only-learning",
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));
    let Ok(response) = reply(response) else {
        panic!("session start did not return state");
    };
    assert!(response.learning_available);
    assert!(!response.learning_writable);
}

#[test]
fn uses_the_configured_keyboard_language_for_unspecified_sessions() {
    let dictionary = dictionary_root();
    let mut engine = Engine::open(dictionary).unwrap();
    let resources = resources_mut(&mut engine);
    resources.set_foreign_completion_provider(Arc::new(GreekCompleter));
    resources
        .apply_conversion_options(&ConversionConfig {
            input_style: InputStyleConfig::Direct,
            keyboard_language: KeyboardLanguageConfig::Greek,
            foreign_prediction: PredictionConfig::Automatic,
            // Expose the candidate list rather than the hidden live-conversion window.
            live_conversion: false,
            ..Default::default()
        })
        .unwrap();
    let request = |request_id, payload| envelope(request_id, "greek", payload);
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));

    let response = engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "καλ".into(),
            ..Default::default()
        }),
    ));
    let Ok(state) = reply(response) else {
        panic!("conversion did not return state");
    };

    assert!(
        state
            .candidates
            .iter()
            .any(|candidate| candidate.text == "καλά"),
        "{state:?}"
    );
}

#[test]
fn splits_fcitx_surrounding_text_around_the_selection() {
    let context = surrounding_context(Some(&protocol::SurroundingText {
        available: true,
        text: "甲😀選択乙".into(),
        cursor: 4,
        anchor: 2,
    }))
    .unwrap();

    assert_eq!(context.left.as_deref(), Some("甲😀"));
    assert_eq!(context.right.as_deref(), Some("乙"));
}

#[test]
fn limits_dynamic_context_to_thirty_trimmed_characters_on_the_current_line() {
    let left = format!("ignored line\n   {}", "あ".repeat(35));
    let text = format!("{left}選択{}   \nignored", "い".repeat(35));
    let left_count = left.chars().count();
    let context = surrounding_context(Some(&protocol::SurroundingText {
        available: true,
        text,
        cursor: (left_count + 2) as u32,
        anchor: left_count as u32,
    }))
    .unwrap();

    assert_eq!(
        context.left.as_deref(),
        Some("ああああああああああああああああああああああああああああああ")
    );
    assert_eq!(
        context.right.as_deref(),
        Some("いいいいいいいいいいいいいいいいいいいいいいいいいいいいいい")
    );
}

#[test]
fn rejects_out_of_range_surrounding_text_positions() {
    let error = surrounding_context(Some(&protocol::SurroundingText {
        available: true,
        text: "甲😀".into(),
        cursor: 3,
        anchor: 2,
    }))
    .unwrap_err();

    assert!(error.contains("exceed 2 characters"));
}

#[test]
fn applies_dynamic_context_without_replacing_zenz_conditions() {
    let version = ZenzVersionConfig::V3(ZenzV3Config {
        profile: Some("profile".into()),
        left_context: Some("stale left".into()),
        right_context: Some("stale right".into()),
        ..Default::default()
    });
    let updated = version_with_context(
        &version,
        &SurroundingContext {
            left: Some("left".into()),
            right: Some("right".into()),
        },
    );

    assert_eq!(
        updated,
        ZenzVersionConfig::V3(ZenzV3Config {
            profile: Some("profile".into()),
            left_context: Some("left".into()),
            right_context: Some("right".into()),
            ..Default::default()
        })
    );
}

#[test]
fn applies_static_zenz_configuration() {
    let dictionary = dictionary_root();
    let mut engine = Engine::open(dictionary).unwrap();
    resources_mut(&mut engine).apply_zenz_options(&crate::ZenzConfig {
        inference_limit: 7,
        rich_candidates: true,
        predictive_input: true,
        profile: Some("profile".into()),
        topic: Some("topic".into()),
        style: Some("style".into()),
        preference: Some("preference".into()),
        enable_alignment_separator: true,
        personalization: None,
    });

    let resources = resources_mut(&mut engine);
    assert_eq!(resources.zenz_inference_limit, 7);
    assert!(resources.zenz_rich_candidates);
    assert!(resources.zenz_predictive_input);
    assert_eq!(
        resources.zenz_version,
        ZenzVersionConfig::V3(ZenzV3Config {
            profile: Some("profile".into()),
            topic: Some("topic".into()),
            style: Some("style".into()),
            preference: Some("preference".into()),
            enable_alignment_separator: true,
            ..Default::default()
        })
    );
}

#[test]
fn loads_fixed_format_personalization_models() {
    let dictionary = dictionary_root();
    let ngram = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../converter/tests/data/ngram");
    let mut engine = Engine::open(dictionary).unwrap();
    let config = crate::ZenzConfig {
        personalization: Some(crate::PersonalizationConfig {
            base_ngram: ngram.join("lm"),
            personal_ngram: ngram.join("personal"),
            alpha: 0.5,
        }),
        ..Default::default()
    };

    resources_mut(&mut engine)
        .load_zenz_personalization(&config)
        .unwrap();

    assert!(resources_mut(&mut engine).zenz_personalization.is_some());
}

#[test]
fn exposes_lm_typo_candidates_through_the_daemon_state() {
    let dictionary = dictionary_root();
    let ngram = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../converter/tests/data/ngram");
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../converter/assets/tokenizer");
    let models = tempfile::TempDir::new().unwrap();
    install_lm_typo_models(models.path(), &ngram);
    let mut engine = Engine::open(dictionary).unwrap();
    resources_mut(&mut engine)
        .load_lm_typo(
            &crate::LmTypoCorrectionConfig {
                enabled: true,
                max_steps: Some(0),
                ..Default::default()
            },
            &assets,
            models.path(),
        )
        .unwrap();
    let request = |request_id, payload| envelope(request_id, "typo", payload);
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));
    engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "kana".into(),
            ..Default::default()
        }),
    ));

    let correction = reply(engine.handle(request(
        3,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    )))
    .expect("LM typo correction must return a state");
    assert_eq!(
        correction.candidate_window,
        protocol::CandidateWindow::TypoCorrection as i32
    );
    assert_eq!(
        correction.input_state,
        protocol::InputState::TypoCorrection as i32
    );
    assert_eq!(correction.selected_candidate, 0);
    assert_eq!(correction.preedit, "かな");
    assert!(!correction.candidates.is_empty());
    for (index, candidate) in correction.candidates.iter().enumerate() {
        assert_eq!(candidate.index as usize, index);
        assert!(!candidate.is_regular);
        assert!(!candidate.text.is_empty());
    }
    assert_eq!(correction.candidates[0].annotation, "kana");
    let expected_commit = correction.candidates[0].text.clone();

    let invalid = reply(engine.handle(request(
        4,
        Payload::SelectCandidate(protocol::SelectCandidate {
            index: correction.candidates.len() as u32,
        }),
    )))
    .expect_err("an out-of-range correction must be rejected");
    assert_eq!(invalid.code, Code::InvalidPayload as i32);
    // A validation failure must not discard the modal typo list.
    let preserved = reply(engine.handle(request(
        5,
        Payload::SelectCandidate(protocol::SelectCandidate { index: 0 }),
    )))
    .expect("an out-of-range index must preserve the typo list");
    assert_eq!(preserved.commit, expected_commit);
    assert!(preserved.reset);

    engine.handle(request(
        6,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "kana".into(),
            ..Default::default()
        }),
    ));
    reply(engine.handle(request(
        7,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    )))
    .expect("LM typo correction must return a state");
    let selected = reply(engine.handle(request(
        8,
        Payload::SelectCandidate(protocol::SelectCandidate { index: 0 }),
    )))
    .expect("selecting a correction must return state");
    assert_eq!(selected.commit, expected_commit);
    assert!(selected.consumed);
    assert!(selected.reset);
    assert!(selected.preedit.is_empty());
}

fn typo_candidate(index: usize) -> beankey_converter::LmTypoCandidate {
    beankey_converter::LmTypoCandidate {
        corrected_input: format!("reading-{index}"),
        converted_text: format!("correction-{index}"),
        score: 0.0,
        lm_score: 0.0,
        channel_cost: 0.0,
        prominence: 0.0,
    }
}

#[test]
fn typo_mode_navigates_clamps_and_falls_back_to_normal_input() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    let request = |request_id, payload| envelope(request_id, "typo-navigation", payload);
    let key = |action: protocol::UserAction, shift: bool| {
        Payload::KeyEvent(protocol::KeyEvent {
            action: action as i32,
            shift,
            ..Default::default()
        })
    };
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));
    let composing = reply(engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "kana".into(),
            ..Default::default()
        }),
    )))
    .expect("input must compose");
    assert_eq!(
        composing.input_state,
        protocol::InputState::Composing as i32
    );

    let enter_typo_mode = |engine: &mut Engine| {
        engine
            .sessions
            .get_mut("typo-navigation")
            .unwrap()
            .begin_typo_correction(vec![
                typo_candidate(0),
                typo_candidate(1),
                typo_candidate(2),
            ]);
        make_state(
            &engine.sessions["typo-navigation"],
            &engine.resources,
            true,
            String::new(),
            false,
        )
    };
    let mut request_id = 2;
    let initial = enter_typo_mode(&mut engine);
    assert_eq!(
        initial.candidate_window,
        protocol::CandidateWindow::TypoCorrection as i32
    );
    assert_eq!(initial.selected_candidate, 0);
    assert_eq!(initial.candidates.len(), 3);

    request_id += 1;
    let down = reply(engine.handle(request(request_id, key(protocol::UserAction::Down, false))))
        .expect("Down must move forward");
    assert_eq!(down.selected_candidate, 1);
    request_id += 1;
    let space = reply(engine.handle(request(request_id, key(protocol::UserAction::Space, false))))
        .expect("Space must move forward");
    assert_eq!(space.selected_candidate, 2);
    request_id += 1;
    let clamped_down =
        reply(engine.handle(request(request_id, key(protocol::UserAction::Down, false))))
            .expect("Down must clamp at the end");
    assert_eq!(clamped_down.selected_candidate, 2);
    request_id += 1;
    let shift_space =
        reply(engine.handle(request(request_id, key(protocol::UserAction::Space, true))))
            .expect("Shift+Space must move backward");
    assert_eq!(shift_space.selected_candidate, 1);
    request_id += 1;
    let up = reply(engine.handle(request(request_id, key(protocol::UserAction::Up, false))))
        .expect("Up must move backward");
    assert_eq!(up.selected_candidate, 0);
    request_id += 1;
    let clamped_up =
        reply(engine.handle(request(request_id, key(protocol::UserAction::Up, false))))
            .expect("Up must clamp at zero");
    assert_eq!(clamped_up.selected_candidate, 0);

    request_id += 1;
    let escaped = reply(engine.handle(request(
        request_id,
        key(protocol::UserAction::Escape, false),
    )))
    .expect("Escape must return to the normal presentation");
    assert_eq!(escaped.input_state, protocol::InputState::Composing as i32);
    assert_eq!(escaped.preedit, "かな");
    assert_ne!(
        escaped.candidate_window,
        protocol::CandidateWindow::TypoCorrection as i32
    );

    let _ = enter_typo_mode(&mut engine);
    request_id += 1;
    let typed = reply(engine.handle(request(
        request_id,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "a".into(),
            ..Default::default()
        }),
    )))
    .expect("ordinary input must leave typo mode and apply once");
    assert_eq!(typed.preedit, "かなあ");
    assert_eq!(typed.input_state, protocol::InputState::Composing as i32);

    let _ = enter_typo_mode(&mut engine);
    request_id += 1;
    let digit = reply(engine.handle(request(
        request_id,
        Payload::SelectCandidate(protocol::SelectCandidate { index: 2 }),
    )))
    .expect("digit selection must commit the correction");
    assert_eq!(digit.commit, "correction-2");
    assert!(digit.consumed && digit.reset);

    request_id += 1;
    reply(engine.handle(request(
        request_id,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "kana".into(),
            ..Default::default()
        }),
    )))
    .expect("input must compose again");
    let _ = enter_typo_mode(&mut engine);
    request_id += 1;
    let entered =
        reply(engine.handle(request(request_id, key(protocol::UserAction::Enter, false))))
            .expect("Enter must commit the highlighted correction");
    assert_eq!(entered.commit, "correction-0");
}

#[test]
fn empty_typo_list_keeps_the_normal_state() {
    let mut engine = Engine::open_with_zenz_model(
        dictionary_root(),
        Box::new(TypoFailureModel {
            failure: Arc::new(std::sync::atomic::AtomicU8::new(1)),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }),
    )
    .unwrap();
    let resources = resources_mut(&mut engine);
    resources.default_input_style = beankey_converter::InputStyle::Direct;
    resources.lm_typo_enabled = true;
    resources.lm_typo_ngram = as_typo_model(resources.zenz_model.clone());
    resources.lm_typo_config.beam_size = 2;
    resources.lm_typo_config.top_k = 2;
    resources.lm_typo_config.max_steps = Some(8);
    let request = |request_id, payload| envelope(request_id, "empty-typo", payload);
    engine.handle(request(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));
    reply(engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "かな".into(),
            ..Default::default()
        }),
    )))
    .expect("input must compose");
    let state = reply(engine.handle(request(
        3,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    )))
    .expect("an empty correction list is not an error");
    assert_eq!(state.input_state, protocol::InputState::Composing as i32);
    assert_ne!(
        state.candidate_window,
        protocol::CandidateWindow::TypoCorrection as i32
    );
    assert_eq!(state.preedit, "かな");
    assert_eq!(
        engine.sessions["empty-typo"].input_mode.kind(),
        ModeKind::Composing
    );
    assert!(engine.sessions["empty-typo"].typo_overlay.is_none());
}

#[test]
fn rejects_new_sessions_beyond_the_per_connection_limit() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    let start = |session_id: &str, request_id: u64| {
        envelope(
            request_id,
            session_id,
            Payload::StartSession(protocol::StartSession::default()),
        )
    };

    for index in 0..MAX_SESSIONS_PER_CONNECTION {
        let response = engine.handle(start(&format!("session-{index}"), 1));
        assert!(
            reply(response).is_ok(),
            "session {index} was rejected below the limit"
        );
    }
    let rejected = reply(engine.handle(start("one-too-many", 1)))
        .expect_err("a new session above the limit must be an invalid payload");
    assert_eq!(rejected.code, Code::InvalidPayload as i32);
    assert!(rejected.message.contains("session limit"));
    let restarted = engine.handle(start("session-0", 2));
    assert!(
        reply(restarted).is_ok(),
        "restarting an existing session must not count against the limit"
    );
}

#[test]
fn sequential_session_lifecycles_reclaim_the_per_connection_limit() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    for index in 0..(MAX_SESSIONS_PER_CONNECTION + 6) {
        let session_id = format!("sequential-{index}");
        let started = reply(engine.handle(envelope(
            1,
            &session_id,
            Payload::StartSession(protocol::StartSession::default()),
        )));
        assert!(started.is_ok(), "sequential session {index} was rejected");
        let ended = reply(engine.handle(envelope(
            2,
            &session_id,
            Payload::EndSession(protocol::EndSession::default()),
        )));
        assert!(ended.is_ok(), "sequential session {index} could not end");
    }
    assert!(engine.sessions.is_empty());
}

#[test]
fn rejects_requests_for_an_ended_session_id() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    let request = |request_id, payload| envelope(request_id, "ended-session", payload);
    assert!(
        reply(engine.handle(request(
            1,
            Payload::StartSession(protocol::StartSession::default()),
        )))
        .is_ok()
    );
    assert!(
        reply(engine.handle(request(
            2,
            Payload::EndSession(protocol::EndSession::default()),
        )))
        .is_ok()
    );

    let error = reply(engine.handle(request(
        3,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "a".into(),
            ..Default::default()
        }),
    )))
    .expect_err("an ended session must no longer accept requests");
    assert_eq!(error.code, Code::UnknownSession as i32);
}

#[test]
fn end_session_commits_the_highlighted_selection_from_typo_mode() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    let request = |request_id, payload| envelope(request_id, "typo-end", payload);
    assert!(
        reply(engine.handle(request(
            1,
            Payload::StartSession(protocol::StartSession::default()),
        )))
        .is_ok()
    );
    assert!(
        reply(engine.handle(request(
            2,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: "shikai".into(),
                ..Default::default()
            }),
        )))
        .is_ok()
    );
    // Down leaves Composing and enters Selecting even with live conversion off.
    assert!(
        reply(engine.handle(request(
            3,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Down as i32,
                ..Default::default()
            }),
        )))
        .is_ok()
    );

    let session = engine.sessions.get_mut("typo-end").unwrap();
    assert_eq!(session.input_mode.kind(), ModeKind::Selecting);
    let mut candidate = session.display_candidates[0].candidate.clone();
    candidate.text = "司会".into();
    session.display_candidates = vec![DisplayCandidate {
        candidate,
        remainder: "です".into(),
        annotation: String::new(),
    }];
    session.set_selected_candidate(0);
    session.begin_typo_correction(vec![typo_candidate(0)]);
    assert_eq!(session.mode(), ModeKind::Selecting);
    assert!(session.typo_overlay.is_some());

    let state = reply(engine.handle(request(
        4,
        Payload::EndSession(protocol::EndSession {
            commit_composition: true,
        }),
    )))
    .expect("EndSession must commit the displayed preedit");
    assert_eq!(state.commit, "司会です");
    assert!(state.consumed);
    assert!(state.reset);
    assert!(!engine.sessions.contains_key("typo-end"));
}

#[test]
fn end_session_preserves_the_commit_when_the_learning_flush_fails() {
    let learning_directory = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(dictionary_root()).unwrap();
    resources_mut(&mut engine)
        .load_learning(learning_directory.path(), &LearningConfig::default())
        .unwrap();
    let request = |request_id, payload| envelope(request_id, "learning-flush", payload);
    assert!(
        reply(engine.handle(request(
            1,
            Payload::StartSession(protocol::StartSession::default()),
        )))
        .is_ok()
    );
    let converted = reply(engine.handle(request(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "shikai".into(),
            ..Default::default()
        }),
    )))
    .expect("input must convert");
    let index = converted
        .candidates
        .iter()
        .find(|candidate| candidate.text == "司会")
        .expect("the fixed dictionary must offer 司会")
        .index;
    assert!(
        reply(engine.handle(request(
            3,
            Payload::SelectCandidate(protocol::SelectCandidate { index }),
        )))
        .is_ok()
    );
    let composed = reply(engine.handle(request(
        4,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "ねこ".into(),
            ..Default::default()
        }),
    )))
    .expect("input must compose");
    assert_eq!(composed.preedit, "ねこ");

    // Removing the learning directory makes the deferred flush fail while the
    // session still holds the committed text.
    std::fs::remove_dir_all(learning_directory.path()).unwrap();
    let state = reply(engine.handle(request(
        5,
        Payload::EndSession(protocol::EndSession {
            commit_composition: true,
        }),
    )))
    .expect("the committed text must survive a failed learning flush");
    assert_eq!(state.commit, "ねこ");
    assert!(state.consumed);
    assert!(!engine.sessions.contains_key("learning-flush"));
}

#[test]
fn every_commit_path_stages_learning_for_the_presented_candidate() {
    #[derive(Clone, Copy, Debug)]
    enum CommitPath {
        ImplicitInput,
        DigitZero,
        CommitComposition,
        EndSession,
    }

    for path in [
        CommitPath::ImplicitInput,
        CommitPath::DigitZero,
        CommitPath::CommitComposition,
        CommitPath::EndSession,
    ] {
        let state = tempfile::tempdir().unwrap();
        let mut engine = Engine::open_with_learning(dictionary_root(), state.path()).unwrap();
        resources_mut(&mut engine).default_input_style = beankey_converter::InputStyle::Direct;
        let mut request_id = 0;
        let mut send = |engine: &mut Engine, payload| {
            request_id += 1;
            reply(engine.handle(envelope(request_id, "learning-commit-path", payload)))
                .expect("unexpected response")
        };
        send(
            &mut engine,
            Payload::StartSession(protocol::StartSession::default()),
        );
        send(
            &mut engine,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: "しかい".into(),
                ..Default::default()
            }),
        );
        // Space previews the first candidate without live conversion.
        send(
            &mut engine,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Space as i32,
                ..Default::default()
            }),
        );
        let committed = match path {
            CommitPath::ImplicitInput => send(
                &mut engine,
                Payload::KeyEvent(protocol::KeyEvent {
                    action: protocol::UserAction::Input as i32,
                    input: "a".into(),
                    ..Default::default()
                }),
            ),
            CommitPath::DigitZero => {
                send(
                    &mut engine,
                    Payload::KeyEvent(protocol::KeyEvent {
                        action: protocol::UserAction::Space as i32,
                        ..Default::default()
                    }),
                );
                send(
                    &mut engine,
                    Payload::KeyEvent(protocol::KeyEvent {
                        action: protocol::UserAction::Input as i32,
                        input: "0".into(),
                        ..Default::default()
                    }),
                )
            }
            CommitPath::CommitComposition => send(
                &mut engine,
                Payload::CommitComposition(protocol::CommitComposition {}),
            ),
            CommitPath::EndSession => send(
                &mut engine,
                Payload::EndSession(protocol::EndSession {
                    commit_composition: true,
                }),
            ),
        };
        assert!(
            !committed.commit.is_empty(),
            "the commit path must produce the presented text: {path:?}"
        );
        if matches!(path, CommitPath::EndSession) {
            assert!(
                state.path().join("memory.louds").exists(),
                "EndSession must flush the selection staged by its commit"
            );
        } else {
            assert!(
                engine.commit_learning().unwrap(),
                "the commit path must stage a learning record"
            );
        }
    }
}

#[test]
fn typo_overlay_keeps_the_underlying_selection_presentation() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    resources_mut(&mut engine).default_input_style = beankey_converter::InputStyle::Direct;
    let mut request_id = 0;
    let mut send = |engine: &mut Engine, payload| {
        request_id += 1;
        reply(engine.handle(envelope(request_id, "typo-overlay", payload)))
            .expect("unexpected response")
    };
    send(
        &mut engine,
        Payload::StartSession(protocol::StartSession::default()),
    );
    for input in ["しかい", "", ""] {
        send(
            &mut engine,
            Payload::KeyEvent(protocol::KeyEvent {
                action: if input.is_empty() {
                    protocol::UserAction::Space as i32
                } else {
                    protocol::UserAction::Input as i32
                },
                input: input.into(),
                ..Default::default()
            }),
        );
    }
    let selecting = send(
        &mut engine,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Space as i32,
            ..Default::default()
        }),
    );
    assert_eq!(
        selecting.input_state,
        protocol::InputState::Selecting as i32
    );
    assert!(!selecting.preedit.is_empty());

    let session = engine.sessions.get_mut("typo-overlay").unwrap();
    session.begin_typo_correction(vec![typo_candidate(0)]);
    // Navigation is handled while the overlay is active and must still present
    // the selected row of the underlying Selecting mode.
    let overlay = send(
        &mut engine,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Down as i32,
            ..Default::default()
        }),
    );
    assert_eq!(
        overlay.input_state,
        protocol::InputState::TypoCorrection as i32
    );
    assert_eq!(overlay.preedit, selecting.preedit);

    let escaped = send(
        &mut engine,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Escape as i32,
            ..Default::default()
        }),
    );
    assert_eq!(escaped.input_state, protocol::InputState::Selecting as i32);
    assert_eq!(escaped.preedit, selecting.preedit);
    assert_eq!(escaped.selected_candidate, selecting.selected_candidate);
    let session = &engine.sessions["typo-overlay"];
    assert_eq!(session.mode(), ModeKind::Selecting);
    assert!(session.typo_overlay.is_none());
}

#[test]
fn validation_errors_keep_the_editing_session() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    resources_mut(&mut engine).default_input_style = beankey_converter::InputStyle::Direct;
    let mut request_id = 0;
    let mut send = |engine: &mut Engine, payload| {
        request_id += 1;
        reply(engine.handle(envelope(request_id, "validation", payload)))
    };
    let _ = send(
        &mut engine,
        Payload::StartSession(protocol::StartSession::default()),
    );
    let composing = send(
        &mut engine,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "かな".into(),
            ..Default::default()
        }),
    )
    .expect("input must compose");

    // LM typo correction is disabled by default: the request is invalid, but
    // the composition itself is untouched.
    let disabled = send(
        &mut engine,
        Payload::RequestTypoCorrections(protocol::RequestTypoCorrections {}),
    )
    .expect_err("disabled typo correction must be rejected");
    assert_eq!(disabled.code, Code::InvalidPayload as i32);
    assert_eq!(engine.sessions["validation"].mode(), ModeKind::Composing);
    assert_eq!(
        engine.sessions["validation"]
            .conversion
            .composing()
            .surface(),
        "かな"
    );

    // Out-of-range candidate operations are validation failures too.
    let out_of_range = engine.sessions["validation"].display_candidates.len() as u32;
    for payload in [
        Payload::SelectCandidate(protocol::SelectCandidate {
            index: out_of_range,
        }),
        Payload::ForgetCandidate(protocol::ForgetCandidate {
            index: out_of_range,
        }),
    ] {
        let invalid = send(&mut engine, payload).expect_err("out-of-range index must fail");
        assert_eq!(invalid.code, Code::InvalidPayload as i32);
        assert_eq!(engine.sessions["validation"].mode(), ModeKind::Composing);
    }

    let continued = send(
        &mut engine,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "あ".into(),
            ..Default::default()
        }),
    )
    .expect("the composition must continue after validation errors");
    assert_eq!(continued.preedit, format!("{}あ", composing.preedit));
}

#[test]
fn selecting_mode_without_candidates_reports_no_selection() {
    let mut engine = Engine::open(dictionary_root()).unwrap();
    reply(engine.handle(envelope(
        1,
        "empty-selecting",
        Payload::StartSession(protocol::StartSession::default()),
    )))
    .expect("session start");
    let session = engine.sessions.get_mut("empty-selecting").unwrap();
    session.input_mode = InputMode::Selecting(Default::default());
    session.display_candidates.clear();
    let state = make_state(session, &engine.resources, true, String::new(), false);
    assert_eq!(state.selected_candidate, -1);
    assert!(state.candidates.is_empty());

    // Navigation over an empty list must not panic or invent a selection.
    let down = reply(engine.handle(envelope(
        2,
        "empty-selecting",
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Down as i32,
            ..Default::default()
        }),
    )))
    .expect("Down must tolerate an empty candidate list");
    assert_eq!(down.selected_candidate, -1);
    assert!(down.candidates.is_empty());
}
