//! One job per document. Local image export uses the batch PDF worker so
//! scrolling both visible PDFs can keep using the interactive worker.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub struct LocalJob {
    pub epoch: u64,
    pub path: PathBuf,
    pub start_page: usize,
    pub bilingual: bool,
    pub cached: Vec<Option<OcrPage>>,
    pub save: Option<(PathBuf, Vec<(f32, f32)>)>,
    pub cancel: Arc<AtomicBool>,
}

impl LocalJob {
    pub fn spawn(self, tx: Sender<OcrEvent>) -> Result<(), String> {
        thread::Builder::new()
            .name("lawpdf-local-ocr".into())
            .spawn(move || {
                let outcome =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run(&tx)))
                        .unwrap_or_else(|_| {
                            Err("The OCR worker stopped unexpectedly. Retry OCR.".into())
                        });
                let (state, message) = match outcome {
                    Ok((warning, status)) => (
                        if warning {
                            OcrPageState::Empty
                        } else {
                            OcrPageState::Idle
                        },
                        status,
                    ),
                    Err(error) => (OcrPageState::Failed(error.clone()), error),
                };
                let _ = tx.send(OcrEvent {
                    path: self.path,
                    document_epoch: self.epoch,
                    page_index: usize::MAX,
                    state,
                    status: Some(message),
                    finished: true,
                });
            })
            .map(|_| ())
            .map_err(|e| format!("Could not start local OCR: {e}"))
    }

    fn run(&self, tx: &Sender<OcrEvent>) -> Result<(bool, String), String> {
        let count = self.cached.len();
        let mut pages = self
            .cached
            .iter()
            .cloned()
            .map(Option::unwrap_or_default)
            .collect::<Vec<_>>();
        let mut todo: Vec<_> = (0..count).filter(|&i| pages[i].trim().is_empty()).collect();
        todo.sort_by_key(|&i| (i.abs_diff(self.start_page), i < self.start_page));
        let mut failed = 0;
        let mut empty = Vec::new();
        let mut first_error = None;
        let mut used_fallback = false;
        let mut engine_label = "Cached OCR";
        if !todo.is_empty() {
            let engine =
                choose_engine(self.bilingual).map_err(|e| format!("OCR could not start. {e}"))?;
            engine_label = engine.label();
            let pdf = PdfEngine::new()
                .map_err(|e| format!("OCR could not open the PDF reader: {e:#}"))?;
            let dir = tempfile::Builder::new()
                .prefix("lawpdf-ocr-")
                .tempdir()
                .map_err(|e| format!("Could not create an OCR workspace: {e}"))?;
            for &i in &todo {
                if self.cancel.load(Ordering::Relaxed) {
                    break;
                }
                let send = |state, status| {
                    tx.send(OcrEvent {
                        document_epoch: self.epoch,
                        path: self.path.clone(),
                        page_index: i,
                        state,
                        status,
                        finished: false,
                    })
                    .map_err(|_| "The reader closed.".to_string())
                };
                send(
                    OcrPageState::Running,
                    Some(format!(
                        "{} · reading page {} of {count}",
                        engine.label(),
                        i + 1
                    )),
                )?;
                let image = dir.path().join("page.png");
                let result = pdf
                    .export_page_png(&self.path, i, &image, OCR_RENDER_SCALE)
                    .map_err(|e| format!("Could not render the page: {e:#}"))
                    .and_then(|_| recognize(engine, &image));
                let _ = std::fs::remove_file(&image);
                let state = match result {
                    Ok((page, fallback)) if !page.trim().is_empty() => {
                        used_fallback |= fallback;
                        pages[i] = page.clone();
                        OcrPageState::Done(page)
                    }
                    Ok(_) => {
                        empty.push(i + 1);
                        OcrPageState::Empty
                    }
                    Err(e) => {
                        failed += 1;
                        first_error.get_or_insert_with(|| format!("Page {}: {e}", i + 1));
                        OcrPageState::Failed(e)
                    }
                };
                send(state, None)?;
            }
        }
        let read = pages.iter().filter(|p| !p.trim().is_empty()).count();
        if self.cancel.load(Ordering::Relaxed) {
            return Ok((
                false,
                format!("OCR stopped. Kept text for {read} of {count} pages."),
            ));
        }
        if let Some(detail) = first_error {
            let suffix = if self.save.is_some() {
                " No copy was saved."
            } else {
                ""
            };
            return Err(format!(
                "OCR read {read} of {count} pages. {failed} failed.{suffix} {detail}"
            ));
        }
        if read == 0 {
            return Err("OCR found no readable text. Check the scan or retry with Hebrew + English. No copy was saved.".into());
        }
        let mut status = format!("{engine_label} read {read} of {count} pages.");
        if used_fallback {
            status.push_str(" Used offline fallback OCR.");
        }
        if !empty.is_empty() {
            let examples = empty
                .iter()
                .take(4)
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            status.push_str(&format!(
                " No text on {} page(s), including {examples}.",
                empty.len()
            ));
        }
        if let Some((path, sizes)) = &self.save {
            send_ocr_status(tx, self.epoch, &self.path, "Saving searchable copy…".into());
            crate::pdf_backend::save_with_ocr_pages(&self.path, path, sizes, &pages)
                .map_err(|e| format!("Could not save the searchable copy: {e:#}"))?;
            status.push_str(&format!(" Saved {}.", path.display()));
        }
        Ok((!empty.is_empty(), status))
    }
}
