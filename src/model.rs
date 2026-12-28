use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Select,
    Marker,
    TextBox,
    Signature,
}

impl Tool {
    pub const ALL: [Tool; 4] = [Tool::Select, Tool::Marker, Tool::TextBox, Tool::Signature];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Marker => "Marker",
            Tool::TextBox => "Text box",
            Tool::Signature => "E-sign",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Tool::Select => "Select text and annotations (V)",
            Tool::Marker => "Highlight or underline text (M)",
            Tool::TextBox => "Add a text box (T)",
            Tool::Signature => "Draw an electronic signature (S)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PdfRect {
    pub left: f32,
    pub bottom: f32,
    pub right: f32,
    pub top: f32,
}

impl PdfRect {
    pub fn new(mut left: f32, mut bottom: f32, mut right: f32, mut top: f32) -> Self {
        if left > right {
            std::mem::swap(&mut left, &mut right);
        }
        if bottom > top {
            std::mem::swap(&mut bottom, &mut top);
        }

        Self {
            left,
            bottom,
            right,
            top,
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.top - self.bottom).max(0.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationKind {
    Marker {
        color_rgb: [f32; 3],
        opacity: f32,
        style: MarkerStyle,
    },
    TextBox {
        text: String,
        font_size: f32,
        color_rgb: [f32; 3],
    },
    Comment {
        id: String,
        text: String,
        /// Display name stored in the PDF's standard `/T` author field.
        #[serde(default)]
        author: String,
        /// Stable local profile identity. A display-name edit must never
        /// rename another reader's comments, including anonymous old files.
        #[serde(default)]
        author_id: String,
        color_rgb: [f32; 3],
        created_at: String,
        updated_at: String,
        /// The point on the page text the comment refers to, in PDF
        /// coordinates. The annotation's `rect` is the margin card; a dotted
        /// leader connects this anchor to that card.
        anchor: (f32, f32),
    },
    Signature {
        signer: String,
        signed_at: String,
        strokes: Vec<Vec<(f32, f32)>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkerStyle {
    Highlight,
    Underline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorAnnotation {
    pub page_index: usize,
    pub rect: PdfRect,
    pub kind: AnnotationKind,
}

/// A read-only mark made by another PDF application. It is deliberately not
/// an `EditorAnnotation`, so saving LawPDF edits cannot rewrite or claim it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignAnnotationKind {
    Highlight,
    Underline,
    Squiggly,
    StrikeOut,
    Comment,
    TextBox,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForeignAnnotation {
    pub page_index: usize,
    pub rects: Vec<PdfRect>,
    /// True only when every markup quadrilateral was usable, not when the
    /// navigation rectangle was used as a fallback.
    pub precise_text_geometry: bool,
    pub kind: ForeignAnnotationKind,
    pub text: String,
    pub author: String,
    pub color_rgb: [f32; 3],
    pub key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocumentCommentSource {
    Embedded,
    /// An editable LawPDF annotation; human ownership is determined by
    /// `author_id`, not by the application that wrote it.
    Mine,
}

/// A PDF note and its source geometry, loaded only on demand for Review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentComment {
    pub page_index: usize,
    pub anchor: (f32, f32),
    /// Text-markup bounds when present, otherwise the annotation rectangle.
    /// Coordinates use the same rotation-corrected space as editor annotations.
    pub rect: PdfRect,
    pub text: String,
    pub author: Option<String>,
    pub author_id: Option<String>,
    /// The original PDF color. Review may display a per-author color without
    /// modifying another reader's annotation in the source file.
    pub color_rgb: [f32; 3],
    pub source: DocumentCommentSource,
    pub is_reply: bool,
    pub reply_to: Option<String>,
    pub key: String,
}

impl DocumentComment {
    pub fn from_editor_annotation(annotation: &EditorAnnotation) -> Option<Self> {
        let AnnotationKind::Comment {
            id,
            text,
            author,
            author_id,
            anchor,
            color_rgb,
            ..
        } = &annotation.kind
        else {
            return None;
        };
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        Some(Self {
            page_index: annotation.page_index,
            anchor: *anchor,
            rect: PdfRect::new(anchor.0, anchor.1, anchor.0, anchor.1),
            text: text.to_owned(),
            author: (!author.trim().is_empty()).then(|| author.clone()),
            author_id: (!author_id.is_empty()).then(|| author_id.clone()),
            color_rgb: *color_rgb,
            source: DocumentCommentSource::Mine,
            is_reply: false,
            reply_to: None,
            key: format!("mine-{id}"),
        })
    }

    pub fn is_owned_by(&self, author_id: &str) -> bool {
        !author_id.is_empty() && self.author_id.as_deref() == Some(author_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageInfo {
    pub width: f32,
    pub height: f32,
    pub footnote_divider_y_from_top: Option<f32>,
    pub coord_offset_left: f32,
    pub coord_offset_bottom: f32,
    pub path_object_rects: Vec<PdfRect>,
    pub image_object_rects: Vec<PdfRect>,
    pub thin_horizontal_object_rects: Vec<PdfRect>,
    pub thin_vertical_object_rects: Vec<PdfRect>,
    pub vector_horizontal_rule_rects: Vec<PdfRect>,
    pub vector_vertical_rule_rects: Vec<PdfRect>,
    pub vector_ruled_cell_rects: Vec<PdfRect>,
}

impl PageInfo {
    #[cfg(test)]
    pub fn new(width: f32, height: f32) -> Self {
        Self {
            width,
            height,
            footnote_divider_y_from_top: None,
            coord_offset_left: 0.0,
            coord_offset_bottom: 0.0,
            path_object_rects: Vec::new(),
            image_object_rects: Vec::new(),
            thin_horizontal_object_rects: Vec::new(),
            thin_vertical_object_rects: Vec::new(),
            vector_horizontal_rule_rects: Vec::new(),
            vector_vertical_rule_rects: Vec::new(),
            vector_ruled_cell_rects: Vec::new(),
        }
    }

    pub fn with_footnote_divider_y_from_top(
        width: f32,
        height: f32,
        footnote_divider_y_from_top: Option<f32>,
    ) -> Self {
        Self {
            width,
            height,
            footnote_divider_y_from_top,
            coord_offset_left: 0.0,
            coord_offset_bottom: 0.0,
            path_object_rects: Vec::new(),
            image_object_rects: Vec::new(),
            thin_horizontal_object_rects: Vec::new(),
            thin_vertical_object_rects: Vec::new(),
            vector_horizontal_rule_rects: Vec::new(),
            vector_vertical_rule_rects: Vec::new(),
            vector_ruled_cell_rects: Vec::new(),
        }
    }

    pub fn with_coordinate_offset(mut self, left: f32, bottom: f32) -> Self {
        self.coord_offset_left = left;
        self.coord_offset_bottom = bottom;
        self
    }

    pub fn with_page_object_rects(
        mut self,
        path_object_rects: Vec<PdfRect>,
        image_object_rects: Vec<PdfRect>,
        thin_horizontal_object_rects: Vec<PdfRect>,
        thin_vertical_object_rects: Vec<PdfRect>,
    ) -> Self {
        self.path_object_rects = path_object_rects;
        self.image_object_rects = image_object_rects;
        self.thin_horizontal_object_rects = thin_horizontal_object_rects;
        self.thin_vertical_object_rects = thin_vertical_object_rects;
        self
    }

    pub fn with_vector_rule_geometry(
        mut self,
        horizontal_rules: Vec<PdfRect>,
        vertical_rules: Vec<PdfRect>,
        ruled_cells: Vec<PdfRect>,
    ) -> Self {
        self.vector_horizontal_rule_rects = horizontal_rules;
        self.vector_vertical_rule_rects = vertical_rules;
        self.vector_ruled_cell_rects = ruled_cells;
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageTextChar {
    pub ch: char,
    pub rect: Option<PdfRect>,
    pub font_size: Option<f32>,
    pub bold: bool,
    pub italic: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageLink {
    pub rect: PdfRect,
    pub url: String,
    /// Zero-based page for an internal PDF destination, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_page: Option<usize>,
    /// Distance from the top of the rotated, cropped page, if supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_fraction: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfOutlineItem {
    pub title: String,
    pub page_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_fraction: Option<f32>,
    pub level: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfNavigation {
    pub links: Vec<Vec<PageLink>>,
    pub outline: Vec<PdfOutlineItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedDocument {
    pub path: PathBuf,
    pub title: String,
    pub page_count: usize,
    pub pages: Vec<PageInfo>,
    pub native_text: Vec<String>,
    pub native_text_loaded: Vec<bool>,
    /// Share immutable glyph buffers between live tabs, Review jobs and snapshots.
    /// Replacing a page never mutates a snapshot held by a reader.
    pub text_chars: Vec<Option<std::sync::Arc<[PageTextChar]>>>,
    pub links: Vec<Vec<PageLink>>,
    pub links_loaded: bool,
    /// Fast-opening mode keeps opening, searching, and rendering responsive by
    /// deferring expensive page-layout analysis until Review Mode needs it.
    pub optimized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedPage {
    pub page_index: usize,
    pub width: usize,
    pub height: usize,
    #[serde(skip)]
    pub rgba: crate::page_pixels::PagePixels,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchSource {
    NativeText,
    OcrText,
    ReviewText,
}

impl SearchSource {
    pub fn label(self) -> &'static str {
        match self {
            SearchSource::NativeText => "PDF",
            SearchSource::OcrText => "OCR",
            SearchSource::ReviewText => "Review",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub page_index: usize,
    pub source: SearchSource,
    pub match_start: usize,
    pub match_end: usize,
    pub snippet: String,
    pub snippet_match: std::ops::Range<usize>,
    pub block_index: Option<usize>,
}

/// Boxes use fractions of the displayed page, with a bottom-left origin.
/// Byte offsets refer to the exact logical UTF-8 string, never its folded copy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OcrWord {
    pub start: usize,
    pub end: usize,
    pub bounds: PdfRect,
}

impl OcrWord {
    pub fn from_pixels(
        range: std::ops::Range<usize>,
        [x, y, w, h]: [f32; 4],
        (width, height): (f32, f32),
    ) -> Option<Self> {
        if range.is_empty()
            || ![x, y, w, h, width, height].iter().all(|v| v.is_finite())
            || width <= 0.
            || height <= 0.
            || w <= 0.
            || h <= 0.
        {
            return None;
        }
        let bounds = PdfRect::new(
            (x / width).clamp(0., 1.),
            (1. - (y + h) / height).clamp(0., 1.),
            ((x + w) / width).clamp(0., 1.),
            (1. - y / height).clamp(0., 1.),
        );
        (bounds.width() > 0. && bounds.height() > 0.).then_some(Self {
            start: range.start,
            end: range.end,
            bounds,
        })
    }

    pub fn page_rect(&self, width: f32, height: f32) -> PdfRect {
        let r = self.bounds;
        PdfRect::new(
            r.left * width,
            r.bottom * height,
            r.right * width,
            r.top * height,
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OcrPage {
    pub text: std::sync::Arc<str>,
    #[serde(default, skip_serializing_if = "slice_empty")]
    pub words: std::sync::Arc<[OcrWord]>,
    #[serde(default)]
    pub bilingual: bool,
}

fn slice_empty(words: &[OcrWord]) -> bool {
    words.is_empty()
}

impl From<String> for OcrPage {
    fn from(text: String) -> Self {
        Self {
            text: text.into(),
            ..Default::default()
        }
    }
}

impl From<&str> for OcrPage {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            ..Default::default()
        }
    }
}

impl std::ops::Deref for OcrPage {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl OcrPage {
    pub fn valid_words(&self) -> bool {
        let mut end = 0;
        for word in &self.words[..] {
            let r = word.bounds;
            if word.start < end
                || word.start >= word.end
                || self.text.get(word.start..word.end).is_none()
                || !(0. <= r.left
                    && r.left < r.right
                    && r.right <= 1.
                    && 0. <= r.bottom
                    && r.bottom < r.top
                    && r.top <= 1.)
            {
                return false;
            }
            end = word.end;
        }
        true
    }
}

#[derive(Debug, Clone)]
pub enum OcrPageState {
    Idle,
    Pending,
    Running,
    Empty,
    Done(OcrPage),
    Failed(String),
}

impl OcrPageState {
    pub fn text(&self) -> Option<&str> {
        self.page().map(|page| &*page.text)
    }

    pub fn page(&self) -> Option<&OcrPage> {
        match self {
            OcrPageState::Done(page) if !page.trim().is_empty() => Some(page),
            _ => None,
        }
    }

    pub fn label(&self) -> String {
        match self {
            OcrPageState::Idle => "idle".to_owned(),
            OcrPageState::Pending => "pending".to_owned(),
            OcrPageState::Running => "running".to_owned(),
            OcrPageState::Empty => "no text found".to_owned(),
            OcrPageState::Done(_) => "done".to_owned(),
            OcrPageState::Failed(err) => format!("failed: {err}"),
        }
    }
}
