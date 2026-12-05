use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use beankey_converter::{
    ComposingText, InputStyle, InputTableRegistry, LmTypoConfig, ZenzTokenizer,
    experimental_typo_correction,
};
use beankey_daemon::protocol::envelope::Body;
use beankey_daemon::protocol::request::Payload;
use beankey_daemon::protocol::response::Payload as ResponsePayload;
use beankey_daemon::{
    Engine, LlamaModel, PROTOCOL_VERSION, protocol, read_envelope, write_envelope,
};
use beankey_llama::LlamaContext;
use tempfile::TempDir;

fn dictionary_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../converter/assets/dictionary/azookeyKanaKanji/Dictionary")
}

fn envelope(request_id: u64, payload: Payload) -> protocol::Envelope {
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id,
        session_id: "fixed-model".into(),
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
        other => panic!("daemon returned a non-response body: {other:?}"),
    }
}

const MODELS_SETUP_HINT: &str = "run `beankey setup` to download the models";

fn home_directory() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .expect("HOME must be set to resolve the default beanKey model path")
}

fn models_directory() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home_directory().join("Library/Application Support/beanKey/models")
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_directory().join(".local/share"))
            .join("beankey/models")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        panic!(
            "the default beanKey model path is only defined on macOS and Linux; set BEANKEY_TEST_MODEL and BEANKEY_TEST_INPUT_NGRAM"
        )
    }
}

fn fixed_model_path() -> PathBuf {
    let path = std::env::var_os("BEANKEY_TEST_MODEL").map_or_else(
        || models_directory().join("zenzai/model.gguf"),
        PathBuf::from,
    );
    assert!(
        path.is_file(),
        "{} does not exist; {MODELS_SETUP_HINT}",
        path.display()
    );
    path
}

fn fixed_input_ngram_directory() -> PathBuf {
    let path = std::env::var_os("BEANKEY_TEST_INPUT_NGRAM")
        .map_or_else(|| models_directory().join("lm-typo"), PathBuf::from);
    assert!(
        path.is_dir(),
        "{} does not exist; {MODELS_SETUP_HINT}",
        path.display()
    );
    path
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn converts_with_the_fixed_zenz_model_and_bundled_llama() {
    let mut engine = fixed_model_engine();
    start_input_session(&mut engine);

    let first = engine.handle(envelope(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            shift: false,
            input: "は".into(),
            surrounding_text: None,
            logical_text: String::new(),
            option: false,
        }),
    ));
    let Ok(first) = reply(first) else {
        panic!("fixed-model conversion returned a protocol error");
    };
    assert_eq!(first.preedit, "は");

    let converted = engine.handle(envelope(
        3,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            shift: false,
            input: "し".into(),
            surrounding_text: None,
            logical_text: String::new(),
            option: false,
        }),
    ));

    let Ok(state) = reply(converted) else {
        panic!("fixed-model conversion returned a protocol error");
    };
    assert_eq!(state.preedit, "はし");
    assert_eq!(
        state
            .candidates
            .first()
            .map(|candidate| candidate.text.as_str()),
        Some("はし")
    );
    assert!(
        state
            .candidates
            .iter()
            .any(|candidate| candidate.text == "箸")
    );
    assert!(
        state
            .candidates
            .iter()
            .any(|candidate| candidate.text == "箸")
            && state
                .candidates
                .iter()
                .all(|candidate| candidate.is_regular)
    );
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn fixed_model_capacity_falls_back_without_losing_input_and_recovers() {
    use beankey_converter::ZenzLanguageModel;

    let mut model = LlamaModel::load(fixed_model_path()).unwrap();
    let text = "ゐ".repeat(beankey_llama::CONTEXT_TOKEN_LIMIT + 1);
    assert!(model.tokenize(&text, false).unwrap().len() > beankey_llama::CONTEXT_TOKEN_LIMIT);
    let mut engine = Engine::open_with_zenz_model(dictionary_root(), Box::new(model)).unwrap();
    start_input_session(&mut engine);
    let state = engine.handle(envelope(
        2,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: text.clone(),
            ..Default::default()
        }),
    ));
    let Ok(state) = reply(state) else {
        panic!("context capacity must fall back instead of resetting the composition");
    };
    assert_eq!(state.preedit, text);
    assert!(!state.candidates.is_empty());
    assert!(
        state
            .candidates
            .iter()
            .all(|candidate| candidate.annotation != "Zenzai")
    );
    let committed = engine.handle(envelope(
        3,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Enter as i32,
            ..Default::default()
        }),
    ));
    let Ok(committed) = reply(committed) else {
        panic!("dictionary fallback must remain committable");
    };
    assert_eq!(committed.commit, text);
    assert!(committed.preedit.is_empty());
    let resumed = engine.handle(envelope(
        4,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: "はし".into(),
            surrounding_text: Some(protocol::SurroundingText {
                available: true,
                ..Default::default()
            }),
            ..Default::default()
        }),
    ));
    let Ok(resumed) = reply(resumed) else {
        panic!("a shorter request must resume normal inference");
    };
    assert_eq!(resumed.preedit, "はし");
    assert!(
        resumed
            .candidates
            .iter()
            .any(|candidate| candidate.annotation == "Zenzai")
    );
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn fixed_llama_tokenizer_matches_the_upstream_tokenizer_asset() {
    let model_path = fixed_model_path();
    let tokenizer_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../converter/assets/tokenizer/tokenizer.json");
    let context = LlamaContext::load(model_path).unwrap();
    let tokenizer = ZenzTokenizer::open(tokenizer_path).unwrap();

    for input in [
        "\u{ee00}ハシ\u{ee01}箸",
        "\u{ee02}前文脈\u{ee00}カンジ\u{ee01}漢字",
        "ASCII\u{3000}SPACE",
        "御社を第一に志望しています",
    ] {
        assert_eq!(
            context.tokenize(input, false).unwrap(),
            tokenizer.encode(input).unwrap(),
            "token IDs diverged for {input:?}"
        );
    }
}

fn fixed_model_engine() -> Engine {
    Engine::open_with_llama(dictionary_root(), fixed_model_path())
        .expect("the fixed model and bundled llama.cpp must load")
}

fn start_input_session(engine: &mut Engine) {
    engine.handle(envelope(
        1,
        Payload::StartSession(protocol::StartSession {
            surrounding_text: None,
        }),
    ));
}

fn state_response(
    engine: &mut Engine,
    request_id: u64,
    payload: Payload,
) -> protocol::StateResponse {
    reply(engine.handle(envelope(request_id, payload)))
        .expect("fixed-model conversion returned a protocol error")
}

fn input_state(engine: &mut Engine, request_id: u64, text: &str) -> protocol::StateResponse {
    state_response(
        engine,
        request_id,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Input as i32,
            input: text.into(),
            ..Default::default()
        }),
    )
}

/// Ordered, selectable view of the candidates exposed by a state response.
fn visible_candidates(state: &protocol::StateResponse) -> Vec<(String, String, bool, u32)> {
    state
        .candidates
        .iter()
        .map(|candidate| {
            (
                candidate.text.clone(),
                candidate.annotation.clone(),
                candidate.is_regular,
                candidate.index,
            )
        })
        .collect()
}

fn reveal_candidates(engine: &mut Engine, request_id: u64, input: &str) -> protocol::StateResponse {
    input_state(engine, request_id, input);
    // Down requests neural rich candidates through the same public protocol
    // action used by both frontends.
    let state = state_response(
        engine,
        request_id + 1,
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Down as i32,
            ..Default::default()
        }),
    );
    assert_eq!(state.input_state, protocol::InputState::Selecting as i32);
    assert!(!state.candidates.is_empty());
    state
}

fn assert_commit_cycle(
    committed: &protocol::StateResponse,
    composing: &protocol::StateResponse,
    reset: &protocol::StateResponse,
    expected_commit: &str,
) {
    assert_eq!(committed.commit, expected_commit);
    assert!(committed.reset);
    assert!(committed.preedit.is_empty());
    assert!(committed.candidates.is_empty());
    assert!(!composing.preedit.is_empty());
    assert_eq!(
        composing.input_state,
        protocol::InputState::Composing as i32
    );
    assert!(reset.reset);
    assert!(reset.preedit.is_empty());
    assert!(reset.candidates.is_empty());
    assert_eq!(reset.input_state, protocol::InputState::None as i32);
    assert_eq!(
        reset.candidate_window,
        protocol::CandidateWindow::Hidden as i32
    );
}

fn select_candidate_index(state: &protocol::StateResponse, candidate: &str) -> u32 {
    state
        .candidates
        .iter()
        .find(|visible| visible.text == candidate)
        .unwrap_or_else(|| panic!("missing full candidate {candidate:?}"))
        .index
}

/// Selects one candidate, starts the next composition, and resets the session.
fn commit_and_reset(
    engine: &mut Engine,
    request_id: u64,
    input: &str,
    index: u32,
) -> (
    protocol::StateResponse,
    protocol::StateResponse,
    protocol::StateResponse,
) {
    let committed = state_response(
        engine,
        request_id,
        Payload::SelectCandidate(protocol::SelectCandidate { index }),
    );
    let composing = input_state(engine, request_id + 1, input);
    let reset = state_response(
        engine,
        request_id + 2,
        Payload::ResetSession(protocol::ResetSession {}),
    );
    (committed, composing, reset)
}

const HISTORY_INPUTS: [(&str, &str); 3] =
    [("はし", "箸"), ("てすと", "テスト"), ("かんじ", "漢字")];

/// Rich candidates from a fresh engine for every history input.
///
/// Both traversals compare against this single computation instead of loading
/// the model and running the same inference again. Each step still starts from
/// a fresh engine so the baseline stays a pristine, history-free reference.
fn reference_selections() -> &'static [protocol::StateResponse] {
    static SELECTIONS: OnceLock<Vec<protocol::StateResponse>> = OnceLock::new();
    SELECTIONS.get_or_init(|| {
        HISTORY_INPUTS
            .iter()
            .map(|(input, expected_commit)| {
                let mut reference = fixed_model_engine();
                start_input_session(&mut reference);
                let selected = reveal_candidates(&mut reference, 2, input);
                let index = select_candidate_index(&selected, expected_commit);
                let (committed, composing, reset) =
                    commit_and_reset(&mut reference, 4, input, index);
                assert_commit_cycle(&committed, &composing, &reset, expected_commit);
                selected
            })
            .collect()
    })
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn inference_history_preserves_rich_candidates_and_commits() {
    let references = reference_selections();
    let mut reversed = HISTORY_INPUTS;
    reversed.reverse();
    for inputs in [HISTORY_INPUTS, reversed] {
        let mut engine = fixed_model_engine();
        start_input_session(&mut engine);
        for (step, (input, expected_commit)) in inputs.into_iter().enumerate() {
            let request_id = 2 + u64::try_from(step).unwrap() * 5;
            let selected = reveal_candidates(&mut engine, request_id, input);
            let reference_index = HISTORY_INPUTS
                .iter()
                .position(|(candidate, _)| *candidate == input)
                .expect("every history input has a cached reference");
            let reference = &references[reference_index];
            // Scores may drift with KV allocation; the ordered choices and
            // their selection semantics must still match a fresh engine.
            assert_eq!(
                visible_candidates(&selected),
                visible_candidates(reference),
                "candidate history changed {input:?}"
            );
            assert_eq!(selected.preedit, reference.preedit);
            assert_eq!(selected.selected_candidate, reference.selected_candidate);
            assert_eq!(selected.candidate_window, reference.candidate_window);
            let index = select_candidate_index(&selected, expected_commit);
            let (committed, composing, reset) =
                commit_and_reset(&mut engine, request_id + 2, input, index);
            assert_commit_cycle(&committed, &composing, &reset, expected_commit);
        }
    }
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn matches_the_fixed_upstream_full_conversion_regressions() {
    // One engine and one session cover every sentence: each case resets the
    // session instead of loading the model and its dictionary again.
    let mut engine = fixed_model_engine();
    start_input_session(&mut engine);
    let mut request_id = 2;
    for (input, expected) in [
        (
            "はがいたいのでしかいにみてもらった",
            "歯が痛いので歯科医に診てもらった",
        ),
        (
            "おんしゃをだいいちにしぼうしています",
            "御社を第一に志望しています",
        ),
        (
            "ふくをきて、きをきって、うみにきた",
            "服を着て、木を切って、海に来た",
        ),
        (
            "このぶんしょうはかんじへんかんがせいかくということでわだいのにほんごにゅうりょくしすてむをつかってうちこんでいます",
            "この文章は漢字変換が正確ということで話題の日本語入力システムを使って打ち込んでいます",
        ),
    ] {
        let state = input_state(&mut engine, request_id, input);
        assert_eq!(
            state
                .candidates
                .first()
                .map(|candidate| candidate.text.as_str()),
            Some(expected),
            "fixed upstream top candidate diverged for {input}"
        );
        let reset = state_response(
            &mut engine,
            request_id + 1,
            Payload::ResetSession(protocol::ResetSession {}),
        );
        assert!(reset.reset);
        assert!(reset.preedit.is_empty());
        assert!(reset.candidates.is_empty());
        request_id += 2;
    }
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn matches_the_pending_roman_upstream_regression() {
    let mut engine = fixed_model_engine();
    start_input_session(&mut engine);
    let mut final_state = None;
    for (index, character) in "mizuwonomunda".chars().enumerate() {
        final_state = Some(input_state(
            &mut engine,
            u64::try_from(index).unwrap() + 2,
            &character.to_string(),
        ));
    }
    let state = final_state.unwrap();
    assert_eq!(state.preedit, "みずをのむんだ");
    assert_eq!(
        state
            .candidates
            .first()
            .map(|candidate| candidate.text.as_str()),
        Some("水を飲むんだ")
    );
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn recovers_the_fixed_upstream_roman_typo_regression() {
    let tables = InputTableRegistry::new();
    let mut composing = ComposingText::new();
    composing.insert_str("ojsyougozainasu", InputStyle::RomanToKana, &tables);
    let mut model = LlamaModel::load(fixed_model_path()).unwrap();
    let candidates = experimental_typo_correction(
        &mut model,
        "やあ、",
        &composing,
        &InputStyle::RomanToKana,
        &tables,
        &LmTypoConfig {
            beam_size: 10,
            top_k: 100,
            n_best: 20,
            ..LmTypoConfig::default()
        },
    )
    .unwrap();

    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.corrected_input == "ohayougozaimasu"),
        "expected upstream correction, got {:?}",
        candidates
            .iter()
            .map(|candidate| &candidate.corrected_input)
            .collect::<Vec<_>>()
    );
}

#[test]
#[ignore = "requires models from `beankey setup`"]
fn runs_the_server_executable_with_the_fixed_assets() {
    let package = TempDir::new().unwrap();
    let root = package.path().join("relocated 日本語");
    let executable = root.join("bin/beankey-daemon");
    let models = package.path().join("models");
    if let Some(source) = std::env::var_os("BEANKEY_TEST_PACKAGE") {
        assert!(
            Command::new("cp")
                .arg("-R")
                .arg(source)
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
    } else {
        let dictionaries =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../converter/assets/dictionary");
        let assets = root.join("share/beankey");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(&assets).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_beankey-daemon"), &executable).unwrap();
        for (name, path) in [
            ("dictionary", dictionary_root()),
            (
                "tokenizer.json",
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../converter/assets/tokenizer/tokenizer.json"),
            ),
            (
                "emoji-dictionary.txt",
                dictionaries.join("azookeyEmoji/EmojiDictionary/emoji_all_E17.0.txt"),
            ),
            ("hunspell-english", dictionaries.join("hunspellEnglish")),
            ("hunspell-greek", dictionaries.join("hunspellGreek")),
        ] {
            std::os::unix::fs::symlink(path, assets.join(name)).unwrap();
        }
    }
    install_test_models(&models);
    let runtime = TempDir::new().unwrap();
    let config_path = runtime.path().join("config.toml");
    fs::write(
        &config_path,
        r#"
[conversion]
input_style = "roman_to_kana"
n_best = 10
japanese_prediction = "automatic"
foreign_prediction = "automatic"
full_width_roman = false
half_width_kana = false
typography = false
typo_correction = "automatic"
live_conversion = false
custom_input_tables = {}

[zenz]
inference_limit = 10
rich_candidates = false
predictive_input = false
enable_alignment_separator = false

[lm_typo]
enabled = true
substitution_cost = 2.0
deletion_cost = 3.0
transposition_cost = 2.0

[inference]
context_size = 512
batch_size = 512
micro_batch_size = 64
flash_attention = true
"#,
    )
    .unwrap();
    let learning_directory = runtime.path().join("state/beankey/learning");
    let mut daemon = Command::new(&executable)
        .arg("--config")
        .arg(&config_path)
        .arg("--runtime-root")
        .arg(runtime.path())
        .arg("--learning-directory")
        .arg(&learning_directory)
        .arg("--models-directory")
        .arg(&models)
        .spawn()
        .unwrap();
    let daemon = ChildGuard(&mut daemon);
    let socket = runtime.path().join("beankey/daemon.sock");
    // Metal initialization took 24 seconds on a cold macOS CI runner.
    let mut stream = connect_before(daemon.0, &socket, Duration::from_secs(60));
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    // Match the native clients' request timeout and one-character key events.
    let mut request_id = 0;
    let mut exchange = |session_id: &str, payload| {
        let response = exchange_payload(&mut stream, &mut request_id, session_id, payload);
        match response {
            ResponsePayload::StateResponse(state) => state,
            other => panic!("server returned {other:?}"),
        }
    };
    // The configured input style is Roman-to-kana, so the session exercises
    // the same one-character events the native clients send for Japanese.
    exchange(
        "backspace-typo",
        Payload::StartSession(protocol::StartSession {
            surrounding_text: Some(protocol::SurroundingText {
                available: true,
                text: "やあ、".into(),
                cursor: 3,
                anchor: 3,
            }),
        }),
    );
    // Keep the upstream typo and context, but replay actual typing rather than
    // inserting the whole composition in one request.
    let tables = InputTableRegistry::new();
    let mut raw = ComposingText::new();
    for character in "ojsyougozainasu".chars() {
        raw.insert_str(&character.to_string(), InputStyle::RomanToKana, &tables);
        let typed = exchange(
            "backspace-typo",
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: character.to_string(),
                ..Default::default()
            }),
        );
        assert!(typed.consumed && typed.commit.is_empty());
        assert_eq!(typed.preedit, raw.surface());
    }
    let before_backspace = Instant::now();
    let deleted = exchange(
        "backspace-typo",
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Backspace as i32,
            ..Default::default()
        }),
    );
    let elapsed = before_backspace.elapsed();
    eprintln!(
        "fixed-model automatic Backspace: {elapsed:?}, prediction={:?}",
        deleted.prediction
    );
    assert!(elapsed < Duration::from_secs(5));
    raw.delete_backward(1, &tables);
    assert_eq!(deleted.preedit, raw.surface());
    assert!(deleted.consumed && deleted.commit.is_empty());
    let prediction = deleted
        .prediction
        .expect("fixed model must offer its first converted correction");
    let expected = "おはようございます".to_owned();
    assert!(!prediction.display_text.is_empty());
    let accepted = exchange(
        "backspace-typo",
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Tab as i32,
            ..Default::default()
        }),
    );
    assert!(accepted.consumed && accepted.commit.is_empty());
    assert_eq!(accepted.preedit, expected);
    let committed = exchange(
        "backspace-typo",
        Payload::KeyEvent(protocol::KeyEvent {
            action: protocol::UserAction::Enter as i32,
            ..Default::default()
        }),
    );
    assert_eq!(committed.commit, accepted.preedit);
    assert!(committed.preedit.is_empty() && committed.prediction.is_none());
    for (key, expected) in [("k", "k"), ("a", "か"), ("n", "かn"), ("a", "かな")] {
        let resumed = exchange(
            "backspace-typo",
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: key.into(),
                ..Default::default()
            }),
        );
        assert!(resumed.consumed && resumed.commit.is_empty());
        assert_eq!(resumed.preedit, expected);
    }
    exercise_manual_ngram_correction(&mut stream, &mut request_id);
    drop(stream);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = daemon.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= deadline {
            panic!("daemon did not exit after its last client disconnected");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Mirrors the fixed layout that `beankey setup` installs under the models directory.
fn install_test_models(directory: &Path) {
    let zenzai = directory.join("zenzai");
    fs::create_dir_all(&zenzai).unwrap();
    std::os::unix::fs::symlink(fixed_model_path(), zenzai.join("model.gguf")).unwrap();
    let lm_typo = directory.join("lm-typo");
    fs::create_dir_all(&lm_typo).unwrap();
    let source = fixed_input_ngram_directory();
    for name in [
        "lm_c_abc.marisa",
        "lm_c_bc.marisa",
        "lm_r_xbx.marisa",
        "lm_u_abx.marisa",
        "lm_u_xbc.marisa",
    ] {
        std::os::unix::fs::symlink(source.join(name), lm_typo.join(name)).unwrap();
    }
}

fn exchange_payload(
    stream: &mut UnixStream,
    request_id: &mut u64,
    session_id: &str,
    payload: Payload,
) -> ResponsePayload {
    *request_id += 1;
    let mut request = envelope(*request_id, payload);
    request.session_id = session_id.into();
    write_envelope(stream, &request).unwrap();
    let response = read_envelope(stream).unwrap();
    assert_eq!(response.request_id, *request_id);
    assert_eq!(response.session_id, session_id);
    match response.body {
        Some(Body::Response(response)) => response
            .payload
            .expect("server response must have a payload"),
        other => panic!("server returned a non-response body: {other:?}"),
    }
}

fn exercise_manual_ngram_correction(stream: &mut UnixStream, request_id: &mut u64) {
    let mut exchange = |payload| exchange_payload(stream, request_id, "manual-typo", payload);
    exchange(Payload::StartSession(protocol::StartSession {
        surrounding_text: Some(protocol::SurroundingText {
            available: true,
            text: "やあ、".into(),
            cursor: 3,
            anchor: 3,
        }),
    }));
    let tables = InputTableRegistry::new();
    for select in [false, true] {
        let mut raw = ComposingText::new();
        for character in "ojsyougozainasu".chars() {
            let text = character.to_string();
            raw.insert_str(&text, InputStyle::RomanToKana, &tables);
            let typed = exchange(Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: text,
                ..Default::default()
            }));
            assert!(matches!(typed, ResponsePayload::StateResponse(state)
                if state.consumed && state.commit.is_empty() && state.preedit == raw.surface()));
        }
        let correction = match exchange(Payload::RequestTypoCorrections(
            protocol::RequestTypoCorrections {},
        )) {
            ResponsePayload::StateResponse(state) => state,
            other => panic!("expected manual corrections, got {other:?}"),
        };
        assert_eq!(
            correction.candidate_window,
            protocol::CandidateWindow::TypoCorrection as i32
        );
        assert_eq!(
            correction.input_state,
            protocol::InputState::TypoCorrection as i32
        );
        assert!(!correction.candidates.is_empty() && correction.candidates.len() <= 3);
        let first = &correction.candidates[0];
        let mut corrected = ComposingText::new();
        corrected.insert_str(&first.annotation, InputStyle::RomanToKana, &tables);
        assert_eq!(corrected.surface(), "おはようございます");
        assert!(!first.text.is_empty());
        assert!(!first.is_regular);
        let expected = first.text.clone();
        let payload = if select {
            Payload::SelectCandidate(protocol::SelectCandidate { index: 0 })
        } else {
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Enter as i32,
                ..Default::default()
            })
        };
        let committed = exchange(payload);
        assert!(matches!(committed, ResponsePayload::StateResponse(state)
            if state.consumed && state.commit == expected && state.preedit.is_empty() && state.reset));
        assert!(
            matches!(
                exchange(Payload::SelectCandidate(protocol::SelectCandidate {
                    index: 0
                })),
                ResponsePayload::ProtocolError(_)
            ),
            "committing must invalidate correction candidates"
        );
    }
}

struct ChildGuard<'a>(&'a mut Child);

impl Drop for ChildGuard<'_> {
    fn drop(&mut self) {
        // kill can fail if the child already exited. Always wait to reap it,
        // including while unwinding a failed assertion in the parent test.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn connect_before(daemon: &mut Child, path: &Path, timeout: Duration) -> UnixStream {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            panic!("daemon exited before accepting connections: {status}");
        }
        match UnixStream::connect(path) {
            Ok(stream) => return stream,
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("could not connect to daemon: {error}"),
        }
    }
}

#[test]
fn reaps_child_when_startup_times_out() {
    let runtime = TempDir::new().unwrap();
    let mut child = Command::new("sleep").arg("60").spawn().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let child = ChildGuard(&mut child);
        connect_before(
            child.0,
            &runtime.path().join("missing.sock"),
            Duration::ZERO,
        );
    }));
    let reaped = child.try_wait().unwrap().is_some();
    // Also clean up when this regression test fails.
    if !reaped {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(result.is_err());
    assert!(reaped, "a failed startup left its child running");
}

#[test]
#[should_panic(expected = "daemon exited before accepting connections")]
fn reports_daemon_exit_during_startup() {
    let runtime = TempDir::new().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_beankey-daemon"))
        .arg("--invalid-option")
        .spawn()
        .unwrap();
    let child = ChildGuard(&mut child);
    connect_before(
        child.0,
        &runtime.path().join("missing.sock"),
        Duration::from_secs(1),
    );
}
