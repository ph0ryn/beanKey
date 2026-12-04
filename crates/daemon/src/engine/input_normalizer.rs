use beankey_converter::to_full_width;

use super::resources::InputBehavior;
use super::session::SurroundingContext;
use crate::config::PunctuationStyleConfig;
use crate::protocol;

pub(super) struct NormalizedText {
    /// Text the key inserts into the composition.
    pub(super) text: String,
    /// Logical key text after daemon-side Japanese symbol normalization.
    pub(super) logical: String,
}

pub(super) fn valid_event_text(event: &protocol::KeyEvent, text: &str) -> bool {
    !text.is_empty()
        && !text.chars().any(char::is_control)
        && !event.input.chars().any(char::is_control)
        && !event.logical_text.chars().any(char::is_control)
}

pub(super) fn option_direct_input_text(
    event: &protocol::KeyEvent,
    type_backslash: bool,
) -> Option<String> {
    let input = if !event.logical_text.is_empty() {
        event.logical_text.as_str()
    } else {
        event.input.as_str()
    };
    if input.is_empty() || input.chars().any(char::is_control) {
        return None;
    }
    let normalized = match input {
        "¥" | "\\" if type_backslash => "\\",
        "¥" | "\\" => "¥",
        _ => input,
    };
    Some(to_full_width(normalized))
}

pub(super) fn normalize_input_event(
    event: &protocol::KeyEvent,
    behavior: InputBehavior,
) -> NormalizedText {
    if protocol::UserAction::try_from(event.action) != Ok(protocol::UserAction::Input) {
        return NormalizedText {
            text: event.input.clone(),
            logical: event.logical_text.clone(),
        };
    }
    let input = event.input.as_str();
    // Option shortcuts use the logical key; ordinary input keeps its generated glyph.
    let logical = if event.option && !event.logical_text.is_empty() {
        event.logical_text.as_str()
    } else {
        input
    };
    let normalized = match logical {
        "¥" | "\\" if event.shift => Some("｜"),
        "¥" | "\\" if behavior.type_backslash != event.option => Some("＼"),
        "¥" | "\\" => Some("￥"),
        "," if !event.shift => Some(behavior.punctuation_style.comma(event.option)),
        "." if !event.shift => Some(behavior.punctuation_style.period(event.option)),
        "/" if event.option && event.shift => Some("…"),
        "/" if event.option => Some("／"),
        "[" if event.option && event.shift => Some("｛"),
        "[" if event.option => Some("［"),
        "]" if event.option && event.shift => Some("｝"),
        "]" if event.option => Some("］"),
        _ => japanese_symbol_intention(input),
    };
    if let Some(normalized) = normalized {
        return NormalizedText {
            text: normalized.to_owned(),
            logical: normalized.to_owned(),
        };
    }
    if event.option && !input.is_empty() && !input.chars().any(char::is_control) {
        return NormalizedText {
            text: input.to_owned(),
            logical: input.to_owned(),
        };
    }
    NormalizedText {
        text: input.to_owned(),
        logical: event.logical_text.clone(),
    }
}

fn japanese_symbol_intention(input: &str) -> Option<&'static str> {
    match input {
        "!" => Some("！"),
        "\"" => Some("”"),
        "#" => Some("＃"),
        "$" => Some("＄"),
        "%" => Some("％"),
        "&" => Some("＆"),
        "'" => Some("’"),
        "(" => Some("（"),
        ")" => Some("）"),
        "=" => Some("＝"),
        "~" => Some("〜"),
        "|" => Some("｜"),
        "`" => Some("｀"),
        "{" => Some("『"),
        "+" => Some("＋"),
        "*" => Some("＊"),
        "}" => Some("』"),
        "<" => Some("＜"),
        ">" => Some("＞"),
        "?" => Some("？"),
        "_" => Some("＿"),
        "-" => Some("ー"),
        "^" => Some("＾"),
        "\\" => Some("＼"),
        "¥" => Some("￥"),
        "@" => Some("＠"),
        "[" => Some("「"),
        ";" => Some("；"),
        ":" => Some("："),
        "]" => Some("」"),
        "," => Some("、"),
        "." => Some("。"),
        "/" => Some("・"),
        _ => None,
    }
}

impl PunctuationStyleConfig {
    fn comma(self, inverted: bool) -> &'static str {
        let comma = if matches!(self, Self::KutenAndComma | Self::PeriodAndComma) {
            "，"
        } else {
            "、"
        };
        if inverted {
            if comma == "，" { "、" } else { "，" }
        } else {
            comma
        }
    }

    fn period(self, inverted: bool) -> &'static str {
        let period = if matches!(self, Self::PeriodAndToten | Self::PeriodAndComma) {
            "．"
        } else {
            "。"
        };
        if inverted {
            if period == "．" { "。" } else { "．" }
        } else {
            period
        }
    }
}

pub(super) fn surrounding_context(
    surrounding: Option<&protocol::SurroundingText>,
) -> Result<SurroundingContext, String> {
    let Some(surrounding) = surrounding.filter(|surrounding| surrounding.available) else {
        return Ok(SurroundingContext::default());
    };
    let character_count = surrounding.text.chars().count();
    let cursor = surrounding.cursor as usize;
    let anchor = surrounding.anchor as usize;
    if cursor > character_count || anchor > character_count {
        return Err(format!(
            "surrounding text cursor {cursor} and anchor {anchor} exceed {character_count} characters"
        ));
    }
    let selection_start = cursor.min(anchor);
    let selection_end = cursor.max(anchor);
    let left: String = surrounding.text.chars().take(selection_start).collect();
    let left_line = left.rsplit('\n').next().unwrap_or("").trim_start();
    let left = left_line
        .chars()
        .rev()
        .take(30)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let right: String = surrounding.text.chars().skip(selection_end).collect();
    let right = right
        .split('\n')
        .next()
        .unwrap_or("")
        .trim_end()
        .chars()
        .take(30)
        .collect();
    Ok(SurroundingContext {
        left: Some(left),
        right: Some(right),
    })
}

pub(super) fn surrounding_with_left_context(
    surrounding: &SurroundingContext,
    left_context: Option<&str>,
) -> SurroundingContext {
    let mut surrounding = surrounding.clone();
    if let Some(left_context) = left_context {
        surrounding.left = Some(left_context.to_owned());
    }
    surrounding
}
