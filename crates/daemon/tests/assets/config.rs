use beankey_daemon::{DaemonConfig, DaemonConfigError};

const CONFIG: &str = r#"
[conversion]
[zenz]
[inference]
context_size = 512
batch_size = 512
micro_batch_size = 64
flash_attention = true
"#;

#[test]
fn parses_configuration_without_fixed_asset_paths_or_socket() {
    let config = DaemonConfig::parse(CONFIG).unwrap();
    assert_eq!(config.conversion.n_best, 10);
}

#[test]
fn loads_empty_and_partial_toml_with_defaults() {
    let defaults = DaemonConfig::parse(CONFIG).unwrap();
    for source in [
        "",
        "# All settings are optional.\n",
        "[conversion]\n[learning]\n[zenz]\n[lm_typo]\n[inference]\n",
        "[inference]\nflash_attention = true\n",
    ] {
        assert_eq!(DaemonConfig::parse(source).unwrap(), defaults);
    }
    let file = tempfile::NamedTempFile::new().unwrap();
    assert_eq!(DaemonConfig::load(file.path()).unwrap(), defaults);

    let mut expected = defaults;
    expected.conversion.type_backslash = true;
    expected.zenz.inference_limit = 4;
    assert_eq!(
        DaemonConfig::parse("[conversion]\ntype_backslash = true\n[zenz]\ninference_limit = 4\n")
            .unwrap(),
        expected
    );
}

#[test]
fn partial_toml_still_rejects_invalid_settings() {
    for source in [
        "unexpected = true",
        "[conversion]\nunexpected = true",
        "[conversion]\ntype_backslash = 1",
        "[conversion]\nn_best = 0",
        "[inference]\ncontext_size = 1024",
        "[inference]\nflash_attention = false",
        "[zenz.personalization]\nalpha = 1.0",
        "[lm_typo]\nenabled = true\nbeam_size = 0",
    ] {
        assert!(DaemonConfig::parse(source).is_err(), "accepted: {source}");
    }
}

#[test]
fn typo_correction_uses_the_desktop_ngram_search_defaults() {
    let config = DaemonConfig::parse("").unwrap();
    assert!(!config.lm_typo.enabled);
    assert_eq!(config.lm_typo.beam_size, 16);
    assert_eq!(config.lm_typo.top_k, 32);
    assert_eq!(config.lm_typo.n_best, 3);
}

#[test]
fn typo_correction_does_not_offer_a_zenz_backend() {
    assert!(DaemonConfig::parse("[lm_typo]\nlanguage_model = 'zenz'\n").is_err());
}

#[test]
fn bundled_ngram_correction_does_not_require_user_asset_paths() {
    let config = DaemonConfig::parse("[lm_typo]\nenabled = true\n").unwrap();
    assert!(config.lm_typo.enabled);
    assert!(config.lm_typo.ngram.is_none());
}

#[test]
fn accepts_ngram_correction_without_a_backend_selector() {
    let config = DaemonConfig::parse(
        "[lm_typo]\nenabled = true\n[lm_typo.ngram]\n\
         prefix = '/model/lm_'\ntokenizer = '/model/tokenizer.json'\nn = 5\ndiscount = 0.75\n",
    )
    .unwrap();
    assert!(config.lm_typo.enabled);
    let ngram = config.lm_typo.ngram.unwrap();
    assert_eq!(ngram.n, 5);
    assert_eq!(ngram.discount, 0.75);
    assert!(
        DaemonConfig::parse(
            "[lm_typo]\nenabled = true\n[lm_typo.ngram]\n\
         prefix = '/model/lm_'\nn = 5\ndiscount = 0.75\n"
        )
        .is_err(),
        "an external ngram must declare its tokenizer"
    );
}

#[test]
fn rejects_the_obsolete_llama_backend_directory_setting() {
    let config = format!("llama_backend_directory = \"/obsolete/backend\"\n{CONFIG}");
    let error = DaemonConfig::parse(&config).unwrap_err();
    let DaemonConfigError::Parse(error) = error else {
        panic!("the obsolete setting must be rejected as an unknown field: {error}");
    };

    assert!(
        error
            .to_string()
            .contains("unknown field `llama_backend_directory`"),
        "unexpected config error: {error}"
    );
}

#[test]
fn reports_the_configuration_path_when_reading_fails() {
    let missing = tempfile::tempdir()
        .unwrap()
        .path()
        .join("missing-config.toml");
    match DaemonConfig::load(&missing) {
        Err(DaemonConfigError::Read { path, .. }) => assert_eq!(path, missing),
        other => panic!("unreadable configuration did not name its path: {other:?}"),
    }
}

#[test]
fn requires_a_positive_learning_limit_unless_learning_is_disabled() {
    match DaemonConfig::parse("[learning]\nmax_count = 0\n") {
        Err(DaemonConfigError::InvalidValue { field, reason }) => {
            assert_eq!(field, "learning.max_count");
            assert!(reason.contains("nothing"), "unexpected reason: {reason}");
        }
        other => panic!("zero learning records must be rejected: {other:?}"),
    }
    let disabled = DaemonConfig::parse("[learning]\nmode = \"nothing\"\nmax_count = 0\n").unwrap();
    assert_eq!(disabled.learning.max_count, 0);
}

#[test]
fn bounds_the_conversion_candidate_count() {
    assert!(DaemonConfig::parse("[conversion]\nn_best = 100\n").is_ok());
    assert!(matches!(
        DaemonConfig::parse("[conversion]\nn_best = 101\n"),
        Err(DaemonConfigError::InvalidConversionCandidateCount)
    ));
}

#[test]
fn validates_lm_typo_parameters_even_when_disabled() {
    for (setting, expected_field) in [
        ("beam_size = 0", "lm_typo.beam_size"),
        ("beam_size = 257", "lm_typo.beam_size"),
        ("top_k = 0", "lm_typo.top_k"),
        ("top_k = 257", "lm_typo.top_k"),
        ("n_best = 0", "lm_typo.n_best"),
        ("n_best = 65", "lm_typo.n_best"),
        ("max_steps = 129", "lm_typo.max_steps"),
        ("substitution_cost = -1.0", "lm_typo.substitution_cost"),
        ("deletion_cost = nan", "lm_typo.deletion_cost"),
        ("transposition_cost = inf", "lm_typo.transposition_cost"),
    ] {
        let source = format!("[lm_typo]\n{setting}\n");
        match DaemonConfig::parse(&source) {
            Err(DaemonConfigError::InvalidValue { field, .. }) => {
                assert_eq!(field, expected_field, "unexpected field for {setting}");
            }
            other => panic!("disabled lm_typo accepted an invalid {setting}: {other:?}"),
        }
    }
    assert!(
        DaemonConfig::parse(
            "[lm_typo]\nbeam_size = 256\ntop_k = 256\nn_best = 64\nmax_steps = 128\n"
        )
        .is_ok()
    );
}

#[test]
fn rejects_invalid_ngram_parameters_even_when_disabled() {
    for (n, discount) in [("2", "0.0"), ("5", "0.75"), ("2", "0.999")] {
        let source = format!(
            "[lm_typo.ngram]\nprefix = '/model/lm_'\ntokenizer = '/model/tokenizer.json'\nn = {n}\ndiscount = {discount}\n"
        );
        assert!(
            DaemonConfig::parse(&source).is_ok(),
            "valid ngram parameters were rejected: {source}"
        );
    }
    for (n, discount) in [
        ("1", "0.5"),
        ("5", "1.0"),
        ("5", "-0.1"),
        ("5", "nan"),
        ("5", "inf"),
    ] {
        let source = format!(
            "[lm_typo.ngram]\nprefix = '/model/lm_'\ntokenizer = '/model/tokenizer.json'\nn = {n}\ndiscount = {discount}\n"
        );
        assert!(
            matches!(
                DaemonConfig::parse(&source),
                Err(DaemonConfigError::InvalidValue { .. })
            ),
            "invalid ngram parameters were accepted: {source}"
        );
    }
}
