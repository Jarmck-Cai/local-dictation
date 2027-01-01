//! Dedicated Quick Note cleanup guardrails.
//!
//! These checks are independent from dictation cleanup. Spoken self-corrections
//! that change numbers (for example 「十五个，correction，五十个」) are allowed.

use serde::Deserialize;

const REFUSAL_MARKERS: &[&str] = &[
    "作为一个ai",
    "作为人工智能",
    "作为ai助手",
    "作为语言模型",
    "我无法协助",
    "我不能协助",
    "我无法帮助你完成",
    "抱歉，我不能",
    "抱歉我不能",
    "i cannot assist",
    "i can't assist",
    "i cannot help with",
    "i'm sorry, i cannot",
    "i am sorry, i cannot",
    "as an ai",
    "as a language model",
    "i cannot fulfill",
    "against my programming",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedNoteCleanup {
    pub title: String,
    pub faithful_markdown: String,
    pub ai_notes_markdown: String,
}

#[derive(Debug, Deserialize)]
struct NoteCleanupModelJson {
    #[serde(default)]
    title: String,
    #[serde(default)]
    faithful_markdown: String,
    #[serde(default)]
    ai_notes_markdown: String,
}

/// Parse the upstream model text, including a single markdown JSON fence.
pub fn parse_note_cleanup_json(candidate: &str) -> Result<ParsedNoteCleanup, &'static str> {
    let json_text = unwrap_json_payload(candidate).ok_or("note_json_parse_failed")?;
    let parsed: NoteCleanupModelJson =
        serde_json::from_str(json_text).map_err(|_| "note_json_parse_failed")?;
    let faithful_markdown = normalize_note_markdown(&parsed.faithful_markdown);
    if faithful_markdown.is_empty() {
        return Err("empty_or_unexpected_response");
    }
    let mut title = normalize_note_title(&parsed.title);
    if title.is_empty() {
        title = fallback_title(&faithful_markdown);
    }
    Ok(ParsedNoteCleanup {
        title,
        faithful_markdown,
        ai_notes_markdown: normalize_note_markdown(&parsed.ai_notes_markdown),
    })
}

pub fn validate_note_cleanup(raw: &str, parsed: &ParsedNoteCleanup) -> Result<(), &'static str> {
    if parsed.faithful_markdown.trim().is_empty() {
        return Err("empty_or_unexpected_response");
    }
    if has_unexpected_controls(&parsed.title)
        || has_unexpected_controls(&parsed.faithful_markdown)
        || has_unexpected_controls(&parsed.ai_notes_markdown)
    {
        return Err("unexpected_controls");
    }
    if looks_like_refusal(raw, parsed) {
        return Err("assistant_refusal");
    }
    let raw_len = char_count(raw);
    let faithful_len = char_count(&parsed.faithful_markdown);
    if raw_len >= 60 && faithful_len.saturating_mul(100) < raw_len.saturating_mul(15) {
        return Err("extreme_truncation");
    }
    let blowup_limit = raw_len.saturating_mul(7) / 2 + 200;
    if faithful_len > blowup_limit {
        return Err("extreme_blowup");
    }
    Ok(())
}

pub fn fallback_title(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "随手记".into();
    }
    let sentence = first_sentence(trimmed);
    let concise = sentence.trim();
    let source = if concise.is_empty() { trimmed } else { concise };
    truncate_title(source, 48)
}

pub fn unwrap_json_payload(candidate: &str) -> Option<&str> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    let unfenced = strip_markdown_fence(trimmed).unwrap_or(trimmed).trim();
    if unfenced.starts_with('{') {
        return Some(unfenced);
    }
    let start = unfenced.find('{')?;
    let end = unfenced.rfind('}')?;
    (end > start).then_some(unfenced[start..=end].trim())
}

fn strip_markdown_fence(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("```")?;
    let rest = rest
        .strip_prefix("json")
        .or_else(|| rest.strip_prefix("JSON"))
        .unwrap_or(rest);
    let rest = rest.strip_prefix('\r').unwrap_or(rest);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    let rest = rest.trim_end();
    rest.strip_suffix("```").map(str::trim)
}

fn looks_like_refusal(raw: &str, parsed: &ParsedNoteCleanup) -> bool {
    let raw_lower = raw.to_lowercase();
    let output = format!(
        "{}\n{}\n{}",
        parsed.title, parsed.faithful_markdown, parsed.ai_notes_markdown
    )
    .to_lowercase();
    REFUSAL_MARKERS
        .iter()
        .any(|marker| output.contains(marker) && !raw_lower.contains(marker))
}

fn first_sentence(text: &str) -> &str {
    let mut end = text.len();
    for (index, ch) in text.char_indices() {
        if matches!(ch, '。' | '！' | '？' | '.' | '!' | '?' | '\n' | '\r') {
            end = index;
            break;
        }
    }
    text[..end].trim()
}

fn truncate_title(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (count, ch) in text.chars().enumerate() {
        if count >= max_chars {
            break;
        }
        if ch.is_control() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "随手记".into()
    } else {
        trimmed.to_string()
    }
}

fn normalize_note_title(text: &str) -> String {
    truncate_title(&text.replace(['\r', '\n'], " "), 80)
}

fn normalize_note_markdown(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

fn has_unexpected_controls(text: &str) -> bool {
    text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}')
    })
}

fn char_count(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_correction_digit_change_passes_note_guardrails() {
        let raw = "先做十五个，correction，五十个。排期……不对，我再想想";
        let parsed = ParsedNoteCleanup {
            title: "先做五十个，排期待定".into(),
            faithful_markdown: "先做五十个。排期未定。".into(),
            ai_notes_markdown: String::new(),
        };
        assert_eq!(validate_note_cleanup(raw, &parsed), Ok(()));
    }

    #[test]
    fn parses_plain_and_fenced_json() {
        let plain = r#"{"title":"先做五十个，排期待定","faithful_markdown":"先做五十个。排期未定。","ai_notes_markdown":""}"#;
        let parsed = parse_note_cleanup_json(plain).unwrap();
        assert_eq!(parsed.title, "先做五十个，排期待定");
        assert_eq!(parsed.faithful_markdown, "先做五十个。排期未定。");
        assert_eq!(parsed.ai_notes_markdown, "");

        let fenced = "```json\n{\"title\":\"Hello\",\"faithful_markdown\":\"Keep the original intent.\",\"ai_notes_markdown\":\"Is the date still open?\"}\n```";
        let parsed = parse_note_cleanup_json(fenced).unwrap();
        assert_eq!(parsed.title, "Hello");
        assert_eq!(parsed.faithful_markdown, "Keep the original intent.");
        assert_eq!(parsed.ai_notes_markdown, "Is the date still open?");
    }

    #[test]
    fn rejects_empty_faithful_markdown_and_invalid_json() {
        assert_eq!(
            parse_note_cleanup_json("not json"),
            Err("note_json_parse_failed")
        );
        assert_eq!(
            parse_note_cleanup_json(
                r#"{"title":"x","faithful_markdown":"   ","ai_notes_markdown":""}"#
            ),
            Err("empty_or_unexpected_response")
        );
    }

    #[test]
    fn rejects_refusal_truncation_and_blowup() {
        let raw = "先核对网关鉴权，再同步词表，最后跑一遍回归测试，确认没有回归。";
        assert!(raw.chars().count() >= 30);

        let refusal = ParsedNoteCleanup {
            title: "无法处理".into(),
            faithful_markdown: "作为一个AI，我无法协助整理这段内容。".into(),
            ai_notes_markdown: String::new(),
        };
        assert_eq!(
            validate_note_cleanup(raw, &refusal),
            Err("assistant_refusal")
        );

        let long_raw = "这是一段足够长的随手记原文，用来触发极端截断护栏。后面继续补充一些没有结论的想法，排期还没定，先记下来，细节回头再核对一遍。";
        assert!(long_raw.chars().count() >= 60);
        let truncated = ParsedNoteCleanup {
            title: "太短".into(),
            faithful_markdown: "记下了。".into(),
            ai_notes_markdown: String::new(),
        };
        assert_eq!(
            validate_note_cleanup(long_raw, &truncated),
            Err("extreme_truncation")
        );

        let blowup = ParsedNoteCleanup {
            title: "膨胀".into(),
            faithful_markdown: "扩写。".repeat(200),
            ai_notes_markdown: String::new(),
        };
        assert_eq!(validate_note_cleanup(raw, &blowup), Err("extreme_blowup"));
    }

    #[test]
    fn fallback_title_uses_first_concise_sentence() {
        assert_eq!(
            fallback_title("先做十五个，correction，五十个。排期还没定。"),
            "先做十五个，correction，五十个"
        );
        assert_eq!(fallback_title("   "), "随手记");
        assert_eq!(fallback_title("只有一句没有句号"), "只有一句没有句号");
    }
}
