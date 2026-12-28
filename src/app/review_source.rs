use super::*;
use crate::model::PageInfo;

/// Only snapshot the requested prefix. In particular a preview must cost the
/// same whether or not search/selection already loaded the rest of the PDF.
pub(super) struct ReviewInput {
    pages: Vec<PageInfo>,
    chars: Vec<Option<Arc<[PageTextChar]>>>,
    native: Vec<String>,
    ocr: Vec<OcrPageState>,
}

impl ReviewInput {
    pub(super) fn capture(doc: &LoadedDocument, ocr: &[OcrPageState], limit: usize) -> Self {
        Self {
            pages: doc.pages[..limit.min(doc.pages.len())].to_vec(),
            chars: doc.text_chars[..limit.min(doc.text_chars.len())].to_vec(),
            native: doc.native_text[..limit.min(doc.native_text.len())].to_vec(),
            ocr: ocr[..limit.min(ocr.len())].to_vec(),
        }
    }

    pub(super) fn prepare(self, request: &mut LiquidMode2Request) {
        let (pages, overrides) = select_text(&self.pages, &self.chars, &self.native, &self.ocr);
        request.deep_source_lines = layout_roles::deep_source_lines_for_pages_with_text_overrides(
            &self.pages,
            &self.chars,
            &pages,
            &overrides,
        );
        request.pages = pages;
    }
}

pub(super) fn select_text(
    pages: &[PageInfo],
    chars: &[Option<Arc<[PageTextChar]>>],
    native: &[String],
    ocr: &[OcrPageState],
) -> (Vec<String>, Vec<bool>) {
    layout_roles::source_pages_from_text_chars(pages, chars)
        .into_iter()
        .enumerate()
        .map(|(i, layout)| {
            let native = native.get(i).map_or("", |text| text.trim());
            let layout = layout.as_deref().unwrap_or_default().trim();
            let ocr = ocr.get(i).and_then(OcrPageState::text).unwrap_or_default();
            let prefer = should_prefer_ocr_page_text(native, ocr);
            // Physical x-order is not reading order for Hebrew. Keep the
            // same logical text as Find, including when deep layout is built.
            let hebrew = crate::hebrew::contains(native);
            let text = if prefer {
                ocr
            } else if hebrew {
                native
            } else if !layout.is_empty() {
                layout
            } else if !native.is_empty() {
                native
            } else {
                ocr
            };
            let override_text = !ocr.trim().is_empty()
                && (native.is_empty() || should_prefer_ocr_page_text(native, ocr.trim()));
            (text.to_owned(), override_text || hebrew)
        })
        .unzip()
}

pub(super) fn page_for_block(document: &LiquidDocument, block: usize) -> Option<usize> {
    document
        .block_source_lines
        .iter()
        .find(|source| source.block_index == block)?
        .lines
        .first()
        .map(|line| line.page_index)
}

#[derive(Default)]
pub(super) struct Job {
    pub(super) token: Arc<()>,
    probe: Probe,
}

#[derive(Default, PartialEq, Eq)]
enum Probe {
    #[default]
    Unchecked,
    Waiting,
    Checked,
}

pub(super) enum ReviewResult {
    CacheMiss(u64, std::sync::Weak<()>),
    Finished(LiquidMode2Event, Option<Indexes>),
}

impl PdfEditorApp {
    /// Probe once per open document and runtime. A miss on open must not
    /// start text extraction unless the reader has actually requested it.
    pub(super) fn checking_review_cache(&mut self, ctx: &Context) -> bool {
        if self.liquid_mode2_preview_spawned || self.liquid_mode2_full_spawned {
            return false;
        }
        let Some(document) = &self.document else {
            return false;
        };
        let document_epoch = self.document_epoch;
        let job = self.review_jobs.entry(document_epoch).or_default();
        if job.probe != Probe::Unchecked {
            return job.probe == Probe::Waiting;
        }
        // Opening a cached pre-OCR Review would hide newly recognized text.
        if has_usable_ocr_text(&self.ocr_states) {
            job.probe = Probe::Checked;
            return false;
        }
        job.probe = Probe::Waiting;
        let generation = Arc::downgrade(&job.token);
        let path = document.path.clone();
        let runtime_choice = self.liquid_mode2_runtime_choice;
        let use_pymupdf = self.settings.liquid_mode2_use_pymupdf_blocks;
        let use_regions = self.settings.liquid_mode2_use_pp_footnote_regions;
        let tx = self.liquid_mode2_tx.clone();
        let ctx = ctx.clone();
        let result = std::thread::Builder::new()
            .name("lawpdf-review-cache".into())
            .spawn(move || {
                let cached = std::panic::catch_unwind(|| {
                    let document = load_fast_cached_liquid_mode2_document(
                        &path,
                        use_pymupdf,
                        use_regions,
                        runtime_choice,
                    )?;
                    if generation.strong_count() == 0 {
                        return None;
                    }
                    let indexes = Indexes::new(&document);
                    Some((document, indexes))
                })
                .ok()
                .flatten();
                let message = match cached {
                    Some((document, indexes)) => ReviewResult::Finished(
                        LiquidMode2Event {
                            document_epoch,
                            path,
                            generation,
                            runtime_choice,
                            complete: true,
                            preview_page_count: None,
                            result: Ok(document),
                        },
                        Some(indexes),
                    ),
                    None => ReviewResult::CacheMiss(document_epoch, generation),
                };
                let _ = tx.send(message);
                ctx.request_repaint();
            });
        if result.is_err() {
            job.probe = Probe::Checked;
            return false;
        }
        true
    }

    pub(super) fn finish_review_cache_probe(&mut self, epoch: u64) {
        if let Some(job) = self.review_jobs.get_mut(&epoch) {
            job.probe = Probe::Checked;
        }
    }
}

/// Constructed before delivery. A complete volume can otherwise spend several
/// frames' worth of time finding headings and cross-references on the UI thread.
pub(super) struct Indexes {
    pub(super) footnotes: HashMap<u16, String>,
    pub(super) references: review_references::ReferenceIndex,
    pub(super) derived: ReviewDerivedCache,
}

impl Indexes {
    pub(super) fn new(document: &LiquidDocument) -> Self {
        let hidden = review_hidden_display_mask(&document.blocks);
        Self {
            footnotes: build_liquid_footnote_index(&document.blocks),
            references: review_references::ReferenceIndex::new(document),
            derived: ReviewDerivedCache {
                key: None,
                outline: Arc::new(liquid_outline_with_mask(&document.blocks, &hidden)),
                hidden_contents: Arc::new(hidden),
                feedback_ids: Arc::new(
                    document
                        .blocks
                        .iter()
                        .enumerate()
                        .map(|(index, block)| {
                            liquid_feedback_id(&document.source_signature, index, block)
                        })
                        .collect(),
                ),
                note_indices: Arc::new(
                    document
                        .blocks
                        .iter()
                        .enumerate()
                        .filter_map(|(index, block)| {
                            is_review_note_display_block(block).then_some(index)
                        })
                        .collect(),
                ),
                needs_ocr: liquid_document_needs_ocr(document),
                low_confidence: liquid_reflow_low_confidence(document),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars_at(x: f32) -> Arc<[PageTextChar]> {
        "Some words"
            .chars()
            .enumerate()
            .map(|(i, ch)| {
                let left = x + 6.0 * i as f32;
                PageTextChar {
                    ch,
                    rect: Some(PdfRect::new(left, 700.0, left + 5.0, 711.0)),
                    font_size: Some(11.0),
                    bold: false,
                    italic: false,
                }
            })
            .collect()
    }

    #[test]
    fn hebrew_review_retains_logical_search_and_source_pages() {
        let engine = crate::pdf_backend::PdfEngine::new().unwrap();
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr/hebrew-native.pdf");
        let mut source = engine.load_document(&path).unwrap();
        let native = engine.load_page_text(&path, 0).unwrap();
        source.native_text[0] = native.clone();
        source.text_chars[0] = Some(engine.load_page_text_chars(&path, 0).unwrap().into());
        let mut request = LiquidMode2Request {
            document_epoch: 1,
            path,
            title: "חוזה".into(),
            pages: vec![],
            deep_source_lines: vec![],
            use_pymupdf_blocks: false,
            use_pp_footnote_regions: false,
            external_emissions_path: None,
            runtime_choice: Default::default(),
            preview_only: false,
            skip_progressive_preview: true,
        };
        ReviewInput::capture(&source, &[], 1).prepare(&mut request);
        assert_eq!(request.pages[0], native.trim());
        let review = crate::liquid2::prepare_liquid_mode2_document(request).unwrap();
        for term in ["בית המשפט העליון", "פסק דין", "סעיף 12", "Contract law"]
        {
            let hits = search_state::review_search_hits(&review, term);
            assert!(!hits.is_empty(), "Missing {term} in {:?}", review.blocks);
            assert_eq!(
                page_for_block(&review, hits[0].block_index.unwrap()),
                Some(0)
            );
        }
    }

    #[test]
    fn opening_preview_snapshot_stops_at_limit_and_shares_glyphs() {
        let (mut app, _, _) = annotation_saving::tests::fixture();
        let doc = app.document.as_mut().unwrap();
        doc.page_count = 8;
        doc.pages.resize(8, PageInfo::new(612., 792.));
        doc.text_chars = vec![Some(chars_at(50.)); 8];
        doc.native_text.resize(8, "loaded".into());
        let input = ReviewInput::capture(doc, &vec![OcrPageState::Idle; 8], 4);
        assert_eq!(
            (
                input.pages.len(),
                input.chars.len(),
                input.native.len(),
                input.ocr.len()
            ),
            (4, 4, 4, 4)
        );
        assert!(Arc::ptr_eq(
            input.chars[3].as_ref().unwrap(),
            doc.text_chars[3].as_ref().unwrap()
        ));
    }

    #[test]
    fn cached_review_requests_only_missing_page_then_tracks_replaced_glyphs() {
        let (mut app, _, rx) = annotation_saving::tests::fixture();
        let doc = app.document.as_mut().unwrap();
        doc.page_count = 2;
        doc.pages.push(PageInfo::new(612., 792.));
        doc.text_chars.push(Some(chars_at(45.)));
        app.pending_source_lines = vec![(0, 0)];
        app.finish_source_highlight();
        app.finish_source_highlight();
        assert!(matches!(
            rx.try_recv(),
            Ok(RenderRequest::TextCharsAsync { page_index: 0, .. })
        ));
        assert!(rx.try_recv().is_err());
        assert!(app.liquid_provenance_highlight.is_empty());
        let doc = app.document.as_mut().unwrap();
        doc.text_chars[0] = Some(chars_at(65.));
        let full = layout_roles::deep_source_lines_for_pages(&doc.pages, &doc.text_chars);
        let line = full.iter().find(|line| line.page_index == 0).unwrap();
        app.finish_source_highlight();
        assert!(app.pending_source_lines.is_empty());
        assert_eq!(
            app.liquid_provenance_highlight,
            vec![(
                0,
                PdfRect::new(line.left, line.bottom, line.right, line.top)
            )]
        );
        assert_eq!(app.review_source_geometry.as_ref().unwrap().pages.len(), 1);
        app.document.as_mut().unwrap().text_chars[0] = Some(chars_at(91.));
        let rects = app.review_source_geometry_for_pages([0, 1]).unwrap();
        assert_eq!(rects[&(0, 0)].left, 91.);
        assert_eq!(rects[&(1, 0)].left, 45.);
    }

    #[test]
    fn reset_rejects_already_queued_results_for_the_same_path_and_epoch() {
        let (mut app, ctx, _) = annotation_saving::tests::fixture();
        let epoch = app.document_epoch;
        let event = LiquidMode2Event {
            generation: Arc::downgrade(&app.review_jobs.entry(epoch).or_default().token),
            document_epoch: epoch,
            path: app.document.as_ref().unwrap().path.clone(),
            complete: true,
            preview_page_count: None,
            runtime_choice: app.liquid_mode2_runtime_choice,
            result: Err("obsolete error".into()),
        };
        app.liquid_mode2_tx
            .send(ReviewResult::Finished(event, None))
            .unwrap();
        app.reset_liquid_mode2_jobs();
        app.review_jobs.entry(epoch).or_default();
        app.poll_liquid_mode2_results(&ctx);
        assert!(!matches!(app.liquid_mode2_state, LiquidState::Failed(_)));
        assert!(app.notices.is_empty());
    }
}
