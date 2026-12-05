use std::fs;
use std::path::PathBuf;

use beankey_converter::{DictionaryError, DictionaryStore, parse_connection_cost_line};
use tempfile::TempDir;

fn dictionary_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/dictionary/azookeyKanaKanji/Dictionary")
}

#[test]
fn searches_fixed_entries_and_costs_through_the_store() {
    let store = DictionaryStore::open(dictionary_root()).unwrap();

    let entries = store.exact_match("シカイ").unwrap();
    assert!(entries.iter().any(|entry| entry.word == "司会"));
    assert!(entries.iter().any(|entry| entry.word == "視界"));
    assert!(entries.iter().all(|entry| entry.ruby == "シカイ"));

    let prefixes = store.matches_from_start("シカイシャ", 20).unwrap();
    assert!(prefixes.iter().any(|item| item.surface_end == 4));
    assert!(prefixes.iter().any(|item| item.surface_end > 4));

    assert!((store.connection_cost(1285, 0).unwrap() - -18.43).abs() < 0.0001);
    assert!((store.connection_cost(1318, 10).unwrap() - -7.3947).abs() < 0.0001);
    assert_eq!(store.meaning_cost(500, 20), Some(0.0));
}

#[test]
fn cached_connection_rows_preserve_every_cost_and_missing_cost_defaults() {
    let root = dictionary_root();
    let store = DictionaryStore::open(&root).unwrap();
    for former in [0, 1285, 1318] {
        let binary = fs::read(root.join(format!("cb/{former}.binary"))).unwrap();
        let expected = parse_connection_cost_line(&binary).unwrap();
        for _ in 0..2 {
            for (latter, value) in expected.iter().enumerate() {
                assert_eq!(
                    store.connection_cost(former, latter).unwrap().to_bits(),
                    value.to_bits(),
                    "former={former}, latter={latter}",
                );
            }
            for latter in [expected.len(), usize::MAX] {
                assert_eq!(store.connection_cost(former, latter).unwrap(), -25.0);
            }
        }
    }
    for _ in 0..2 {
        assert_eq!(store.connection_cost(usize::MAX, 0).unwrap(), -25.0);
    }
}

#[test]
fn connection_row_load_errors_are_not_cached_as_missing_costs() {
    let root = dictionary_root();
    let temporary = TempDir::new().unwrap();
    fs::create_dir(temporary.path().join("louds")).unwrap();
    fs::create_dir(temporary.path().join("cb")).unwrap();
    for name in ["louds/charID.chid", "mm.binary"] {
        fs::copy(root.join(name), temporary.path().join(name)).unwrap();
    }
    let path = temporary.path().join("cb/1285.binary");
    fs::create_dir(&path).unwrap();
    let store = DictionaryStore::open(temporary.path()).unwrap();
    assert!(matches!(
        store.connection_cost(1285, 0),
        Err(DictionaryError::Io { .. })
    ));
    fs::remove_dir(&path).unwrap();
    fs::write(&path, [0]).unwrap();
    assert!(matches!(
        store.connection_cost(1285, 0),
        Err(DictionaryError::Binary(_))
    ));
    fs::copy(root.join("cb/1285.binary"), &path).unwrap();
    assert_eq!(store.connection_cost(1285, 0).unwrap(), -18.43);
}
