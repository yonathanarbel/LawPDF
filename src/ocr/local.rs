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
    pub page_sizes: Vec<(f32, f32)>,
    pub save: Option<PathBuf>,
    pub cancel: Arc<AtomicBool>,
}

// Scanners often write pixel counts as point sizes. Keep ordinary PDFs at
// the existing sampling rate, but bound the work for those scans and give
// unusually small pages enough pixels for the recognizer.
fn scan_scale(size: (f32, f32)) -> f32 {
    let side = size.0.max(size.1);
    if side.is_finite() && side > 0.0 {
        (side * OCR_RENDER_SCALE).clamp(1720., 2800.) / side
    } else {
        OCR_RENDER_SCALE
    }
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
        if count != self.page_sizes.len() {
            return Err("Page sizes changed. Reopen the PDF before retrying OCR.".into());
        }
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
                    .export_page_png(&self.path, i, &image, scan_scale(self.page_sizes[i]))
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
        if let Some(path) = &self.save {
            send_ocr_status(tx, self.epoch, &self.path, "Saving searchable copy…".into());
            crate::pdf_backend::save_with_ocr_pages(&self.path, path, &self.page_sizes, &pages)
                .map_err(|e| format!("Could not save the searchable copy: {e:#}"))?;
            status.push_str(&format!(" Saved {}.", path.display()));
        }
        Ok((!empty.is_empty(), status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_scale_limits_oversized_scans_without_shrinking_normal_pages() {
        assert_eq!(scan_scale((612., 792.)), OCR_RENDER_SCALE);
        assert_eq!(scan_scale((792., 612.)), OCR_RENDER_SCALE);
        assert!((scan_scale((4960., 7016.)) * 7016. - 2800.).abs() < 0.01);
        assert!((scan_scale((300., 230.)) * 300. - 1720.).abs() < 0.01);
        assert_eq!(scan_scale((0., 0.)), OCR_RENDER_SCALE);
    }
}
