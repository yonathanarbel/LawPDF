use std::ops::Range;

/// Case-insensitive matches expressed as byte ranges in the original text.
pub fn match_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    if text.is_ascii() && query.is_ascii() {
        return text
            .to_ascii_lowercase()
            .match_indices(&query.to_ascii_lowercase())
            .map(|(start, value)| start..start + value.len())
            .collect();
    }
    if crate::hebrew::contains(query) {
        return hebrew_ranges(text, query);
    }
    let needle = query
        .chars()
        .flat_map(char::to_lowercase)
        .collect::<String>();
    let mut folded = String::with_capacity(text.len());
    let mut boundaries = vec![(0, 0)];
    for (start, ch) in text.char_indices() {
        folded.extend(ch.to_lowercase());
        boundaries.push((folded.len(), start + ch.len_utf8()));
    }
    folded
        .match_indices(&needle)
        .map(|(start, value)| {
            let first = boundaries.partition_point(|(offset, _)| *offset <= start) - 1;
            let last = boundaries.partition_point(|(offset, _)| *offset < start + value.len());
            boundaries[first].1..boundaries[last].1
        })
        .collect()
}

/// Fold Hebrew spelling and layout differences without rewriting the source:
/// both the sidebar and PDF highlights need exact UTF-8 offsets. Isolated
/// format controls and vowels must not produce zero-length matches.
fn hebrew_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    use crate::hebrew::{is_format, is_mark};
    use unicode_normalization::char::decompose_compatible;

    #[derive(Clone, Copy)]
    struct Offset {
        folded: usize,
        start: usize,
        end: usize,
    }

    fn fold(input: &str, mut offsets: Option<&mut Vec<Offset>>) -> String {
        let mut result = String::with_capacity(input.len());
        for (start, ch) in input.char_indices() {
            let end = start + ch.len_utf8();
            if is_format(ch) {
                continue;
            }
            let mut emit = |c: char| {
                if is_mark(c) {
                    if let Some(last) = offsets.as_deref_mut().and_then(|v| v.last_mut()) {
                        last.end = end;
                    }
                    return;
                }
                let c = match c {
                    '״' | '“' | '”' | '„' => '"',
                    '׳' | '‘' | '’' | '‛' => '\'',
                    '־' | '-' | '‐' | '‑' | '–' => ' ',
                    c if c.is_whitespace() => ' ',
                    _ => c,
                };
                if c == ' ' && result.ends_with(' ') {
                    return;
                }
                if let Some(offsets) = offsets.as_deref_mut() {
                    offsets.push(Offset {
                        folded: result.len(),
                        start,
                        end,
                    });
                }
                result.extend(c.to_lowercase());
            };
            if matches!(ch, '\u{fb1d}'..='\u{fb4f}') {
                decompose_compatible(ch, &mut emit);
            } else {
                emit(ch);
            }
        }
        result
    }

    if !crate::hebrew::contains(text) {
        return vec![];
    }
    let folded_query = fold(query, None);
    let needle = folded_query.trim();
    if needle.is_empty() {
        return vec![];
    }
    let mut offsets = Vec::with_capacity(text.len() / 2);
    let haystack = fold(text, Some(&mut offsets));
    let mut ranges = Vec::new();
    for (i, matched) in haystack.match_indices(needle) {
        let a = offsets.partition_point(|o| o.folded <= i) - 1;
        let b = offsets.partition_point(|o| o.folded < i + matched.len()) - 1;
        let range = offsets[a].start..offsets[b].end;
        if ranges.last() != Some(&range) {
            ranges.push(range);
        }
    }
    ranges
}

/// Bound context by characters without rescanning or copying the whole page per hit.
pub fn snippet_with_match(
    text: &str,
    range: Range<usize>,
    context_chars: usize,
) -> (String, Range<usize>) {
    let left = text[..range.start]
        .char_indices()
        .rev()
        .take(context_chars)
        .last()
        .map_or(range.start, |(offset, _)| offset);
    let right = text[range.end..]
        .char_indices()
        .nth(context_chars)
        .map_or(text.len(), |(offset, _)| range.end + offset);
    let mut result = String::new();
    if left > 0 {
        result.push('…');
    }
    let before = &text[left..range.start];
    let after = &text[range.end..right];
    let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let prefix = words(before);
    result.push_str(&prefix);
    if !prefix.is_empty() && before.ends_with(char::is_whitespace) {
        result.push(' ');
    }
    let start = result.len();
    result.push_str(&words(&text[range]));
    let matched = start..result.len();
    let suffix = words(after);
    if !suffix.is_empty() && after.starts_with(char::is_whitespace) {
        result.push(' ');
    }
    result.push_str(&suffix);
    if right < text.len() {
        result.push('…');
    }
    (result, matched)
}

#[cfg(test)]
fn snippet(text: &str, range: Range<usize>, context_chars: usize) -> String {
    snippet_with_match(text, range, context_chars).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_emphasis_identifies_the_actual_repeat_after_whitespace_folding() {
        let text = "漢法   LAW\nlaw\tÅ";
        let range = match_ranges(text, "law").pop().unwrap();
        let (snippet, found) = snippet_with_match(text, range, 40);
        assert_eq!(snippet, "漢法 LAW law Å");
        assert_eq!(&snippet[found], "law");
    }

    #[test]
    fn unicode_matches_keep_original_offsets_and_case() {
        let text = "İ ÉCOLE éCoLe 漢字";
        let ranges = match_ranges(text, "école");
        assert_eq!(
            ranges.iter().map(|r| &text[r.clone()]).collect::<Vec<_>>(),
            ["ÉCOLE", "éCoLe"]
        );
        assert_eq!(&text[match_ranges(text, "i")[0].clone()], "İ");
        assert_eq!(&text[match_ranges(text, "漢字")[0].clone()], "漢字");
        assert!(match_ranges(text, "").is_empty());
    }

    #[test]
    fn ascii_search_preserves_nonoverlapping_match_order() {
        assert_eq!(match_ranges("LAW law lawful", "LaW"), [0..3, 4..7, 8..11]);
        assert_eq!(match_ranges("aaaa", "aa"), [0..2, 2..4]);
    }

    #[test]
    fn snippets_stay_bounded_at_multibyte_boundaries() {
        let text = format!("{}ÉCOLE{}", "界".repeat(10_000), "é".repeat(10_000));
        let found = match_ranges(&text, "école").remove(0);
        let result = snippet(&text, found, 24);
        assert_eq!(
            result,
            format!("…{}ÉCOLE{}…", "界".repeat(24), "é".repeat(24))
        );
        assert_eq!(snippet("a law b", 2..5, 42), "a law b");
    }
}

#[cfg(test)]
mod hebrew_tests {
    use super::*;

    #[test]
    fn vowels_cantillation_and_direction_controls_keep_exact_source_ranges() {
        let text = "12 § בֵּית\u{200f}־הַמִּשְׁפָּט הָעֶלְיוֹן. בית\r\nהמשפט";
        let ranges = match_ranges(text, "בית המשפט");
        assert_eq!(ranges.len(), 2);
        assert_eq!(&text[ranges[0].clone()], "בֵּית\u{200f}־הַמִּשְׁפָּט");
        assert_eq!(&text[ranges[1].clone()], "בית\r\nהמשפט");
        let (snippet, marked) = snippet_with_match(text, ranges[1].clone(), 4);
        assert_eq!(&snippet[marked], "בית המשפט");
        assert_eq!(
            match_ranges("בית המשפט", "בֵּית-הַמִּשְׁפָּט"),
            [0.."בית המשפט".len()]
        );
        assert!(match_ranges(text, "\u{05b0}\u{200e}").is_empty());
    }

    #[test]
    fn hebrew_legal_abbreviations_and_presentation_forms() {
        let text = "בג״ץ בג\"ץ בג”ץ, ר' ר׳ ר’ שָׁלוֹם";
        assert_eq!(match_ranges(text, "בג\"ץ").len(), 3);
        assert_eq!(match_ranges(text, "ר׳").len(), 3);
        let range = match_ranges(text, "שלום").remove(0);
        assert_eq!(&text[range], "שָׁלוֹם");
        assert!(match_ranges("רב", "בר").is_empty());
        assert_eq!(
            match_ranges("סעיף 12 (Civil LAW)", "סעיף 12 (civil law)").len(),
            1
        );
    }
}
