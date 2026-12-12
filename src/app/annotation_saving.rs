use super::*;
use crate::pdf_backend::SaveReport;

impl PdfEditorApp {
    /// Keep live state equal to the normalized save snapshot. Otherwise a name
    /// change can look like an unsaved edit immediately after a successful save.
    pub(super) fn normalize_document_comment_authors(&mut self, epoch: u64) {
        let normalize = |annotations: &mut [EditorAnnotation]| {
            crate::comments::normalize_comment_authors(
                annotations,
                &self.settings.comment_author_id,
                &self.settings.comment_author_name,
            )
        };
        if self.document_epoch == epoch && normalize(&mut self.annotations) > 0 {
            self.annotations_dirty = true;
        }
        for tab in &mut self.tabs {
            if tab.document_epoch == epoch && normalize(&mut tab.annotations) > 0 {
                tab.annotations_dirty = true;
            }
        }
        if let Some(session) = self.annotation_sessions.get_mut(&epoch) {
            normalize(&mut session.current);
        }
    }

    pub(super) fn queue_annotation_save(
        &mut self,
        epoch: u64,
        path: PathBuf,
        mut annotations: Vec<EditorAnnotation>,
    ) -> Result<(), String> {
        self.normalize_document_comment_authors(epoch);
        crate::comments::normalize_comment_authors(
            &mut annotations,
            &self.settings.comment_author_id,
            &self.settings.comment_author_name,
        );
        let session = self
            .annotation_sessions
            .get(&epoch)
            .ok_or_else(|| "No recovery source is available; save a copy instead.".to_owned())?;
        if session.recovery_pending {
            return Err("Resolve the earlier recovered edits before saving this PDF.".to_owned());
        }
        self.annotation_save_generation += 1;
        let generation = self.annotation_save_generation;
        self.journal.submit(
            &self.repaint_context,
            epoch,
            &path,
            &session.revision,
            generation,
            &annotations,
        )?;
        self.pending_annotation_saves.insert(
            path.clone(),
            PendingAnnotationSave {
                document_epoch: epoch,
                path,
                generation,
                annotations,
                due_at: Instant::now(),
            },
        );
        self.status = "Saving annotations…".to_owned();
        Ok(())
    }

    /// Every annotation mutation enters the same queue. Snapshots belong to a
    /// document epoch, so a late completion cannot acknowledge a different tab.
    pub(super) fn mark_annotations_changed(&mut self) {
        if self.page_rotation_in_flight {
            if let Some(session) = self.annotation_sessions.get(&self.document_epoch) {
                self.annotations = session.current.clone();
            }
            self.push_error_notice("Wait for page rotation to finish before changing annotations.");
            return;
        }
        if let Some(session) = self.annotation_sessions.get(&self.document_epoch)
            && session.recovery_pending
        {
            self.annotations = session.current.clone();
            self.push_error_notice("Recover or discard the earlier edits before editing this PDF.");
            return;
        }
        self.normalize_document_comment_authors(self.document_epoch);
        self.annotations_dirty = true;
        let Some(path) = self.document.as_ref().map(|document| document.path.clone()) else {
            return;
        };
        self.annotation_save_generation += 1;
        if let Err(error) = self.journal_active_annotations(self.annotation_save_generation) {
            self.pending_annotation_saves.remove(&path);
            self.push_error_notice(error);
            return;
        }
        self.pending_annotation_saves.insert(
            path.clone(),
            PendingAnnotationSave {
                document_epoch: self.document_epoch,
                path,
                generation: self.annotation_save_generation,
                annotations: self.annotations.clone(),
                due_at: Instant::now() + ANNOTATION_AUTOSAVE_DELAY,
            },
        );
    }

    pub(super) fn schedule_annotation_autosave(&mut self, ctx: &Context) {
        self.mark_annotations_changed();
        ctx.request_repaint_after(ANNOTATION_AUTOSAVE_DELAY);
    }

    pub(super) fn schedule_annotation_autosave_now(&mut self, ctx: &Context) {
        self.schedule_annotation_autosave(ctx);
        if let Some(document) = &self.document
            && let Some(save) = self.pending_annotation_saves.get_mut(&document.path)
        {
            save.due_at = Instant::now();
        }
        self.start_due_annotation_saves(ctx);
    }

    pub(super) fn start_due_annotation_saves(&mut self, ctx: &Context) {
        self.poll_journal();
        let now = Instant::now();
        let paths = self
            .pending_annotation_saves
            .iter()
            .filter(|(path, save)| {
                save.due_at <= now
                    && !self.active_annotation_saves.contains_key(*path)
                    && !self.journal.writing(save.document_epoch)
            })
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        for path in paths {
            let Some(mut save) = self.pending_annotation_saves.remove(&path) else {
                continue;
            };
            self.normalize_document_comment_authors(save.document_epoch);
            crate::comments::normalize_comment_authors(
                &mut save.annotations,
                &self.settings.comment_author_id,
                &self.settings.comment_author_name,
            );
            let Some(session) = self.annotation_sessions.get(&save.document_epoch) else {
                self.push_error_notice(
                    "Could not find this PDF's recovery state. Keep it open and save a copy.",
                );
                continue;
            };
            let request = RenderRequest::AutosaveAnnotations {
                document_epoch: save.document_epoch,
                path: save.path.clone(),
                generation: save.generation,
                annotations: save.annotations.clone(),
                expected_revision: session.revision.clone(),
            };
            match self.render_tx.send(request) {
                Err(error) if error.is_full() => {
                    let mut save = save;
                    save.due_at = Instant::now() + RENDER_POLL_INTERVAL;
                    self.pending_annotation_saves.insert(path, save);
                    ctx.request_repaint_after(RENDER_POLL_INTERVAL);
                }
                Err(_) => self.push_error_notice("PDF worker is not available. Your annotations are still unsaved; keep this document open."),
                Ok(()) => {
                    self.active_annotation_saves.insert(path, save);
                    self.status = "Saving annotations…".to_owned();
                    ctx.request_repaint();
                }
            }
        }
        if let Some(next) = self
            .pending_annotation_saves
            .iter()
            .filter(|(path, save)| {
                !self.active_annotation_saves.contains_key(*path)
                    && !self.journal.writing(save.document_epoch)
            })
            .map(|(_, save)| save.due_at)
            .min()
        {
            ctx.request_repaint_after(next.saturating_duration_since(now));
        }
    }

    pub(super) fn finish_annotation_autosave(
        &mut self,
        epoch: u64,
        path: PathBuf,
        generation: u64,
        result: Result<SaveReport, String>,
        ctx: &Context,
    ) {
        // Explicit Save may already have superseded this completion.
        if !self
            .active_annotation_saves
            .get(&path)
            .is_some_and(|save| save.document_epoch == epoch && save.generation == generation)
        {
            return;
        }
        let saved = self
            .active_annotation_saves
            .remove(&path)
            .expect("matched save");
        match result {
            Ok(report) => {
                if let Some(revision) = report.revision
                    && let Some(session) = self.annotation_sessions.get_mut(&epoch)
                {
                    session.revision = revision.clone();
                    // Rebase even a still-queued edit onto the saved revision.
                    if let Some(pending) = self.pending_annotation_saves.get(&path)
                        && let Err(error) = self.journal.submit(
                            ctx,
                            epoch,
                            &path,
                            &revision,
                            pending.generation,
                            &pending.annotations,
                        )
                    {
                        self.pending_annotation_saves.remove(&path);
                        self.push_error_notice(error);
                    }
                }
                self.save_active_tab_state();
                let newer_pending = self.pending_annotation_saves.contains_key(&path);
                for tab in &mut self.tabs {
                    if tab.document_epoch == epoch
                        && tab.document.path == path
                        && !newer_pending
                        && tab.annotations == saved.annotations
                    {
                        tab.annotations_dirty = false;
                    }
                }
                if self.is_current_document(epoch, &path)
                    && !newer_pending
                    && self.annotations == saved.annotations
                {
                    self.annotations_dirty = false;
                    self.status = "All annotations saved to PDF.".to_owned();
                    self.chrome.confirm_save(epoch);
                }
                if let Some(warning) = report.recovery_warning {
                    self.push_error_notice(format!(
                        "The PDF was saved, but recovery cleanup needs attention: {warning}"
                    ));
                }
            }
            Err(error) => self.push_retry_save_notice(
                format!(
                    "Could not save annotations to {}: {error}. Your changes are still unsaved.",
                    path.display()
                ),
                epoch,
                path,
            ),
        }
        ctx.request_repaint();
    }

    /// Retry only the still-open document and its latest edits, never the
    /// potentially stale snapshot that failed earlier.
    pub(super) fn retry_annotation_save(&mut self, epoch: u64, path: PathBuf, ctx: &Context) {
        self.save_active_tab_state();
        let Some(tab) = self
            .tabs
            .iter()
            .find(|tab| tab.document_epoch == epoch && tab.document.path == path)
        else {
            self.push_warning_notice(
                "That PDF is no longer open. Check its recovery copy before trying again.",
            );
            return;
        };
        if !tab.annotations_dirty {
            self.push_info_notice("The current annotations are already saved.");
            return;
        }
        let annotations = tab.annotations.clone();
        if let Err(error) = self.queue_annotation_save(epoch, path, annotations) {
            self.push_error_notice(format!(
                "Could not retry saving: {error}. Your changes remain unsaved."
            ));
            return;
        }
        self.start_due_annotation_saves(ctx);
        ctx.request_repaint();
    }

    pub(super) fn close_target_is_saving(&self, target: CloseTarget) -> bool {
        self.save_as.is_some()
            || self.page_rotation_in_flight
            || self.recovery_ui.is_writing()
            || self
                .pending_annotation_saves
                .values()
                .chain(self.active_annotation_saves.values())
                .any(|save| match target {
                    CloseTarget::Window => true,
                    CloseTarget::Tab(epoch) => save.document_epoch == epoch,
                })
    }

    pub(super) fn close_target_is_dirty(&self, target: CloseTarget) -> bool {
        match target {
            CloseTarget::Window => self.has_unsaved_annotations(),
            CloseTarget::Tab(epoch) => self
                .tabs
                .iter()
                .any(|tab| tab.document_epoch == epoch && tab.annotations_dirty),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::model::PageInfo;

    pub(crate) fn fixture() -> (PdfEditorApp, Context, Receiver<RenderRequest>) {
        let ctx = Context::default();
        let mut app = PdfEditorApp::new(
            &ctx,
            Vec::new(),
            unbounded().1,
            #[cfg(target_os = "macos")]
            None,
        );
        let (tx, rx) = unbounded();
        app.render_tx = tx.into();
        let source = tempfile::tempdir()
            .unwrap()
            .keep()
            .join("autosave-fixture.pdf");
        std::fs::write(&source, b"initial test document").unwrap();
        let revision = crate::document_store::DocumentStore::new()
            .unwrap()
            .capture(&source)
            .unwrap();
        let document = LoadedDocument {
            path: source,
            title: "Fixture".to_owned(),
            page_count: 1,
            pages: vec![PageInfo::new(612.0, 792.0)],
            native_text: vec!["Read this".to_owned()],
            native_text_loaded: vec![true],
            text_chars: vec![None],
            links: vec![Vec::new()],
            links_loaded: true,
            optimized: true,
        };
        app.document = Some(document.clone());
        app.document_epoch = 7;
        app.annotation_sessions.insert(
            7,
            super::super::annotation_session::AnnotationSession::new(revision, Vec::new()),
        );
        app.active_tab = Some(0);
        app.tabs.push(app.active_tab_snapshot(document));
        (app, ctx, rx)
    }

    fn start_save(
        app: &mut PdfEditorApp,
        ctx: &Context,
        rx: &Receiver<RenderRequest>,
    ) -> PendingAnnotationSave {
        app.journal.wait(app.document_epoch).unwrap();
        for save in app.pending_annotation_saves.values_mut() {
            save.due_at = Instant::now();
        }
        app.start_due_annotation_saves(ctx);
        let RenderRequest::AutosaveAnnotations {
            path,
            document_epoch,
            generation,
            annotations,
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected annotation save")
        };
        PendingAnnotationSave {
            path,
            document_epoch,
            generation,
            annotations,
            due_at: Instant::now(),
        }
    }

    #[test]
    fn pending_save_waits_for_active_save_without_repainting_and_then_runs() {
        let (mut app, ctx, requests) = fixture();
        let path = app.document.as_ref().unwrap().path.clone();
        let first = PendingAnnotationSave {
            document_epoch: 7,
            path: path.clone(),
            generation: 1,
            annotations: Vec::new(),
            due_at: Instant::now(),
        };
        let mut second = first.clone();
        second.generation = 2;
        app.active_annotation_saves
            .insert(path.clone(), first.clone());
        app.pending_annotation_saves.insert(path.clone(), second);
        for frame in 0..8 {
            let output = ctx.run(
                egui::RawInput {
                    time: Some(frame as f64 * 0.2),
                    ..Default::default()
                },
                |ctx| app.start_due_annotation_saves(ctx),
            );
            if frame >= 4 {
                assert_eq!(
                    output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                    Duration::MAX
                );
            }
        }
        assert!(requests.try_recv().is_err());
        assert!(app.pending_annotation_saves.contains_key(&path));
        let _ = ctx.run(Default::default(), |ctx| {
            app.finish_annotation_autosave(
                7,
                path.clone(),
                first.generation,
                Ok(SaveReport::default()),
                ctx,
            );
            app.start_due_annotation_saves(ctx);
        });
        assert!(matches!(
            requests.try_recv().unwrap(),
            RenderRequest::AutosaveAnnotations { generation: 2, .. }
        ));
    }

    #[test]
    fn worker_failure_keeps_unsaved_and_pending_annotations() {
        let (mut app, ctx, _worker) = fixture();
        let path = app.document.as_ref().unwrap().path.clone();
        let active = PendingAnnotationSave {
            document_epoch: 7,
            path: path.clone(),
            generation: 1,
            annotations: Vec::new(),
            due_at: Instant::now(),
        };
        let mut pending = active.clone();
        pending.generation = 2;
        app.annotations_dirty = true;
        app.active_annotation_saves.insert(path.clone(), active);
        app.pending_annotation_saves.insert(path.clone(), pending);
        let (sender, receiver) = unbounded();
        app.render_rx = receiver;
        sender.send(RenderEvent::WorkerStopped).unwrap();
        let _ = ctx.run(Default::default(), |ctx| app.poll_render_results(ctx));
        assert!(app.annotations_dirty);
        assert!(app.active_annotation_saves.is_empty());
        assert_eq!(app.pending_annotation_saves[&path].generation, 2);
        assert!(app.notices.iter().any(|notice| {
            notice
                .message
                .contains("worker stopped before confirming the save")
        }));
    }

    #[test]
    fn text_box_creation_edit_and_deletion_all_queue_complete_snapshots() {
        let (mut app, ctx, rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        let first = start_save(&mut app, &ctx, &rx);
        assert_eq!(first.annotations, app.annotations);
        assert_eq!(first.annotations.len(), 1);
        app.finish_annotation_autosave(
            7,
            first.path.clone(),
            first.generation,
            Ok(SaveReport::default()),
            &ctx,
        );
        assert!(!app.annotations_dirty);
        app.delete_text_box(0);
        assert!(app.annotations_dirty);
        let deleted = start_save(&mut app, &ctx, &rx);
        assert!(
            deleted.annotations.is_empty(),
            "deleting the last annotation must also be saved"
        );
    }

    #[test]
    fn highlighting_text_queues_a_save_without_pressing_save() {
        let (mut app, ctx, rx) = fixture();
        app.document.as_mut().unwrap().text_chars[0] = Some(
            vec![
                crate::model::PageTextChar {
                    ch: 'A',
                    rect: Some(PdfRect::new(10.0, 20.0, 20.0, 32.0)),
                    font_size: Some(12.0),
                    bold: false,
                    italic: false,
                },
                crate::model::PageTextChar {
                    ch: 'B',
                    rect: Some(PdfRect::new(20.0, 20.0, 30.0, 32.0)),
                    font_size: Some(12.0),
                    bold: false,
                    italic: false,
                },
            ]
            .into(),
        );
        app.selection_state.text = Some(TextSelection::range(0, 0, 0, 1));
        app.mark_selection(MARKER_PRESETS[0]);
        assert!(app.annotations_dirty);
        let saved = start_save(&mut app, &ctx, &rx);
        assert!(!saved.annotations.is_empty());
        assert!(
            saved
                .annotations
                .iter()
                .all(|annotation| matches!(annotation.kind, AnnotationKind::Marker { .. }))
        );
    }

    #[test]
    fn older_save_cannot_acknowledge_newer_edits_or_supersede_explicit_save() {
        let (mut app, ctx, rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        let first = start_save(&mut app, &ctx, &rx);
        app.add_text_box_annotation(0, PdfRect::new(10.0, 80.0, 200.0, 100.0));
        app.finish_annotation_autosave(
            7,
            first.path.clone(),
            first.generation,
            Ok(SaveReport::default()),
            &ctx,
        );
        assert!(app.annotations_dirty);
        let second = start_save(&mut app, &ctx, &rx);
        assert_eq!(second.annotations.len(), 2);
        // A delayed duplicate event cannot remove the newer active save.
        app.finish_annotation_autosave(
            7,
            first.path,
            first.generation,
            Ok(SaveReport::default()),
            &ctx,
        );
        assert_eq!(app.active_annotation_saves.len(), 1);
        app.finish_annotation_autosave(
            7,
            second.path,
            second.generation,
            Ok(SaveReport::default()),
            &ctx,
        );
        assert!(!app.annotations_dirty);
        assert!(!app.tabs[0].annotations_dirty);
    }

    #[test]
    fn retry_button_saves_latest_edits_after_a_failed_autosave() {
        let (mut app, ctx, rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        let failed = start_save(&mut app, &ctx, &rx);
        app.add_text_box_annotation(0, PdfRect::new(10.0, 80.0, 200.0, 100.0));
        app.finish_annotation_autosave(
            7,
            failed.path.clone(),
            failed.generation,
            Err("File temporarily unavailable".into()),
            &ctx,
        );
        assert!(app.annotations_dirty);
        ctx.enable_accesskit();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 700.0));
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                app.draw_notices(ctx);
            },
        );
        let tree = output.platform_output.accesskit_update.unwrap();
        let target = tree
            .nodes
            .iter()
            .find_map(|(id, node)| (node.label() == Some("Retry saving")).then_some(*id))
            .expect("accessible retry action");
        let input = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target,
                    data: None,
                },
            )],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.draw_notices(ctx));
        app.journal.wait(7).unwrap();
        app.start_due_annotation_saves(&ctx);
        match rx.try_recv().expect("retried autosave") {
            RenderRequest::AutosaveAnnotations {
                document_epoch,
                path,
                annotations,
                ..
            } => {
                assert_eq!(document_epoch, 7);
                assert_eq!(path, failed.path);
                assert_eq!(annotations.len(), 2);
            }
            _ => panic!("retry did not request an annotation save"),
        }
        assert!(app.annotations_dirty);
        assert_eq!(
            std::fs::read(&failed.path).unwrap(),
            b"initial test document"
        );
    }

    #[test]
    fn stale_retry_does_not_save_a_closed_or_already_saved_document() {
        let (mut app, ctx, rx) = fixture();
        let path = app.document.as_ref().unwrap().path.clone();
        app.retry_annotation_save(7, path.clone(), &ctx);
        assert!(rx.try_recv().is_err());
        assert!(
            app.notices
                .back()
                .unwrap()
                .message
                .contains("already saved")
        );
        app.tabs.clear();
        app.document = None;
        app.active_tab = None;
        app.retry_annotation_save(7, path, &ctx);
        assert!(rx.try_recv().is_err());
        assert!(
            app.notices
                .back()
                .unwrap()
                .message
                .contains("no longer open")
        );
    }

    #[test]
    fn closing_waits_for_autosave_and_failed_save_keeps_changes_open() {
        let (mut app, ctx, rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        app.close_tab(0, &ctx);
        app.journal.wait(7).unwrap();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.draw_unsaved_close_prompt(ctx)
        });
        let RenderRequest::AutosaveAnnotations {
            path, generation, ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected save before close")
        };
        assert_eq!(app.tabs.len(), 1);
        app.finish_annotation_autosave(7, path, generation, Err("read-only file".to_owned()), &ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.draw_unsaved_close_prompt(ctx)
        });
        assert_eq!(app.tabs.len(), 1);
        assert!(app.annotations_dirty);
        assert_eq!(app.pending_close, Some(CloseTarget::Tab(7)));
        assert!(!app.notices.is_empty());
    }

    #[test]
    fn successful_autosave_finishes_close_without_discarding_other_tabs() {
        let (mut app, ctx, rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        app.save_active_tab_state();
        let mut other = app.tabs[0].clone();
        other.document_epoch = 9;
        other.document.path = PathBuf::from("other.pdf");
        other.annotations_dirty = false;
        app.tabs.push(other);
        app.close_tab(0, &ctx);
        let saved = start_save(&mut app, &ctx, &rx);
        app.finish_annotation_autosave(
            7,
            saved.path,
            saved.generation,
            Ok(SaveReport::default()),
            &ctx,
        );
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.draw_unsaved_close_prompt(ctx)
        });
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].document_epoch, 9);
        assert!(app.pending_close.is_none());
    }

    #[test]
    fn save_completion_updates_the_original_tab_after_switching_documents() {
        let (mut app, ctx, rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        let saved = start_save(&mut app, &ctx, &rx);
        app.save_active_tab_state();
        let mut other = app.tabs[0].clone();
        other.document_epoch = 9;
        other.document.path = PathBuf::from("other.pdf");
        app.tabs.push(other.clone());
        app.document = Some(other.document);
        app.document_epoch = 9;
        app.active_tab = Some(1);
        app.finish_annotation_autosave(
            7,
            saved.path,
            saved.generation,
            Ok(SaveReport::default()),
            &ctx,
        );
        assert!(!app.tabs[0].annotations_dirty);
        assert!(app.tabs[1].annotations_dirty);
        assert!(
            app.annotations_dirty,
            "saving another tab cannot mark this tab saved"
        );
    }

    #[test]
    fn stopped_worker_does_not_leave_close_waiting_forever_for_a_save() {
        let (mut app, ctx, rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        let _ = start_save(&mut app, &ctx, &rx);
        let (events, results) = unbounded();
        app.render_rx = results;
        drop(events);
        app.poll_render_results(&ctx);
        assert!(app.active_annotation_saves.is_empty());
        assert!(app.annotations_dirty);
        assert!(!app.notices.is_empty());
    }

    #[cfg(not(feature = "microsoft-store"))]
    #[test]
    fn background_update_network_failure_is_quiet_but_integrity_failure_is_visible() {
        let (mut app, ctx, _rx) = fixture();
        app.update_ui.tx.send(UpdateEvent::Checking).unwrap();
        app.update_ui
            .tx
            .send(UpdateEvent::CheckDeferred("network unavailable".to_owned()))
            .unwrap();
        app.poll_update_events(&ctx);
        assert!(app.notices.is_empty());
        assert!(app.update_ui.notice.is_none());
        assert!(app.update_ui.next_check.is_some());
        assert!(!app.update_ui.check_in_flight);
        assert!(app.update_ui.last_check_error.is_some());
        app.update_ui
            .tx
            .send(UpdateEvent::Failed("checksum mismatch".to_owned()))
            .unwrap();
        app.poll_update_events(&ctx);
        assert!(!app.notices.is_empty());
        assert!(app.update_ui.notice.is_some());
    }

    #[cfg(not(feature = "microsoft-store"))]
    #[test]
    fn manual_update_check_always_finishes_with_a_visible_result() {
        let (mut app, ctx, _rx) = fixture();
        app.update_ui.manual_check = true;
        app.update_ui.tx.send(UpdateEvent::Checking).unwrap();
        app.update_ui
            .tx
            .send(UpdateEvent::CheckDeferred("offline".to_owned()))
            .unwrap();
        app.poll_update_events(&ctx);
        assert!(!app.update_ui.manual_check);
        assert!(!app.update_ui.check_in_flight);
        assert!(app.update_ui.notice.is_some());
        app.update_ui.manual_check = true;
        app.update_ui.tx.send(UpdateEvent::NotAvailable).unwrap();
        app.poll_update_events(&ctx);
        assert!(app.update_ui.last_check_error.is_none());
        assert!(!app.update_ui.manual_check);
        assert!(app.update_ui.notice.is_some());
    }

    #[cfg(feature = "microsoft-store")]
    #[test]
    fn store_build_ignores_direct_update_events_without_disrupting_edits() {
        let (mut app, ctx, _rx) = fixture();
        app.add_text_box_annotation(0, PdfRect::new(10.0, 20.0, 200.0, 60.0));
        app.update_ui.tx.send(UpdateEvent::Checking).unwrap();
        app.update_ui
            .tx
            .send(UpdateEvent::Failed(
                "direct channel must be ignored".to_owned(),
            ))
            .unwrap();
        app.poll_update_events(&ctx);
        assert!(app.annotations_dirty);
        assert!(app.update_ui.notice.is_none());
        assert!(app.update_ui.next_check.is_none());
        assert!(!app.update_ui.check_in_flight);
        assert!(app.notices.is_empty());
    }
}
