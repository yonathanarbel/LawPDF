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
pub(crate) fn line_order(line: &str, base: Option<Level>) -> Vec<usize> {
    let bidi = BidiInfo::new(line, base);
    let mut order = Vec::with_capacity(line.chars().count());
    let mut start = 0;
    for para in &bidi.paragraphs {
        let mut levels = Vec::new();
        let mut clusters = Vec::new();
        for (offset, cluster) in line[para.range.clone()].grapheme_indices(true) {
            let end = start + cluster.chars().count();
            levels.push(bidi.levels[para.range.start + offset]);
            clusters.push(start..end);
            start = end;
        }
        for index in BidiInfo::reorder_visual(&levels) {
            order.extend(clusters[index].clone());
        }
    }
    order
}

pub(crate) fn visual_line(line: &str) -> std::borrow::Cow<'_, str> {
    if !contains(line) {
        return line.into();
    }
    let chars: Vec<_> = line.chars().collect();
    line_order(line, None)
        .into_iter()
        .map(|i| chars[i])
        .collect::<String>()
        .into()
}

/// PDFium can return RTL letters within each word but put the words
/// left-to-right. Recover physical order first, then use bidi levels, moving
/// glyph boxes with their characters. Do not guess at lines without geometry.
pub(crate) fn order_pdf_text(chars: &mut [PageTextChar]) {
    for line in chars.split_mut(|c| matches!(c.ch, '\r' | '\n')) {
        if !line.iter().any(|c| is_hebrew(c.ch)) || line.len() < 2 {
            continue;
        }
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
                .map(|r| (r.left + r.right) * 0.5)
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
            word.iter()
                .filter_map(|c| c.rect)
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(left, right), r| {
                    (left.min(r.left), right.max(r.right))
                })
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
        clusters.sort_by(|a, b| a.0.total_cmp(&b.0));
        if clusters.first().unwrap().0 == clusters.last().unwrap().0 {
            continue;
        }
        let physical: Vec<_> = clusters.into_iter().flat_map(|(_, r)| r).collect();
        let text: String = physical.iter().map(|&i| line[i].ch).collect();
        let rtl = text
            .chars()
            .filter(|c| is_hebrew(*c) && c.is_alphabetic())
            .count();
        let ltr = text
            .chars()
            .filter(|c| !is_hebrew(*c) && c.is_alphabetic())
            .count();
        let base = if rtl >= ltr {
            Level::rtl()
        } else {
            Level::ltr()
        };
        let original = line.to_vec();
        for (c, idx) in line.iter_mut().zip(line_order(&text, Some(base))) {
            *c = original[physical[idx]].clone();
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
        assert!(rtl_first("12. בית המשפט"));
        assert!(!rtl_first("Law 12"));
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
        order_pdf_text(&mut glyphs);
        assert_eq!(glyphs.iter().map(|c| c.ch).collect::<String>(), "פסק דין");
        assert_eq!(glyphs[0].rect.unwrap().left, 70.);
        assert_eq!(glyphs[6].rect.unwrap().left, 10.);
        let again = glyphs.clone();
        order_pdf_text(&mut glyphs);
        assert_eq!(glyphs.iter().map(|c| c.ch).collect::<String>(), "פסק דין");
        assert_eq!(glyphs[0].rect, again[0].rect);
    }
}
