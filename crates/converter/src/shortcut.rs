use crate::dictionary::{DictionaryEntry, DictionaryMetadata};

/// Part-of-speech ID used by the desktop dictionaries for proper nouns and
/// dynamic date shortcuts.
pub const DESKTOP_PROPER_NOUN_ID: u16 = 1288;
/// Meaning ID shared by the desktop proper-noun and general-purpose entries.
pub const DESKTOP_GENERAL_MEANING_ID: u16 = 501;
/// Base score of a user dictionary entry supplied by the desktop integration.
pub const DESKTOP_USER_DICTIONARY_VALUE: f32 = -5.0;

/// Builds a user dictionary entry with the desktop part-of-speech IDs and
/// score, marking it as a user dictionary entry so Zenzai can personalize on it.
pub fn user_dictionary_entry(word: impl Into<String>, ruby: impl Into<String>) -> DictionaryEntry {
    DictionaryEntry {
        word: word.into(),
        ruby: ruby.into(),
        left_id: DESKTOP_PROPER_NOUN_ID,
        right_id: DESKTOP_PROPER_NOUN_ID,
        meaning_id: DESKTOP_GENERAL_MEANING_ID,
        base_value: DESKTOP_USER_DICTIONARY_VALUE,
        adjustment: 0.0,
        metadata: DictionaryMetadata::USER_DICTIONARY,
    }
}

/// Built-in product names the desktop integration always makes available.
pub fn default_user_dictionary() -> Vec<DictionaryEntry> {
    [("azooKey", "アズーキー"), ("beanKey", "ビーンキー")]
        .into_iter()
        .map(|(word, ruby)| user_dictionary_entry(word, ruby))
        .collect()
}

/// Dynamic date and time shortcuts offered by the desktop integration.
pub fn dynamic_shortcuts() -> Vec<DictionaryEntry> {
    const DATE_FORMATS: [(&str, f32, &str); 7] = [
        ("M/d", -18.0, "western"),
        ("yyyy/MM/dd", -18.1, "western"),
        ("yyyy-MM-dd", -18.2, "western"),
        ("M月d日（E）", -18.3, "western"),
        ("yyyy年M月d日", -18.4, "western"),
        ("Gyyyy年M月d日", -18.5, "japanese"),
        ("E曜日", -18.6, "western"),
    ];
    const RELATIVE_DATES: [(&str, i64, i64); 5] = [
        ("オトトイ", -2, 86_400),
        ("キノウ", -1, 86_400),
        ("キョウ", 0, 1),
        ("アシタ", 1, 86_400),
        ("アサッテ", 2, 86_400),
    ];

    let mut shortcuts = Vec::with_capacity(41);
    for (format, value, calendar) in DATE_FORMATS {
        shortcuts.extend(RELATIVE_DATES.map(|(ruby, delta, delta_unit)| {
            date_shortcut(format, calendar, ruby, delta, delta_unit, value)
        }));
    }
    shortcuts.extend([
        date_shortcut("MM月", "western", "コンゲツ", 0, 1, -18.0),
        date_shortcut("yyyy年", "western", "コトシ", 0, 1, -18.0),
        date_shortcut("Gyyyy年", "japanese", "コトシ", 0, 1, -18.1),
        date_shortcut("HH:mm", "western", "イマ", 0, 1, -18.0),
        date_shortcut("HH時mm分", "western", "イマ", 0, 1, -18.1),
        date_shortcut("aK時mm分", "western", "イマ", 0, 1, -18.2),
    ]);
    shortcuts
}

fn date_shortcut(
    format: &str,
    calendar: &str,
    ruby: &str,
    delta: i64,
    delta_unit: i64,
    value: f32,
) -> DictionaryEntry {
    DictionaryEntry {
        word: format!(
            r#"<date format="{format}" type="{calendar}" language="ja_JP" delta="{delta}" deltaunit="{delta_unit}">"#
        ),
        ruby: ruby.to_owned(),
        left_id: DESKTOP_PROPER_NOUN_ID,
        right_id: DESKTOP_PROPER_NOUN_ID,
        meaning_id: DESKTOP_GENERAL_MEANING_ID,
        base_value: value,
        adjustment: 0.0,
        metadata: DictionaryMetadata::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_shortcuts_expand_through_the_template_syntax() {
        let shortcuts = dynamic_shortcuts();
        assert_eq!(shortcuts.len(), 41);

        let today = shortcuts
            .iter()
            .find(|entry| {
                entry.ruby == "キョウ" && entry.word.starts_with("<date format=\"yyyy年M月d日\"")
            })
            .expect("today shortcut must exist");
        assert!(today.word.contains(r#"type="western""#));
        assert!(today.word.contains(r#"delta="0""#));
        assert!(today.word.contains(r#"deltaunit="1""#));
        assert_ne!(crate::expand_templates(&today.word), today.word);
    }

    #[test]
    fn user_dictionary_entries_use_the_desktop_score_and_metadata() {
        let entry = user_dictionary_entry("beanKey", "ビーンキー");
        assert_eq!(entry.left_id, DESKTOP_PROPER_NOUN_ID);
        assert_eq!(entry.right_id, DESKTOP_PROPER_NOUN_ID);
        assert_eq!(entry.meaning_id, DESKTOP_GENERAL_MEANING_ID);
        assert_eq!(entry.base_value, DESKTOP_USER_DICTIONARY_VALUE);
        assert!(entry.metadata.contains(DictionaryMetadata::USER_DICTIONARY));

        let defaults = default_user_dictionary();
        assert_eq!(defaults.len(), 2);
        assert!(
            defaults
                .iter()
                .all(|entry| entry.metadata.contains(DictionaryMetadata::USER_DICTIONARY))
        );
    }
}
