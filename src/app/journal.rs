//! A serialized recovery writer. Each open document has at most one waiting
//! snapshot in addition to the one being written. New edits replace a waiting
//! snapshot, never the active write. No model or filesystem work holds the lock.
use super::*;
use crate::document_store::{DocumentStore, FileRevision};
use std::sync::Mutex;

type Reply = Result<(), String>;
type Slot = Arc<Mutex<Option<Write>>>;

struct Write {
    path: PathBuf,
    revision: FileRevision,
    generation: u64,
    annotations: Vec<EditorAnnotation>,
    reply: Sender<Reply>,
}

struct Ticket {
    slot: std::sync::Weak<Mutex<Option<Write>>>,
    generation: u64,
    result: Receiver<Reply>,
}

#[derive(Default)]
pub(super) struct JournalWriter {
    worker: Option<Sender<Slot>>,
    latest: HashMap<u64, Ticket>,
}

const STOPPED: &str = "The recovery writer stopped. Keep this PDF open and save a copy.";

impl JournalWriter {
    pub(super) fn submit(
        &mut self,
        ctx: &Context,
        epoch: u64,
        path: &Path,
        revision: &FileRevision,
        generation: u64,
        annotations: &[EditorAnnotation],
    ) -> Reply {
        if self.worker.is_none() {
            let (tx, rx) = unbounded::<Slot>();
            let ctx = ctx.clone();
            std::thread::Builder::new()
                .name("lawpdf-recovery".into())
                .spawn(move || {
                    while let Ok(slot) = rx.recv() {
                        let Some(write) = slot.lock().unwrap().take() else {
                            continue;
                        };
                        let result = DocumentStore::new().and_then(|store| {
                            store.journal(
                                &write.path,
                                &write.revision,
                                write.generation,
                                &write.annotations,
                            )
                        });
                        let _ = write.reply.send(result);
                        ctx.request_repaint();
                    }
                })
                .map_err(|error| format!("Could not start the recovery writer: {error}"))?;
            self.worker = Some(tx);
        }
        let (reply, result) = crossbeam_channel::bounded(1);
        let write = Write {
            path: path.to_owned(),
            revision: revision.clone(),
            generation,
            annotations: annotations.to_vec(),
            reply,
        };
        let slot = self
            .latest
            .get(&epoch)
            .and_then(|ticket| ticket.slot.upgrade())
            .unwrap_or_default();
        let wake = slot.lock().unwrap().replace(write).is_none();
        if wake && self.worker.as_ref().unwrap().send(slot.clone()).is_err() {
            self.worker = None;
            self.latest.remove(&epoch);
            return Err(STOPPED.into());
        }
        self.latest.insert(
            epoch,
            Ticket {
                slot: Arc::downgrade(&slot),
                generation,
                result,
            },
        );
        Ok(())
    }

    pub(super) fn writing(&self, epoch: u64) -> bool {
        self.latest.contains_key(&epoch)
    }

    fn completed(&mut self) -> Vec<(u64, u64, Reply)> {
        let mut done = Vec::new();
        self.latest.retain(|&epoch, ticket| {
            let result = match ticket.result.try_recv() {
                Ok(result) => result,
                Err(crossbeam_channel::TryRecvError::Empty) => return true,
                Err(crossbeam_channel::TryRecvError::Disconnected) => Err(STOPPED.to_owned()),
            };
            done.push((epoch, ticket.generation, result));
            false
        });
        done
    }

    // Only Save As and shutdown may wait. The caller performs a
    // fresh durable write before discarding the source recovery record.
    pub(super) fn wait(&mut self, epoch: u64) -> Reply {
        if let Some(ticket) = self.latest.remove(&epoch) {
            return ticket.result.recv().unwrap_or_else(|_| Err(STOPPED.into()));
        }
        Ok(())
    }
}

impl Drop for JournalWriter {
    fn drop(&mut self) {
        self.worker.take();
        for (_, ticket) in self.latest.drain() {
            let _ = ticket.result.recv();
        }
    }
}

impl PdfEditorApp {
    pub(super) fn poll_journal(&mut self) {
        for (epoch, generation, result) in self.journal.completed() {
            let Some(session) = self.annotation_sessions.get_mut(&epoch) else {
                continue;
            };
            session.recovery_error = result.as_ref().err().cloned();
            if let Err(error) = result {
                self.pending_annotation_saves.retain(|_, save| {
                    save.document_epoch != epoch || save.generation != generation
                });
                self.push_error_notice(format!("Could not protect this edit for recovery. {error} Your edits are still unsaved."));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapid_edits_persist_the_latest_snapshot_before_save() {
        let (mut app, ctx, rx) = annotation_saving::tests::fixture();
        let path = app.document.as_ref().unwrap().path.clone();
        let epoch = app.document_epoch;
        app.add_text_box_annotation(0, PdfRect::new(1., 5., 80., 25.));
        for n in 1..=24 {
            app.annotations[0].rect.top = 25. + n as f32;
            app.mark_annotations_changed();
        }
        assert!(app.journal.writing(epoch));
        assert!(app.close_target_is_saving(CloseTarget::Tab(epoch)));
        assert!(rx.try_recv().is_err());
        app.journal.wait(epoch).unwrap();
        let store = DocumentStore::new().unwrap();
        let saved = store.pending_for(&path).unwrap().unwrap().record;
        assert_eq!(saved.generation, app.annotation_save_generation);
        assert_eq!(saved.annotations, app.annotations);
        assert!(app.annotations_dirty);
        app.restore_annotation_history(false, &ctx);
        app.journal.wait(epoch).unwrap();
        let undone = store.pending_for(&path).unwrap().unwrap().record;
        assert_ne!(saved.annotations, undone.annotations);
        assert_eq!(app.annotations, undone.annotations);
        assert!(undone.generation > saved.generation);
    }

    #[test]
    fn broken_snapshot_never_acknowledges_or_autosaves_an_unprotected_edit() {
        let (mut app, ctx, rx) = annotation_saving::tests::fixture();
        let epoch = app.document_epoch;
        app.annotation_sessions.get_mut(&epoch).unwrap().revision =
            FileRevision::from_bytes(b"absent recovery test snapshot");
        app.add_text_box_annotation(0, PdfRect::new(1., 5., 80., 25.));
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.journal.writing(epoch) {
            app.start_due_annotation_saves(&ctx);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(app.annotations_dirty);
        assert!(app.annotation_sessions[&epoch].recovery_error.is_some());
        assert!(!app.close_target_is_saving(CloseTarget::Tab(epoch)));
        assert!(rx.try_recv().is_err());
        assert!(!app.notices.is_empty());
    }
}
