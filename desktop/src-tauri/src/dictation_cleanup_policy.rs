//! Pure text safety policy; kept free of platform and network dependencies.

pub(crate) fn validate_cleanup_text(raw: &str, candidate: &str) -> Result<String, &'static str> {
    let text = unwrap_single_quote_wrapper(raw, candidate.trim());
    if text.is_empty()
        || text.contains("<think>")
        || text.contains("</think>")
        || text.starts_with("```")
        || (text.starts_with(['"', '“']) && !raw.trim_start().starts_with(['"', '“']))
        || (text.starts_with(['{', '[']) && !raw.trim_start().starts_with(['{', '[']))
    {
        return Err("empty_or_unexpected_response");
    }
    if text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
            || matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}')
    }) {
        return Err("unexpected_controls");
    }
    let stripped = strip_repeated_spoken_list_labels(text);
    let text = stripped.as_str();
    if !numbers_preserved_or_valid_spoken_list(raw, text) {
        return Err("digits_changed");
    }
    if has_added_preface(raw, text) {
        return Err("unexpected_preface");
    }
    // Ignore punctuation and paragraph whitespace when bounding additions.
    // This is a conservative expansion guard, not a claim to prove semantic
    // equivalence; factual and action fidelity also remain prompt constraints.
    let source_length = comparison_text(raw).chars().count();
    let candidate_length = comparison_text(text).chars().count();
    if candidate_length > source_length.saturating_mul(6) / 5 + 8 {
        return Err("unexpected_expansion");
    }
    if meaning_markers(raw) != meaning_markers(text) {
        return Err("meaning_markers_changed");
    }
    if qualified_markers(raw) != qualified_markers(text) {
        return Err("qualifiers_changed");
    }
    if technical_tokens(raw) != technical_tokens(text) {
        return Err("technical_tokens_changed");
    }
    Ok(text.to_string())
}

/// Conservative line-start cleanup for `N. 第二，正文` leftovers after list
/// formatting. Only strips when the matching spoken ordinal is immediately
/// followed by punctuation/separator and remaining body text.
pub(crate) fn strip_repeated_spoken_list_labels(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.lines().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&strip_repeated_spoken_list_label_line(line));
    }
    out
}

fn strip_repeated_spoken_list_label_line(line: &str) -> String {
    let Some((number, rest)) = parse_ordered_list_line(line) else {
        return line.to_string();
    };
    let Some(body) = strip_matching_spoken_ordinal(number, rest) else {
        return line.to_string();
    };
    let prefix_len = line.len().saturating_sub(rest.len());
    format!("{}{}", &line[..prefix_len], body)
}

fn strip_matching_spoken_ordinal(number: usize, rest: &str) -> Option<&str> {
    let rest = rest.trim_start_matches([' ', '\t']);
    let after_marker = spoken_ordinal_prefix(number, rest)?;
    let after_marker = after_marker.trim_start_matches([' ', '\t']);
    let body = take_after_list_separator(after_marker)?;
    let body = body.trim_start_matches([' ', '\t']);
    body.chars().any(|ch| !ch.is_whitespace()).then_some(body)
}

fn spoken_ordinal_prefix(number: usize, text: &str) -> Option<&str> {
    if let Some(after_di) = text.strip_prefix('第') {
        let after_di = after_di.trim_start_matches([' ', '\t']);
        if let Some(word) = CHINESE_ORDINALS.get(number.saturating_sub(1)) {
            if let Some(rest) = after_di.strip_prefix(*word) {
                return Some(strip_optional_point_classifier(rest));
            }
        }
        let digits = after_di.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after_di[..digits].parse::<usize>().ok() == Some(number) {
            return Some(strip_optional_point_classifier(&after_di[digits..]));
        }
    }
    let transitional = match number {
        1 => &["首先", "一是"][..],
        2 => &["其次", "二是"][..],
        3 => &["三是"][..],
        _ => &[][..],
    };
    for cue in transitional {
        if let Some(rest) = text.strip_prefix(*cue) {
            return Some(rest);
        }
    }
    if let Some(word) = ENGLISH_ORDINALS.get(number.saturating_sub(1)) {
        let end = text.bytes().take_while(u8::is_ascii_alphabetic).count();
        if end > 0 && text[..end].eq_ignore_ascii_case(word) {
            return Some(&text[end..]);
        }
    }
    None
}

fn strip_optional_point_classifier(text: &str) -> &str {
    let trimmed = text.trim_start_matches([' ', '\t']);
    trimmed.strip_prefix('点').unwrap_or(trimmed)
}

fn take_after_list_separator(text: &str) -> Option<&str> {
    let mut chars = text.chars();
    match chars.next() {
        Some(',' | '，' | ';' | '；' | '、' | ':' | '：' | '.' | '。') => Some(chars.as_str()),
        Some(ch) if ch.is_whitespace() => Some(text.trim_start()),
        _ => None,
    }
}

/// Cloud faithful/light cleanup can skip Luna for very short, single-line
/// utterances that have no list or self-correction cues. `clear` still runs.
pub(crate) fn short_utterance_fast_path_for_strength(strength: &str, raw: &str) -> bool {
    matches!(strength, "faithful" | "light") && short_utterance_fast_path(raw)
}

/// Conservative short-utterance detector. Strength gating lives in
/// [`short_utterance_fast_path_for_strength`].
pub(crate) fn short_utterance_fast_path(raw: &str) -> bool {
    if raw.contains(['\n', '\r']) {
        return false;
    }
    let compact: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    let count = compact.chars().count();
    if count == 0 || count > 15 {
        return false;
    }
    let lower = compact.to_ascii_lowercase();
    const LIST_CUES: &[&str] = &[
        "第一", "第二", "第三", "首先", "其次", "一是", "二是", "三是", "1.", "2.", "3.", "1、",
        "2、", "3、", "first", "second", "third",
    ];
    const CORRECTION_CUES: &[&str] = &[
        "不对",
        "改成",
        "我是说",
        "重新说",
        "其实不是",
        "sorry",
        "actually",
    ];
    if LIST_CUES
        .iter()
        .any(|cue| compact.contains(cue) || lower.contains(cue))
    {
        return false;
    }
    if CORRECTION_CUES
        .iter()
        .any(|cue| compact.contains(cue) || lower.contains(cue))
    {
        return false;
    }
    true
}

fn unwrap_single_quote_wrapper<'a>(raw: &str, text: &'a str) -> &'a str {
    let raw = raw.trim_start();
    for (open, close) in [('"', '"'), ('“', '”'), ('\'', '\''), ('‘', '’')] {
        if raw.starts_with(open) {
            continue;
        }
        if !(text.starts_with(open) && text.ends_with(close) && text.len() > open.len_utf8()) {
            continue;
        }
        let inner = &text[open.len_utf8()..text.len() - close.len_utf8()];
        if inner.contains(open) || inner.contains(close) || inner.trim().is_empty() {
            continue;
        }
        return inner.trim();
    }
    text
}

fn numeric_fragments(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut fragments = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if let Some((canonical, consumed)) = chinese_quantity_at(&chars, index) {
            fragments.push(attach_numeric_affixes(
                &chars,
                index,
                index + consumed,
                canonical,
            ));
            index += consumed;
            continue;
        }
        if !chars[index].is_numeric() {
            index += 1;
            continue;
        }
        let value_start = index;
        index += 1;
        while index < chars.len() {
            if chars[index].is_numeric() {
                index += 1;
            } else if matches!(chars[index], '.' | ',')
                && chars.get(index + 1).is_some_and(|c| c.is_numeric())
            {
                index += 2;
            } else {
                break;
            }
        }
        let mut end = index;
        while end < chars.len() && chars[end].is_whitespace() {
            end += 1;
        }
        if end < chars.len() && matches!(chars[end], '%' | '％') {
            index = end + 1;
        }
        let body: String = chars[value_start..index]
            .iter()
            .filter(|c| !c.is_whitespace())
            .map(|c| match c {
                '−' => '-',
                '％' => '%',
                other => *other,
            })
            .collect();
        fragments.push(attach_numeric_affixes(&chars, value_start, index, body));
    }
    fragments
}

fn attach_numeric_affixes(
    chars: &[char],
    value_start: usize,
    value_end: usize,
    body: String,
) -> String {
    let mut start = value_start;
    while start > 0 && chars[start - 1].is_whitespace() {
        start -= 1;
    }
    if start > 0
        && matches!(
            chars[start - 1],
            '+' | '-' | '−' | '±' | '<' | '>' | '=' | '≤' | '≥'
        )
    {
        while start > 0
            && matches!(
                chars[start - 1],
                '+' | '-' | '−' | '±' | '<' | '>' | '=' | '≤' | '≥'
            )
        {
            start -= 1;
        }
        let prefix: String = chars[start..value_start]
            .iter()
            .filter(|c| !c.is_whitespace())
            .map(|c| if *c == '−' { '-' } else { *c })
            .collect();
        let suffix = if value_end > value_start
            && chars[value_start..value_end]
                .iter()
                .any(|c| matches!(c, '%' | '％'))
        {
            ""
        } else {
            ""
        };
        format!("{prefix}{body}{suffix}")
    } else {
        body
    }
}

fn chinese_digit_value(ch: char) -> Option<u32> {
    Some(match ch {
        '零' | '〇' => 0,
        '一' => 1,
        '二' | '两' => 2,
        '三' => 3,
        '四' => 4,
        '五' => 5,
        '六' => 6,
        '七' => 7,
        '八' => 8,
        '九' => 9,
        _ => return None,
    })
}

fn is_chinese_numeral_char(ch: char) -> bool {
    chinese_digit_value(ch).is_some() || matches!(ch, '十' | '百' | '千' | '万' | '亿')
}

fn is_numeric_classifier(ch: char) -> bool {
    matches!(
        ch,
        '个' | '只'
            | '条'
            | '件'
            | '张'
            | '本'
            | '台'
            | '次'
            | '遍'
            | '回'
            | '趟'
            | '点'
            | '分'
            | '秒'
            | '号'
            | '月'
            | '日'
            | '年'
            | '块'
            | '元'
            | '岁'
            | '人'
            | '位'
            | '种'
            | '类'
            | '款'
            | '项'
            | '步'
            | '名'
            | '楼'
            | '层'
            | '页'
            | '章'
            | '节'
            | '钟'
            | '倍'
    )
}

fn parse_chinese_number(chars: &[char], start: usize) -> Option<(String, usize)> {
    if start >= chars.len() || !is_chinese_numeral_char(chars[start]) {
        return None;
    }
    let mut digit_end = start;
    while digit_end < chars.len() && chinese_digit_value(chars[digit_end]).is_some() {
        digit_end += 1;
    }
    if digit_end - start >= 2
        && chars[start..digit_end]
            .iter()
            .all(|ch| chinese_digit_value(*ch).is_some())
        && (digit_end == chars.len()
            || !matches!(chars[digit_end], '十' | '百' | '千' | '万' | '亿'))
    {
        let digits: String = chars[start..digit_end]
            .iter()
            .map(|ch| char::from_digit(chinese_digit_value(*ch).unwrap(), 10).unwrap())
            .collect();
        let canonical = digits.trim_start_matches('0');
        return Some((
            if canonical.is_empty() {
                "0".into()
            } else {
                canonical.into()
            },
            digit_end - start,
        ));
    }

    let mut index = start;
    let mut total: i64 = 0;
    let mut section: i64 = 0;
    let mut number: i64 = 0;
    let mut saw = false;
    while index < chars.len() {
        if let Some(digit) = chinese_digit_value(chars[index]) {
            number = i64::from(digit);
            saw = true;
            index += 1;
            continue;
        }
        let unit = match chars[index] {
            '十' => 10,
            '百' => 100,
            '千' => 1_000,
            '万' => 10_000,
            '亿' => 100_000_000,
            _ => break,
        };
        saw = true;
        if unit >= 10_000 {
            section = (section
                + if number == 0 && section == 0 {
                    1
                } else {
                    number
                })
                * unit;
            total += section;
            section = 0;
        } else {
            section += (if number == 0 { 1 } else { number }) * unit;
        }
        number = 0;
        index += 1;
    }
    if !saw {
        return None;
    }
    Some(((total + section + number).to_string(), index - start))
}

fn chinese_quantity_at(chars: &[char], index: usize) -> Option<(String, usize)> {
    let (canonical, len) = parse_chinese_number(chars, index)?;
    if len == 0 {
        return None;
    }
    if len >= 2 {
        return Some((canonical, len));
    }
    let prev = index.checked_sub(1).and_then(|i| chars.get(i)).copied();
    let next = chars.get(index + len).copied();
    let next2 = chars.get(index + len + 1).copied();
    if prev == Some('负') {
        return Some((format!("-{canonical}"), len));
    }
    if prev == Some('第') {
        return Some((canonical, len));
    }
    if chars[index] == '十' && next == Some('分') && next2 != Some('钟') {
        return None;
    }
    if chars[index] == '一'
        && matches!(
            next,
            Some('下' | '些' | '直' | '般' | '样' | '起' | '共' | '定' | '切' | '边' | '会')
        )
    {
        return None;
    }
    if chars[index] == '一' && next == Some('点') && next2 != Some('钟') {
        return None;
    }
    next.filter(|ch| is_numeric_classifier(*ch))
        .map(|_| (canonical, len))
}

fn numbers_preserved_or_valid_spoken_list(raw: &str, candidate: &str) -> bool {
    let (candidate_body, candidate_labels) = split_numbered_list(candidate);
    if candidate_labels.is_empty() {
        return numeric_fragments(raw) == numeric_fragments(candidate);
    }

    let (raw_body, raw_labels) = split_numbered_list(raw);
    let candidate_numbers = numeric_fragments(&candidate_body);
    if raw_labels == candidate_labels {
        return numeric_fragments(&raw_body) == candidate_numbers;
    }
    if !raw_labels.is_empty() || !is_sequential_list(&candidate_labels) {
        return false;
    }

    // An unpunctuated “第2点…” may name a point in the body of an item.
    // Prefer a complete sequence of explicit markers whenever it exists.
    strip_spoken_list_markers(raw, &candidate_labels, false)
        .or_else(|| strip_spoken_list_markers(raw, &candidate_labels, true))
        .is_some_and(|raw_body| numeric_fragments(&raw_body) == candidate_numbers)
}

fn split_numbered_list(text: &str) -> (String, Vec<usize>) {
    let mut body = String::with_capacity(text.len());
    let mut labels = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if index > 0 {
            body.push('\n');
        }
        if let Some((number, rest)) = parse_ordered_list_line(line) {
            labels.push(number);
            body.push_str(rest);
        } else {
            body.push_str(line);
        }
    }
    (body, labels)
}

fn is_sequential_list(labels: &[usize]) -> bool {
    let mut expected = 1;
    for &label in labels {
        if label == 1 && expected >= 3 {
            expected = 1;
        }
        if label != expected || label > 20 {
            return false;
        }
        expected += 1;
    }
    expected >= 3
}

fn parse_ordered_list_line(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let digit_len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len == 0 || digit_len > 2 {
        return None;
    }
    let number: usize = trimmed[..digit_len].parse().ok()?;
    if number == 0 {
        return None;
    }
    let after_digits = &trimmed[digit_len..];
    let rest = if let Some(rest) = after_digits.strip_prefix(['.', ')']) {
        if !rest.starts_with([' ', '\t']) {
            return None;
        }
        rest
    } else {
        after_digits.strip_prefix('、')?
    };
    let rest = rest.trim_start_matches([' ', '\t']);
    (!rest.trim().is_empty()).then_some((number, rest))
}

const CHINESE_ORDINALS: [&str; 20] = [
    "一", "二", "三", "四", "五", "六", "七", "八", "九", "十", "十一", "十二", "十三", "十四",
    "十五", "十六", "十七", "十八", "十九", "二十",
];

const ENGLISH_ORDINALS: [&str; 20] = [
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
    "twentieth",
];

const CLAUSE_PUNCTUATION: [char; 15] = [
    ',', '，', ';', '；', '、', ':', '：', '.', '。', '?', '？', '!', '！', '\r', '\n',
];

#[derive(Clone, Copy)]
enum SpokenListMarker {
    Ordinal(usize),
    UnpunctuatedArabicPoint(usize),
    First,
    Next,
    Last,
}

fn strip_spoken_list_markers(
    raw: &str,
    labels: &[usize],
    allow_unpunctuated_points: bool,
) -> Option<String> {
    let mut body = String::with_capacity(raw.len());
    let mut labels = labels.iter().copied().peekable();
    let mut clause_start = true;
    let mut word_start = true;
    let mut previous_body_start = None;
    let mut transitional_list = false;

    for (index, ch) in raw.char_indices() {
        let at_clause_start = clause_start;
        let at_word_start = word_start;
        word_start = ch.is_whitespace() || CLAUSE_PUNCTUATION.contains(&ch);
        if !ch.is_whitespace() || CLAUSE_PUNCTUATION.contains(&ch) {
            clause_start = CLAUSE_PUNCTUATION.contains(&ch);
        }
        if !at_word_start || previous_body_start.is_some_and(|end| index < end) {
            continue;
        }

        let Some((marker, len)) = spoken_list_marker(&raw[index..], at_clause_start) else {
            continue;
        };
        if !allow_unpunctuated_points
            && matches!(marker, SpokenListMarker::UnpunctuatedArabicPoint(_))
        {
            continue;
        }
        if !transitional_list && matches!(marker, SpokenListMarker::Next | SpokenListMarker::Last) {
            continue;
        }

        let expected = labels.next()?;
        let matches = match marker {
            SpokenListMarker::Ordinal(number)
            | SpokenListMarker::UnpunctuatedArabicPoint(number) => number == expected,
            SpokenListMarker::First => expected == 1,
            SpokenListMarker::Next => expected > 1,
            SpokenListMarker::Last => expected > 1 && matches!(labels.peek(), None | Some(1)),
        };
        if !matches {
            return None;
        }
        if expected == 1 {
            transitional_list = matches!(marker, SpokenListMarker::First);
        }

        let previous_end = previous_body_start.unwrap_or(0);
        let previous_body = &raw[previous_end..index];
        if previous_body_start.is_some() && !previous_body.chars().any(char::is_alphanumeric) {
            return None;
        }
        body.push_str(previous_body);
        body.push(' ');
        previous_body_start = Some(index + len);
    }

    let tail = &raw[previous_body_start?..];
    if labels.next().is_some() || !tail.chars().any(char::is_alphanumeric) {
        return None;
    }
    body.push_str(tail);
    Some(body)
}

fn spoken_list_marker(text: &str, at_clause_start: bool) -> Option<(SpokenListMarker, usize)> {
    use SpokenListMarker::{First, Last, Next, Ordinal};

    if let Some(rest) = text.strip_prefix('第') {
        return chinese_ordinal(rest, at_clause_start)
            .map(|(marker, len)| (marker, '第'.len_utf8() + len));
    }

    for (cue, marker) in [
        ("首先", First),
        ("其次", Next),
        ("再者", Next),
        ("再次", Next),
        ("另外", Next),
        ("此外", Next),
        ("然后", Next),
        ("最后", Last),
    ] {
        if text.starts_with(cue) {
            return Some((marker, cue.len()));
        }
    }

    if let Some(rest) = text.strip_prefix('其') {
        if let Some((number, cue)) = chinese_ordinal_word(rest) {
            return Some((Ordinal(number), '其'.len_utf8() + cue.len()));
        }
    }
    if let Some((number, cue)) = chinese_ordinal_word(text) {
        if text[cue.len()..].starts_with(['是', '、', '，']) {
            return Some((Ordinal(number), cue.len()));
        }
    }

    if !at_clause_start {
        return None;
    }
    let word_end = text.bytes().take_while(u8::is_ascii_alphabetic).count();
    if word_end == 0
        || !text[word_end..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_whitespace() || CLAUSE_PUNCTUATION.contains(&ch))
    {
        return None;
    }
    let word = &text[..word_end];
    ENGLISH_ORDINALS
        .iter()
        .position(|cue| {
            word.eq_ignore_ascii_case(cue)
                || (word.len() == cue.len() + 2
                    && word[..cue.len()].eq_ignore_ascii_case(cue)
                    && word[cue.len()..].eq_ignore_ascii_case("ly"))
        })
        .map(|index| (Ordinal(index + 1), word_end))
}

fn chinese_ordinal_word(text: &str) -> Option<(usize, &str)> {
    CHINESE_ORDINALS
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, &word)| text.starts_with(word).then_some((index + 1, word)))
}

fn chinese_ordinal(text: &str, at_clause_start: bool) -> Option<(SpokenListMarker, usize)> {
    let trimmed = text.trim_start_matches([' ', '\t']);
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let (number, word_len) = if digits == 0 {
        let (number, word) = chinese_ordinal_word(trimmed)?;
        (number, word.len())
    } else if at_clause_start {
        (trimmed[..digits].parse().ok()?, digits)
    } else {
        return None;
    };
    let suffix = trimmed[word_len..].trim_start_matches([' ', '\t']);
    let after_classifier = suffix
        .strip_prefix(['点', '个', '项', '条', '步'])
        .map(|rest| rest.trim_start_matches([' ', '\t']));
    let has_separator = |text: &str| {
        let mut chars = text.chars();
        match chars.next() {
            Some(',' | ':') => !chars.next().is_some_and(char::is_numeric),
            Some('是' | '，' | '、' | '：') => true,
            _ => false,
        }
    };
    // Attached classifiers can describe a numbered entity within a list item.
    // Accept an explicit separator, or the common unpunctuated prefix “第 1 点检查”.
    let len = text.len() - trimmed.len() + word_len;
    if has_separator(suffix) || after_classifier.is_some_and(has_separator) {
        return Some((SpokenListMarker::Ordinal(number), len));
    }
    if let Some(rest) = after_classifier {
        if rest.starts_with(|ch: char| ch.is_numeric() || matches!(ch, '钟' | '的')) {
            return None;
        }
        if digits > 0 {
            return suffix
                .starts_with('点')
                .then_some((SpokenListMarker::UnpunctuatedArabicPoint(number), len));
        }
        return (!suffix.starts_with('个')).then_some((SpokenListMarker::Ordinal(number), len));
    }
    // Remove only the number (and its “第” prefix) so nearby body digits remain intact.
    let non_list_suffixes = [
        "时间",
        "名",
        "人称",
        "线",
        "季度",
        "届",
        "页",
        "版",
        "章",
        "节",
        "天",
        "周",
        "年",
        "个月",
        "阶段",
        "印象",
        "反应",
        "顺位",
        "梯队",
        "现场",
        "生产力",
        "要务",
        "号",
        "位",
        "代",
    ];
    (digits == 0
        && !non_list_suffixes
            .iter()
            .any(|word| suffix.starts_with(word)))
    .then_some((SpokenListMarker::Ordinal(number), len))
}

fn comparison_text(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn has_added_preface(raw: &str, text: &str) -> bool {
    let line = text.lines().next().unwrap_or_default();
    let normalized = comparison_text(line);
    if !normalized.is_empty() && comparison_text(raw).contains(&normalized) {
        return false;
    }
    let normalized = normalized.strip_prefix("好的").unwrap_or(&normalized);
    let chinese = [
        "整理后的文字",
        "整理后的文本",
        "整理后的转录",
        "转录内容如下",
        "转写结果",
        "整理结果",
        "修正后的文本",
        "处理后的文字",
        "以下是整理",
        "下面是整理",
    ];
    if chinese.iter().any(|prefix| normalized.starts_with(prefix)) {
        return true;
    }
    let introductory = [
        "好的我会",
        "好的我将",
        "我会",
        "我将",
        "以下",
        "下面",
        "这是",
    ];
    if introductory
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
        && ["转录", "整理", "润色", "录音内容"]
            .iter()
            .any(|word| normalized.contains(word))
    {
        return true;
    }
    let english = normalized.trim_start_matches("sure");
    [
        "heresthecleaned",
        "hereisthecleaned",
        "hereisthecorrected",
        "heresthecorrected",
        "hereisthepolished",
        "thecleanedtranscript",
        "cleanedtranscript",
        "correctedtranscript",
        "polishedtranscript",
        "thetranscriptis",
        "thetranscriptionis",
        "hereisthetranscript",
        "heresthetranscript",
        "hereisthetext",
        "transcript",
        "transcription",
        "cleanedtext",
        "correctedtext",
        "iwillcleanupthe",
        "illcleanupthe",
    ]
    .iter()
    .any(|prefix| english.starts_with(prefix))
}

fn meaning_markers(text: &str) -> Vec<String> {
    const WORDS: &[&str] = &[
        "i",
        "me",
        "my",
        "mine",
        "myself",
        "we",
        "us",
        "our",
        "ours",
        "ourselves",
        "you",
        "your",
        "yours",
        "yourself",
        "yourselves",
        "he",
        "him",
        "his",
        "himself",
        "she",
        "her",
        "hers",
        "herself",
        "it",
        "its",
        "itself",
        "they",
        "them",
        "their",
        "theirs",
        "themselves",
        "not",
        "no",
        "never",
        "cannot",
        "can't",
        "don't",
        "doesn't",
        "didn't",
        "won't",
        "wouldn't",
        "shouldn't",
        "couldn't",
        "mustn't",
        "isn't",
        "aren't",
        "wasn't",
        "weren't",
        "hasn't",
        "haven't",
        "hadn't",
        "shan't",
        "ain't",
    ];
    let normalized = text.to_lowercase().replace('’', "'");
    let append_word = |markers: &mut Vec<String>, word: &str| {
        if WORDS.contains(&word) {
            markers.push(word.to_string());
        } else if let Some((person, suffix)) = word.split_once('\'') {
            if ["i", "we", "you", "he", "she", "it", "they"].contains(&person)
                && ["m", "re", "s", "ll", "ve", "d"].contains(&suffix)
            {
                markers.push(person.to_string());
            }
        }
    };
    // Keep markers in spoken order: equal counts alone miss a negation moved
    // from one person's action to another person's action.
    let mut markers = Vec::new();
    let chars: Vec<char> = normalized.chars().collect();
    let mut index = 0;
    let mut word = String::new();
    while index < chars.len() {
        let c = chars[index];
        if c.is_ascii_alphabetic() || c == '\'' {
            word.push(c);
            index += 1;
            continue;
        }
        append_word(&mut markers, &word);
        word.clear();
        if let Some((marker, len)) = chinese_meaning_marker_at(&chars, index) {
            if let Some(marker) = marker {
                markers.push(marker.to_string());
            }
            index += len;
            continue;
        }
        index += 1;
    }
    append_word(&mut markers, &word);
    markers
}

fn chinese_meaning_marker_at(
    chars: &[char],
    index: usize,
) -> Option<(Option<&'static str>, usize)> {
    const SKIP: &[&str] = &[
        "不过", "特别", "别人", "别的", "其他", "其它", "未来", "不错", "无论", "无限", "无线",
        "无聊", "无非", "未必", "无数", "非常", "别致",
    ];
    const PRONOUNS: &[(&str, &str)] = &[
        ("我们", "we"),
        ("咱们", "we"),
        ("你们", "you"),
        ("他们", "they"),
        ("她们", "they"),
        ("它们", "they"),
        ("我", "i"),
        ("你", "you"),
        ("您", "you"),
        ("他", "he"),
        ("她", "she"),
        ("它", "it"),
        ("咱", "we"),
    ];
    const NEGATIONS: &[&str] = &[
        "不要", "不能", "不会", "不是", "没有", "无法", "并非", "未", "别", "莫", "勿", "不", "没",
        "无",
    ];
    let rest: String = chars[index..].iter().collect();
    if let Some(skip) = SKIP.iter().find(|word| rest.starts_with(**word)) {
        return Some((None, skip.chars().count()));
    }
    if let Some((word, marker)) = PRONOUNS.iter().find(|(word, _)| rest.starts_with(*word)) {
        return Some((Some(*marker), word.chars().count()));
    }
    if let Some(word) = NEGATIONS.iter().find(|word| rest.starts_with(**word)) {
        return Some((Some("neg"), word.chars().count()));
    }
    None
}

fn qualified_markers(text: &str) -> Vec<String> {
    const ENGLISH: &[&str] = &[
        "may",
        "might",
        "maybe",
        "perhaps",
        "probably",
        "possibly",
        "certainly",
        "definitely",
        "if",
        "unless",
        "only",
        "must",
        "should",
        "could",
        "would",
    ];
    const CHINESE: &[&str] = &[
        "可能", "也许", "或许", "大概", "应该", "应当", "确定", "肯定", "如果", "除非", "只有",
        "否则",
    ];
    let text = text.to_lowercase();
    let mut markers = Vec::new();
    let mut offset = 0;
    while offset < text.len() {
        let suffix = &text[offset..];
        if let Some(marker) = CHINESE.iter().find(|marker| suffix.starts_with(**marker)) {
            markers.push(canonical_qualifier(marker).to_string());
            offset += marker.len();
        } else if suffix.as_bytes()[0].is_ascii_alphabetic() {
            let length = suffix.bytes().take_while(u8::is_ascii_alphabetic).count();
            let word = &suffix[..length];
            if ENGLISH.contains(&word) {
                markers.push(word.to_string());
            }
            offset += length;
        } else {
            offset += suffix.chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
    markers
}

fn canonical_qualifier(marker: &str) -> &str {
    match marker {
        "可能" | "也许" | "或许" | "大概" => "maybe",
        "应该" | "应当" => "should",
        "确定" | "肯定" => "certain",
        other => other,
    }
}

fn technical_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '，' | '。' | '；' | '！' | '？' | '、' | '“' | '”' | '"' | '`'
            )
    })
    .map(|word| {
        word.trim_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | '!' | '?' | '(' | ')' | '（' | '）' | '：'
            )
        })
    })
    .filter(|word| {
        let flag = word.starts_with("--")
            || (word.starts_with('-')
                && word.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic()));
        flag || word.contains('\\')
            || word.contains('/')
            || word.contains('=')
            || word.contains('_')
    })
    .map(str::to_string)
    .collect()
}

pub(crate) fn local_endpoint(base: &str) -> Result<String, &'static str> {
    let invalid = "local_endpoint_must_be_loopback";
    let base = base.trim().trim_end_matches('/');
    let (scheme, remainder) = base.split_once("://").ok_or(invalid)?;
    if !matches!(scheme, "http" | "https")
        || remainder
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '?' | '#' | '\\'))
    {
        return Err(invalid);
    }
    let authority = remainder.split('/').next().ok_or(invalid)?;
    let port = if let Some(suffix) = authority.strip_prefix("[::1]") {
        suffix
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, ""), |(host, _port)| {
                (host, &authority[host.len()..])
            });
        if !matches!(host, "localhost" | "127.0.0.1") {
            return Err(invalid);
        }
        port
    };
    if !port.is_empty() {
        let port = port.strip_prefix(':').ok_or(invalid)?;
        if port.is_empty()
            || !port.chars().all(|c| c.is_ascii_digit())
            || port.parse::<u16>().ok().filter(|port| *port > 0).is_none()
        {
            return Err(invalid);
        }
    }
    Ok(format!("{base}/chat/completions"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_expansion_but_accepts_natural_paragraph_breaks() {
        assert_eq!(
            validate_cleanup_text(
                "先讨论",
                "先讨论。接下来制定实施计划并完成所有功能，然后进行部署。"
            ),
            Err("unexpected_expansion")
        );
        assert!(validate_cleanup_text(
            "请先看当前问题 然后讨论下一步的安排",
            "请先看当前问题。\n\n然后讨论下一步的安排。"
        )
        .is_ok());
    }

    #[test]
    fn certainty_and_conditions_are_not_filler_words() {
        for (raw, candidate) in [
            ("可能可以先讨论", "可以先讨论。"),
            ("如果通过再开始", "通过再开始。"),
            ("we might need this", "we need this."),
            ("only if it works", "if it works."),
        ] {
            assert_eq!(
                validate_cleanup_text(raw, candidate),
                Err("qualifiers_changed")
            );
        }
    }

    #[test]
    fn accepts_conservative_punctuation_and_mixed_language() {
        assert_eq!(
            validate_cleanup_text(
                "请打开 YouTube 然后 mute OK",
                "请打开 YouTube，然后 mute，OK。"
            ),
            Ok("请打开 YouTube，然后 mute，OK。".into())
        );
    }

    #[test]
    fn rejects_empty_reasoning_and_markdown_wrappers() {
        for text in [
            "",
            " \n\t",
            "<think>secret</think>正文",
            "```text\n正文\n```",
        ] {
            assert!(validate_cleanup_text("正文", text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn preserves_ordered_numbers_signs_and_percentages() {
        for (raw, candidate) in [
            ("预算 -3.5% 到 +4", "预算 3.5% 到 +4"),
            ("参数 1,024 和 0.02", "参数 1024 和 0.02"),
            ("先 3 后 5", "先 5 后 3"),
        ] {
            assert_eq!(validate_cleanup_text(raw, candidate), Err("digits_changed"));
        }
        assert!(validate_cleanup_text("下降 −3.5 ％", "下降 -3.5%。").is_ok());
    }

    #[test]
    fn rejects_added_prefaces_but_preserves_spoken_preface() {
        for text in [
            "好的，我会按照保守整理的方式处理这段转录内容：\n原文。",
            "整理后的文本如下：\n原文。",
            "Sure, here is the cleaned transcript:\nOriginal.",
        ] {
            assert_eq!(
                validate_cleanup_text("原文 Original", text),
                Err("unexpected_preface"),
                "{text}"
            );
        }
        assert!(validate_cleanup_text(
            "好的我会整理这段转录内容 然后发送",
            "好的，我会整理这段转录内容：然后发送。"
        )
        .is_ok());
    }

    #[test]
    fn rejects_changed_person_or_negation() {
        for (raw, candidate) in [
            ("I don't need your help", "You don't need my help."),
            ("我们不要删除文件", "我们要删除文件。"),
            ("They cannot enable it", "They can enable it."),
        ] {
            assert_eq!(
                validate_cleanup_text(raw, candidate),
                Err("meaning_markers_changed")
            );
        }
        assert!(validate_cleanup_text("I don't need your help", "I don't need your help.").is_ok());
    }

    #[test]
    fn preserves_contracted_person_and_signed_thresholds() {
        assert_eq!(
            validate_cleanup_text("I'm ready", "You're ready."),
            Err("meaning_markers_changed")
        );
        assert_eq!(
            validate_cleanup_text("we’re ready", "they’re ready"),
            Err("meaning_markers_changed")
        );
        assert_eq!(
            validate_cleanup_text("误差 ≤3", "误差 ≥3"),
            Err("digits_changed")
        );
        assert_eq!(
            validate_cleanup_text("预算 ±３", "预算 ３"),
            Err("digits_changed")
        );
    }

    #[test]
    fn rejects_moving_negation_between_the_same_people() {
        assert_eq!(
            validate_cleanup_text("你不要保存，我要执行", "你要保存，我不要执行。"),
            Err("meaning_markers_changed")
        );
        assert_eq!(
            validate_cleanup_text("I do not want you to save it", "I want you to not save it."),
            Err("meaning_markers_changed")
        );
    }

    #[test]
    fn rejects_additional_common_prefaces_and_wrapped_body() {
        for candidate in [
            "好的，以下是整理后的内容：\n正文",
            "Here's the transcript:\n正文",
        ] {
            assert!(
                validate_cleanup_text("正文", candidate).is_err(),
                "{candidate}"
            );
        }
        assert_eq!(
            validate_cleanup_text("正文", "\"正文。\"").as_deref(),
            Ok("正文。")
        );
    }

    #[test]
    fn rejects_added_json_wrappers_and_short_result_labels() {
        for candidate in [
            "{\"text\":\"正文\"}",
            "[正文]",
            "整理结果：正文",
            "Transcript: 正文",
        ] {
            assert!(
                validate_cleanup_text("正文", candidate).is_err(),
                "{candidate}"
            );
        }
        assert!(validate_cleanup_text("{ foo: bar }", "{ foo: bar }").is_ok());
    }

    #[test]
    fn preserves_paths_flags_identifiers_and_values() {
        for (raw, candidate) in [
            (
                r"运行 tool --dry-run --cache_size=32",
                r"运行 tool --run --cache_size=32。",
            ),
            (r"保存到 C:\work\app.py", r"保存到 C:\works\app.py。"),
            ("设置 cache_size=32", "设置 cache_count=32。"),
            ("打开 ./src/main.rs", "打开 ./src/lib.rs。"),
        ] {
            assert_eq!(
                validate_cleanup_text(raw, candidate),
                Err("technical_tokens_changed")
            );
        }
        assert!(validate_cleanup_text(
            r"运行 tool --dry-run C:\work\app.py",
            r"运行 tool --dry-run C:\work\app.py。"
        )
        .is_ok());
    }

    #[test]
    fn rejects_new_control_characters_and_keeps_literal_paths() {
        assert_eq!(
            validate_cleanup_text("正文", "正\u{1b}文"),
            Err("unexpected_controls")
        );
        assert!(validate_cleanup_text(r"C:\new\test", "C:\\new\\test\r\n").is_ok());
    }

    #[test]
    fn local_endpoint_only_accepts_literal_loopback_without_credentials_or_queries() {
        for base in [
            "http://localhost:8080/v1",
            "http://127.0.0.1:8080/v1/",
            "https://[::1]:443/v1",
        ] {
            assert!(local_endpoint(base).is_ok(), "{base}");
        }
        assert_eq!(
            local_endpoint("http://127.0.0.1:8080/v1/"),
            Ok("http://127.0.0.1:8080/v1/chat/completions".into())
        );
        for base in [
            "https://example.com/v1",
            "http://localhost.example.com/v1",
            "http://127.0.0.1@evil.test/v1",
            "http://user@localhost/v1",
            "file://localhost/v1",
            "http://127.1/v1",
            "http://localhost/v1?redirect=evil",
            "http://[::ffff:127.0.0.1]/v1",
            "http://localhost:wrong/v1",
            "http://localhost/v1#secret",
        ] {
            assert_eq!(
                local_endpoint(base),
                Err("local_endpoint_must_be_loopback"),
                "{base}"
            );
        }
    }

    #[test]
    fn allows_spoken_ordinals_rewritten_to_multiline_ordered_lists() {
        // Positive 1: Spoken 第一/第二/第三 -> 1. / 2. / 3.
        assert_eq!(
            validate_cleanup_text(
                "今天有三个重点 第一 把网关鉴权写好 第二 同步 SQLite 词库 第三 支持本地懒加载兜底",
                "今天有三个重点：\n1. 把网关鉴权写好\n2. 同步 SQLite 词库\n3. 支持本地懒加载兜底"
            ),
            Ok(
                "今天有三个重点：\n1. 把网关鉴权写好\n2. 同步 SQLite 词库\n3. 支持本地懒加载兜底"
                    .into()
            )
        );

        // Positive 2: Spoken 首先/其次/最后 with inline amounts, dates, negative percentages, and negations
        assert!(validate_cleanup_text(
            "首先不要修改 3500 元预算，其次误差控制在 -2.5% 以内，最后在 11 月 20 日前交付",
            "1. 不要修改 3500 元预算；\n2. 误差控制在 -2.5% 以内；\n3. 在 11 月 20 日前交付。"
        )
        .is_ok());

        // Positive 3: Spoken 一是/二是 and 其一/其二
        assert!(validate_cleanup_text(
            "主要改动两块，一是放开多行列表，二是保持零常驻内存",
            "主要改动两块：\n1. 放开多行列表\n2. 保持零常驻内存"
        )
        .is_ok());
        assert!(validate_cleanup_text(
            "其一检查端口 8787，其二检查证书有效期 90 天",
            "1. 检查端口 8787\n2. 检查证书有效期 90 天"
        )
        .is_ok());

        // Positive 4: Mixed ASR output (`第 1 点` + `第二点`) and English (`first` + `second`)
        assert!(validate_cleanup_text(
            "第 1 点打开日志，第二点核对超时 8000 毫秒",
            "1. 打开日志\n2. 核对超时 8000 毫秒"
        )
        .is_ok());
        assert!(validate_cleanup_text(
            "Please do two things, first run cargo test, second push the branch",
            "Please do two things:\n1. Run cargo test\n2. Push the branch"
        )
        .is_ok());
    }

    #[test]
    fn keeps_factual_ordinals_inside_spoken_list_items() {
        for (raw, preserved, altered) in [
            (
                "第一，桌面采用第2个方案，第二，运行测试",
                "1. 桌面采用第2个方案\n2. 运行测试",
                "1. 桌面采用该方案\n2. 运行测试",
            ),
            (
                "第1点，读取配置，第2项保留原值，第二点，运行测试",
                "1. 读取配置，第2项保留原值\n2. 运行测试",
                "1. 读取配置，保留原值\n2. 运行测试",
            ),
            (
                "第1点，读取配置，第2点配置保留原值，第二点，运行测试",
                "1. 读取配置，第2点配置保留原值\n2. 运行测试",
                "1. 读取配置，配置保留原值\n2. 运行测试",
            ),
            (
                "首先准备日志，第2点钟检查运行情况，其次检查缓存",
                "1. 准备日志，第2点钟检查运行情况\n2. 检查缓存",
                "1. 准备日志，检查运行情况\n2. 检查缓存",
            ),
        ] {
            assert_eq!(
                validate_cleanup_text(raw, preserved).as_deref(),
                Ok(preserved)
            );
            assert_eq!(
                validate_cleanup_text(raw, altered),
                Err("digits_changed"),
                "{raw}"
            );
        }
    }

    #[test]
    fn requires_source_markers_to_support_new_list_labels() {
        for (raw, candidate) in [
            (
                "采用第1个方案，再采用第2个方案",
                "1. 采用方案\n2. 再采用方案",
            ),
            ("第二，运行测试，第一，打开日志", "1. 运行测试\n2. 打开日志"),
            (
                "第一，打开日志，第二，运行测试并打印结果",
                "1. 打开日志\n2. 运行测试\n3. 打印结果",
            ),
            (
                "Use the first option and fall back to the second option",
                "1. Use the option\n2. Fall back to the option",
            ),
            ("第一，打开日志，第三，运行测试", "1. 打开日志\n2. 运行测试"),
        ] {
            assert_eq!(
                validate_cleanup_text(raw, candidate),
                Err("digits_changed"),
                "{raw}"
            );
        }
    }

    #[test]
    fn allows_consecutive_markers_without_consuming_item_numbers() {
        for (raw, candidate) in [
            (
                "第 1 项是核对第2项配置，第二点检查端口，第三步：读取第3条记录",
                "1. 核对第2项配置\n2. 检查端口\n3. 读取第3条记录",
            ),
            (
                "第一，打开日志，第2点检查端口 8787，第3，核对超时 8000 毫秒",
                "1. 打开日志\n2. 检查端口 8787\n3. 核对超时 8000 毫秒",
            ),
            (
                "First, verify port 8787; second, run the tests; third, check exit code 0",
                "1. Verify port 8787\n2. Run the tests\n3. Check exit code 0",
            ),
            (
                "1. 读取第2项配置\n2. 核对端口 8787",
                "1. 读取第2项配置。\n2. 核对端口 8787。",
            ),
        ] {
            assert_eq!(
                validate_cleanup_text(raw, candidate).as_deref(),
                Ok(candidate),
                "{raw}"
            );
        }
    }

    #[test]
    fn rejects_tampering_inside_spoken_lists_and_fake_non_enumeration_lists() {
        // Negative 1: Tampered amount inside a valid spoken list
        assert_eq!(
            validate_cleanup_text(
                "第一预算定在 3500 元，第二工期定在 14 天",
                "1. 预算定在 4500 元\n2. 工期定在 14 天"
            ),
            Err("digits_changed")
        );

        // Negative 2: Dropped minus sign inside a spoken list
        assert_eq!(
            validate_cleanup_text(
                "首先偏差不超过 -1.5%，其次保留 2 台机器",
                "1. 偏差不超过 1.5%\n2. 保留 2 台机器"
            ),
            Err("digits_changed")
        );

        // Negative 3: Altered date inside a spoken list
        assert_eq!(
            validate_cleanup_text(
                "第一在 11 月 17 日冻结，第二在 11 月 20 日发布",
                "1. 在 11 月 18 日冻结\n2. 在 11 月 20 日发布"
            ),
            Err("digits_changed")
        );

        // Negative 4: Dropped negation inside a spoken list
        assert_eq!(
            validate_cleanup_text("第一不要删除备份，第二更新配置", "1. 删除备份\n2. 更新配置"),
            Err("meaning_markers_changed")
        );

        // Negative 5: Non-enumeration compounds ("第一时间", "第一名") must not allow list digits
        assert_eq!(
            validate_cleanup_text(
                "请第一时间同步进展，争取拿到第一名",
                "1. 请同步进展\n2. 争取拿到好成绩"
            ),
            Err("digits_changed")
        );

        // Negative 6: Absorbing real time/quantity digit ("1 点钟") into list marker `1.`
        assert_eq!(
            validate_cleanup_text(
                "请在 1 点钟发邮件，第二点确认会议室",
                "1. 发邮件\n2. 确认会议室"
            ),
            Err("digits_changed")
        );

        // Negative 7: Out-of-order / skipped list numbers (`1.` then `3.`) or single `1.`
        assert_eq!(
            validate_cleanup_text("第一检查网关，第二检查词表", "1. 检查网关\n3. 检查词表"),
            Err("digits_changed")
        );
        assert_eq!(
            validate_cleanup_text("第一检查网关", "1. 检查网关"),
            Err("digits_changed")
        );
    }

    #[test]
    fn light_layout_allows_punctuation_questions_paragraphs_and_lists() {
        assert_eq!(
            validate_cleanup_text(
                "请打开 Claude Code 然后运行测试可以吗",
                "请打开 Claude Code，然后运行测试，可以吗？"
            )
            .as_deref(),
            Ok("请打开 Claude Code，然后运行测试，可以吗？")
        );
        assert!(validate_cleanup_text(
            "先核对端口。然后同步词表。最后再跑一遍回归",
            "先核对端口。\n\n然后同步词表。最后再跑一遍回归。"
        )
        .is_ok());
        assert!(validate_cleanup_text(
            "首先检查日志 其次核对缓存 最后发布",
            "1. 检查日志\n2. 核对缓存\n3. 发布"
        )
        .is_ok());
        assert_eq!(
            validate_cleanup_text("请第一时间通知我", "请第一时间通知我。").as_deref(),
            Ok("请第一时间通知我。")
        );
        assert_eq!(
            validate_cleanup_text("他得了第一名", "他得了第一名。").as_deref(),
            Ok("他得了第一名。")
        );
    }

    #[test]
    fn light_layout_still_rejects_fact_changes_and_expansion() {
        assert_eq!(
            validate_cleanup_text("预算是 1200 元", "预算是 1500 元。"),
            Err("digits_changed")
        );
        assert_eq!(
            validate_cleanup_text("不要重启服务", "重启服务。"),
            Err("meaning_markers_changed")
        );
        assert_eq!(
            validate_cleanup_text(
                "先讨论",
                "先讨论。接下来制定实施计划并完成所有功能，然后进行部署。"
            ),
            Err("unexpected_expansion")
        );
    }

    #[test]
    fn strips_repeated_spoken_ordinals_after_numeric_list_labels() {
        assert_eq!(
            strip_repeated_spoken_list_labels("2. 第二，在排版上面"),
            "2. 在排版上面"
        );
        assert_eq!(
            strip_repeated_spoken_list_labels("1. 第一、测试"),
            "1. 测试"
        );
        assert_eq!(
            validate_cleanup_text(
                "第一，先核对端口。第二，在排版上面补标点",
                "1. 第一、先核对端口\n2. 第二，在排版上面补标点"
            )
            .as_deref(),
            Ok("1. 先核对端口\n2. 在排版上面补标点")
        );
        assert_eq!(
            strip_repeated_spoken_list_labels("2. 第二个方案先保留"),
            "2. 第二个方案先保留"
        );
        assert_eq!(
            strip_repeated_spoken_list_labels("1. 第一时间处理告警"),
            "1. 第一时间处理告警"
        );
        assert_eq!(
            strip_repeated_spoken_list_labels("2. 第2项预算先不动"),
            "2. 第2项预算先不动"
        );
    }

    #[test]
    fn short_utterance_fast_path_covers_chinese_and_english_bounds() {
        assert!(short_utterance_fast_path("打开设置"));
        assert!(short_utterance_fast_path("Open the file"));
        assert!(short_utterance_fast_path("一二三四五六七八九十一二三四五"));
        assert!(!short_utterance_fast_path(
            "一二三四五六七八九十一二三四五六"
        ));
        assert!(!short_utterance_fast_path("Please open the file"));
        assert!(!short_utterance_fast_path("先核对\n再同步"));
        assert!(!short_utterance_fast_path("第一检查端口"));
        assert!(!short_utterance_fast_path("首先打开设置"));
        assert!(!short_utterance_fast_path("1. 打开设置"));
        assert!(!short_utterance_fast_path("不对改成明天"));
        assert!(!short_utterance_fast_path("sorry wait"));
        assert!(!short_utterance_fast_path("actually open it"));
        assert!(!short_utterance_fast_path("   "));
        assert!(short_utterance_fast_path_for_strength(
            "faithful",
            "打开设置"
        ));
        assert!(short_utterance_fast_path_for_strength("light", "打开设置"));
        assert!(!short_utterance_fast_path_for_strength("clear", "打开设置"));
        assert!(!short_utterance_fast_path_for_strength(
            "light",
            "第一检查端口"
        ));
    }

    #[test]
    fn light_rewrites_keep_harmless_markers_and_chinese_quantities() {
        for (raw, candidate) in [
            ("不过我想先核对端口", "但是我想先核对端口。"),
            ("这个特别重要", "这个很重要。"),
            ("我们明天同步词表", "咱们明天同步词表。"),
            ("你先看一下日志", "您先看一下日志。"),
            ("其他方案先保留", "别的方案先保留。"),
            ("三点开会", "3点开会。"),
            ("两个方案都保留", "2个方案都保留。"),
            ("十二个文件", "12个文件。"),
            ("可能明天发布", "也许明天发布。"),
        ] {
            assert!(
                validate_cleanup_text(raw, candidate).is_ok(),
                "{raw} -> {candidate}"
            );
        }
    }

    #[test]
    fn still_rejects_real_negation_person_and_number_tampering() {
        assert_eq!(
            validate_cleanup_text("我们不要删除文件", "我们要删除文件。"),
            Err("meaning_markers_changed")
        );
        assert_eq!(
            validate_cleanup_text("你不要保存，我要执行", "你要保存，我不要执行。"),
            Err("meaning_markers_changed")
        );
        assert_eq!(
            validate_cleanup_text("我明天同步词表", "你明天同步词表。"),
            Err("meaning_markers_changed")
        );
        assert_eq!(
            validate_cleanup_text("两个方案都保留", "3个方案都保留。"),
            Err("digits_changed")
        );
        assert_eq!(
            validate_cleanup_text("预算是 1200 元", "预算是 1500 元。"),
            Err("digits_changed")
        );
        assert_eq!(
            validate_cleanup_text("可能可以先讨论", "可以先讨论。"),
            Err("qualifiers_changed")
        );
        assert_eq!(
            validate_cleanup_text("如果通过再开始", "通过再开始。"),
            Err("qualifiers_changed")
        );
        assert_eq!(
            validate_cleanup_text("正文", "```text\n正文\n```"),
            Err("empty_or_unexpected_response")
        );
        assert_eq!(
            validate_cleanup_text("正文", "{\"text\":\"正文\"}"),
            Err("empty_or_unexpected_response")
        );
    }
}
