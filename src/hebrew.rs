//! Hebrew in PDF text, OCR, and the UI. Keep stored text in logical order.
//! The viewer needs a visual order only where it paints an actual line.
use crate::model::PageTextChar;
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const FONT: &[u8] = include_bytes!("../vendor/fonts/FrankRuhlLibre-Regular.ttf");

pub(crate) fn is_hebrew(ch: char) -> bool {
    matches!(ch, '\u{0590}'..='\u{05ff}' | '\u{fb1d}'..='\u{fb4f}')
}

pub(crate) fn contains(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(is_hebrew)
}

pub(crate) fn is_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0591}'
            ..='\u{05bd}'
                | '\u{05bf}'
                | '\u{05c1}'
                | '\u{05c2}'
                | '\u{05c4}'
                | '\u{05c5}'
                | '\u{05c7}'
                | '\u{fb1e}'
    )
}

pub(crate) fn is_format(ch: char) -> bool {
    matches!(ch, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

pub(crate) fn rtl_first(text: &str) -> bool {
    text.chars()
        .find(|c| c.is_alphabetic() && !is_mark(*c))
        .is_some_and(is_hebrew)
}

/// Visual character index -> source character index, with combining marks
/// attached to their base. Applying the bidi algorithm to a physical RTL
/// line also recovers its logical runs (including embedded Latin and numbers).
pub(crate) fn resolved_order(line: &str, base: Option<Level>) -> (Vec<usize>, Vec<bool>) {
    order_with_levels(line, base, false)
}

fn order_with_levels(line: &str, base: Option<Level>, physical: bool) -> (Vec<usize>, Vec<bool>) {
    let bidi = BidiInfo::new(line, base);
    let mut order = Vec::with_capacity(line.chars().count());
    let mut directions = Vec::with_capacity(order.capacity());
    let mut start = 0;
    for para in &bidi.paragraphs {
        let mut levels = bidi.reordered_levels(para, para.range.clone());
        if physical && para.level.is_rtl() {
            // In x order, a Latin title followed by a dash and a section
            // number would absorb that number into the Latin run (UAX #9
            // rule W7). Keep the separated number with the Hebrew citation.
            for (i, ch) in line[para.range.clone()].char_indices() {
                if !matches!(ch, '—' | '–' | '|') {
                    continue;
                }
                let i = para.range.start + i;
                let after = &line[i + ch.len_utf8()..para.range.end];
                let digits = after.trim_start();
                if !digits.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    continue;
                }
                let end = para.range.end - digits.len();
                let before = &line[para.range.start..i];
                let start = para.range.start + before.trim_end().len();
                if start < i && end > i + ch.len_utf8() {
                    levels[start..end].fill(Level::rtl());
                }
            }
        }
        let mut cluster_levels = Vec::new();
        let mut clusters = Vec::new();
        for (offset, cluster) in line[para.range.clone()].grapheme_indices(true) {
            let end = start + cluster.chars().count();
            let level = levels[para.range.start + offset];
            cluster_levels.push(level);
            directions.resize(end, level.is_rtl());
            clusters.push(start..end);
            start = end;
        }
        for i in BidiInfo::reorder_visual(&cluster_levels) {
            order.extend(clusters[i].clone());
        }
    }
    (order, directions)
}

// egui does not apply Unicode bidirectional mirroring. In legal citations
// this matters in particular for (א), [1984] and nested subsection numbers.
const PAIRS: [(char, char); 6] = [
    ('(', ')'),
    ('[', ']'),
    ('{', '}'),
    ('<', '>'),
    ('«', '»'),
    ('‹', '›'),
];

pub(crate) fn display_char(ch: char, rtl: bool) -> char {
    if rtl
        && matches!(
            ch,
            '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '«' | '»' | '‹' | '›'
        )
    {
        for (a, b) in PAIRS {
            if ch == a {
                return b;
            }
            if ch == b {
                return a;
            }
        }
    }
    ch
}

pub(crate) fn visual_line(line: &str) -> std::borrow::Cow<'_, str> {
    if !contains(line) {
        return line.into();
    }
    let chars: Vec<_> = line.chars().collect();
    let (order, rtl) = resolved_order(line, None);
    order
        .into_iter()
        .map(|i| display_char(chars[i], rtl[i]))
        .collect::<String>()
        .into()
}

// PDFium may already have mirrored just one of the two brackets in a
// physical pair. Reconcile complete pairs for the bidi pass, leaving
// unpaired characters (including continuations on the next line) alone.
fn physical_brackets(line: &mut [char]) {
    for (open, close) in PAIRS {
        if open == '<' {
            continue;
        } // inequalities need not be paired
        let positions: Vec<_> = line
            .iter()
            .enumerate()
            .filter_map(|(i, &ch)| (ch == open || ch == close).then_some(i))
            .collect();
        if positions.is_empty() || positions.len() % 2 != 0 {
            continue;
        }
        let mut depth = 0i32;
        let balanced = positions.iter().all(|&i| {
            depth += if line[i] == open { 1 } else { -1 };
            depth >= 0
        }) && depth == 0;
        if balanced {
            continue;
        }
        for pair in positions.chunks_exact(2) {
            line[pair[0]] = open;
            line[pair[1]] = close;
        }
    }
}

/// Keep the familiar filename extension on the right of the tab. Only
/// display labels change; the real path and accessibility name stay logical.
pub(crate) fn file_label(name: &str) -> String {
    if contains(name)
        && let Some((stem, suffix)) = name.rsplit_once('.')
        && suffix.eq_ignore_ascii_case("pdf")
    {
        format!("{}.{suffix}", visual_line(stem))
    } else {
        visual_line(name).into_owned()
    }
}

/// PDFium can return RTL letters within each word but put the words
/// left-to-right. Recover physical order first, then use bidi levels, moving
/// glyph boxes with their characters. Do not guess at lines without geometry.
pub(crate) fn order_pdf_text(chars: &mut [PageTextChar], baselines: &[u8]) {
    let (mut page_hebrew, mut page_latin) = (0usize, 0usize);
    for c in chars
        .iter()
        .filter(|c| c.ch.is_alphabetic() && !is_mark(c.ch))
    {
        if is_hebrew(c.ch) {
            page_hebrew += 1;
        } else {
            page_latin += 1;
        }
    }
    let page_rtl = page_hebrew > page_latin;
    for (index, line) in chars.split_mut(|c| matches!(c.ch, '\r' | '\n')).enumerate() {
        if !line.iter().any(|c| is_hebrew(c.ch)) || line.len() < 2 {
            continue;
        }
        // Project onto the printed baseline before recovering word order.
        // Keep the original glyph rectangles for highlights and selection.
        let quarter_turns = baselines.get(index).copied().unwrap_or(0);
        let span = |r: crate::model::PdfRect| match quarter_turns {
            1 => (-r.top, -r.bottom),
            2 => (-r.right, -r.left),
            3 => (r.bottom, r.top),
            _ => (r.left, r.right),
        };
        let mut clusters: Vec<(f32, std::ops::Range<usize>)> = Vec::new();
        let mut usable = true;
        for (i, c) in line.iter().enumerate() {
            if (is_mark(c.ch) || is_format(c.ch))
                && let Some(last) = clusters.last_mut()
            {
                last.1.end += 1;
                continue;
            }
            let x = c
                .rect
                .map(span)
                .map(|(a, b)| (a + b) * 0.5)
                .filter(|x| x.is_finite());
            if x.is_none() && !c.ch.is_whitespace() && !is_format(c.ch) {
                usable = false;
                break;
            }
            clusters.push((x.unwrap_or(f32::NAN), i..i + 1));
        }
        if !usable || clusters.len() < 2 {
            continue;
        }
        // PDFium inserts zero-width spaces between separate text objects.
        // Its neighboring *characters* can be at the far ends of two RTL
        // words. Interpolate between the closest edges of the two *words*.
        let extent = |word: &[PageTextChar]| {
            word.iter().filter_map(|c| c.rect).map(span).fold(
                (f32::INFINITY, f32::NEG_INFINITY),
                |(left, right), (a, b)| (left.min(a), right.max(b)),
            )
        };
        let mut index = 0;
        while index < clusters.len() {
            if clusters[index].0.is_finite() {
                index += 1;
                continue;
            }
            let start = index;
            while index < clusters.len() && !clusters[index].0.is_finite() {
                index += 1;
            }
            let before = &line[..clusters[start].1.start];
            let after = &line[clusters[index - 1].1.end..];
            let left = before
                .rsplit(|c| c.ch.is_whitespace())
                .next()
                .unwrap_or_default();
            let right = after
                .split(|c| c.ch.is_whitespace())
                .next()
                .unwrap_or_default();
            let (a, b) = extent(left);
            let (c, d) = extent(right);
            let mid = if !a.is_finite() {
                -f32::MAX
            } else if !c.is_finite() {
                f32::MAX
            } else if a <= c {
                (b + c) * 0.5
            } else {
                (a + d) * 0.5
            };
            for item in &mut clusters[start..index] {
                item.0 = mid;
            }
        }
        let letter = |i: usize| matches!(line[i].ch, 'א'..='ת');
        if quarter_turns != 0 {
            // Some older OCR layers draw glyphs with an upside-down text
            // matrix over an upright scan. PDFium still returns the letters
            // of each Hebrew word in reading order. Check the direction of
            // those runs before trusting the sign of the reported axis.
            // Do not infer direction from the gaps between separate words.
            let (mut along, mut against) = (0_usize, 0_usize);
            for pair in clusters.windows(2) {
                let [(a, first), (b, second)] = pair else {
                    continue;
                };
                if letter(first.start) && letter(second.start) {
                    along += usize::from(b < a);
                    against += usize::from(b > a);
                }
            }
            if against > 2 * along {
                for (position, _) in &mut clusters {
                    *position = -*position;
                }
            }
        }
        // A superscript or a synthesized space can overlap the middle of
        // another word. Give the letters of an intact word one sorting
        // position, preserving their physical order and individual boxes.
        let count = clusters.len();
        for word in clusters.chunk_by_mut(|a, b| letter(a.1.start) && letter(b.1.start)) {
            if word.len() < 2 || word.len() == count {
                continue;
            }
            word.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mid = (word[0].0 + word[word.len() - 1].0) * 0.5;
            for (position, _) in word {
                *position = mid;
            }
        }
        clusters.sort_by(|a, b| a.0.total_cmp(&b.0));
        if clusters.first().unwrap().0 == clusters.last().unwrap().0 {
            continue;
        }
        let physical: Vec<_> = clusters.into_iter().flat_map(|(_, r)| r).collect();
        let mut glyphs: Vec<_> = physical.iter().map(|&i| line[i].ch).collect();
        physical_brackets(&mut glyphs);
        let mut depth = 0usize;
        let (mut rtl, mut ltr) = (0usize, 0usize);
        for &ch in &glyphs {
            if matches!(ch, '(' | '[' | '{') {
                depth += 1;
            }
            if matches!(ch, ')' | ']' | '}') {
                depth = depth.saturating_sub(1);
            }
            if depth == 0 && ch.is_alphabetic() && !is_mark(ch) {
                if is_hebrew(ch) {
                    rtl += 1;
                } else {
                    ltr += 1;
                }
            }
        }
        let right_hebrew = glyphs
            .iter()
            .rev()
            .find(|c| c.is_alphabetic() && !is_mark(**c))
            .is_some_and(|c| is_hebrew(*c));
        let is_rtl = rtl >= ltr || (page_rtl && rtl > 0 && right_hebrew);
        let base = if is_rtl { Level::rtl() } else { Level::ltr() };
        let text: String = glyphs.iter().collect();
        let (order, directions) = order_with_levels(&text, Some(base), true);
        let original = line.to_vec();
        for (c, idx) in line.iter_mut().zip(order) {
            *c = original[physical[idx]].clone();
            c.ch = display_char(glyphs[idx], directions[idx]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PdfRect;

    #[test]
    fn mixed_direction_keeps_numbers_and_english_readable() {
        assert_eq!(visual_line("סעיף 123 לחוק"), "קוחל 123 ףיעס");
        assert_eq!(visual_line("Law 12 סעיף"), "Law 12 ףיעס");
        assert_eq!(visual_line("בֵּית"), "תיבֵּ");
        assert_eq!(visual_line("סעיף 12(א) לחוק"), "קוחל (א)12 ףיעס");
        assert_eq!(
            visual_line("Article 4 (בית המשפט)"),
            "Article 4 (טפשמה תיב)"
        );
        assert!(rtl_first("12. בית המשפט"));
        assert!(!rtl_first("Law 12"));
    }

    #[test]
    fn citations_in_real_pdfs_preserve_subsection_numbers_and_mixed_titles() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/ocr/hebrew-citations.pdf");
        let pdf = crate::pdf_backend::PdfEngine::new().unwrap();
        let actual = pdf.load_page_text(&path, 0).unwrap();
        let chars = pdf.load_page_text_chars(&path, 0).unwrap();
        assert_eq!(chars.iter().map(|c| c.ch).collect::<String>(), actual);
        assert_eq!(
            actual.lines().collect::<Vec<_>>(),
            [
                "סעיף 12(א) לחוק החוזים",
                "בית (המשפט) העליון",
                "בתיק 1234/25 (2026) הוחלט",
                "סעיף 15(ב)(2)",
                "סעיף 12 — Civil Rights Act",
                "Article 4 (בית המשפט)",
                "בג״ץ 1234/25 – פסק דין",
                "הסכם פשרה – ע״א 146/97",
                "א. הסדר בין 2 הצדדים",
                "חקיקה (חוק בתי המשפט) [1984]"
            ]
        );
    }

    #[test]
    fn upside_down_ocr_matrices_and_genuinely_rotated_pages_keep_citations() {
        // The same angle can mean an upright OCR layer or rotated content.
        // Spaces synthesized by PDFium need not have a glyph box.
        for (angle, dx, dy) in [
            (2, 1., 0.),
            (2, -1., 0.),
            (1, 0., -1.),
            (3, 0., 1.),
            (0, 1., 0.),
        ] {
            let mut chars = "25 סעיף"
                .chars()
                .zip([10., 20., 30., 70., 60., 50., 40.])
                .map(|(ch, distance)| {
                    let x = 100. + distance * dx;
                    let y = 100. + distance * dy;
                    PageTextChar {
                        ch,
                        rect: (ch != ' ').then(|| PdfRect::new(x, y, x + 8., y + 8.)),
                        font_size: None,
                        bold: false,
                        italic: false,
                    }
                })
                .collect::<Vec<_>>();
            let original = chars.clone();
            order_pdf_text(&mut chars, &[angle]);
            assert_eq!(chars.iter().map(|c| c.ch).collect::<String>(), "סעיף 25");
            for (glyph, original_index) in chars.iter().zip([3, 4, 5, 6, 2, 0, 1]) {
                assert_eq!(glyph.rect, original[original_index].rect);
            }
        }
    }

    #[test]
    fn overlapping_spaces_and_footnote_markers_do_not_split_words() {
        for separator in [' ', '*'] {
            let mut chars = format!("דין{separator}פסק")
                .chars()
                .zip([30., 20., 10., 56., 70., 60., 50.])
                .map(|(ch, x)| PageTextChar {
                    ch,
                    rect: Some(PdfRect::new(x, 5., x + 8., 15.)),
                    font_size: None,
                    bold: false,
                    italic: false,
                })
                .collect::<Vec<_>>();
            order_pdf_text(&mut chars, &[0]);
            assert_eq!(
                chars.iter().map(|c| c.ch).collect::<String>(),
                format!("פסק{separator}דין")
            );
            assert_eq!(chars[0].rect.unwrap().left, 70.);
            assert_eq!(chars[2].rect.unwrap().left, 50.);
        }
    }

    #[test]
    fn pdfium_hybrid_order_reorders_words_and_their_boxes() {
        let mut glyphs = "דין פסק"
            .chars()
            .zip([30., 20., 10., 40., 70., 60., 50.])
            .map(|(ch, x)| PageTextChar {
                ch,
                rect: Some(PdfRect::new(x, 5., x + 8., 15.)),
                font_size: None,
                bold: false,
                italic: false,
            })
            .collect::<Vec<_>>();
        order_pdf_text(&mut glyphs, &[]);
        assert_eq!(glyphs.iter().map(|c| c.ch).collect::<String>(), "פסק דין");
        assert_eq!(glyphs[0].rect.unwrap().left, 70.);
        assert_eq!(glyphs[6].rect.unwrap().left, 10.);
        let again = glyphs.clone();
        order_pdf_text(&mut glyphs, &[]);
        assert_eq!(glyphs.iter().map(|c| c.ch).collect::<String>(), "פסק דין");
        assert_eq!(glyphs[0].rect, again[0].rect);
    }
}
