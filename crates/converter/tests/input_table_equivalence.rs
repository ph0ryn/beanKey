use std::collections::BTreeSet;

use beankey_converter::{InputModifier, InputPiece, InputTable, KeyElement, ValueElement};

fn displayed(piece: &InputPiece) -> Option<&str> {
    match piece {
        InputPiece::Character(value) => Some(value),
        InputPiece::CompositionSeparator => None,
        InputPiece::Key {
            intention, input, ..
        } => Some(intention.as_deref().unwrap_or(input)),
    }
}

// Keep the allocating rule interpreter independent of the optimized matcher.
fn reference_match(
    key: &[KeyElement],
    buffer: &[String],
    added: &InputPiece,
) -> Option<Option<InputPiece>> {
    if key.is_empty() {
        return None;
    }
    let mut wildcard = None;
    for (depth, expected) in key.iter().rev().enumerate() {
        let current = if depth == 0 {
            added.clone()
        } else {
            InputPiece::Character(buffer[buffer.len().checked_sub(depth)?].clone())
        };
        match expected {
            KeyElement::Any => {
                if let Some(previous) = &wildcard {
                    if previous != &current {
                        return None;
                    }
                } else {
                    wildcard = Some(current);
                }
            }
            KeyElement::Piece(expected) => {
                let matches = match (expected, &current) {
                    (InputPiece::Character(value), current) => displayed(current) == Some(value),
                    (InputPiece::CompositionSeparator, InputPiece::CompositionSeparator) => true,
                    (
                        InputPiece::Key {
                            input: expected,
                            modifiers: expected_modifiers,
                            ..
                        },
                        InputPiece::Key { modifiers, .. },
                    ) => displayed(&current) == Some(expected) && modifiers == expected_modifiers,
                    _ => false,
                };
                if !matches {
                    return None;
                }
            }
        }
    }
    Some(wildcard)
}

fn sequences<T: Clone>(alphabet: &[T], maximum: usize) -> Vec<Vec<T>> {
    let mut all = vec![Vec::new()];
    let mut level = vec![Vec::new()];
    for _ in 0..maximum {
        level = level
            .iter()
            .flat_map(|prefix| {
                alphabet.iter().map(move |item| {
                    let mut next = prefix.clone();
                    next.push(item.clone());
                    next
                })
            })
            .collect();
        all.extend(level.clone());
    }
    all
}

#[test]
fn applying_rules_matches_the_reference_interpreter_on_a_finite_domain() {
    let mut pieces = ["", "a", "b", "が", "か\u{3099}"]
        .map(InputPiece::character)
        .to_vec();
    pieces.push(InputPiece::CompositionSeparator);
    for intention in [None, Some("a".into()), Some("b".into())] {
        for modifiers in [BTreeSet::new(), BTreeSet::from([InputModifier::Shift])] {
            pieces.push(InputPiece::Key {
                intention: intention.clone(),
                input: "a".into(),
                modifiers,
            });
        }
    }
    let mut keys: Vec<_> = pieces.iter().cloned().map(KeyElement::Piece).collect();
    keys.push(KeyElement::Any);
    let buffers = sequences(
        &["a".to_owned(), "b".to_owned(), "か\u{3099}".to_owned()],
        3,
    );
    let mut checked = 0;
    for key in sequences(&keys, 3) {
        let table = InputTable::new([(
            key.clone(),
            vec![ValueElement::Character("matched".into()), ValueElement::Any],
        )]);
        for buffer in &buffers {
            for added in &pieces {
                let mut expected = buffer.clone();
                let expected_deleted = if let Some(wildcard) = reference_match(&key, buffer, added)
                {
                    let deleted = key.len() - 1;
                    expected.truncate(expected.len() - deleted);
                    expected.push("matched".into());
                    if let Some(value) = wildcard.as_ref().and_then(displayed) {
                        expected.push(value.to_owned());
                    }
                    deleted
                } else {
                    if let Some(value) = displayed(added) {
                        expected.push(value.to_owned());
                    }
                    0
                };
                let mut actual = buffer.clone();
                let deleted = table.apply(&mut actual, added.clone());
                assert_eq!(
                    (deleted, &actual),
                    (expected_deleted, &expected),
                    "key={key:?}, buffer={buffer:?}, added={added:?}"
                );
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 1_142_400);
}

#[test]
fn repeated_wildcards_keep_piece_identity_instead_of_only_displayed_text() {
    let table = InputTable::new([(
        vec![KeyElement::Any, KeyElement::Any],
        vec![ValueElement::Character("match".into()), ValueElement::Any],
    )]);
    assert_eq!(table.applied("a", InputPiece::character("a")), "matcha");
    assert_eq!(
        table.applied(
            "a",
            InputPiece::Key {
                intention: Some("a".into()),
                input: "different physical key".into(),
                modifiers: BTreeSet::from([InputModifier::Shift]),
            }
        ),
        "aa"
    );
}
