use std::path::PathBuf;

use beankey_converter::{
    Candidate, ComposingCount, ConversionSession, DictionaryStore, InputStyle, InputTableId,
    InputTableRegistry, NormalConverter, TextTransform,
};

fn dictionary_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/dictionary/azookeyKanaKanji/Dictionary")
}

#[test]
fn transforms_composition_for_the_desktop_function_keys() {
    let tables = InputTableRegistry::new();
    let mut session = ConversionSession::new();
    session.insert_str("gattu", InputStyle::RomanToKana, &tables);

    assert_eq!(session.transformed_text(TextTransform::Hiragana), "がっつ");
    assert_eq!(session.transformed_text(TextTransform::Katakana), "ガッツ");
    assert_eq!(
        session.transformed_text(TextTransform::HalfWidthKatakana),
        "ｶﾞｯﾂ"
    );
    assert_eq!(
        session.transformed_text(TextTransform::FullWidthRoman),
        "ｇａｔｔｕ"
    );
    assert_eq!(
        session.transformed_text(TextTransform::HalfWidthRoman),
        "gattu"
    );
}

#[test]
fn resolves_pending_roman_input_at_the_desktop_conversion_boundary() {
    let tables = InputTableRegistry::new();
    let mut session = ConversionSession::new();
    session.insert_str("kan", InputStyle::RomanToKana, &tables);
    assert_eq!(session.composing().surface(), "かn");

    session.insert_composition_separator(InputStyle::RomanToKana, &tables);
    assert_eq!(session.composing().surface(), "かん");
    let input_count = session.composing().input().len();

    session.insert_composition_separator(InputStyle::RomanToKana, &tables);
    assert_eq!(session.composing().surface(), "かん");
    assert_eq!(session.composing().input().len(), input_count);
}

#[test]
fn remaining_text_matches_prefix_completion_without_changing_the_session() {
    let dictionary = DictionaryStore::open(dictionary_root()).unwrap();
    let converter = NormalConverter::new(&dictionary);
    let tables = InputTableRegistry::new();
    let mut seed = ConversionSession::new();
    seed.insert_str("あ", InputStyle::Direct, &tables);
    let mut candidate = seed.request_candidates(&converter, &tables, 1).unwrap()[0].clone();
    let grapheme_input = "a\u{301}👨‍👩‍👧‍👦か\u{3099}";

    for style in [
        InputStyle::Direct,
        InputStyle::RomanToKana,
        InputStyle::Mapped(InputTableId::DefaultAzik),
        InputStyle::Mapped(InputTableId::DefaultKanaJis),
        InputStyle::Mapped(InputTableId::DefaultKanaUs),
    ] {
        for input in [
            "",
            "k",
            "kan",
            "kya",
            "gattu",
            "nihongonyuuryoku",
            "かな漢字",
            grapheme_input,
        ] {
            let mut session = ConversionSession::new();
            session.insert_str(input, style.clone(), &tables);
            if style == InputStyle::Direct && input == grapheme_input {
                assert_eq!(session.composing().surface_graphemes().len(), 3);
            }
            for stage in 0..6 {
                match stage {
                    1 => {
                        session.move_cursor(-2);
                    }
                    2 => session.insert_str("きゃ", InputStyle::Direct, &tables),
                    3 => session.delete_backward(1, &tables),
                    4 => {
                        session.with_segment_request(&tables, |segment| {
                            assert_remaining_text(
                                segment,
                                &mut candidate,
                                &tables,
                                &format!("style={style:?}, input={input:?}, stage={stage}"),
                            );
                        });
                    }
                    _ => {}
                }
                assert_remaining_text(
                    &session,
                    &mut candidate,
                    &tables,
                    &format!("style={style:?}, input={input:?}, stage={stage}"),
                );
            }
        }
    }
}

#[test]
fn selects_and_commits_a_candidate_without_leaking_between_sessions() {
    let dictionary = DictionaryStore::open(dictionary_root()).unwrap();
    let converter = NormalConverter::new(&dictionary);
    let tables = InputTableRegistry::new();
    let mut first = ConversionSession::new();
    let mut second = ConversionSession::new();
    first.insert_str("shikai", InputStyle::RomanToKana, &tables);
    second.insert_str("かな", InputStyle::Direct, &tables);

    let candidates = first.request_candidates(&converter, &tables, 10).unwrap();
    let index = candidates
        .iter()
        .position(|candidate| candidate.text == "司会")
        .unwrap();
    let committed = first.select_candidate(index, &tables).unwrap();

    assert_eq!(committed, "司会");
    assert!(first.composing().is_empty());
    assert_eq!(second.composing().surface(), "かな");
    assert!(second.candidates().is_empty());
}

#[test]
fn partially_commits_the_first_clause_and_converts_the_remainder() {
    let dictionary = DictionaryStore::open(dictionary_root()).unwrap();
    let converter = NormalConverter::new(&dictionary);
    let tables = InputTableRegistry::new();
    let mut session = ConversionSession::new();
    session.insert_str("わがはいはねこ", InputStyle::Direct, &tables);

    let candidates = session.request_candidates(&converter, &tables, 10).unwrap();
    let index = candidates
        .iter()
        .position(|candidate| candidate.text == "吾輩は")
        .unwrap();
    assert_eq!(session.select_candidate(index, &tables).unwrap(), "吾輩は");
    assert_eq!(session.composing().surface(), "ねこ");

    let remaining = session.request_candidates(&converter, &tables, 10).unwrap();
    assert!(remaining.iter().any(|candidate| candidate.text == "猫"));
}

fn assert_remaining_text(
    session: &ConversionSession,
    candidate: &mut Candidate,
    tables: &InputTableRegistry,
    label: &str,
) {
    let original = session.composing().clone();
    let surface_len = original.surface_graphemes().len();
    let counts = (0..=surface_len + 1)
        .map(ComposingCount::Surface)
        .chain([ComposingCount::Surface(usize::MAX)])
        .chain((0..=original.input().len()).map(ComposingCount::Input))
        .chain([
            ComposingCount::Composite(
                Box::new(ComposingCount::Surface(1)),
                Box::new(ComposingCount::Surface(1)),
            ),
            ComposingCount::Composite(
                Box::new(ComposingCount::Input(1)),
                Box::new(ComposingCount::Surface(1)),
            ),
            ComposingCount::Composite(
                Box::new(ComposingCount::Surface(1)),
                Box::new(ComposingCount::Input(1)),
            ),
        ]);
    for count in counts {
        candidate.composing_count = count.clone();
        let mut completed = original.clone();
        completed.complete_prefix(count, tables);
        assert_eq!(
            session.remaining_after_candidate(candidate, tables),
            completed.surface(),
            "{label}, count={:?}",
            candidate.composing_count,
        );
        assert_eq!(session.composing(), &original);
    }
}
