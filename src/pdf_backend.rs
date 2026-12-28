use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result, anyhow};
use image::RgbaImage;
use lopdf::{
    Dictionary, Document, Object, ObjectId, Stream, StringFormat,
    content::{Content, Operation},
    dictionary,
};
use pdfium_render::prelude::*;

use crate::model::{
    AnnotationKind, DocumentComment, DocumentCommentSource, EditorAnnotation, LoadedDocument,
    MarkerStyle, OcrPage, PageInfo, PageLink, PageTextChar, PdfNavigation, PdfRect, RenderedPage,
};
use crate::performance_cache::{CachedDocumentMetadata, PerformanceCache};

mod foreign_annotations;
mod navigation;
mod ocr_font;
mod watermarks;
pub use foreign_annotations::load_foreign_annotations_checked;

#[cfg(not(test))]
pub use crate::native_process::PdfEngine;
#[cfg(test)]
pub type PdfEngine = NativePdfEngine;

pub(crate) const MAX_PAGE_PIXELS: usize = 16_000_000;

pub struct NativePdfEngine {
    pdfium: &'static Pdfium,
    open_documents: RefCell<VecDeque<OpenPdfDocument>>,
    performance_cache: PerformanceCache,
    editor_performance_cache: PerformanceCache,
}

struct OpenPdfDocument {
    path: PathBuf,
    document: PdfDocument<'static>,
    editor_annotation_indices: HashMap<usize, Vec<usize>>,
    watermarks: watermarks::Watermarks,
}

struct AnnotationVisibilityGuard<'a>(Vec<(PdfPageAnnotation<'a>, bool)>);

impl AnnotationVisibilityGuard<'_> {
    fn restore(&mut self) -> Result<()> {
        for (annotation, was_hidden) in &mut self.0 {
            annotation.set_is_hidden(*was_hidden)?;
        }
        self.0.clear();
        Ok(())
    }
}

impl Drop for AnnotationVisibilityGuard<'_> {
    fn drop(&mut self) {
        // Restore on error paths too, before the cached document is reused.
        for (annotation, was_hidden) in &mut self.0 {
            let _ = annotation.set_is_hidden(*was_hidden);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RenderQuality {
    Crisp,
    Fast,
    Print,
}

/// RGB page raster for LiquidVision (LmV tier), plus page size in points.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct VisionPage {
    #[serde(skip)]
    pub rgb: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub page_width_pts: f64,
    pub page_height_pts: f64,
}

const OPEN_DOCUMENT_CACHE_CAP: usize = 3;
static PDFIUM: OnceLock<Result<&'static Pdfium, String>> = OnceLock::new();
// pdfium-render 0.8's `sync` feature locks library *lifetimes*, not individual
// calls through a shared instance. Our process-wide instance therefore needs
// an operation lock too, including document destruction on worker teardown.
static PDFIUM_ACCESS: Mutex<()> = Mutex::new(());

fn lock_pdfium() -> MutexGuard<'static, ()> {
    PDFIUM_ACCESS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

impl Drop for NativePdfEngine {
    fn drop(&mut self) {
        let _native_access = lock_pdfium();
        self.open_documents.get_mut().clear();
    }
}

pub const LAWPDF_COMMENT_ID_PREFIX: &str = "LawPDF-comment-";
const LAWPDF_WIDE_FOOTNOTE_DIVIDERS_ENV: &str = "LAWPDF_WIDE_FOOTNOTE_DIVIDERS";

impl NativePdfEngine {
    pub fn new() -> Result<Self> {
        let _native_access = lock_pdfium();
        let pdfium = PDFIUM
            .get_or_init(|| {
                bind_pdfium()
                    .map(Pdfium::new)
                    .map(|pdfium| Box::leak(Box::new(pdfium)) as &'static Pdfium)
                    .map_err(|error| format!("{error:#}"))
            })
            .as_ref()
            .copied()
            .map_err(|error| anyhow!(error.clone()))?;

        Ok(Self {
            pdfium,
            open_documents: RefCell::new(VecDeque::new()),
            performance_cache: PerformanceCache::new(),
            editor_performance_cache: PerformanceCache::new().for_editor(),
        })
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn warm_standard_fonts(&self) -> Result<()> {
        // The first standard font can trigger a process-wide scan of macOS font
        // folders. Use an empty in-memory document, without reading a user's PDF.
        let _native_access = lock_pdfium();
        let mut document = self.pdfium.create_new_pdf()?;
        document.fonts_mut().helvetica();
        Ok(())
    }

    pub fn load_document_adaptive(
        &self,
        path: &Path,
        optimize_large_documents: bool,
    ) -> Result<LoadedDocument> {
        if !optimize_large_documents {
            return self.load_document(path);
        }

        self.load_document_optimized(path)
    }

    fn load_document_optimized(&self, path: &Path) -> Result<LoadedDocument> {
        if let Some(cached) = self.performance_cache.load_document_metadata(path, true) {
            return Ok(self.optimized_document_from_metadata(path, cached));
        }

        let metadata = self.with_open_document(path, |document| {
            let page_count = document.pages().len() as usize;
            let mut pages = Vec::with_capacity(page_count);
            for page_index in 0..page_count {
                // Optimized metadata contains only the displayed page dimensions:
                // vectors and footnote dividers are loaded later. PDFium can read
                // these dimensions by index without loading each page's contents.
                let dimensions = document
                    .pages()
                    .page_size(page_index as u16)
                    .ok()
                    .map(|size| (size.width().value, size.height().value))
                    .filter(|(width, height)| {
                        width.is_finite() && height.is_finite() && *width > 0.0 && *height > 0.0
                    });
                let (width, height) = if let Some(dimensions) = dimensions {
                    dimensions
                } else {
                    // Preserve the previous loading path for unusual PDFs where
                    // PDFium cannot provide a valid indexed size.
                    let page = document
                        .pages()
                        .get(page_index as u16)
                        .with_context(|| format!("failed to read page {}", page_index + 1))?;
                    (page.width().value, page.height().value)
                };
                pages.push(PageInfo::with_footnote_divider_y_from_top(
                    width, height, None,
                ));
            }
            Ok(CachedDocumentMetadata {
                links: vec![Vec::new(); page_count],
                pages,
                optimized: true,
            })
        })?;
        self.performance_cache
            .save_document_metadata(path, &metadata);
        Ok(self.optimized_document_from_metadata(path, metadata))
    }

    #[cfg(feature = "devtools")]
    pub fn load_document_metadata_only(&self, path: &Path) -> Result<LoadedDocument> {
        self.load_document_optimized(path)
    }

    fn optimized_document_from_metadata(
        &self,
        path: &Path,
        metadata: CachedDocumentMetadata,
    ) -> LoadedDocument {
        let mut document = loaded_document_from_metadata(path, metadata);
        if let Some(links) = self.performance_cache.load_document_links(path) {
            document.links = links;
            document.links_loaded = true;
        }
        document
    }

    pub fn load_document_links(
        &self,
        path: &Path,
        page_count: usize,
    ) -> Result<Vec<Vec<PageLink>>> {
        Ok(self.load_document_navigation(path, page_count)?.links)
    }

    pub fn load_document_navigation(
        &self,
        path: &Path,
        page_count: usize,
    ) -> Result<PdfNavigation> {
        if let Some(navigation) = self.performance_cache.load_document_navigation(path)
            && navigation.links.len() == page_count
        {
            return Ok(navigation);
        }
        let navigation = navigation::load_pdf_navigation(path, page_count)?;
        self.performance_cache
            .save_document_navigation(path, &navigation);
        Ok(navigation)
    }

    pub fn load_document(&self, path: &Path) -> Result<LoadedDocument> {
        self.with_open_document(path, |document| {
            let page_count = document.pages().len() as usize;
            let mut pages = Vec::with_capacity(page_count);
            let mut native_text = Vec::with_capacity(page_count);
            let mut native_text_loaded = Vec::with_capacity(page_count);
            let mut text_chars = Vec::with_capacity(page_count);
            let links = load_pdf_web_links(path, page_count)
                .unwrap_or_else(|_| vec![Vec::new(); page_count]);
            let vector_rule_pages = load_pdf_vector_rule_pages(path, page_count)
                .unwrap_or_else(|_| vec![PageVectorRuleGeometry::default(); page_count]);

            for page_index in 0..page_count {
                let page = document
                    .pages()
                    .get(page_index as u16)
                    .with_context(|| format!("failed to read page {}", page_index + 1))?;

                let geometry = native_page_geometry(&page);
                let width = page.width().value;
                let height = page.height().value;
                let crop_box = None;
                let mut page_info = PageInfo::with_footnote_divider_y_from_top(
                    width,
                    height,
                    detect_footnote_divider_y_from_top(&page, page_index, crop_box, width, height),
                );
                let (
                    path_object_rects,
                    image_object_rects,
                    thin_horizontal_object_rects,
                    thin_vertical_object_rects,
                ) = page_object_rects(&page, crop_box);
                let vector_rules = vector_rule_pages
                    .get(page_index)
                    .cloned()
                    .unwrap_or_default()
                    .with_crop_box(crop_box);
                page_info = page_info.with_page_object_rects(
                    path_object_rects,
                    image_object_rects,
                    thin_horizontal_object_rects,
                    thin_vertical_object_rects,
                );
                page_info = page_info.with_vector_rule_geometry(
                    vector_rules.horizontal_rules,
                    vector_rules.vertical_rules,
                    vector_rules.ruled_cells,
                );
                map_page_geometry(&mut page_info, geometry);
                pages.push(page_info);
                native_text.push(String::new());
                native_text_loaded.push(false);
                text_chars.push(None);
            }

            let title = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Untitled PDF")
                .to_owned();

            Ok(LoadedDocument {
                path: path.to_path_buf(),
                title,
                page_count,
                pages,
                native_text,
                native_text_loaded,
                text_chars,
                links,
                links_loaded: true,
                optimized: false,
            })
        })
    }

    pub fn load_page_text(&self, path: &Path, page_index: usize) -> Result<String> {
        if let Some(text) = self.performance_cache.load_page_text(path, page_index) {
            return Ok(text);
        }
        let text = self.with_open_document_data(path, |open| {
            let document = &open.document;
            let page = document
                .pages()
                .get(page_index as u16)
                .with_context(|| format!("failed to read page {}", page_index + 1))?;

            let text_page = page
                .text()
                .with_context(|| format!("failed to read text on page {}", page_index + 1))?;

            let excluded = open.watermarks.excluded(document, page_index, &page, &text_page);
            let text = if excluded.iter().any(|&skip| skip) {
                text_page
                    .chars()
                    .iter()
                    .filter(|ch| !excluded[ch.index() as usize])
                    .filter_map(|ch| ch.unicode_char().filter(|&c| c != '\0'))
                    .collect::<String>()
            } else {
                text_page.all()
            };
            if crate::hebrew::contains(&text) {
                // The same ordering as selection and Find geometry. Avoid font
                // and style queries here, and keep the Latin fast path intact.
                let chars = extract_text_chars(&text_page, &excluded, false);
                Ok(chars.into_iter().map(|c| c.ch).collect())
            } else {
                Ok(text)
            }
        })?;
        self.performance_cache
            .save_page_text(path, page_index, &text);
        Ok(text)
    }

    pub fn load_page_text_chars(
        &self,
        path: &Path,
        page_index: usize,
    ) -> Result<Vec<PageTextChar>> {
        if let Some(chars) = self
            .performance_cache
            .load_page_text_chars(path, page_index)
        {
            return Ok(chars);
        }
        let chars = self.with_open_document_data(path, |open| {
            let document = &open.document;
            let page = document
                .pages()
                .get(page_index as u16)
                .with_context(|| format!("failed to read page {}", page_index + 1))?;

            let text_page = page
                .text()
                .with_context(|| format!("failed to read text on page {}", page_index + 1))?;

            let geometry = native_page_geometry(&page);
            let excluded = open.watermarks.excluded(document, page_index, &page, &text_page);
            let mut chars = extract_text_chars(&text_page, &excluded, true);
            for character in &mut chars {
                character.rect = character.rect.map(|rect| geometry.rect(rect, false));
            }
            Ok(chars)
        })?;
        self.performance_cache
            .save_page_text_chars(path, page_index, &chars);
        Ok(chars)
    }

    pub fn render_page(&self, path: &Path, page_index: usize, zoom: f32) -> Result<RenderedPage> {
        self.render_page_internal(path, page_index, zoom, RenderQuality::Crisp, false)
    }

    pub fn render_page_with_quality(
        &self,
        path: &Path,
        page_index: usize,
        zoom: f32,
        quality: RenderQuality,
    ) -> Result<RenderedPage> {
        self.render_page_internal(path, page_index, zoom, quality, true)
    }

    #[cfg(test)]
    pub(crate) fn render_page_interactive(
        &self,
        path: &Path,
        page_index: usize,
        zoom: f32,
        quality: RenderQuality,
        editor: bool,
        _retry: bool,
    ) -> Result<RenderedPage> {
        self.render_page_internal(path, page_index, zoom, quality, editor)
    }

    #[cfg(test)]
    pub(crate) fn render_opening_preview(&self, path: &Path, page: usize) -> Result<RenderedPage> {
        self.render_page_internal(path, page, 1.0, RenderQuality::Fast, false)
    }

    pub(crate) fn render_page_internal(
        &self,
        path: &Path,
        page_index: usize,
        zoom: f32,
        quality: RenderQuality,
        editor: bool,
    ) -> Result<RenderedPage> {
        let fast = quality == RenderQuality::Fast;
        let cache = if editor {
            &self.editor_performance_cache
        } else {
            &self.performance_cache
        };
        let cache_path = (quality != RenderQuality::Print)
            .then(|| cache.render_path(path, page_index, zoom, fast))
            .flatten();
        if let Some(cache_path) = &cache_path
            && let Some(rendered) = PerformanceCache::load_rendered_page_at(cache_path, page_index)
        {
            return Ok(rendered);
        }
        let (rendered, render_time) = self.with_open_document_data(path, |open| {
            let page = open
                .document
                .pages()
                .get(page_index as u16)
                .with_context(|| format!("failed to read page {}", page_index + 1))?;

            let config = match quality {
                RenderQuality::Crisp | RenderQuality::Print => PdfRenderConfig::new()
                    .render_form_data(true)
                    .use_lcd_text_rendering(quality != RenderQuality::Print)
                    .use_print_quality(quality == RenderQuality::Print)
                    .set_text_smoothing(true)
                    .set_path_smoothing(true)
                    .set_image_smoothing(true),
                RenderQuality::Fast => PdfRenderConfig::new()
                    .render_form_data(true)
                    .use_lcd_text_rendering(false)
                    .set_text_smoothing(false)
                    .set_path_smoothing(false)
                    .set_image_smoothing(false),
            };

            // LawPDF draws editable annotations as overlays. Hide only the
            // successfully decoded owned annotations in this in-memory render;
            // third-party annotations and exported rasters remain visible.
            let mut hidden = AnnotationVisibilityGuard(Vec::new());
            if editor {
                for &index in open
                    .editor_annotation_indices
                    .get(&page_index)
                    .into_iter()
                    .flatten()
                {
                    let mut annotation = page.annotations().get(index as _)?;
                    let was_hidden = annotation.is_hidden();
                    annotation.set_is_hidden(true)?;
                    hidden.0.push((annotation, was_hidden));
                }
            }
            let render_started = std::time::Instant::now();
            let rendered = render_rgba(&page, page_index, config, zoom);
            hidden.restore()?;
            let rendered =
                rendered.with_context(|| format!("failed to render page {}", page_index + 1))?;
            Ok((rendered, render_started.elapsed()))
        })?;
        // A scanned sample rendered in roughly 24 ms before channel
        // normalization and benefited from cache hits on this machine.
        if render_time >= std::time::Duration::from_millis(25)
            && let Some(cache_path) = cache_path
        {
            cache.queue_rendered_page_at(cache_path, &rendered);
        }
        Ok(rendered)
    }

    /// Render a page for LiquidVision (LmV tier): letterbox-ready RGB raster
    /// scaled so the long edge is `imgsz` px, plus the page size in points.
    /// Config matches the plain render validated against the Python (fitz) sidecar.
    pub fn render_page_for_vision(
        &self,
        path: &Path,
        page_index: usize,
        imgsz: u32,
    ) -> Result<VisionPage> {
        anyhow::ensure!(
            (1..=4096).contains(&imgsz),
            "The requested analysis raster exceeds the size limit."
        );
        self.with_open_document(path, |document| {
            let page = document
                .pages()
                .get(page_index as u16)
                .with_context(|| format!("failed to read page {}", page_index + 1))?;
            let w_pts = page.width().value as f64;
            let h_pts = page.height().value as f64;
            let scale = (imgsz as f64 / w_pts).min(imgsz as f64 / h_pts);
            let target_w = (w_pts * scale).round().clamp(1.0, imgsz as f64) as i32;
            let target_h = (h_pts * scale).round().clamp(1.0, imgsz as f64) as i32;
            let config = PdfRenderConfig::new()
                .set_target_width(target_w)
                .set_target_height(target_h)
                .render_form_data(true);
            let bitmap = page
                .render_with_config(&config)
                .with_context(|| format!("failed to render page {}", page_index + 1))?;
            let image = bitmap.as_image().to_rgb8();
            let (width, height) = image.dimensions();
            Ok(VisionPage {
                rgb: image.into_raw(),
                width: width as usize,
                height: height as usize,
                page_width_pts: w_pts,
                page_height_pts: h_pts,
            })
        })
    }

    pub fn export_page_png(
        &self,
        pdf_path: &Path,
        page_index: usize,
        destination: &Path,
        scale: f32,
    ) -> Result<()> {
        let rendered = self.render_page(pdf_path, page_index, scale)?;
        save_rgba_png(
            destination,
            rendered.width as u32,
            rendered.height as u32,
            rendered.rgba.into_bytes(),
        )
    }

    pub fn close_document(&self, path: &Path) {
        let _native_access = lock_pdfium();
        self.open_documents
            .borrow_mut()
            .retain(|open| open.path != path);
    }

    fn with_open_document<T>(
        &self,
        path: &Path,
        operation: impl FnOnce(&PdfDocument<'static>) -> Result<T>,
    ) -> Result<T> {
        self.with_open_document_data(path, |open| operation(&open.document))
    }

    fn with_open_document_data<T>(
        &self,
        path: &Path,
        operation: impl FnOnce(&OpenPdfDocument) -> Result<T>,
    ) -> Result<T> {
        let _native_access = lock_pdfium();
        let mut open_documents = self.open_documents.borrow_mut();
        if let Some(position) = open_documents.iter().position(|open| open.path == path) {
            if position != 0 {
                if let Some(open_document) = open_documents.remove(position) {
                    open_documents.push_front(open_document);
                }
            }
        } else {
            let document = self
                .pdfium
                .load_pdf_from_file(path, None)
                .with_context(|| format!("failed to open {}", path.display()))?;
            anyhow::ensure!(
                document.pages().len() as usize <= 20_000,
                "This PDF exceeds the 20,000-page limit."
            );
            open_documents.push_front(OpenPdfDocument {
                path: path.to_path_buf(),
                document,
                editor_annotation_indices: editor_annotation_indices(path).unwrap_or_default(),
                watermarks: watermarks::Watermarks::default(),
            });
            while open_documents.len() > OPEN_DOCUMENT_CACHE_CAP {
                open_documents.pop_back();
            }
        }

        let open_document = open_documents
            .front()
            .ok_or_else(|| anyhow!("internal PDF cache is empty"))?;
        operation(open_document)
    }
}

/// Use the same width-driven rounding as PdfRenderConfig::set_target_width.
/// Check both axes again after rounding, before requesting a native bitmap.
fn raster_dimensions(width: f32, height: f32, zoom: f32) -> Result<(i32, i32)> {
    anyhow::ensure!(
        [width, height, zoom]
            .into_iter()
            .all(|n| n.is_finite() && n > 0.0),
        "This page has invalid dimensions."
    );
    let limit_by_area = (MAX_PAGE_PIXELS as f32 * width / height).sqrt();
    let limit_by_height = 8192.0 * width / height;
    let w = (width * zoom)
        .round()
        .min(limit_by_area)
        .min(limit_by_height)
        .clamp(1.0, 8192.0) as i32;
    let h = (height * (w as f32 / width)).round() as i32;
    anyhow::ensure!(
        (1..=8192).contains(&h) && (w as usize) * (h as usize) <= MAX_PAGE_PIXELS,
        "This page exceeds the raster size limit."
    );
    Ok((w, h))
}

fn render_rgba(
    page: &PdfPage<'_>,
    page_index: usize,
    config: PdfRenderConfig,
    zoom: f32,
) -> Result<RenderedPage> {
    let (width, height) = raster_dimensions(page.width().value, page.height().value, zoom)?;
    let config = config
        .set_fixed_size(width, height)
        .set_format(PdfBitmapFormat::BGRA)
        .set_reverse_byte_order(true);
    #[cfg(not(feature = "bench-image-conversion"))]
    let rgba = {
        let mut bytes = vec![0u8; PdfBitmap::bytes_required_for_size(width, height)];
        // SAFETY: raster_dimensions bounded both axes and the pixel count.
        // BGRA has a 4*width stride, already a multiple of four. The bitmap
        // borrows the entire aligned allocation until it is dropped. Use
        // the same fixed size for the bitmap and the render, with PDFium
        // writing the channels in RGBA order directly into the outgoing buffer.
        let external = bytes.as_ptr().cast::<u32>().is_aligned() && {
            match unsafe {
                PdfBitmap::from_bytes(
                    width,
                    height,
                    PdfBitmapFormat::BGRA,
                    &mut bytes,
                    page.bindings(),
                )
            } {
                Ok(mut bitmap) => {
                    page.render_into_bitmap_with_config(&mut bitmap, &config)?;
                    true
                }
                Err(_) => false,
            }
        };
        if external {
            bytes
        } else {
            // Some PDFium builds may decline an external buffer.
            drop(bytes);
            page.render_with_config(&config)?.as_rgba_bytes()
        }
    };
    #[cfg(feature = "bench-image-conversion")]
    let rgba = page
        .render_with_config(&config)?
        .as_image()
        .to_rgba8()
        .into_raw();
    Ok(RenderedPage {
        page_index,
        width: width as usize,
        height: height as usize,
        rgba: rgba.into(),
    })
}

fn editor_annotation_indices(path: &Path) -> Result<HashMap<usize, Vec<usize>>> {
    let document = Document::load(path)?;
    let mut indices = HashMap::new();
    for (number, page_id) in document.get_pages() {
        let page = document.get_object(page_id)?.as_dict()?;
        let Ok(annots) = page.get(b"Annots") else {
            continue;
        };
        let annots = match annots {
            Object::Reference(id) => document.get_object(*id)?,
            annots => annots,
        };
        let Ok(annots) = annots.as_array() else {
            continue;
        };
        let page_index = number as usize - 1;
        let owned = annots
            .iter()
            .enumerate()
            .filter_map(|(index, annot)| {
                lawpdf_owned_annotation_from_pdf(&document, annot, page_index).map(|_| index)
            })
            .collect::<Vec<_>>();
        if !owned.is_empty() {
            indices.insert(page_index, owned);
        }
    }
    Ok(indices)
}

fn loaded_document_from_metadata(path: &Path, metadata: CachedDocumentMetadata) -> LoadedDocument {
    let page_count = metadata.pages.len();
    let title = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled PDF")
        .to_owned();
    LoadedDocument {
        path: path.to_path_buf(),
        title,
        page_count,
        pages: metadata.pages,
        native_text: vec![String::new(); page_count],
        native_text_loaded: vec![false; page_count],
        text_chars: vec![None; page_count],
        links: metadata.links,
        links_loaded: false,
        optimized: metadata.optimized,
    }
}

fn page_crop_box(page: &PdfPage<'_>) -> PdfRect {
    page.boundaries()
        .crop()
        .map(|box_| {
            PdfRect::new(
                box_.bounds.left().value,
                box_.bounds.bottom().value,
                box_.bounds.right().value,
                box_.bounds.top().value,
            )
        })
        .unwrap_or_else(|_| PdfRect::new(0.0, 0.0, page.width().value, page.height().value))
}

fn page_media_box(page: &PdfPage<'_>) -> PdfRect {
    page.boundaries()
        .media()
        .map(|box_| {
            PdfRect::new(
                box_.bounds.left().value,
                box_.bounds.bottom().value,
                box_.bounds.right().value,
                box_.bounds.top().value,
            )
        })
        .unwrap_or_else(|_| PdfRect::new(0.0, 0.0, page.width().value, page.height().value))
}

fn native_page_geometry(page: &PdfPage<'_>) -> crate::page_geometry::PageGeometry {
    let crop = page_crop_box(page);
    let media = page_media_box(page);
    crate::page_geometry::PageGeometry {
        bounds: PdfRect::new(
            crop.left.max(media.left),
            crop.bottom.max(media.bottom),
            crop.right.min(media.right),
            crop.top.min(media.top),
        ),
        rotation: page
            .rotation()
            .map(|rotation| rotation.as_degrees() as i64)
            .unwrap_or(0),
    }
}

fn map_page_geometry(page: &mut PageInfo, geometry: crate::page_geometry::PageGeometry) {
    for rectangles in [
        &mut page.path_object_rects,
        &mut page.image_object_rects,
        &mut page.thin_horizontal_object_rects,
        &mut page.thin_vertical_object_rects,
        &mut page.vector_horizontal_rule_rects,
        &mut page.vector_vertical_rule_rects,
        &mut page.vector_ruled_cell_rects,
    ] {
        for rect in rectangles {
            *rect = geometry.rect(*rect, false);
        }
    }
    if geometry.rotation % 180 != 0 {
        std::mem::swap(
            &mut page.thin_horizontal_object_rects,
            &mut page.thin_vertical_object_rects,
        );
        std::mem::swap(
            &mut page.vector_horizontal_rule_rects,
            &mut page.vector_vertical_rule_rects,
        );
    }
    if geometry.rotation != 0 || geometry.bounds.bottom != 0.0 {
        page.footnote_divider_y_from_top = None;
    }
}

fn crop_local_visible_rect(rect: PdfRect, crop_box: PdfRect) -> Option<PdfRect> {
    let left = (rect.left - crop_box.left).max(0.0);
    let bottom = (rect.bottom - crop_box.bottom).max(0.0);
    let right = (rect.right - crop_box.left).min(crop_box.width());
    let top = (rect.top - crop_box.bottom).min(crop_box.height());
    (right > left && top > bottom).then(|| PdfRect::new(left, bottom, right, top))
}

fn extract_text_chars(
    text_page: &PdfPageText<'_>,
    excluded: &[bool],
    style: bool,
) -> Vec<PageTextChar> {
    let mut line_index = 0;
    let mut baselines = Vec::new();
    let mut chars = text_page
        .chars()
        .iter()
        .filter(|ch| !excluded.get(ch.index() as usize).copied().unwrap_or(false))
        .filter_map(|char| {
            let ch = char.unicode_char()?;
            if ch == '\0' {
                return None;
            }
            if matches!(ch, '\r' | '\n') {
                line_index += 1;
            } else if line_index >= baselines.len() && crate::hebrew::is_hebrew(ch) {
                // PDFium reports clockwise angles in the original PDF space.
                // A rotated scan may have a counter-rotated text layer.
                let angle = char.angle_degrees().unwrap_or(0.);
                baselines.resize(line_index + 1, 0);
                baselines[line_index] = (angle / 90.).round() as u8 % 4;
            }
            let rect = char
                .loose_bounds()
                .or_else(|_| char.tight_bounds())
                .ok()
                .map(|rect| {
                    PdfRect::new(
                        rect.left().value,
                        rect.bottom().value,
                        rect.right().value,
                        rect.top().value,
                    )
                })
                .filter(|rect| rect.width() > 0.0 && rect.height() > 0.0);

            if !style {
                return Some(PageTextChar {
                    ch,
                    rect,
                    font_size: None,
                    bold: false,
                    italic: false,
                });
            }
            let font_size = {
                let size = char.scaled_font_size().value;
                size.is_finite().then_some(size).filter(|size| *size > 0.0)
            };
            let font_name = char.font_name().to_ascii_lowercase();
            let bold = font_weight_is_bold(char.font_weight())
                || char.font_is_bold_reenforced()
                || font_name.contains("bold")
                || font_name.contains("black")
                || font_name.contains("semibold");
            let italic = char.font_is_italic()
                || font_name.contains("italic")
                || font_name.contains("oblique");

            Some(PageTextChar {
                ch,
                rect,
                font_size,
                bold,
                italic,
            })
        })
        .collect::<Vec<_>>();
    if !baselines.is_empty() {
        crate::hebrew::order_pdf_text(&mut chars, &baselines);
    }
    chars
}

fn font_weight_is_bold(weight: Option<PdfFontWeight>) -> bool {
    matches!(
        weight,
        Some(
            PdfFontWeight::Weight600
                | PdfFontWeight::Weight700Bold
                | PdfFontWeight::Weight800
                | PdfFontWeight::Weight900
        )
    ) || matches!(weight, Some(PdfFontWeight::Custom(value)) if value >= 600)
}

fn detect_footnote_divider_y_from_top(
    page: &PdfPage<'_>,
    page_index: usize,
    crop_box: Option<PdfRect>,
    width: f32,
    height: f32,
) -> Option<f32> {
    let detector_mode = if page_index > 0 && wide_footnote_dividers_enabled() {
        FootnoteDividerDetectorMode::Wide
    } else {
        FootnoteDividerDetectorMode::Current
    };
    let mut candidates = Vec::new();
    for object in page.objects().iter() {
        let Some(_path) = object.as_path_object() else {
            continue;
        };
        let Ok(bounds) = object.bounds() else {
            continue;
        };
        let bounds = PdfRect::new(
            bounds.left().value,
            bounds.bottom().value,
            bounds.right().value,
            bounds.top().value,
        );
        let Some(bounds) = crop_box
            .map(|box_| crop_local_visible_rect(bounds, box_))
            .unwrap_or(Some(bounds))
        else {
            continue;
        };
        let left = bounds.left;
        let right = bounds.right;
        let bottom = bounds.bottom;
        let top = bounds.top;
        let line_width = (right - left).abs();
        let line_height = (top - bottom).abs();
        let y_from_top = height - ((top + bottom) * 0.5);
        if is_footnote_divider_candidate(
            left,
            line_width,
            line_height,
            y_from_top,
            width,
            height,
            detector_mode,
        ) {
            candidates.push((y_from_top, left));
        }
    }

    candidates.sort_by(|(y_a, x_a), (y_b, x_b)| {
        (x_a / width.max(1.0) - 0.12)
            .abs()
            .total_cmp(&(x_b / width.max(1.0) - 0.12).abs())
            .then_with(|| y_b.total_cmp(y_a))
    });
    candidates.first().map(|(y, _)| *y)
}

#[derive(Debug, Clone, Copy)]
enum FootnoteDividerDetectorMode {
    Current,
    Wide,
}

fn is_footnote_divider_candidate(
    left: f32,
    line_width: f32,
    line_height: f32,
    y_from_top: f32,
    page_width: f32,
    page_height: f32,
    mode: FootnoteDividerDetectorMode,
) -> bool {
    let page_width = page_width.max(1.0);
    let page_height = page_height.max(1.0);
    let y_ratio = y_from_top / page_height;
    let width_ratio = line_width / page_width;
    let left_ratio = left / page_width;
    match mode {
        FootnoteDividerDetectorMode::Current => {
            line_height <= 2.5
                && (0.45..=0.90).contains(&y_ratio)
                && (0.10..=0.55).contains(&width_ratio)
                && left_ratio <= 0.28
        }
        FootnoteDividerDetectorMode::Wide => {
            line_height <= 4.0
                && (0.42..=0.94).contains(&y_ratio)
                && (0.06..=0.92).contains(&width_ratio)
                && left_ratio <= 0.45
        }
    }
}

fn page_object_rects(
    page: &PdfPage<'_>,
    crop_box: Option<PdfRect>,
) -> (Vec<PdfRect>, Vec<PdfRect>, Vec<PdfRect>, Vec<PdfRect>) {
    let mut path_rects = Vec::new();
    let mut image_rects = Vec::new();
    let mut thin_horizontal = Vec::new();
    let mut thin_vertical = Vec::new();
    for object in page.objects().iter() {
        let is_path = object.as_path_object().is_some();
        let is_image = object.as_image_object().is_some();
        if !is_path && !is_image {
            continue;
        }
        let Ok(bounds) = object.bounds() else {
            continue;
        };
        let bounds = PdfRect::new(
            bounds.left().value,
            bounds.bottom().value,
            bounds.right().value,
            bounds.top().value,
        );
        let Some(bounds) = crop_box
            .map(|box_| crop_local_visible_rect(bounds, box_))
            .unwrap_or(Some(bounds))
        else {
            continue;
        };
        if is_path {
            let width = bounds.width();
            let height = bounds.height();
            if height <= 3.0 && width >= 8.0 {
                thin_horizontal.push(bounds);
            }
            if width <= 3.0 && height >= 8.0 {
                thin_vertical.push(bounds);
            }
            path_rects.push(bounds);
        } else if is_image {
            image_rects.push(bounds);
        }
    }
    (path_rects, image_rects, thin_horizontal, thin_vertical)
}

#[derive(Debug, Clone, Default)]
struct PageVectorRuleGeometry {
    horizontal_rules: Vec<PdfRect>,
    vertical_rules: Vec<PdfRect>,
    ruled_cells: Vec<PdfRect>,
}

impl PageVectorRuleGeometry {
    fn with_crop_box(self, crop_box: Option<PdfRect>) -> Self {
        let Some(crop_box) = crop_box else {
            return self;
        };
        Self {
            horizontal_rules: self
                .horizontal_rules
                .into_iter()
                .filter_map(|rect| crop_local_visible_rect(rect, crop_box))
                .collect(),
            vertical_rules: self
                .vertical_rules
                .into_iter()
                .filter_map(|rect| crop_local_visible_rect(rect, crop_box))
                .collect(),
            ruled_cells: self
                .ruled_cells
                .into_iter()
                .filter_map(|rect| crop_local_visible_rect(rect, crop_box))
                .filter(|rect| rect.width() >= 8.0 && rect.height() >= 6.0)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ContentMatrix {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Default for ContentMatrix {
    fn default() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }
}

impl ContentMatrix {
    fn multiply(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    fn transform_point(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct VectorGraphicsState {
    ctm: ContentMatrix,
    line_width: f32,
}

impl Default for VectorGraphicsState {
    fn default() -> Self {
        Self {
            ctm: ContentMatrix::default(),
            line_width: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PathSegment {
    start: (f32, f32),
    end: (f32, f32),
    line_width: f32,
}

#[derive(Debug, Clone, Copy)]
struct PendingRect {
    rect: PdfRect,
    line_width: f32,
}

fn load_pdf_vector_rule_pages(
    source: &Path,
    page_count: usize,
) -> Result<Vec<PageVectorRuleGeometry>> {
    let document = Document::load(source)
        .with_context(|| format!("failed to load source PDF {}", source.display()))?;
    let pages = document.get_pages();
    let mut output = vec![PageVectorRuleGeometry::default(); page_count];
    for (page_number, page_id) in pages {
        let Some(slot) = output.get_mut(page_number.saturating_sub(1) as usize) else {
            continue;
        };
        let Ok(content) = document.get_and_decode_page_content(page_id) else {
            continue;
        };
        *slot = vector_rules_from_operations(&content.operations);
    }
    Ok(output)
}

fn vector_rules_from_operations(operations: &[Operation]) -> PageVectorRuleGeometry {
    let mut state = VectorGraphicsState::default();
    let mut stack = Vec::new();
    let mut current_point: Option<(f32, f32)> = None;
    let mut subpath_start: Option<(f32, f32)> = None;
    let mut segments = Vec::new();
    let mut rects = Vec::new();
    let mut geometry = PageVectorRuleGeometry::default();

    for operation in operations {
        match operation.operator.as_str() {
            "q" => stack.push(state),
            "Q" => {
                if let Some(previous) = stack.pop() {
                    state = previous;
                }
            }
            "cm" => {
                if operation.operands.len() >= 6
                    && let Some(matrix) = matrix_from_operands(&operation.operands)
                {
                    state.ctm = state.ctm.multiply(matrix);
                }
            }
            "w" => {
                if let Some(width) = operand_number(&operation.operands, 0) {
                    state.line_width = width.max(0.1);
                }
            }
            "m" => {
                if let Some(point) = transformed_point(&operation.operands, state.ctm) {
                    current_point = Some(point);
                    subpath_start = Some(point);
                }
            }
            "l" => {
                if let (Some(start), Some(end)) = (
                    current_point,
                    transformed_point(&operation.operands, state.ctm),
                ) {
                    segments.push(PathSegment {
                        start,
                        end,
                        line_width: state.line_width,
                    });
                    current_point = Some(end);
                }
            }
            "h" => {
                if let (Some(start), Some(end)) = (current_point, subpath_start) {
                    segments.push(PathSegment {
                        start,
                        end,
                        line_width: state.line_width,
                    });
                    current_point = Some(end);
                }
            }
            "re" => {
                if let Some(rect) = transformed_rect_from_operands(&operation.operands, state.ctm) {
                    let line_width = state.line_width.max(0.1);
                    rects.push(PendingRect { rect, line_width });
                    append_rect_segments(rect, line_width, &mut segments);
                }
            }
            "S" | "s" | "B" | "B*" | "b" | "b*" => {
                append_stroked_path_geometry(&mut geometry, &segments, &rects, true);
                segments.clear();
                rects.clear();
                current_point = None;
                subpath_start = None;
            }
            "f" | "f*" | "F" => {
                append_stroked_path_geometry(&mut geometry, &[], &rects, false);
                segments.clear();
                rects.clear();
                current_point = None;
                subpath_start = None;
            }
            "n" => {
                segments.clear();
                rects.clear();
                current_point = None;
                subpath_start = None;
            }
            _ => {}
        }
    }

    dedupe_rects(&mut geometry.horizontal_rules);
    dedupe_rects(&mut geometry.vertical_rules);
    dedupe_rects(&mut geometry.ruled_cells);
    geometry
}

fn append_stroked_path_geometry(
    geometry: &mut PageVectorRuleGeometry,
    segments: &[PathSegment],
    rects: &[PendingRect],
    stroked: bool,
) {
    if stroked {
        for segment in segments {
            append_axis_aligned_segment(geometry, *segment);
        }
    }
    for pending in rects {
        let rect = pending.rect;
        if stroked && rect.width() >= 8.0 && rect.height() >= 6.0 {
            geometry.ruled_cells.push(rect);
        }
        if stroked {
            append_rect_rule_edges(geometry, rect, pending.line_width);
        } else {
            append_thin_filled_rect_rule(geometry, rect);
        }
    }
}

fn append_axis_aligned_segment(geometry: &mut PageVectorRuleGeometry, segment: PathSegment) {
    let dx = (segment.end.0 - segment.start.0).abs();
    let dy = (segment.end.1 - segment.start.1).abs();
    let pad = (segment.line_width.max(0.5) * 0.5).max(0.25);
    if dx >= 8.0 && dy <= 0.75 {
        let rect = PdfRect::new(
            segment.start.0.min(segment.end.0),
            segment.start.1.min(segment.end.1) - pad,
            segment.start.0.max(segment.end.0),
            segment.start.1.max(segment.end.1) + pad,
        );
        geometry.horizontal_rules.push(rect);
    } else if dy >= 8.0 && dx <= 0.75 {
        let rect = PdfRect::new(
            segment.start.0.min(segment.end.0) - pad,
            segment.start.1.min(segment.end.1),
            segment.start.0.max(segment.end.0) + pad,
            segment.start.1.max(segment.end.1),
        );
        geometry.vertical_rules.push(rect);
    }
}

fn append_rect_rule_edges(geometry: &mut PageVectorRuleGeometry, rect: PdfRect, line_width: f32) {
    let pad = (line_width.max(0.5) * 0.5).max(0.25);
    if rect.width() >= 8.0 {
        geometry.horizontal_rules.push(PdfRect::new(
            rect.left,
            rect.bottom - pad,
            rect.right,
            rect.bottom + pad,
        ));
        geometry.horizontal_rules.push(PdfRect::new(
            rect.left,
            rect.top - pad,
            rect.right,
            rect.top + pad,
        ));
    }
    if rect.height() >= 8.0 {
        geometry.vertical_rules.push(PdfRect::new(
            rect.left - pad,
            rect.bottom,
            rect.left + pad,
            rect.top,
        ));
        geometry.vertical_rules.push(PdfRect::new(
            rect.right - pad,
            rect.bottom,
            rect.right + pad,
            rect.top,
        ));
    }
}

fn append_thin_filled_rect_rule(geometry: &mut PageVectorRuleGeometry, rect: PdfRect) {
    if rect.height() <= 3.0 && rect.width() >= 8.0 {
        geometry.horizontal_rules.push(rect);
    } else if rect.width() <= 3.0 && rect.height() >= 8.0 {
        geometry.vertical_rules.push(rect);
    }
}

fn append_rect_segments(rect: PdfRect, line_width: f32, segments: &mut Vec<PathSegment>) {
    let bottom_left = (rect.left, rect.bottom);
    let bottom_right = (rect.right, rect.bottom);
    let top_right = (rect.right, rect.top);
    let top_left = (rect.left, rect.top);
    segments.push(PathSegment {
        start: bottom_left,
        end: bottom_right,
        line_width,
    });
    segments.push(PathSegment {
        start: bottom_right,
        end: top_right,
        line_width,
    });
    segments.push(PathSegment {
        start: top_right,
        end: top_left,
        line_width,
    });
    segments.push(PathSegment {
        start: top_left,
        end: bottom_left,
        line_width,
    });
}

fn transformed_point(operands: &[Object], ctm: ContentMatrix) -> Option<(f32, f32)> {
    let x = operand_number(operands, 0)?;
    let y = operand_number(operands, 1)?;
    Some(ctm.transform_point(x, y))
}

fn transformed_rect_from_operands(operands: &[Object], ctm: ContentMatrix) -> Option<PdfRect> {
    let x = operand_number(operands, 0)?;
    let y = operand_number(operands, 1)?;
    let width = operand_number(operands, 2)?;
    let height = operand_number(operands, 3)?;
    let points = [
        ctm.transform_point(x, y),
        ctm.transform_point(x + width, y),
        ctm.transform_point(x + width, y + height),
        ctm.transform_point(x, y + height),
    ];
    Some(rect_from_points(&points))
}

fn rect_from_points(points: &[(f32, f32); 4]) -> PdfRect {
    let mut left = f32::INFINITY;
    let mut bottom = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    let mut top = f32::NEG_INFINITY;
    for (x, y) in points {
        left = left.min(*x);
        bottom = bottom.min(*y);
        right = right.max(*x);
        top = top.max(*y);
    }
    PdfRect::new(left, bottom, right, top)
}

fn matrix_from_operands(operands: &[Object]) -> Option<ContentMatrix> {
    Some(ContentMatrix {
        a: operand_number(operands, 0)?,
        b: operand_number(operands, 1)?,
        c: operand_number(operands, 2)?,
        d: operand_number(operands, 3)?,
        e: operand_number(operands, 4)?,
        f: operand_number(operands, 5)?,
    })
}

fn operand_number(operands: &[Object], index: usize) -> Option<f32> {
    operands
        .get(index)
        .and_then(|object| object.as_float().ok())
}

fn dedupe_rects(rects: &mut Vec<PdfRect>) {
    rects.sort_by(|left, right| {
        quantize_rect(*left)
            .partial_cmp(&quantize_rect(*right))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rects.dedup_by(|left, right| rects_close(*left, *right, 0.25));
}

fn quantize_rect(rect: PdfRect) -> (i32, i32, i32, i32) {
    (
        (rect.left * 4.0).round() as i32,
        (rect.bottom * 4.0).round() as i32,
        (rect.right * 4.0).round() as i32,
        (rect.top * 4.0).round() as i32,
    )
}

fn rects_close(left: PdfRect, right: PdfRect, tolerance: f32) -> bool {
    (left.left - right.left).abs() <= tolerance
        && (left.bottom - right.bottom).abs() <= tolerance
        && (left.right - right.right).abs() <= tolerance
        && (left.top - right.top).abs() <= tolerance
}

fn wide_footnote_dividers_enabled() -> bool {
    let explicit = std::env::var(LAWPDF_WIDE_FOOTNOTE_DIVIDERS_ENV)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    explicit
        || std::env::var("LAWPDF_LM2_RUNTIME_PRESET")
            .ok()
            .is_some_and(|value| {
                value.eq_ignore_ascii_case(
                    "v25-d1-sandwiched-note-start-wide-sandwich-postcue-citation-next1-near8cue-wide-divider-guard",
                )
            })
}

fn bind_pdfium() -> Result<Box<dyn PdfiumLibraryBindings>> {
    for candidate in pdfium_candidates() {
        if candidate.exists() {
            return Pdfium::bind_to_library(candidate.to_string_lossy().to_string())
                .with_context(|| format!("failed to bind PDFium from {}", candidate.display()));
        }
    }

    Pdfium::bind_to_system_library().context(
        "failed to bind PDFium; put the PDFium dynamic library beside the executable, in vendor/, on the system library path, or set PDFIUM_DYNAMIC_LIB_PATH",
    )
}

fn pdfium_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let library_names = pdfium_library_names();

    if let Ok(path) = std::env::var("PDFIUM_DYNAMIC_LIB_PATH") {
        if !path.trim().is_empty() {
            candidates.push(PathBuf::from(path));
        }
    }

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            push_pdfium_names(&mut candidates, exe_dir, &library_names);
            if cfg!(target_os = "macos")
                && exe_dir
                    .file_name()
                    .is_some_and(|name| name == std::ffi::OsStr::new("MacOS"))
            {
                if let Some(contents_dir) = exe_dir.parent() {
                    push_pdfium_names(
                        &mut candidates,
                        &contents_dir.join("Frameworks"),
                        &library_names,
                    );
                    push_pdfium_names(
                        &mut candidates,
                        &contents_dir.join("Resources"),
                        &library_names,
                    );
                }
            }
        }
    }

    if let Ok(current_dir) = std::env::current_dir() {
        push_pdfium_names(&mut candidates, &current_dir, &library_names);
        push_pdfium_names(&mut candidates, &current_dir.join("vendor"), &library_names);
    }

    push_pdfium_names(
        &mut candidates,
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vendor"),
        &library_names,
    );
    candidates
}

fn push_pdfium_names(candidates: &mut Vec<PathBuf>, dir: &Path, names: &[&str]) {
    for name in names {
        candidates.push(dir.join(name));
    }
}

fn pdfium_library_names() -> Vec<&'static str> {
    if cfg!(target_os = "windows") {
        vec!["pdfium.dll"]
    } else if cfg!(target_os = "macos") {
        vec!["libpdfium.dylib", "pdfium.dylib"]
    } else {
        vec!["libpdfium.so", "pdfium.so"]
    }
}

pub fn save_rgba_png(path: &Path, width: u32, height: u32, rgba: Vec<u8>) -> Result<()> {
    let image = RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| anyhow!("rendered page buffer has invalid dimensions"))?;
    crate::atomic_file::replace_with(path, |file| {
        image
            .write_to(file, image::ImageFormat::Png)
            .map_err(std::io::Error::other)
    })
    .with_context(|| format!("failed to save PNG {}", path.display()))
}

pub fn export_text(path: &Path, document: &LoadedDocument, ocr_text: &[String]) -> Result<()> {
    let mut output = String::new();

    for page_index in 0..document.page_count {
        output.push_str(&format!("--- Page {} ---\n", page_index + 1));

        let native = document
            .native_text
            .get(page_index)
            .map(String::as_str)
            .unwrap_or_default()
            .trim();
        if !native.is_empty() {
            output.push_str(native);
            output.push('\n');
        }

        let ocr = ocr_text
            .get(page_index)
            .map(String::as_str)
            .unwrap_or_default()
            .trim();
        if !ocr.is_empty() && ocr != native {
            output.push_str("\n[OCR]\n");
            output.push_str(ocr);
            output.push('\n');
        }

        output.push('\n');
    }

    crate::atomic_file::write(path, output.as_bytes())
        .with_context(|| format!("failed to write {}", path.display()))
}

/// What a successful annotation save did beyond writing `destination`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveReport {
    /// A copy of the previous file contents, written before an in-place save.
    pub backup: Option<PathBuf>,
    /// The source carried an owner password (empty user password) and the
    /// copy written to a new destination no longer does.
    pub owner_password_removed: bool,
    /// Hash of the exact bytes written, not a later read of a cloud-synced file.
    pub revision: Option<crate::document_store::FileRevision>,
    pub recovery_warning: Option<String>,
}

impl SaveReport {
    pub fn status_suffix(&self) -> String {
        let mut notes = Vec::new();
        if self.owner_password_removed {
            notes.push("owner password removed from the copy".to_owned());
        }
        if let Some(backup) = &self.backup {
            notes.push(format!("previous version kept at {}", backup.display()));
        }
        if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join("; "))
        }
    }
}

/// Why LawPDF refuses to rewrite a PDF in place through lopdf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteHazard {
    /// The source is protected, including files automatically decrypted with an
    /// empty user password. A full rewrite must not silently remove protection.
    Encrypted,
    /// The file carries a digital signature. A full rewrite changes the bytes
    /// the signature's `/ByteRange` covers, which invalidates it.
    Signed,
}

impl RewriteHazard {
    fn in_place_message(self, path: &Path) -> String {
        match self {
            Self::Encrypted => format!(
                "{} is protected by an owner password. LawPDF cannot automatically preserve \
                 that protection when saving. Use Save As to write an unlocked copy.",
                path.display()
            ),
            Self::Signed => format!(
                "{} is digitally signed. Saving annotations into it would invalidate the \
                 signature. Use Save As to write an annotated copy.",
                path.display()
            ),
        }
    }
}

/// Detect the conditions under which rewriting `document` would damage it.
pub fn rewrite_hazard(document: &Document) -> Option<RewriteHazard> {
    if document.is_encrypted() || document.was_encrypted() {
        return Some(RewriteHazard::Encrypted);
    }
    let is_signature = |dictionary: &Dictionary| {
        let named = |key: &[u8], expected: &[u8]| {
            dictionary
                .get(key)
                .ok()
                .and_then(|object| object.as_name().ok())
                .is_some_and(|name| name == expected)
        };
        named(b"Type", b"Sig") || (named(b"FT", b"Sig") && dictionary.has(b"V"))
    };
    let signed = document.objects.values().any(|object| match object {
        Object::Dictionary(dictionary) => is_signature(dictionary),
        Object::Stream(stream) => is_signature(&stream.dict),
        _ => false,
    });
    signed.then_some(RewriteHazard::Signed)
}

/// Check the original PDF before annotation export can remove an owner-password
/// wrapper. This matches the macOS PDFKit print path's allowsPrinting check.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
fn allows_printing(document: &Document) -> bool {
    // lopdf removes /Encrypt after automatically decrypting an empty user
    // password. The original permissions survive in its encryption state.
    if let Some(state) = document.encryption_state.as_ref() {
        return state.permissions().contains(lopdf::Permissions::PRINTABLE);
    }
    const PRINT_PERMISSION: i64 = 1 << 2;
    if !(document.is_encrypted() || document.was_encrypted()) {
        return true;
    }
    document
        .get_dict_in_dict(&document.trailer, b"Encrypt")
        .ok()
        .and_then(|dictionary| dictionary.get(b"P").ok())
        .and_then(|object| object.as_i64().ok())
        .is_none_or(|permissions| permissions & PRINT_PERMISSION != 0)
}

#[cfg(any(target_os = "linux", target_os = "windows", test))]
pub(crate) fn allows_printing_at(source: &Path) -> Result<bool> {
    Ok(allows_printing(&Document::load(source)?))
}

/// Drop the owner-password wrapper from a document lopdf has already decrypted,
/// so that saving it produces a readable, unencrypted file.
fn strip_owner_password(document: &mut Document) -> Result<()> {
    if document.encryption_state.is_none() {
        return Err(anyhow!(
            "this PDF requires a password to open; LawPDF cannot save changes into it"
        ));
    }
    let encrypt_id = document
        .trailer
        .remove(b"Encrypt")
        .and_then(|object| object.as_reference().ok());
    if let Some(id) = encrypt_id {
        document.objects.remove(&id);
    }
    document.encryption_state = None;
    document.max_id = document
        .objects
        .keys()
        .map(|(number, _)| *number)
        .max()
        .unwrap_or(0);
    Ok(())
}

/// Apply the rewrite policy before `document` is written to `destination`.
///
/// In place (`source == destination`): refuse when a hazard exists, and keep a
/// copy of the previous file first. To a new path: allow, stripping an owner
/// password so the copy is readable, and report what happened.
fn prepare_rewrite(
    document: &mut Document,
    source: &Path,
    destination: &Path,
) -> Result<SaveReport> {
    let mut report = SaveReport::default();
    let in_place = same_file(source, destination);
    match rewrite_hazard(document) {
        Some(hazard) if in_place => return Err(anyhow!(hazard.in_place_message(source))),
        Some(RewriteHazard::Encrypted) => {
            strip_owner_password(document)?;
            report.owner_password_removed = true;
        }
        Some(RewriteHazard::Signed) | None => {}
    }
    if in_place {
        report.backup = backup_before_rewrite(source)?;
    }
    Ok(report)
}

fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

const REWRITE_BACKUP_DIR: &str = "backups";
const REWRITE_BACKUP_LIMIT: usize = 40;

/// Copy `source` into `<app data>/backups/` before it is rewritten in place.
///
/// One rolling copy is kept per document (the newest pre-save contents), and
/// the folder is bounded so it cannot grow without limit. Returns the backup
/// path, or `None` when no app data directory is available.
fn backup_before_rewrite(source: &Path) -> Result<Option<PathBuf>> {
    let Some(root) = rewrite_backup_dir() else {
        return Ok(None);
    };
    backup_before_rewrite_in(source, &root)
}

fn backup_before_rewrite_in(source: &Path, root: &Path) -> Result<Option<PathBuf>> {
    fs::create_dir_all(root)
        .with_context(|| format!("failed to create backup folder {}", root.display()))?;
    let key = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let digest = crate::hashing::sha256_hex(key.to_string_lossy().as_bytes());
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("document.pdf");
    let backup = root.join(format!("{}-{file_name}", &digest[..12]));
    crate::atomic_file::replace_with(&backup, |file| {
        let mut input = fs::File::open(source)?;
        std::io::copy(&mut input, file).map(|_| ())
    })
    .with_context(|| format!("failed to back up {} before saving", source.display()))?;
    prune_rewrite_backups(root, REWRITE_BACKUP_LIMIT);
    Ok(Some(backup))
}

fn rewrite_backup_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LAWPDF_BACKUP_DIR") {
        return Some(PathBuf::from(dir));
    }
    crate::settings::app_data_dir().map(|dir| dir.join(REWRITE_BACKUP_DIR))
}

fn prune_rewrite_backups(root: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut files = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            metadata
                .is_file()
                .then(|| (metadata.modified().ok(), entry.path()))
        })
        .collect::<Vec<_>>();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in files.into_iter().skip(keep) {
        let _ = fs::remove_file(path);
    }
}

pub fn save_with_annotations(
    source: &Path,
    destination: &Path,
    annotations: &[EditorAnnotation],
) -> Result<SaveReport> {
    let revision =
        crate::document_store::FileRevision::read(source).map_err(|error| anyhow!(error))?;
    save_with_annotations_checked(source, destination, annotations, &revision)
}

pub fn save_with_annotations_checked(
    source: &Path,
    destination: &Path,
    annotations: &[EditorAnnotation],
    expected: &crate::document_store::FileRevision,
) -> Result<SaveReport> {
    use crate::document_store::{FileRevision, MAX_DOCUMENT_BYTES, read_limited};
    crate::document_store::validate_annotations(annotations).map_err(|error| anyhow!(error))?;
    let source_bytes = read_limited(source, MAX_DOCUMENT_BYTES).map_err(|error| anyhow!(error))?;
    if FileRevision::from_bytes(&source_bytes) != *expected {
        return Err(anyhow!(
            "The PDF changed outside LawPDF. Your changes remain in recovery; save a separate copy."
        ));
    }
    let in_place = same_file(source, destination);
    let destination_revision = if in_place {
        Some(expected.clone())
    } else if destination.exists() {
        Some(FileRevision::read(destination).map_err(|error| anyhow!(error))?)
    } else {
        None
    };
    let mut document = Document::load_mem(&source_bytes)
        .with_context(|| format!("failed to load source PDF {}", source.display()))?;
    let mut report = prepare_rewrite(&mut document, source, destination)?;
    let mut previous_comments = existing_comment_objects(&document);
    remove_lawpdf_owned_annotations(&mut document)?;
    let pages = document.get_pages();

    for annotation in annotations {
        let page_number = annotation.page_index as u32 + 1;
        let page_id = *pages
            .get(&page_number)
            .ok_or_else(|| anyhow!("PDF has no page {}", page_number))?;
        let previous = match &annotation.kind {
            AnnotationKind::Comment { id, .. } => previous_comments.remove(id),
            _ => None,
        };
        let annotation_id = previous
            .as_ref()
            .map(|(id, _)| *id)
            .unwrap_or_else(|| document.new_object_id());
        let mut annotation = annotation.clone();
        pdf_page_geometry(&document, page_id)?.annotation(&mut annotation, true);
        let mut object = annotation_to_pdf_object(&annotation);
        preserve_comment_reply(&mut object, previous.as_ref());
        document.objects.insert(annotation_id, object);
        append_annotation(&mut document, page_id, annotation_id)?;
    }

    document.prune_objects();
    document.compress();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes)?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(anyhow!(
            "The annotated PDF exceeds the 512 MB document limit."
        ));
    }
    let revision = if in_place {
        crate::document_store::DocumentStore::new()
            .and_then(|store| store.preserve_bytes(&bytes))
            .map_err(anyhow::Error::msg)?
    } else {
        FileRevision::from_bytes(&bytes)
    };
    crate::atomic_file::replace_with_guard(
        destination,
        |writer| std::io::Write::write_all(writer, &bytes),
        || match &destination_revision {
            Some(previous) => previous
                .require_current(destination)
                .map_err(std::io::Error::other),
            None if destination.exists() => Err(std::io::Error::other(
                "A file appeared at the chosen destination. Choose another filename.",
            )),
            None => Ok(()),
        },
    )?;
    report.revision = Some(revision);

    Ok(report)
}

pub fn rotate_pdf_page(source: &Path, page_index: usize, clockwise: bool) -> Result<i64> {
    let expected = crate::document_store::FileRevision::read(source).map_err(anyhow::Error::msg)?;
    rotate_pdf_page_checked(source, page_index, clockwise, &expected).map(|(rotation, _)| rotation)
}

pub fn rotate_pdf_page_checked(
    source: &Path,
    page_index: usize,
    clockwise: bool,
    expected: &crate::document_store::FileRevision,
) -> Result<(i64, crate::document_store::FileRevision)> {
    let bytes =
        crate::document_store::read_limited(source, crate::document_store::MAX_DOCUMENT_BYTES)
            .map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        crate::document_store::FileRevision::from_bytes(&bytes) == *expected,
        "This PDF changed outside LawPDF. Reopen it before rotating a page."
    );
    let mut document = Document::load_mem(&bytes)
        .with_context(|| format!("failed to load source PDF {}", source.display()))?;
    prepare_rewrite(&mut document, source, source)?;
    let page_number = page_index as u32 + 1;
    let page_id = document
        .get_pages()
        .get(&page_number)
        .copied()
        .ok_or_else(|| anyhow!("PDF has no page {page_number}"))?;
    let current_rotation = inherited_page_rotation(&document, page_id)?;
    let delta = if clockwise { 90 } else { -90 };
    let rotation = (current_rotation + delta).rem_euclid(360);

    document
        .get_object_mut(page_id)?
        .as_dict_mut()?
        .set("Rotate", Object::Integer(rotation));
    document.prune_objects();
    document.compress();
    let mut output = Vec::new();
    document.save_to(&mut output)?;
    anyhow::ensure!(
        output.len() as u64 <= crate::document_store::MAX_DOCUMENT_BYTES,
        "The rotated PDF exceeds the document size limit."
    );
    let revision = crate::document_store::DocumentStore::new()
        .and_then(|store| store.preserve_bytes(&output))
        .map_err(anyhow::Error::msg)?;
    crate::atomic_file::replace_with_guard(
        source,
        |file| std::io::Write::write_all(file, &output),
        || {
            expected
                .require_current(source)
                .map_err(std::io::Error::other)
        },
    )?;
    Ok((rotation, revision))
}

fn inherited_page_rotation(document: &Document, page_id: ObjectId) -> Result<i64> {
    let mut object_id = page_id;
    for _ in 0..64 {
        let dictionary = document.get_object(object_id)?.as_dict()?;
        if let Ok(value) = dictionary.get(b"Rotate") {
            return pdf_integer(document, value)
                .map(|rotation| rotation.rem_euclid(360))
                .ok_or_else(|| anyhow!("PDF page has an invalid Rotate value"));
        }
        let Some(parent_id) = dictionary
            .get(b"Parent")
            .ok()
            .and_then(|parent| match parent {
                Object::Reference(id) => Some(*id),
                _ => None,
            })
        else {
            return Ok(0);
        };
        object_id = parent_id;
    }
    Err(anyhow!("PDF page tree is too deeply nested"))
}

fn pdf_integer<'a>(document: &'a Document, mut value: &'a Object) -> Option<i64> {
    for _ in 0..64 {
        match value {
            Object::Integer(value) => return Some(*value),
            Object::Reference(id) => value = document.get_object(*id).ok()?,
            _ => return None,
        }
    }
    None
}

fn pdf_page_geometry(
    document: &Document,
    page_id: ObjectId,
) -> Result<crate::page_geometry::PageGeometry> {
    let inherited_rect = |key: &[u8]| -> Option<PdfRect> {
        let mut id = page_id;
        for _ in 0..64 {
            let dict = document.get_object(id).ok()?.as_dict().ok()?;
            if let Ok(value) = dict.get(key) {
                let value = match value {
                    Object::Reference(id) => document.get_object(*id).ok()?,
                    value => value,
                };
                return pdf_rect_from_object(value);
            }
            id = dict.get(b"Parent").ok()?.as_reference().ok()?;
        }
        None
    };
    let media =
        inherited_rect(b"MediaBox").ok_or_else(|| anyhow!("PDF page has no valid MediaBox"))?;
    let crop = inherited_rect(b"CropBox").unwrap_or(media);
    let bounds = PdfRect::new(
        crop.left.max(media.left),
        crop.bottom.max(media.bottom),
        crop.right.min(media.right),
        crop.top.min(media.top),
    );
    anyhow::ensure!(
        bounds.width() > 0.0 && bounds.height() > 0.0,
        "PDF page has an empty visible area"
    );
    let rotation = inherited_page_rotation(document, page_id)?;
    anyhow::ensure!(
        rotation % 90 == 0,
        "PDF page rotation must be a multiple of 90 degrees"
    );
    Ok(crate::page_geometry::PageGeometry { bounds, rotation })
}

pub fn load_pdf_web_links(source: &Path, page_count: usize) -> Result<Vec<Vec<PageLink>>> {
    Ok(navigation::load_pdf_navigation(source, page_count)?.links)
}

pub fn load_lawpdf_annotations(source: &Path) -> Result<Vec<EditorAnnotation>> {
    let document = Document::load(source)
        .with_context(|| format!("failed to load source PDF {}", source.display()))?;
    let pages = document.get_pages();
    let mut annotations = Vec::new();

    for (page_number, page_id) in pages {
        let first_annotation = annotations.len();
        let page_index = page_number.saturating_sub(1) as usize;
        let annots = {
            let page = document.get_object(page_id)?.as_dict()?;
            page.get(b"Annots").ok().cloned()
        };
        let Some(annots) = annots else {
            continue;
        };

        match annots {
            Object::Array(annots) => {
                for annot in &annots {
                    if let Some(annotation) =
                        lawpdf_owned_annotation_from_pdf(&document, annot, page_index)
                    {
                        annotations.push(annotation);
                    }
                }
            }
            Object::Reference(annots_id) => {
                if let Ok(annots) = document.get_object(annots_id).and_then(Object::as_array) {
                    for annot in annots {
                        if let Some(annotation) =
                            lawpdf_owned_annotation_from_pdf(&document, annot, page_index)
                        {
                            annotations.push(annotation);
                        }
                    }
                }
            }
            annot => {
                if let Some(annotation) =
                    lawpdf_owned_annotation_from_pdf(&document, &annot, page_index)
                {
                    annotations.push(annotation);
                }
            }
        }
        if first_annotation < annotations.len() {
            let geometry = pdf_page_geometry(&document, page_id)?;
            for annotation in &mut annotations[first_annotation..] {
                geometry.annotation(annotation, false);
            }
        }
    }

    Ok(annotations)
}

/// Read embedded remarks on demand, from exactly the source revision requested
/// by the tab. Opening a PDF does not invoke this parse. Hashing and parsing use
/// the same immutable bytes so cloud replacement cannot mix comment geometry
/// from one revision with the article text of another.
pub fn load_document_comments_checked(
    source: &Path,
    expected: &crate::document_store::FileRevision,
) -> Result<Vec<DocumentComment>> {
    use crate::document_store::{FileRevision, MAX_DOCUMENT_BYTES, read_limited};
    let bytes = read_limited(source, MAX_DOCUMENT_BYTES).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        FileRevision::from_bytes(&bytes) == *expected,
        "The PDF changed outside LawPDF. Reopen it to load comments from the new revision."
    );
    let document = Document::load_mem(&bytes)
        .with_context(|| format!("failed to read PDF comments from {}", source.display()))?;
    document_comments(&document)
}

fn document_comments(document: &Document) -> Result<Vec<DocumentComment>> {
    let mut comments = Vec::new();
    for (page_number, page_id) in document.get_pages() {
        let page_index = page_number.saturating_sub(1) as usize;
        let page = document.get_object(page_id)?.as_dict()?;
        let Ok(annots) = page.get(b"Annots") else {
            continue;
        };
        let annots = match annots {
            Object::Reference(id) => document.get_object(*id)?,
            value => value,
        };
        let items = match annots {
            Object::Array(items) => items.as_slice(),
            value => std::slice::from_ref(value),
        };
        let mut geometry = None;
        for (ordinal, annotation) in items.iter().enumerate() {
            let Some(mut comment) =
                foreign_comment_from_annotation(document, annotation, page_index, ordinal)
            else {
                continue;
            };
            let geometry = match geometry {
                Some(geometry) => geometry,
                None => {
                    let loaded = pdf_page_geometry(document, page_id)?;
                    geometry = Some(loaded);
                    loaded
                }
            };
            comment.anchor = geometry.to_display(comment.anchor);
            comment.rect = geometry.rect(comment.rect, false);
            comments.push(comment);
        }
    }
    comments.sort_by(|a, b| {
        a.page_index
            .cmp(&b.page_index)
            .then_with(|| b.anchor.1.total_cmp(&a.anchor.1))
            .then_with(|| a.anchor.0.total_cmp(&b.anchor.0))
            .then_with(|| a.key.cmp(&b.key))
    });
    Ok(comments)
}

fn foreign_comment_from_annotation(
    document: &Document,
    annotation: &Object,
    page_index: usize,
    ordinal: usize,
) -> Option<DocumentComment> {
    let dict = annotation_dict(document, annotation)?;
    if is_lawpdf_owned_dict(dict) {
        return None;
    }
    let subtype = dict.get(b"Subtype").ok().and_then(pdf_object_text)?;
    if ![
        "Text",
        "FreeText",
        "Highlight",
        "Underline",
        "Squiggly",
        "StrikeOut",
        "Caret",
        "Ink",
        "Stamp",
    ]
    .contains(&subtype.as_str())
    {
        return None;
    }
    let text = dict
        .get(b"Contents")
        .ok()
        .and_then(pdf_object_text)
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())?;
    let mut rect = dict.get(b"Rect").ok().and_then(pdf_rect_from_object)?;
    let mut anchor = (rect.left, rect.top);
    // Markup quadrilaterals refer to the actual highlighted text. A popup's
    // icon rectangle can be far away, especially in a two-column article.
    if let Some(quad) = dict
        .get(b"QuadPoints")
        .ok()
        .and_then(|value| value.as_array().ok())
    {
        if let Some(points) = quad
            .get(..8)
            .and_then(|values| values.iter().map(pdf_number).collect::<Option<Vec<_>>>())
        {
            let xs = [points[0], points[2], points[4], points[6]];
            let ys = [points[1], points[3], points[5], points[7]];
            rect = PdfRect::new(
                xs.into_iter().fold(f32::INFINITY, f32::min),
                ys.into_iter().fold(f32::INFINITY, f32::min),
                xs.into_iter().fold(f32::NEG_INFINITY, f32::max),
                ys.into_iter().fold(f32::NEG_INFINITY, f32::max),
            );
            anchor = (
                (rect.left + rect.right) * 0.5,
                (rect.bottom + rect.top) * 0.5,
            );
        }
    }
    let author = dict
        .get(b"T")
        .ok()
        .and_then(pdf_object_text)
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    let author_id = dict
        .get(b"LawAuthorId")
        .ok()
        .and_then(pdf_object_text)
        .filter(|id| !id.is_empty());
    let color_rgb = dict
        .get(b"C")
        .ok()
        .and_then(pdf_color_from_object)
        .unwrap_or([0.42, 0.47, 0.58]);
    let reply_to = dict
        .get(b"IRT")
        .ok()
        .and_then(|parent| comment_reference_key(document, parent));
    let key = comment_reference_key(document, annotation)
        .unwrap_or_else(|| format!("doc-inline-{page_index}-{ordinal}"));
    Some(DocumentComment {
        page_index,
        anchor,
        rect,
        text,
        author,
        author_id,
        color_rgb,
        source: DocumentCommentSource::Embedded,
        is_reply: dict.get(b"IRT").is_ok(),
        reply_to,
        key,
    })
}

fn comment_reference_key(document: &Document, value: &Object) -> Option<String> {
    let id = value.as_reference().ok()?;
    if let Some(dict) = annotation_dict(document, value).filter(|dict| is_lawpdf_comment_dict(dict))
    {
        if let Some(name) = dict.get(b"NM").ok().and_then(pdf_object_text) {
            return Some(format!("mine-{name}"));
        }
    }
    Some(format!("doc-{}-{}", id.0, id.1))
}

#[cfg(test)]
fn load_lawpdf_comments(source: &Path) -> Result<Vec<EditorAnnotation>> {
    Ok(load_lawpdf_annotations(source)?
        .into_iter()
        .filter(|annotation| matches!(annotation.kind, AnnotationKind::Comment { .. }))
        .collect())
}

pub fn sync_lawpdf_comments(source: &Path, comments: &[EditorAnnotation]) -> Result<usize> {
    let mut document = Document::load(source)
        .with_context(|| format!("failed to load source PDF {}", source.display()))?;
    prepare_rewrite(&mut document, source, source)?;
    let mut previous_comments = existing_comment_objects(&document);
    remove_lawpdf_comment_annotations(&mut document)?;
    let pages = document.get_pages();
    let mut saved = 0usize;

    for annotation in comments {
        if !matches!(annotation.kind, AnnotationKind::Comment { .. }) {
            continue;
        }

        let page_number = annotation.page_index as u32 + 1;
        let Some(page_id) = pages.get(&page_number).copied() else {
            continue;
        };
        let previous = match &annotation.kind {
            AnnotationKind::Comment { id, .. } => previous_comments.remove(id),
            _ => None,
        };
        let annotation_id = previous
            .as_ref()
            .map(|(id, _)| *id)
            .unwrap_or_else(|| document.new_object_id());
        let mut annotation = annotation.clone();
        pdf_page_geometry(&document, page_id)?.annotation(&mut annotation, true);
        let mut object = annotation_to_pdf_object(&annotation);
        preserve_comment_reply(&mut object, previous.as_ref());
        document.objects.insert(annotation_id, object);
        append_annotation(&mut document, page_id, annotation_id)?;
        saved += 1;
    }

    document.prune_objects();
    document.compress();
    save_document_in_place(&mut document, source)?;

    Ok(saved)
}

/// Keep object IDs of surviving comments so Acrobat/Preview reply and popup
/// references continue to point at their parent after a LawPDF save.
fn existing_comment_objects(document: &Document) -> HashMap<String, (ObjectId, Option<Object>)> {
    document
        .objects
        .iter()
        .filter_map(|(&object_id, object)| {
            let dict = object.as_dict().ok()?;
            if !is_lawpdf_comment_dict(dict) {
                return None;
            }
            let id = dict.get(b"NM").ok().and_then(pdf_object_text)?;
            Some((id, (object_id, dict.get(b"IRT").ok().cloned())))
        })
        .collect()
}

fn preserve_comment_reply(object: &mut Object, previous: Option<&(ObjectId, Option<Object>)>) {
    if let Some((_, Some(reply_to))) = previous {
        if let Ok(dict) = object.as_dict_mut() {
            dict.set("IRT", reply_to.clone());
        }
    }
}

pub fn save_with_ocr_text(
    source: &Path,
    destination: &Path,
    page_sizes: &[(f32, f32)],
    ocr_text: &[String],
) -> Result<SaveReport> {
    let pages = ocr_text
        .iter()
        .map(|s| OcrPage::from(s.as_str()))
        .collect::<Vec<_>>();
    save_with_ocr_pages(source, destination, page_sizes, &pages)
}

pub(crate) fn save_with_ocr_pages(
    source: &Path,
    destination: &Path,
    page_sizes: &[(f32, f32)],
    ocr: &[OcrPage],
) -> Result<SaveReport> {
    anyhow::ensure!(
        !same_file(source, destination),
        "Choose a different file for the searchable copy."
    );
    anyhow::ensure!(
        ocr.iter().any(|page| !page.trim().is_empty()),
        "No readable text was found. No copy was saved."
    );
    let mut document = Document::load(source)
        .with_context(|| format!("failed to load source PDF {}", source.display()))?;
    let report = prepare_rewrite(&mut document, source, destination)?;
    let pages = document.get_pages();
    anyhow::ensure!(
        ocr.len() == pages.len(),
        "The page count changed during OCR. Reopen the document and try again."
    );
    let unicode = ocr
        .iter()
        .any(|p| {
            !p.words.is_empty()
                || p.chars()
                    .any(|c| !c.is_control() && c != '?' && win_ansi_byte(c) == b'?')
        })
        .then(|| ocr_font::Font::embed(&mut document, ocr))
        .transpose()?;
    let font_id = unicode.as_ref().map(|f| f.id).unwrap_or_else(|| document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    }));
    for (index, page) in ocr.iter().enumerate() {
        if page.trim().is_empty() {
            continue;
        }
        let id = *pages
            .get(&(index as u32 + 1))
            .context("Missing OCR source page")?;
        let size = page_sizes.get(index).copied().unwrap_or((612., 792.));
        let name = add_ocr_font_resource(&mut document, id, font_id)?;
        let mut content = if let Some(font) = &unicode {
            font.content(page, size, pdf_page_geometry(&document, id)?, &name)?
        } else {
            legacy_ocr_text_content(page, size, &name)?
        };
        // Isolate the layer from transforms and clipping left by the scan.
        let mut streams = document.get_page_contents(id);
        if !streams.is_empty() {
            let save = document.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
            streams.insert(0, save);
            content.splice(0..0, b"\nQ\n".iter().copied());
        }
        streams.push(document.add_object(Stream::new(dictionary! {}, content)));
        document.get_object_mut(id)?.as_dict_mut()?.set(
            "Contents",
            Object::Array(streams.into_iter().map(Object::Reference).collect()),
        );
    }
    document.prune_objects();
    document.compress();
    save_document_in_place(&mut document, destination)?;
    Ok(report)
}

/// Copy inherited resources into this page. Mutating a shared dictionary or
/// shadowing it with a font-only dictionary can erase scans on other pages.
fn add_ocr_font_resource(
    document: &mut Document,
    page_id: ObjectId,
    font: ObjectId,
) -> Result<Vec<u8>> {
    let mut id = page_id;
    let mut resources = Dictionary::new();
    for _ in 0..64 {
        let page = document.get_dictionary(id)?;
        if let Ok(obj) = page.get(b"Resources") {
            resources = document.dereference(obj)?.1.as_dict()?.clone();
            break;
        }
        let Ok(parent) = page.get(b"Parent").and_then(Object::as_reference) else {
            break;
        };
        id = parent;
    }
    let mut fonts = match resources.get(b"Font") {
        Ok(obj) => document.dereference(obj)?.1.as_dict()?.clone(),
        Err(_) => Dictionary::new(),
    };
    let mut name = b"LawPDFOCR".to_vec();
    let mut suffix = 1;
    while fonts.has(&name) {
        name = format!("LawPDFOCR{suffix}").into_bytes();
        suffix += 1;
    }
    fonts.set(name.clone(), font);
    resources.set("Font", fonts);
    document
        .get_object_mut(page_id)?
        .as_dict_mut()?
        .set("Resources", resources);
    Ok(name)
}

#[cfg(test)]
fn ocr_text_content(text: &str, page_size: (f32, f32)) -> Result<Vec<u8>> {
    legacy_ocr_text_content(text, page_size, b"LawPDFOCR")
}

fn legacy_ocr_text_content(text: &str, page_size: (f32, f32), name: &[u8]) -> Result<Vec<u8>> {
    let (_, page_height) = page_size;
    let mut operations = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec![Object::Name(name.to_vec()), Object::Real(8.0)]),
        Operation::new("TL", vec![Object::Real(9.6)]),
        Operation::new("Tr", vec![Object::Integer(3)]),
        Operation::new(
            "Tm",
            vec![
                Object::Real(1.0),
                Object::Real(0.0),
                Object::Real(0.0),
                Object::Real(1.0),
                Object::Real(36.0),
                Object::Real((page_height - 36.0).max(36.0)),
            ],
        ),
    ];

    for line in ocr_pdf_lines(text) {
        operations.push(Operation::new(
            "Tj",
            vec![win_ansi_literal(&sanitize_pdf_text(&line))],
        ));
        operations.push(Operation::new("T*", vec![]));
    }
    operations.push(Operation::new("ET", vec![]));

    Content { operations }
        .encode()
        .context("failed to encode OCR text layer")
}

fn ocr_pdf_lines(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return vec![String::new()];
            }
            line.chars()
                .collect::<Vec<_>>()
                .chunks(96)
                .map(|chunk| chunk.iter().collect::<String>())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Encodes OCR text for the WinAnsi Helvetica font used by the invisible text
/// layer. Content-stream strings are font codes, not PDF text strings, so a
/// UTF-16 byte-order mark would be read as the characters "þÿ" followed by
/// interleaved zero bytes, breaking search on any line with "§" or curly
/// quotes. Characters outside Windows-1252 become "?".
fn win_ansi_literal(text: &str) -> Object {
    let bytes = text.chars().map(win_ansi_byte).collect::<Vec<_>>();
    Object::String(bytes, StringFormat::Literal)
}

fn win_ansi_byte(ch: char) -> u8 {
    match ch {
        '\u{20}'..='\u{7e}' => ch as u8,
        '\u{a0}'..='\u{ff}' => ch as u32 as u8,
        '\u{20ac}' => 0x80,
        '\u{201a}' => 0x82,
        '\u{0192}' => 0x83,
        '\u{201e}' => 0x84,
        '\u{2026}' => 0x85,
        '\u{2020}' => 0x86,
        '\u{2021}' => 0x87,
        '\u{02c6}' => 0x88,
        '\u{2030}' => 0x89,
        '\u{0160}' => 0x8a,
        '\u{2039}' => 0x8b,
        '\u{0152}' => 0x8c,
        '\u{017d}' => 0x8e,
        '\u{2018}' => 0x91,
        '\u{2019}' => 0x92,
        '\u{201c}' => 0x93,
        '\u{201d}' => 0x94,
        '\u{2022}' => 0x95,
        '\u{2013}' => 0x96,
        '\u{2014}' => 0x97,
        '\u{02dc}' => 0x98,
        '\u{2122}' => 0x99,
        '\u{0161}' => 0x9a,
        '\u{203a}' => 0x9b,
        '\u{0153}' => 0x9c,
        '\u{017e}' => 0x9e,
        '\u{0178}' => 0x9f,
        _ => b'?',
    }
}

fn sanitize_pdf_text(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
}

fn append_page_content_stream(
    document: &mut Document,
    page_id: ObjectId,
    stream_id: ObjectId,
) -> Result<()> {
    let existing = {
        let page = document.get_object(page_id)?.as_dict()?;
        page.get(b"Contents").ok().cloned()
    };

    let contents = match existing {
        Some(Object::Array(mut array)) => {
            array.push(Object::Reference(stream_id));
            Object::Array(array)
        }
        Some(Object::Reference(existing_id)) => Object::Array(vec![
            Object::Reference(existing_id),
            Object::Reference(stream_id),
        ]),
        Some(other) => Object::Array(vec![other, Object::Reference(stream_id)]),
        None => Object::Reference(stream_id),
    };

    document
        .get_object_mut(page_id)?
        .as_dict_mut()?
        .set("Contents", contents);
    Ok(())
}

fn annotation_to_pdf_object(annotation: &EditorAnnotation) -> Object {
    match &annotation.kind {
        AnnotationKind::Marker {
            color_rgb,
            opacity,
            style,
        } => {
            let rect = rect_array(annotation.rect);
            let quad_points = quad_points(annotation.rect);
            let subtype = match style {
                MarkerStyle::Highlight => b"Highlight".to_vec(),
                MarkerStyle::Underline => b"Underline".to_vec(),
            };
            let contents = match style {
                MarkerStyle::Highlight => "Highlighted text",
                MarkerStyle::Underline => "Underlined text",
            };
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Annot".to_vec()),
                "Subtype" => Object::Name(subtype),
                "Rect" => rect,
                "QuadPoints" => quad_points,
                "C" => color_array(*color_rgb),
                "CA" => Object::Real(*opacity),
                "Contents" => literal(contents),
                "LawPDF" => Object::Boolean(true),
                "F" => Object::Integer(4),
            })
        }
        AnnotationKind::TextBox {
            text,
            font_size,
            color_rgb,
        } => Object::Dictionary(dictionary! {
            "Type" => Object::Name(b"Annot".to_vec()),
            "Subtype" => Object::Name(b"FreeText".to_vec()),
            "Rect" => rect_array(annotation.rect),
            "Contents" => literal(text),
            "DA" => literal(format!("/Helv {font_size} Tf {} {} {} rg", color_rgb[0], color_rgb[1], color_rgb[2])),
            "LawPDF" => Object::Boolean(true),
            "LawFontSize" => Object::Real(*font_size),
            "C" => color_array(*color_rgb),
            "F" => Object::Integer(4),
        }),
        AnnotationKind::Comment {
            id,
            text,
            author,
            author_id,
            color_rgb,
            updated_at,
            created_at,
            anchor,
        } => Object::Dictionary(dictionary! {
            "Type" => Object::Name(b"Annot".to_vec()),
            "Subtype" => Object::Name(b"Text".to_vec()),
            "Rect" => rect_array(annotation.rect),
            "Contents" => literal(text),
            "T" => literal(author),
            "LawAuthorId" => literal(author_id),
            "NM" => literal(id),
            "M" => literal(updated_at),
            "CreationDate" => literal(created_at),
            "Name" => Object::Name(b"Comment".to_vec()),
            "Open" => Object::Boolean(false),
            "C" => color_array(*color_rgb),
            // Private key: the on-text anchor point for the dotted leader.
            "LawA" => Object::Array(vec![Object::Real(anchor.0), Object::Real(anchor.1)]),
            "LawPDF" => Object::Boolean(true),
            "F" => Object::Integer(4),
        }),
        AnnotationKind::Signature {
            signer,
            signed_at,
            strokes,
        } => {
            let mut contents = format!("Signed by {signer}");
            if !signed_at.trim().is_empty() {
                contents.push_str(&format!(" at {signed_at}"));
            }

            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Annot".to_vec()),
                "Subtype" => Object::Name(b"Ink".to_vec()),
                "Rect" => rect_array(annotation.rect),
                "InkList" => ink_list(strokes),
                "LawPDF" => Object::Boolean(true),
                "LawSigner" => literal(signer),
                "LawSignedAt" => literal(signed_at),
                "C" => color_array([0.0, 0.0, 0.0]),
                "Border" => Object::Array(vec![0.into(), 0.into(), 1.into()]),
                "Contents" => literal(contents),
                "F" => Object::Integer(4),
            })
        }
    }
}

fn lawpdf_comment_from_annotation(
    document: &Document,
    annotation: &Object,
    page_index: usize,
) -> Option<EditorAnnotation> {
    let dict = annotation_dict(document, annotation)?;
    if !is_lawpdf_comment_dict(dict) {
        return None;
    }

    let id = dict.get(b"NM").ok().and_then(pdf_object_text)?;
    let text = dict
        .get(b"Contents")
        .ok()
        .and_then(pdf_object_text)
        .unwrap_or_default();
    let rect = dict.get(b"Rect").ok().and_then(pdf_rect_from_object)?;
    let color_rgb = dict
        .get(b"C")
        .ok()
        .and_then(pdf_color_from_object)
        .unwrap_or([1.0, 0.86, 0.32]);
    let updated_at = dict
        .get(b"M")
        .ok()
        .and_then(pdf_object_text)
        .unwrap_or_default();
    let created_at = dict
        .get(b"CreationDate")
        .ok()
        .and_then(pdf_object_text)
        .unwrap_or_else(|| updated_at.clone());
    let author = dict
        .get(b"T")
        .ok()
        .and_then(pdf_object_text)
        .unwrap_or_default();
    let author_id = dict
        .get(b"LawAuthorId")
        .ok()
        .and_then(pdf_object_text)
        .unwrap_or_default();
    // Older files (and non-LawPDF readers) won't have the anchor; fall back to
    // the card's center so the leader still points somewhere sensible.
    let anchor = dict
        .get(b"LawA")
        .ok()
        .and_then(pdf_point_from_object)
        .unwrap_or((
            (rect.left + rect.right) * 0.5,
            (rect.top + rect.bottom) * 0.5,
        ));

    Some(EditorAnnotation {
        page_index,
        rect,
        kind: AnnotationKind::Comment {
            id,
            text,
            author,
            author_id,
            color_rgb,
            created_at,
            updated_at,
            anchor,
        },
    })
}

fn lawpdf_owned_annotation_from_pdf(
    document: &Document,
    annotation: &Object,
    page_index: usize,
) -> Option<EditorAnnotation> {
    let dict = annotation_dict(document, annotation)?;
    if is_lawpdf_comment_dict(dict) {
        return lawpdf_comment_from_annotation(document, annotation, page_index);
    }
    if !is_lawpdf_owned_dict(dict) {
        return None;
    }
    let subtype = dict.get(b"Subtype").ok().and_then(pdf_object_text)?;
    let rect = dict.get(b"Rect").ok().and_then(pdf_rect_from_object)?;
    let color_rgb = dict
        .get(b"C")
        .ok()
        .and_then(pdf_color_from_object)
        .unwrap_or([1.0, 0.93, 0.45]);
    let kind = match subtype.as_str() {
        "Highlight" | "Underline" => AnnotationKind::Marker {
            color_rgb,
            opacity: dict
                .get(b"CA")
                .ok()
                .and_then(pdf_number)
                .unwrap_or(0.42)
                .clamp(0.0, 1.0),
            style: if subtype == "Highlight" {
                MarkerStyle::Highlight
            } else {
                MarkerStyle::Underline
            },
        },
        "FreeText" => AnnotationKind::TextBox {
            text: dict
                .get(b"Contents")
                .ok()
                .and_then(pdf_object_text)
                .unwrap_or_default(),
            font_size: dict
                .get(b"LawFontSize")
                .ok()
                .and_then(pdf_number)
                .unwrap_or(12.0),
            color_rgb,
        },
        "Ink" => {
            let strokes = dict
                .get(b"InkList")
                .ok()?
                .as_array()
                .ok()?
                .iter()
                .map(|stroke| {
                    let values = stroke.as_array().ok()?;
                    if values.len() % 2 != 0 {
                        return None;
                    }
                    values
                        .chunks_exact(2)
                        .map(|pair| Some((pdf_number(&pair[0])?, pdf_number(&pair[1])?)))
                        .collect::<Option<Vec<_>>>()
                })
                .collect::<Option<Vec<_>>>()?;
            AnnotationKind::Signature {
                signer: dict
                    .get(b"LawSigner")
                    .ok()
                    .and_then(pdf_object_text)
                    .unwrap_or_default(),
                signed_at: dict
                    .get(b"LawSignedAt")
                    .ok()
                    .and_then(pdf_object_text)
                    .unwrap_or_default(),
                strokes,
            }
        }
        _ => return None,
    };
    Some(EditorAnnotation {
        page_index,
        rect,
        kind,
    })
}

fn pdf_uri_from_action(document: &Document, action: &Object) -> Option<String> {
    let dict = annotation_dict(document, action)?;
    let action_type = dict.get(b"S").ok().and_then(pdf_object_text)?;
    if !action_type.eq_ignore_ascii_case("URI") {
        return None;
    }

    dict.get(b"URI").ok().and_then(pdf_object_text)
}

fn normalize_web_url(uri: &str) -> Option<String> {
    let trimmed = uri.trim().trim_matches(char::from(0));
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(trimmed.to_owned())
    } else if lower.starts_with("www.") {
        Some(format!("https://{trimmed}"))
    } else {
        None
    }
}

fn remove_lawpdf_comment_annotations(document: &mut Document) -> Result<usize> {
    remove_lawpdf_annotations_matching(document, false)
}

fn remove_lawpdf_owned_annotations(document: &mut Document) -> Result<usize> {
    remove_lawpdf_annotations_matching(document, true)
}

fn remove_lawpdf_annotations_matching(
    document: &mut Document,
    include_owned: bool,
) -> Result<usize> {
    let pages = document.get_pages();
    let mut removed = 0usize;
    let mut removed_object_ids = Vec::new();

    for page_id in pages.values().copied() {
        let annots = {
            let page = document.get_object(page_id)?.as_dict()?;
            page.get(b"Annots").ok().cloned()
        };
        let Some(annots) = annots else {
            continue;
        };

        match annots {
            Object::Array(annots) => {
                let filtered = filter_lawpdf_comment_annots(
                    document,
                    annots,
                    &mut removed_object_ids,
                    &mut removed,
                    include_owned,
                );
                document
                    .get_object_mut(page_id)?
                    .as_dict_mut()?
                    .set("Annots", Object::Array(filtered));
            }
            Object::Reference(annots_id) => {
                let annots = document
                    .get_object(annots_id)?
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let filtered = filter_lawpdf_comment_annots(
                    document,
                    annots,
                    &mut removed_object_ids,
                    &mut removed,
                    include_owned,
                );
                let annots_array = document.get_object_mut(annots_id)?.as_array_mut()?;
                annots_array.clear();
                annots_array.extend(filtered);
            }
            annot => {
                if is_matching_lawpdf_annotation(document, &annot, include_owned) {
                    document
                        .get_object_mut(page_id)?
                        .as_dict_mut()?
                        .set("Annots", Object::Array(Vec::new()));
                    removed += 1;
                }
            }
        }
    }

    for id in removed_object_ids {
        document.objects.remove(&id);
    }

    Ok(removed)
}

fn filter_lawpdf_comment_annots(
    document: &Document,
    annots: Vec<Object>,
    removed_object_ids: &mut Vec<ObjectId>,
    removed: &mut usize,
    include_owned: bool,
) -> Vec<Object> {
    let mut kept = Vec::with_capacity(annots.len());
    for annot in annots {
        if is_matching_lawpdf_annotation(document, &annot, include_owned) {
            if let Object::Reference(id) = annot {
                removed_object_ids.push(id);
            }
            *removed += 1;
        } else {
            kept.push(annot);
        }
    }
    kept
}

fn is_matching_lawpdf_annotation(
    document: &Document,
    annotation: &Object,
    include_owned: bool,
) -> bool {
    annotation_dict(document, annotation).is_some_and(|dict| {
        if include_owned {
            lawpdf_owned_annotation_from_pdf(document, annotation, 0).is_some()
        } else {
            is_lawpdf_comment_dict(dict)
        }
    })
}

fn is_lawpdf_comment_dict(dict: &Dictionary) -> bool {
    dict.get(b"NM")
        .ok()
        .and_then(pdf_object_text)
        .is_some_and(|id| id.starts_with(LAWPDF_COMMENT_ID_PREFIX))
}

fn is_lawpdf_owned_dict(dict: &Dictionary) -> bool {
    matches!(dict.get(b"LawPDF"), Ok(Object::Boolean(true))) || is_lawpdf_comment_dict(dict)
}

fn annotation_dict<'a>(document: &'a Document, annotation: &'a Object) -> Option<&'a Dictionary> {
    match annotation {
        Object::Dictionary(dict) => Some(dict),
        Object::Reference(id) => document.get_object(*id).ok()?.as_dict().ok(),
        _ => None,
    }
}

fn append_annotation(
    document: &mut Document,
    page_id: ObjectId,
    annotation_id: ObjectId,
) -> Result<()> {
    let existing_annots = {
        let page = document.get_object(page_id)?.as_dict()?;
        page.get(b"Annots").ok().cloned()
    };

    match existing_annots {
        Some(Object::Array(mut annots)) => {
            annots.push(Object::Reference(annotation_id));
            document
                .get_object_mut(page_id)?
                .as_dict_mut()?
                .set("Annots", Object::Array(annots));
        }
        Some(Object::Reference(annots_id)) => {
            let annots = document.get_object_mut(annots_id)?.as_array_mut()?;
            annots.push(Object::Reference(annotation_id));
        }
        _ => {
            document.get_object_mut(page_id)?.as_dict_mut()?.set(
                "Annots",
                Object::Array(vec![Object::Reference(annotation_id)]),
            );
        }
    }

    Ok(())
}

fn rect_array(rect: PdfRect) -> Object {
    Object::Array(vec![
        Object::Real(rect.left),
        Object::Real(rect.bottom),
        Object::Real(rect.right),
        Object::Real(rect.top),
    ])
}

fn quad_points(rect: PdfRect) -> Object {
    Object::Array(vec![
        Object::Real(rect.left),
        Object::Real(rect.top),
        Object::Real(rect.right),
        Object::Real(rect.top),
        Object::Real(rect.left),
        Object::Real(rect.bottom),
        Object::Real(rect.right),
        Object::Real(rect.bottom),
    ])
}

fn color_array(rgb: [f32; 3]) -> Object {
    Object::Array(vec![
        Object::Real(rgb[0]),
        Object::Real(rgb[1]),
        Object::Real(rgb[2]),
    ])
}

fn pdf_object_text(object: &Object) -> Option<String> {
    match object {
        Object::String(bytes, _) if bytes.starts_with(&[0xfe, 0xff]) => {
            Some(String::from_utf16_lossy(
                &bytes[2..]
                    .chunks_exact(2)
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                    .collect::<Vec<_>>(),
            ))
        }
        Object::String(bytes, _) => Some(String::from_utf8_lossy(bytes).to_string()),
        Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).to_string()),
        _ => None,
    }
}

fn pdf_rect_from_object(object: &Object) -> Option<PdfRect> {
    let values = object.as_array().ok()?;
    if values.len() < 4 {
        return None;
    }
    Some(PdfRect::new(
        pdf_number(&values[0])?,
        pdf_number(&values[1])?,
        pdf_number(&values[2])?,
        pdf_number(&values[3])?,
    ))
}

fn pdf_point_from_object(object: &Object) -> Option<(f32, f32)> {
    let values = object.as_array().ok()?;
    if values.len() < 2 {
        return None;
    }
    Some((pdf_number(&values[0])?, pdf_number(&values[1])?))
}

fn pdf_color_from_object(object: &Object) -> Option<[f32; 3]> {
    let values = object.as_array().ok()?;
    if values.len() < 3 {
        return None;
    }
    Some([
        pdf_number(&values[0])?.clamp(0.0, 1.0),
        pdf_number(&values[1])?.clamp(0.0, 1.0),
        pdf_number(&values[2])?.clamp(0.0, 1.0),
    ])
}

fn pdf_number(object: &Object) -> Option<f32> {
    match object {
        Object::Integer(value) => Some(*value as f32),
        Object::Real(value) => Some(*value),
        _ => None,
    }
}

fn ink_list(strokes: &[Vec<(f32, f32)>]) -> Object {
    Object::Array(
        strokes
            .iter()
            .map(|stroke| {
                Object::Array(
                    stroke
                        .iter()
                        .flat_map(|(x, y)| [Object::Real(*x), Object::Real(*y)])
                        .collect(),
                )
            })
            .collect(),
    )
}

fn literal(value: impl AsRef<str>) -> Object {
    let text = value.as_ref();
    let bytes = if text.is_ascii() {
        text.as_bytes().to_vec()
    } else {
        let mut bytes = vec![0xfe, 0xff];
        bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        bytes
    };
    Object::String(bytes, StringFormat::Literal)
}

fn save_document_in_place(document: &mut Document, destination: &Path) -> Result<()> {
    crate::atomic_file::replace_with(destination, |file| document.save_to(file))
        .with_context(|| format!("failed to save {}", destination.display()))
}

pub fn sidecar_path_for_export(source: &Path, suffix: &str, extension: &str) -> PathBuf {
    let stem = source
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("document");
    source.with_file_name(format!("{stem}-{suffix}.{extension}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_size_is_bounded_even_for_extreme_aspect_ratios() {
        assert_eq!(
            raster_dimensions(612.0, 792.0, 3.125).unwrap(),
            (1913, 2476)
        );
        assert_eq!(
            raster_dimensions(500.0, 500.0, 100.0).unwrap(),
            (4000, 4000)
        );
        for (width, height, zoom) in [
            (0., 10., 1.),
            (10., -1., 1.),
            (f32::NAN, 1., 1.),
            (1., f32::INFINITY, 1.),
            (10., 20., f32::NAN),
            (1., 1e9, 1.),
        ] {
            assert!(raster_dimensions(width, height, zoom).is_err());
        }
    }

    #[test]
    fn hebrew_pdf_find_and_selection_use_the_same_logical_letters() {
        let engine = NativePdfEngine::new().unwrap();
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr/hebrew-native.pdf");
        let text = engine.load_page_text(&path, 0).unwrap();
        let glyphs = engine.load_page_text_chars(&path, 0).unwrap();
        assert_eq!(text, glyphs.iter().map(|c| c.ch).collect::<String>());
        assert!(text.starts_with("בית המשפט העליון"), "{text}");
        assert!(text.contains("סעיף 12 לחוק החוזים"), "{text}");
        assert!(text.contains("Contract law and civil rights"), "{text}");
        let matches = crate::text_search::match_ranges(&text, "בֵּית המשפט");
        assert_eq!(matches.len(), 2);
        assert!(glyphs[0].rect.unwrap().left > glyphs[6].rect.unwrap().left);
        assert_eq!(crate::text_search::match_ranges(&text, "בג\"ץ").len(), 1);
    }

    #[test]
    fn worker_pixels_match_pdfium_owned_bitmaps() {
        let directory = tempfile::tempdir().unwrap();
        let engine = NativePdfEngine::new().unwrap();
        let input = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/ocr/scanned-law-review-sample.pdf");
        for rotation in [0, 90, 180, 270] {
            let path = directory.path().join(format!("rotated-{rotation}.pdf"));
            let mut pdf = Document::load(&input).unwrap();
            let id = pdf.get_pages()[&1];
            let dict = pdf.get_object_mut(id).unwrap().as_dict_mut().unwrap();
            dict.set("Rotate", Object::Integer(rotation));
            if rotation == 180 {
                dict.set(
                    "CropBox",
                    Object::Array(
                        [17, 26, 577, 721]
                            .into_iter()
                            .map(Object::Integer)
                            .collect(),
                    ),
                );
            }
            pdf.save(&path).unwrap();
            engine
                .with_open_document(&path, |document| {
                    let page = document.pages().get(0)?;
                    for zoom in [0.33, 1.25] {
                        let width = (page.width().value * zoom).round() as i32;
                        let baseline = page
                            .render_with_config(&PdfRenderConfig::new().set_target_width(width))?;
                        let actual = render_rgba(&page, 0, PdfRenderConfig::new(), zoom)?;
                        assert_eq!(
                            (actual.width, actual.height),
                            (baseline.width() as usize, baseline.height() as usize)
                        );
                        assert!(
                            actual.rgba.as_slice() == baseline.as_rgba_bytes(),
                            "rotation {rotation} at {zoom}"
                        );
                    }
                    Ok(())
                })
                .unwrap();
        }
    }

    #[test]
    fn ocr_text_layer_uses_win_ansi_codes_for_legal_symbols() {
        let content = ocr_text_content(
            "See Restatement \u{a7} 79 \u{2014} \u{201c}bargained\u{201d} \u{2019}49 \u{3b1}",
            (612.0, 792.0),
        )
        .unwrap();
        assert!(!content.windows(2).any(|pair| pair == [0xfe, 0xff]));
        assert!(!content.contains(&0x00));
        for byte in [0xa7u8, 0x97, 0x93, 0x94, 0x92] {
            assert!(content.contains(&byte), "missing WinAnsi byte {byte:#x}");
        }
        assert_eq!(win_ansi_byte('\u{3b1}'), b'?');
        assert_eq!(win_ansi_byte('A'), b'A');
    }

    #[test]
    fn indexed_optimized_page_sizes_match_loaded_pdfium_geometry() {
        let directory = tempfile::tempdir().unwrap();
        let engine =
            NativePdfEngine::new().expect("PDFium must be available for the desktop tests");
        let crops = [
            [0, 0, 612, 792],
            [20, 40, 600, 760],
            [-30, -20, 650, 840],
            [100, 150, 400, 600],
        ];
        for (crop_number, crop) in crops.into_iter().enumerate() {
            for rotation in [0, 90, 180, 270] {
                for inherited in [false, true] {
                    let path = directory
                        .path()
                        .join(format!("size-{crop_number}-{rotation}-{inherited}.pdf"));
                    write_blank_pdf(&path);
                    let mut pdf = Document::load(&path).unwrap();
                    let page_id = pdf.get_pages()[&1];
                    let parent_id = pdf
                        .get_object(page_id)
                        .unwrap()
                        .as_dict()
                        .unwrap()
                        .get(b"Parent")
                        .unwrap()
                        .as_reference()
                        .unwrap();
                    let target = if inherited { parent_id } else { page_id };
                    let dictionary = pdf.get_object_mut(target).unwrap().as_dict_mut().unwrap();
                    dictionary.set("Rotate", Object::Integer(rotation));
                    dictionary.set(
                        "CropBox",
                        Object::Array(crop.into_iter().map(Object::Integer).collect()),
                    );
                    if rotation == 180 {
                        pdf.get_object_mut(page_id)
                            .unwrap()
                            .as_dict_mut()
                            .unwrap()
                            .set("UserUnit", Object::Integer(2));
                    }
                    save_document_in_place(&mut pdf, &path).unwrap();
                    let mut expected = engine
                        .with_open_document(&path, |document| {
                            let page = document.pages().get(0)?;
                            let indexed = document.pages().page_size(0)?;
                            let (width, height) = (page.width().value, page.height().value);
                            assert!((indexed.width().value - width).abs() < 0.001);
                            assert!((indexed.height().value - height).abs() < 0.001);
                            let mut legacy =
                                PageInfo::with_footnote_divider_y_from_top(width, height, None);
                            map_page_geometry(&mut legacy, native_page_geometry(&page));
                            Ok(legacy)
                        })
                        .unwrap();
                    let opened = engine.load_document_optimized(&path).unwrap();
                    assert_eq!(opened.page_count, 1);
                    assert!((opened.pages[0].width - expected.width).abs() < 0.001);
                    assert!((opened.pages[0].height - expected.height).abs() < 0.001);
                    expected.width = opened.pages[0].width;
                    expected.height = opened.pages[0].height;
                    assert_eq!(
                        serde_json::to_value(&opened.pages[0]).unwrap(),
                        serde_json::to_value(expected).unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn marks_round_trip_on_cropped_rotated_pages_and_after_rotation() {
        let directory = tempfile::tempdir().unwrap();
        for rotation in [0, 90, 180, 270] {
            let path = directory.path().join(format!("rotation-{rotation}.pdf"));
            write_blank_pdf(&path);
            let mut pdf = Document::load(&path).unwrap();
            let page_id = pdf.get_pages()[&1];
            let page = pdf.get_object_mut(page_id).unwrap().as_dict_mut().unwrap();
            page.set("Rotate", Object::Integer(rotation));
            page.set(
                "CropBox",
                Object::Array(vec![20.into(), 40.into(), 600.into(), 760.into()]),
            );
            save_document_in_place(&mut pdf, &path).unwrap();
            let mark = EditorAnnotation {
                page_index: 0,
                rect: PdfRect::new(50.0, 100.0, 180.0, 130.0),
                kind: AnnotationKind::Marker {
                    color_rgb: [1.0, 0.9, 0.2],
                    opacity: 0.4,
                    style: MarkerStyle::Highlight,
                },
            };
            save_with_annotations(&path, &path, &[mark.clone()]).unwrap();
            assert_eq!(load_lawpdf_annotations(&path).unwrap(), vec![mark.clone()]);
            let before = Document::load(&path).unwrap();
            let geometry = pdf_page_geometry(&before, before.get_pages()[&1]).unwrap();
            let raw_rect = geometry.rect(mark.rect, true);
            rotate_pdf_page(&path, 0, true).unwrap();
            let after = Document::load(&path).unwrap();
            let new_geometry = pdf_page_geometry(&after, after.get_pages()[&1]).unwrap();
            let mut expected = mark;
            expected.rect = new_geometry.rect(raw_rect, false);
            let loaded = load_lawpdf_annotations(&path).unwrap();
            assert_eq!(loaded, vec![expected]);
            save_with_annotations(&path, &path, &loaded).unwrap();
            assert_eq!(load_lawpdf_annotations(&path).unwrap(), loaded);
        }
    }

    #[test]
    fn rotate_pdf_page_persists_and_normalizes_quarter_turns() {
        let path = std::env::temp_dir().join(format!(
            "lawpdf-rotate-page-{}-unit.pdf",
            std::process::id()
        ));
        write_blank_pdf(&path);

        assert_eq!(rotate_pdf_page(&path, 0, true).unwrap(), 90);
        assert_eq!(stored_page_rotation(&path), 90);
        assert_eq!(rotate_pdf_page(&path, 0, false).unwrap(), 0);
        assert_eq!(stored_page_rotation(&path), 0);
        assert_eq!(rotate_pdf_page(&path, 0, false).unwrap(), 270);
        assert_eq!(stored_page_rotation(&path), 270);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn rotate_pdf_page_respects_inherited_rotation() {
        let path = std::env::temp_dir().join(format!(
            "lawpdf-rotate-inherited-{}-unit.pdf",
            std::process::id()
        ));
        write_blank_pdf(&path);
        let mut document = Document::load(&path).unwrap();
        let page_id = document.get_pages()[&1];
        let parent_id = match document
            .get_object(page_id)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Parent")
            .unwrap()
        {
            Object::Reference(id) => *id,
            _ => panic!("expected page parent reference"),
        };
        document
            .get_object_mut(parent_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Rotate", Object::Integer(270));
        save_document_in_place(&mut document, &path).unwrap();

        assert_eq!(rotate_pdf_page(&path, 0, true).unwrap(), 0);
        assert_eq!(stored_page_rotation(&path), 0);

        let _ = fs::remove_file(path);
    }

    fn stored_page_rotation(path: &Path) -> i64 {
        let document = Document::load(path).unwrap();
        let page_id = document.get_pages()[&1];
        match document
            .get_object(page_id)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Rotate")
            .unwrap()
        {
            Object::Integer(rotation) => *rotation,
            _ => panic!("expected integer page rotation"),
        }
    }

    #[test]
    fn vector_rules_from_operations_extracts_stroked_rect_cells() {
        let operations = vec![
            Operation::new(
                "re",
                vec![
                    Object::from(100),
                    Object::from(200),
                    Object::from(160),
                    Object::from(40),
                ],
            ),
            Operation::new("S", vec![]),
        ];

        let geometry = vector_rules_from_operations(&operations);

        assert_eq!(
            geometry.ruled_cells,
            vec![PdfRect::new(100.0, 200.0, 260.0, 240.0)]
        );
        assert_eq!(geometry.horizontal_rules.len(), 2);
        assert_eq!(geometry.vertical_rules.len(), 2);
    }

    #[test]
    fn vector_rules_from_operations_applies_ctm_to_line_segments() {
        let operations = vec![
            Operation::new(
                "cm",
                vec![
                    Object::from(1),
                    Object::from(0),
                    Object::from(0),
                    Object::from(1),
                    Object::from(10),
                    Object::from(20),
                ],
            ),
            Operation::new("m", vec![Object::from(0), Object::from(0)]),
            Operation::new("l", vec![Object::from(50), Object::from(0)]),
            Operation::new("S", vec![]),
        ];

        let geometry = vector_rules_from_operations(&operations);

        assert_eq!(geometry.horizontal_rules.len(), 1);
        let rule = geometry.horizontal_rules[0];
        assert_eq!(rule.left, 10.0);
        assert_eq!(rule.right, 60.0);
        assert!((rule.bottom - 19.5).abs() < 0.001);
        assert!((rule.top - 20.5).abs() < 0.001);
    }

    #[test]
    fn in_place_save_round_trips_highlights_and_comments_without_duplicates() {
        let path = std::env::temp_dir().join(format!(
            "lawpdf-annotations-roundtrip-{}-unit.pdf",
            std::process::id()
        ));
        write_blank_pdf(&path);
        let annotations = vec![
            EditorAnnotation {
                page_index: 0,
                rect: PdfRect::new(72.0, 650.0, 220.0, 668.0),
                kind: AnnotationKind::Marker {
                    color_rgb: [1.0, 0.93, 0.45],
                    opacity: 0.42,
                    style: MarkerStyle::Highlight,
                },
            },
            EditorAnnotation {
                page_index: 0,
                rect: PdfRect::new(500.0, 650.0, 530.0, 680.0),
                kind: AnnotationKind::Comment {
                    author: "Test Reader".to_owned(),
                    author_id: "test-reader-profile".to_owned(),
                    id: format!("{LAWPDF_COMMENT_ID_PREFIX}roundtrip"),
                    text: "Remember this point".to_owned(),
                    color_rgb: [1.0, 0.78, 0.28],
                    created_at: "2026-07-12T00:00:00Z".to_owned(),
                    updated_at: "2026-07-12T00:00:00Z".to_owned(),
                    anchor: (210.0, 659.0),
                },
            },
        ];

        save_with_annotations(&path, &path, &annotations).unwrap();
        assert_eq!(load_lawpdf_annotations(&path).unwrap().len(), 2);
        save_with_annotations(&path, &path, &annotations).unwrap();
        let loaded = load_lawpdf_annotations(&path).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().any(|annotation| matches!(
            annotation.kind,
            AnnotationKind::Marker {
                style: MarkerStyle::Highlight,
                ..
            }
        )));
        assert!(
            loaded
                .iter()
                .any(|annotation| matches!(annotation.kind, AnnotationKind::Comment { .. }))
        );
        let _ = fs::remove_file(path);
    }

    /// One page, an owner password, an empty user password: the "no copy"
    /// restriction found on court filings and journal downloads.
    const OWNER_PASSWORD_PDF: &[u8] = include_bytes!("../tests/fixtures/owner-password.pdf");

    fn temp_pdf_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "lawpdf-{label}-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    fn highlight_annotation() -> EditorAnnotation {
        EditorAnnotation {
            page_index: 0,
            rect: PdfRect::new(20.0, 90.0, 180.0, 110.0),
            kind: AnnotationKind::Marker {
                color_rgb: [1.0, 0.93, 0.45],
                opacity: 0.42,
                style: MarkerStyle::Highlight,
            },
        }
    }

    #[test]
    fn every_annotation_kind_survives_save_reopen_edit_and_delete() {
        let source = temp_pdf_path("all-annotations");
        write_blank_pdf(&source);
        let rect = PdfRect::new(72.0, 650.0, 220.0, 668.0);
        let mut annotations = vec![
            highlight_annotation(),
            EditorAnnotation {
                page_index: 0,
                rect,
                kind: AnnotationKind::Marker {
                    color_rgb: [0.2, 0.3, 0.4],
                    opacity: 0.7,
                    style: MarkerStyle::Underline,
                },
            },
            EditorAnnotation {
                page_index: 0,
                rect,
                kind: AnnotationKind::TextBox {
                    text: "Café § 2 — שלום".to_owned(),
                    font_size: 16.0,
                    color_rgb: [0.2, 0.3, 0.4],
                },
            },
            EditorAnnotation {
                page_index: 0,
                rect,
                kind: AnnotationKind::Signature {
                    signer: "Zoë".to_owned(),
                    signed_at: "2026-09-17".to_owned(),
                    strokes: vec![vec![(72.0, 651.0), (100.0, 660.0), (210.0, 653.0)]],
                },
            },
            EditorAnnotation {
                page_index: 0,
                rect,
                kind: AnnotationKind::Comment {
                    author: "Test Reader".to_owned(),
                    author_id: "test-reader-profile".to_owned(),
                    id: "LawPDF-comment-roundtrip-all".to_owned(),
                    text: "Check § 2".to_owned(),
                    color_rgb: [1.0, 0.8, 0.3],
                    created_at: "first".to_owned(),
                    updated_at: "later".to_owned(),
                    anchor: (210.0, 659.0),
                },
            },
        ];
        // An unrelated annotation must survive every LawPDF rewrite.
        let mut pdf = Document::load(&source).unwrap();
        let page = *pdf.get_pages().values().next().unwrap();
        let foreign = pdf.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "Rect" => rect_array(rect),
            "Contents" => literal("Other reader's note"),
        });
        append_annotation(&mut pdf, page, foreign).unwrap();
        pdf.save(&source).unwrap();
        for _ in 0..2 {
            save_with_annotations(&source, &source, &annotations).unwrap();
            assert_eq!(load_lawpdf_annotations(&source).unwrap(), annotations);
            let pdf = Document::load(&source).unwrap();
            let page = *pdf.get_pages().values().next().unwrap();
            assert_eq!(
                pdf.get_object(page)
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"Annots")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                annotations.len() + 1
            );
        }
        annotations.clear();
        save_with_annotations(&source, &source, &annotations).unwrap();
        assert!(load_lawpdf_annotations(&source).unwrap().is_empty());
        let pdf = Document::load(&source).unwrap();
        let page = *pdf.get_pages().values().next().unwrap();
        assert_eq!(
            pdf.get_object(page)
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Annots")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        fs::remove_file(source).unwrap();
    }

    #[test]
    fn concurrent_engines_render_and_close_annotated_documents_safely() {
        let source = temp_pdf_path("concurrent-engines");
        write_blank_pdf(&source);
        save_with_annotations(&source, &source, &[highlight_annotation()]).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        std::thread::scope(|scope| {
            for _ in 0..6 {
                let source = &source;
                let barrier = barrier.clone();
                scope.spawn(move || {
                    let engine = PdfEngine::new().unwrap();
                    barrier.wait();
                    for zoom in [0.25, 0.3, 0.35] {
                        let page = engine.render_page(source, 0, zoom).unwrap();
                        assert!(!page.rgba.as_slice().is_empty());
                        engine.close_document(source);
                    }
                    // Leave a native document cached so Drop is exercised while
                    // the other engines may still be rendering or closing.
                    engine.load_document(source).unwrap();
                });
            }
        });
        fs::remove_file(source).unwrap();
    }

    #[test]
    fn editor_does_not_double_paint_saved_marks_but_export_keeps_them() {
        let source = temp_pdf_path("annotation-render");
        write_blank_pdf(&source);
        let engine = PdfEngine::new().expect("PDFium is required for release QA");
        let blank = engine.render_page(&source, 0, 0.5).unwrap();
        engine.close_document(&source);
        save_with_annotations(&source, &source, &[highlight_annotation()]).unwrap();
        let exported = engine.render_page(&source, 0, 0.5).unwrap();
        let editor = engine
            .render_page_with_quality(&source, 0, 0.5, RenderQuality::Crisp)
            .unwrap();
        assert_ne!(
            exported.rgba, blank.rgba,
            "export includes the saved highlight"
        );
        assert_eq!(
            editor.rgba, blank.rgba,
            "editor draws the highlight separately"
        );
        // Force an uncached full render after the editor render: hidden flags
        // must not leak into subsequent exports from the same native document.
        let full_again = engine.render_page(&source, 0, 0.51).unwrap();
        assert!(
            full_again
                .rgba
                .as_slice()
                .chunks_exact(4)
                .any(|p| p[0] != p[2])
        );
        engine.close_document(&source);
        fs::remove_file(source).unwrap();
    }

    #[test]
    fn printing_checks_permissions_before_owner_protection_is_removed() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/owner-password.pdf");
        assert!(
            allows_printing_at(&source).unwrap(),
            "the fixture permits printing"
        );
        let directory = tempfile::tempdir().unwrap();
        for permitted in [false, true] {
            let mut document = Document::load(&source).unwrap();
            let mut permissions = lopdf::Permissions::all();
            permissions.set(lopdf::Permissions::PRINTABLE, permitted);
            let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
                document: &document,
                owner_password: "lawpdf-permission-test",
                user_password: "",
                key_length: 128,
                permissions,
            })
            .unwrap();
            document.encrypt(&state).unwrap();
            assert_eq!(
                allows_printing(&document),
                permitted,
                "encrypted dictionary"
            );
            let path = directory.path().join(format!("printing-{permitted}.pdf"));
            document.save(&path).unwrap();
            let loaded = Document::load(&path).unwrap();
            assert!(loaded.was_encrypted());
            assert!(
                loaded.trailer.get(b"Encrypt").is_err(),
                "lopdf removes the wrapper after decryption"
            );
            assert_eq!(
                allows_printing(&loaded),
                permitted,
                "retained encryption state"
            );
            assert_eq!(
                allows_printing_at(&path).unwrap(),
                permitted,
                "printing checks the actual source"
            );
        }
        assert!(allows_printing(&Document::with_version("1.7")));
    }

    #[test]
    fn owner_password_pdf_is_refused_in_place_and_unlocked_on_save_as() {
        let source = temp_pdf_path("owner-password");
        fs::write(&source, OWNER_PASSWORD_PDF).unwrap();
        let loaded = Document::load(&source).unwrap();
        assert_eq!(rewrite_hazard(&loaded), Some(RewriteHazard::Encrypted));

        let error = save_with_annotations(&source, &source, &[highlight_annotation()])
            .expect_err("in-place save into a protected PDF must be refused");
        assert!(
            error.to_string().contains("owner password"),
            "unexpected error: {error:#}"
        );
        assert_eq!(
            fs::read(&source).unwrap(),
            OWNER_PASSWORD_PDF,
            "a refused save must leave the original untouched"
        );

        let copy = temp_pdf_path("owner-password-copy");
        let report = save_with_annotations(&source, &copy, &[highlight_annotation()]).unwrap();
        assert!(report.owner_password_removed);
        assert!(report.backup.is_none());
        let unlocked = Document::load(&copy).unwrap();
        assert!(unlocked.trailer.get(b"Encrypt").is_err());
        assert!(unlocked.encryption_state.is_none());
        let page_id = *unlocked.get_pages().get(&1).unwrap();
        let content = unlocked.get_page_content(page_id).unwrap();
        assert!(
            content
                .windows(15)
                .any(|window| window == b"HELLO PLAINTEXT"),
            "the copy must carry readable page content"
        );
        assert_eq!(load_lawpdf_annotations(&copy).unwrap().len(), 1);

        let _ = fs::remove_file(source);
        let _ = fs::remove_file(copy);
    }

    #[test]
    fn signed_pdf_is_refused_in_place_but_copies() {
        let source = temp_pdf_path("signed");
        write_blank_pdf(&source);
        let mut document = Document::load(&source).unwrap();
        assert_eq!(rewrite_hazard(&document), None);
        let signature_id = document.new_object_id();
        document.objects.insert(
            signature_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Sig".to_vec()),
                "Filter" => Object::Name(b"Adobe.PPKLite".to_vec()),
                "ByteRange" => Object::Array(vec![Object::Integer(0), Object::Integer(1)]),
            }),
        );
        document
            .trailer
            .set("LawPDFTestSignature", Object::Reference(signature_id));
        document.save(&source).unwrap();
        let signed = Document::load(&source).unwrap();
        assert_eq!(rewrite_hazard(&signed), Some(RewriteHazard::Signed));

        let before = fs::read(&source).unwrap();
        let error = save_with_annotations(&source, &source, &[highlight_annotation()])
            .expect_err("in-place save into a signed PDF must be refused");
        assert!(
            error.to_string().contains("signed"),
            "unexpected error: {error:#}"
        );
        assert_eq!(fs::read(&source).unwrap(), before);

        let copy = temp_pdf_path("signed-copy");
        let report = save_with_annotations(&source, &copy, &[highlight_annotation()]).unwrap();
        assert!(!report.owner_password_removed);
        assert_eq!(load_lawpdf_annotations(&copy).unwrap().len(), 1);

        let _ = fs::remove_file(source);
        let _ = fs::remove_file(copy);
    }

    #[test]
    fn in_place_save_keeps_a_rolling_backup_of_the_previous_bytes() {
        let backup_root = std::env::temp_dir().join(format!(
            "lawpdf-backups-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let source = temp_pdf_path("backup-source");
        write_blank_pdf(&source);
        let original = fs::read(&source).unwrap();

        let backup = backup_before_rewrite_in(&source, &backup_root)
            .unwrap()
            .unwrap();
        assert!(backup.starts_with(&backup_root));
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert!(
            backup.file_name().and_then(|n| n.to_str()).is_some_and(
                |name| name.ends_with(source.file_name().and_then(|n| n.to_str()).unwrap())
            )
        );

        // A second backup of the same document replaces the first: one rolling
        // copy per path, not one per save.
        fs::write(&source, b"%PDF-1.5 changed").unwrap();
        let again = backup_before_rewrite_in(&source, &backup_root)
            .unwrap()
            .unwrap();
        assert_eq!(again, backup);
        assert_eq!(fs::read(&again).unwrap(), b"%PDF-1.5 changed");
        assert_eq!(fs::read_dir(&backup_root).unwrap().count(), 1);

        // The folder is bounded.
        for index in 0..3 {
            let extra = backup_root.join(format!("extra-{index}.pdf"));
            fs::write(&extra, b"x").unwrap();
        }
        prune_rewrite_backups(&backup_root, 2);
        assert_eq!(fs::read_dir(&backup_root).unwrap().count(), 2);

        let _ = fs::remove_dir_all(backup_root);
        let _ = fs::remove_file(source);
    }

    #[test]
    fn sync_lawpdf_comments_updates_without_duplicates_and_deletes() {
        let path = std::env::temp_dir().join(format!(
            "lawpdf-comments-sync-{}-{}.pdf",
            std::process::id(),
            "unit"
        ));
        write_blank_pdf(&path);

        let mut comment = EditorAnnotation {
            page_index: 0,
            rect: PdfRect::new(72.0, 700.0, 100.0, 728.0),
            kind: AnnotationKind::Comment {
                author: "Test Reader".to_owned(),
                author_id: "test-reader-profile".to_owned(),
                id: format!("{LAWPDF_COMMENT_ID_PREFIX}unit"),
                text: "First note".to_owned(),
                color_rgb: [1.0, 0.78, 0.28],
                created_at: "2026-05-29T00:00:00Z".to_owned(),
                updated_at: "2026-05-29T00:00:00Z".to_owned(),
                anchor: (86.0, 714.0),
            },
        };

        assert_eq!(sync_lawpdf_comments(&path, &[comment.clone()]).unwrap(), 1);
        let loaded = load_lawpdf_comments(&path).unwrap();
        assert_eq!(loaded.len(), 1);

        if let AnnotationKind::Comment {
            text, color_rgb, ..
        } = &mut comment.kind
        {
            *text = "Updated note".to_owned();
            *color_rgb = [0.46, 0.70, 1.0];
        }

        assert_eq!(sync_lawpdf_comments(&path, &[comment]).unwrap(), 1);
        let loaded = load_lawpdf_comments(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        match &loaded[0].kind {
            AnnotationKind::Comment {
                text, color_rgb, ..
            } => {
                assert_eq!(text, "Updated note");
                assert_eq!(*color_rgb, [0.46, 0.70, 1.0]);
            }
            _ => panic!("expected comment"),
        }

        assert_eq!(sync_lawpdf_comments(&path, &[]).unwrap(), 0);
        assert!(load_lawpdf_comments(&path).unwrap().is_empty());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn load_pdf_web_links_reads_uri_link_annotations() {
        let path = std::env::temp_dir().join(format!(
            "lawpdf-web-link-{}-{}.pdf",
            std::process::id(),
            "unit"
        ));
        write_link_pdf(&path, "https://example.com/path");

        let links = load_pdf_web_links(&path, 1).unwrap();

        assert_eq!(links.len(), 1);
        assert_eq!(links[0].len(), 1);
        assert_eq!(links[0][0].url, "https://example.com/path");
        assert_eq!(links[0][0].rect, PdfRect::new(72.0, 700.0, 180.0, 720.0));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn load_pdf_web_links_normalizes_www_and_ignores_non_web_actions() {
        let path = std::env::temp_dir().join(format!(
            "lawpdf-web-link-normalize-{}-{}.pdf",
            std::process::id(),
            "unit"
        ));
        write_link_pdf(&path, "www.example.com");

        let links = load_pdf_web_links(&path, 1).unwrap();

        assert_eq!(links[0][0].url, "https://www.example.com");
        assert_eq!(normalize_web_url("javascript:alert(1)"), None);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn foreign_comments_keep_authors_replies_and_geometry_through_save() {
        let path = temp_pdf_path("foreign-comments");
        write_blank_pdf(&path);
        let mut pdf = Document::load(&path).unwrap();
        let page_id = pdf.get_pages()[&1];
        let page = pdf.get_object_mut(page_id).unwrap().as_dict_mut().unwrap();
        page.set(
            "CropBox",
            Object::Array(vec![20.into(), 40.into(), 600.into(), 760.into()]),
        );
        page.set("Rotate", 90);
        let root = pdf.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Highlight",
            // An icon can sit in the margin; the quad is the source anchor.
            "Rect" => rect_array(PdfRect::new(580.0, 700.0, 600.0, 720.0)),
            "QuadPoints" => Object::Array(vec![100.into(),720.into(),180.into(),720.into(),100.into(),700.into(),180.into(),700.into()]),
            "Contents" => literal("Cite the statute here."), "T" => literal("Zoë Reviewer"),
            "C" => color_array([1.0, 0.0, 0.0]),
        });
        let reply = pdf.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect_array(PdfRect::new(100.0, 690.0, 120.0, 710.0)),
            "Contents" => literal("Added § 2."), "T" => literal("B. Author"),
            "IRT" => Object::Reference(root), "C" => color_array([0.0, 0.5, 1.0]),
        });
        append_annotation(&mut pdf, page_id, root).unwrap();
        append_annotation(&mut pdf, page_id, reply).unwrap();
        pdf.save(&path).unwrap();
        let load = || {
            let revision = crate::document_store::FileRevision::read(&path).unwrap();
            load_document_comments_checked(&path, &revision).unwrap()
        };
        let before = load();
        assert_eq!(before.len(), 2);
        let root_comment = before.iter().find(|comment| !comment.is_reply).unwrap();
        assert_eq!(root_comment.author.as_deref(), Some("Zoë Reviewer"));
        assert_eq!(root_comment.anchor, (670.0, 460.0));
        assert_eq!(root_comment.rect, PdfRect::new(660.0, 420.0, 680.0, 500.0));
        assert_eq!(root_comment.color_rgb, [1.0, 0.0, 0.0]);
        assert_eq!(
            before
                .iter()
                .find(|comment| comment.is_reply)
                .unwrap()
                .reply_to
                .as_deref(),
            Some(root_comment.key.as_str())
        );
        for _ in 0..2 {
            save_with_annotations(&path, &path, &[highlight_annotation()]).unwrap();
            assert_eq!(load(), before);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn foreign_reply_to_our_comment_survives_comment_rewrites() {
        let path = temp_pdf_path("foreign-reply-to-mine");
        write_blank_pdf(&path);
        let mut comment = EditorAnnotation {
            page_index: 0,
            rect: PdfRect::new(500.0, 650.0, 530.0, 680.0),
            kind: AnnotationKind::Comment {
                id: format!("{LAWPDF_COMMENT_ID_PREFIX}reply-root"),
                text: "Question".to_owned(),
                author: "Original name".to_owned(),
                author_id: "stable-local-profile".to_owned(),
                created_at: "created".to_owned(),
                updated_at: "updated".to_owned(),
                color_rgb: [0.2, 0.4, 0.7],
                anchor: (220.0, 660.0),
            },
        };
        save_with_annotations(&path, &path, &[comment.clone()]).unwrap();
        let mut pdf = Document::load(&path).unwrap();
        let page_id = pdf.get_pages()[&1];
        let root_id = existing_comment_objects(&pdf)
            .into_values()
            .next()
            .unwrap()
            .0;
        let reply = pdf.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "T" => literal("Other reader"),
            "Rect" => rect_array(comment.rect), "Contents" => literal("Answer"),
            "IRT" => Object::Reference(root_id),
        });
        append_annotation(&mut pdf, page_id, reply).unwrap();
        pdf.save(&path).unwrap();
        if let AnnotationKind::Comment { author, .. } = &mut comment.kind {
            *author = "New name".to_owned();
        }
        for _ in 0..2 {
            save_with_annotations(&path, &path, &[comment.clone()]).unwrap();
            assert_eq!(
                load_lawpdf_annotations(&path).unwrap(),
                vec![comment.clone()]
            );
            let revision = crate::document_store::FileRevision::read(&path).unwrap();
            let mut all = load_document_comments_checked(&path, &revision).unwrap();
            all.push(DocumentComment::from_editor_annotation(&comment).unwrap());
            let threads = crate::review_reading::group_comment_threads(&all);
            assert_eq!(threads.len(), 1);
            assert_eq!(threads[0].root.author.as_deref(), Some("New name"));
            assert_eq!(
                threads[0].replies[0].author.as_deref(),
                Some("Other reader")
            );
            assert_eq!(threads[0].replies[0].text, "Answer");
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn lazy_comment_load_rejects_a_different_source_revision() {
        let path = temp_pdf_path("comments-revision");
        write_blank_pdf(&path);
        let revision = crate::document_store::FileRevision::read(&path).unwrap();
        save_with_annotations(&path, &path, &[highlight_annotation()]).unwrap();
        assert!(
            load_document_comments_checked(&path, &revision)
                .unwrap_err()
                .to_string()
                .contains("changed outside")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_comment_identity_remains_unknown_and_saved_author_is_retained() {
        let pdf = Document::with_version("1.5");
        let legacy = Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "NM" => literal("LawPDF-comment-legacy"),
            "Rect" => rect_array(PdfRect::new(0.0, 0.0, 20.0, 20.0)),
            "Contents" => literal("An old note"), "T" => literal("Someone else"),
        });
        let annotation = lawpdf_comment_from_annotation(&pdf, &legacy, 0).unwrap();
        let comment = DocumentComment::from_editor_annotation(&annotation).unwrap();
        assert_eq!(comment.author.as_deref(), Some("Someone else"));
        assert_eq!(comment.author_id, None);
        assert!(!comment.is_owned_by("local-profile"));
        let mut journal = serde_json::to_value(&annotation).unwrap();
        let fields = journal["kind"]["Comment"].as_object_mut().unwrap();
        fields.remove("author");
        fields.remove("author_id");
        let restored: EditorAnnotation = serde_json::from_value(journal).unwrap();
        let restored = DocumentComment::from_editor_annotation(&restored).unwrap();
        assert_eq!(restored.author_id, None);
        assert_eq!(restored.author, None);
    }

    fn write_blank_pdf(path: &Path) {
        let mut document = Document::with_version("1.5");
        let catalog_id = document.new_object_id();
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();

        document.objects.insert(
            catalog_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Catalog".to_vec()),
                "Pages" => Object::Reference(pages_id),
            }),
        );
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Pages".to_vec()),
                "Kids" => Object::Array(vec![Object::Reference(page_id)]),
                "Count" => Object::Integer(1),
            }),
        );
        document.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Page".to_vec()),
                "Parent" => Object::Reference(pages_id),
                "MediaBox" => Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
                "Resources" => Object::Dictionary(dictionary! {}),
            }),
        );
        document.trailer.set("Root", Object::Reference(catalog_id));
        document.save(path).unwrap();
    }

    fn write_link_pdf(path: &Path, uri: &str) {
        let mut document = Document::with_version("1.5");
        let catalog_id = document.new_object_id();
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let link_id = document.new_object_id();

        document.objects.insert(
            catalog_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Catalog".to_vec()),
                "Pages" => Object::Reference(pages_id),
            }),
        );
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Pages".to_vec()),
                "Kids" => Object::Array(vec![Object::Reference(page_id)]),
                "Count" => Object::Integer(1),
            }),
        );
        document.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Page".to_vec()),
                "Parent" => Object::Reference(pages_id),
                "MediaBox" => Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
                "Resources" => Object::Dictionary(dictionary! {}),
                "Annots" => Object::Array(vec![Object::Reference(link_id)]),
            }),
        );
        document.objects.insert(
            link_id,
            Object::Dictionary(dictionary! {
                "Type" => Object::Name(b"Annot".to_vec()),
                "Subtype" => Object::Name(b"Link".to_vec()),
                "Rect" => Object::Array(vec![72.into(), 700.into(), 180.into(), 720.into()]),
                "Border" => Object::Array(vec![0.into(), 0.into(), 0.into()]),
                "A" => Object::Dictionary(dictionary! {
                    "S" => Object::Name(b"URI".to_vec()),
                    "URI" => literal(uri),
                }),
            }),
        );
        document.trailer.set("Root", Object::Reference(catalog_id));
        document.save(path).unwrap();
    }
}
