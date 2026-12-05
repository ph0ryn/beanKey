//! Model-installation behavior that must work without downloaded models.

use std::fs;
use std::path::{Path, PathBuf};

use beankey_daemon::protocol::envelope::Body;
use beankey_daemon::protocol::request::Payload;
use beankey_daemon::protocol::response::Payload as ResponsePayload;
use beankey_daemon::{DaemonConfig, Engine, EngineOpenError, PROTOCOL_VERSION, protocol};
use tempfile::TempDir;

fn converter_assets() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../converter/assets")
}

/// Builds the fixed asset layout the daemon reads from `share/beankey`.
fn assets_directory() -> (TempDir, PathBuf) {
    let directory = TempDir::new().unwrap();
    let assets = directory.path().to_path_buf();
    let converter_assets = converter_assets();
    for (name, source) in [
        (
            "dictionary",
            converter_assets.join("dictionary/azookeyKanaKanji/Dictionary"),
        ),
        (
            "tokenizer.json",
            converter_assets.join("tokenizer/tokenizer.json"),
        ),
        (
            "emoji-dictionary.txt",
            converter_assets.join("dictionary/azookeyEmoji/EmojiDictionary/emoji_all_E17.0.txt"),
        ),
        (
            "hunspell-english",
            converter_assets.join("dictionary/hunspellEnglish"),
        ),
        (
            "hunspell-greek",
            converter_assets.join("dictionary/hunspellGreek"),
        ),
    ] {
        std::os::unix::fs::symlink(source, assets.join(name)).unwrap();
    }
    (directory, assets)
}

fn envelope(request_id: u64, payload: Payload) -> protocol::Envelope {
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id,
        session_id: "models".into(),
        body: Some(Body::Request(protocol::Request {
            payload: Some(payload),
        })),
    }
}

fn reply(envelope: protocol::Envelope) -> protocol::StateResponse {
    match envelope.body {
        Some(Body::Response(response)) => match response.payload {
            Some(ResponsePayload::StateResponse(state)) => state,
            Some(ResponsePayload::ProtocolError(error)) => {
                panic!("protocol error: {}", error.message)
            }
            None => panic!("response without a payload"),
        },
        other => panic!("daemon returned a non-response body: {other:?}"),
    }
}

fn enabled_lm_typo_config() -> DaemonConfig {
    DaemonConfig::parse("[conversion]\nlive_conversion = false\n[lm_typo]\nenabled = true\n")
        .unwrap()
}

fn open_with_models(
    config: &DaemonConfig,
    assets: &Path,
    learning: &Path,
    models: &Path,
) -> Result<Engine, EngineOpenError> {
    Engine::open_with_config(config, assets, learning, models)
}

#[test]
fn starts_without_downloaded_models_and_converts_kana_kanji() {
    let (_assets_directory, assets) = assets_directory();
    let learning = TempDir::new().unwrap();
    let models_root = TempDir::new().unwrap();
    let missing = models_root.path().join("missing-models");
    let empty = models_root.path().join("empty-models");
    fs::create_dir(&empty).unwrap();
    let config = enabled_lm_typo_config();

    for models in [&missing, &empty] {
        let mut engine = open_with_models(&config, &assets, learning.path(), models)
            .expect("a missing model download must not stop the daemon");
        let start = reply(engine.handle(envelope(
            1,
            Payload::StartSession(protocol::StartSession {
                surrounding_text: None,
            }),
        )));
        assert!(
            !start.lm_typo_available,
            "an uninstalled LM typo model must be reported as unavailable"
        );

        let state = reply(engine.handle(envelope(
            2,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: "はし".into(),
                ..Default::default()
            }),
        )));
        assert_eq!(state.preedit, "はし");
        assert!(
            state
                .candidates
                .iter()
                .any(|candidate| candidate.text == "箸"),
            "dictionary conversion must still produce kana-kanji candidates: {:?}",
            state
                .candidates
                .iter()
                .map(|candidate| &candidate.text)
                .collect::<Vec<_>>()
        );
        let committed = reply(engine.handle(envelope(
            3,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Enter as i32,
                ..Default::default()
            }),
        )));
        assert!(
            !committed.commit.is_empty(),
            "dictionary conversion must produce a committable candidate"
        );
    }
}

#[test]
fn rejects_a_corrupt_zenzai_model_instead_of_falling_back() {
    let (_assets_directory, assets) = assets_directory();
    let learning = TempDir::new().unwrap();
    let models = TempDir::new().unwrap();
    let zenzai = models.path().join("zenzai");
    fs::create_dir(&zenzai).unwrap();
    fs::write(zenzai.join("model.gguf"), b"not a GGUF model").unwrap();

    assert!(matches!(
        open_with_models(
            &DaemonConfig::default(),
            &assets,
            learning.path(),
            models.path()
        ),
        Err(EngineOpenError::Llama(_))
    ));
}

#[test]
fn rejects_partially_installed_lm_typo_models() {
    let (_assets_directory, assets) = assets_directory();
    let learning = TempDir::new().unwrap();
    let models = TempDir::new().unwrap();
    let lm_typo = models.path().join("lm-typo");
    fs::create_dir(&lm_typo).unwrap();
    fs::write(lm_typo.join("lm_c_abc.marisa"), b"partial").unwrap();

    assert!(matches!(
        open_with_models(
            &enabled_lm_typo_config(),
            &assets,
            learning.path(),
            models.path()
        ),
        Err(EngineOpenError::IncompleteLmTypoAssets { .. })
    ));
}

#[test]
fn rejects_corrupt_lm_typo_models_instead_of_disabling_correction() {
    let (_assets_directory, assets) = assets_directory();
    let learning = TempDir::new().unwrap();
    let models = TempDir::new().unwrap();
    let lm_typo = models.path().join("lm-typo");
    fs::create_dir(&lm_typo).unwrap();
    for name in [
        "lm_c_abc.marisa",
        "lm_c_bc.marisa",
        "lm_r_xbx.marisa",
        "lm_u_abx.marisa",
        "lm_u_xbc.marisa",
    ] {
        fs::write(lm_typo.join(name), b"not a marisa trie").unwrap();
    }

    assert!(matches!(
        open_with_models(
            &enabled_lm_typo_config(),
            &assets,
            learning.path(),
            models.path()
        ),
        Err(EngineOpenError::NGram(_))
    ));
}
