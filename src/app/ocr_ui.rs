//! OCR ownership follows the document, even when a different pane has focus.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct LocalRun {
    cancel: Arc<AtomicBool>,
    prior: Vec<OcrPageState>,
    changed: bool,
    pub(super) completed: usize,
}

impl Drop for LocalRun {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl PdfEditorApp {
    pub(super) fn local_bilingual(&self) -> bool {
        self.ocr_bilingual
            || (self.search_state.open && crate::hebrew::contains(&self.search_state.query))
    }

    pub(super) fn ocr_language_control(&mut self, ui: &mut egui::Ui) {
        if self.search_state.open && crate::hebrew::contains(&self.search_state.query) {
            let mut on = true;
            ui.add_enabled(false, egui::Checkbox::new(&mut on, "Hebrew + English OCR"))
                .on_disabled_hover_text("Enabled automatically for this Hebrew search.");
        } else {
            ui.checkbox(&mut self.ocr_bilingual, "Hebrew + English OCR")
                .on_hover_text("Read both languages on this computer. A Hebrew search also selects this option automatically.");
        }
    }

    pub(super) fn draw_local_ocr_button(&mut self, ui: &mut egui::Ui, label: &str) -> bool {
        if let Some(job) = self.local_ocr_jobs.get(&self.document_epoch) {
            let stopping = job.cancel.load(Ordering::Relaxed);
            let clicked = ui
                .add_enabled(
                    !stopping,
                    egui::Button::new(if stopping {
                        "Stopping OCR…"
                    } else {
                        "Stop OCR"
                    }),
                )
                .on_hover_text("Finish this page and keep recognized pages.")
                .clicked();
            if clicked {
                self.stop_local_ocr(self.document_epoch);
            }
            return clicked;
        }
        let clicked = ui
            .add_enabled(
                self.document.is_some() && !self.ocr_is_active(),
                egui::Button::new(label),
            )
            .on_hover_text(LOCAL_OCR_HOVER)
            .clicked();
        if clicked {
            self.start_ocr();
        }
        clicked
    }

    pub(super) fn draw_pair_ocr_button(&mut self, ui: &mut egui::Ui) {
        let Some(mode) = self.sbs_mode else { return };
        let pair = [mode.left_epoch, mode.right_epoch];
        let active = pair
            .iter()
            .all(|epoch| self.local_ocr_jobs.contains_key(epoch));
        let label = if active {
            "Stop OCR on both PDFs"
        } else {
            "Run local OCR on both PDFs"
        };
        if ui.button(label).on_hover_text("Read both documents on this computer. Each keeps its own progress and search results.").clicked() {
            let bilingual = self.local_bilingual();
            for epoch in pair {
                if active {
                    self.stop_local_ocr(epoch);
                } else {
                    self.start_local_for(epoch, bilingual, None);
                }
            }
            ui.close();
        }
    }

    pub(super) fn stop_local_ocr(&self, epoch: u64) {
        if let Some(job) = self.local_ocr_jobs.get(&epoch) {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn start_ocr(&mut self) {
        self.start_local_for(self.document_epoch, self.local_bilingual(), None);
    }

    pub(super) fn start_local_for(&mut self, epoch: u64, bilingual: bool, save: Option<PathBuf>) {
        if self.local_ocr_jobs.contains_key(&epoch) {
            return;
        }
        let (doc, index, states, progress) = if epoch == self.document_epoch {
            let Some(doc) = self.document.as_ref() else {
                return;
            };
            (
                doc,
                self.page_index,
                &mut self.ocr_states,
                &mut self.ocr_progress,
            )
        } else if let Some(tab) = self.tabs.iter_mut().find(|t| t.document_epoch == epoch) {
            (
                &tab.document,
                tab.page_index,
                &mut tab.ocr_states,
                &mut tab.ocr_progress,
            )
        } else {
            return;
        };
        if progress.is_some()
            || states
                .iter()
                .any(|s| matches!(s, OcrPageState::Pending | OcrPageState::Running))
        {
            return;
        }
        states.resize(doc.page_count, OcrPageState::Idle);
        let prior = states.clone();
        let cached: Vec<_> = states
            .iter()
            .map(|s| {
                s.page()
                    .filter(|p| !bilingual || p.bilingual || crate::hebrew::contains(&p.text))
                    .cloned()
            })
            .collect();
        let initial_completed = cached.iter().flatten().count();
        let count = doc.page_count;
        if save.is_none() && initial_completed == count {
            let message = format!("{} already has OCR text for all {count} pages.", doc.title);
            self.push_info_notice(message);
            return;
        }
        for (state, page) in states.iter_mut().zip(&cached) {
            if page.is_none() {
                *state = OcrPageState::Pending;
            }
        }
        *progress = Some(OcrProgress {
            started_at: Instant::now(),
            initial_completed,
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let job = crate::ocr::LocalJob {
            epoch,
            path: doc.path.clone(),
            start_page: index,
            bilingual,
            cached,
            page_sizes: doc.pages.iter().map(|p| (p.width, p.height)).collect(),
            save,
            cancel: cancel.clone(),
        };
        let tx = self.ocr_result_sender(epoch, count);
        match job.spawn(tx) {
            Ok(()) => {
                self.local_ocr_jobs.insert(
                    epoch,
                    LocalRun {
                        cancel,
                        prior,
                        changed: false,
                        completed: initial_completed,
                    },
                );
                if epoch == self.document_epoch {
                    self.status = "Starting local OCR…".into();
                }
            }
            Err(err) => {
                if epoch == self.document_epoch {
                    self.ocr_states = prior;
                    self.ocr_progress = None;
                } else if let Some(tab) = self.tabs.iter_mut().find(|t| t.document_epoch == epoch) {
                    tab.ocr_states = prior;
                    tab.ocr_progress = None;
                }
                self.push_error_notice(err);
            }
        }
    }

    pub(super) fn ocr_result_sender(&self, epoch: u64, page_count: usize) -> Sender<OcrEvent> {
        if let Some(session) = self.annotation_sessions.get(&epoch) {
            crate::ocr::cached_events(
                session.revision.clone(),
                page_count,
                self.ocr_tx.clone(),
                self.repaint_context.clone(),
            )
        } else {
            worker_waking_sender(self.ocr_tx.clone(), self.repaint_context.clone())
        }
    }

    // Only the terminal event may unlock another job. Reading the last page
    // still leaves a possibly long searchable-copy write to finish.
    pub(super) fn receive_ocr(&mut self, ctx: &Context, event: OcrEvent) -> bool {
        let epoch = event.document_epoch;
        let current = self.is_current_document(epoch, &event.path);
        let job = self.local_ocr_jobs.get_mut(&epoch);
        let local = job.is_some();
        let (states, progress, status, chat, document) = if current {
            (
                &mut self.ocr_states,
                &mut self.ocr_progress,
                &mut self.status,
                &mut self.chat_ui.state,
                self.document.as_mut().expect("current OCR document"),
            )
        } else if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| t.document_epoch == epoch && t.document.path == event.path)
        {
            (
                &mut tab.ocr_states,
                &mut tab.ocr_progress,
                &mut tab.status,
                &mut tab.chat_state,
                &mut tab.document,
            )
        } else {
            return false;
        };
        if let Some(message) = &event.status {
            status.clone_from(message);
        }
        if event.finished {
            *progress = None;
            let ended = self.local_ocr_jobs.remove(&epoch);
            let changed = ended
                .as_ref()
                .map_or_else(|| has_usable_ocr_text(states), |job| job.changed);
            for (i, state) in states.iter_mut().enumerate() {
                if matches!(state, OcrPageState::Pending | OcrPageState::Running) {
                    *state = ended
                        .as_ref()
                        .and_then(|r| r.prior.get(i))
                        .cloned()
                        .unwrap_or(OcrPageState::Idle);
                }
            }
            let message = format!("{} · {status}", crate::hebrew::file_label(&document.title));
            match event.state {
                OcrPageState::Failed(_) => self.push_error_notice(message),
                OcrPageState::Empty => self.push_warning_notice(message),
                _ => self.push_info_notice(message),
            }
            if changed && !current {
                self.review_jobs.remove(&epoch);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.document_epoch == epoch) {
                    tab.liquid_state = LiquidState::Idle;
                    tab.liquid_mode2_state = LiquidState::Idle;
                    tab.liquid_mode2_complete = false;
                    tab.liquid_mode2_preview_spawned = false;
                    tab.liquid_mode2_full_spawned = false;
                    tab.search_hits.clear();
                    tab.selected_hit = None;
                }
            }
            return current && changed;
        }
        let Some(state) = states.get_mut(event.page_index) else {
            if let OcrPageState::Failed(err) = event.state {
                let message = format!("{} · {err}", crate::hebrew::file_label(&document.title));
                self.push_error_notice(message);
            }
            return false;
        };
        let done = event.state.text().is_some();
        let failed = matches!(event.state, OcrPageState::Failed(_) | OcrPageState::Empty);
        let previous = job
            .as_ref()
            .and_then(|j| j.prior.get(event.page_index))
            .filter(|s| s.text().is_some());
        *state = if failed && let Some(previous) = previous {
            previous.clone()
        } else {
            event.state
        };
        if done && let Some(page) = state.page() {
            selection_state::install_scan_chars(
                document,
                event.page_index,
                page,
                previous.and_then(OcrPageState::text),
            );
        }
        if let Some(job) = job {
            job.changed |= done;
            job.completed += usize::from(done || failed);
        }
        if done && chat.messages.is_empty() {
            chat.document_context = None;
            chat.context_estimated_tokens = None;
            chat.context_warning = None;
        }
        if !local && let OcrPageState::Failed(error) = state {
            let msg = format!(
                "{} · OCR failed on page {}: {error}",
                crate::hebrew::file_label(&document.title),
                event.page_index + 1
            );
            self.push_error_notice(msg);
        }
        if current && (done || failed) {
            self.update_search_page(ctx, event.page_index);
        }
        false
    }
}
