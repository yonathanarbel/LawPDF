//! Append one completed page at a time. A truncated entry never makes
//! previously recognized pages unreadable. The key is the revision at job
//! creation, even if a different PDF replaces the file during recognition.
use super::*;
use crate::document_store::FileRevision;
use std::io::{BufRead, BufReader, Write};
use std::sync::Mutex;

static WRITER: Mutex<()> = Mutex::new(());

fn log_path(root: &Path, revision: &FileRevision, count: usize) -> PathBuf {
    root.join("ocr-cache")
        .join(format!("v2-{}-{count}.jsonl", revision.sha256))
}

pub fn load_ocr_cache(path: &Path, revision: &FileRevision, count: usize) -> Vec<OcrPageState> {
    let mut states =
        load_legacy_cache(path, count).unwrap_or_else(|| vec![OcrPageState::Idle; count]);
    if let Some(root) = app_data_dir() {
        let _ = replay(&log_path(&root, revision, count), &mut states);
        for state in &mut states {
            if matches!(state, OcrPageState::Done(text) if text.trim().is_empty()) {
                *state = OcrPageState::Idle;
            }
        }
    }
    states
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CachedPage {
    Legacy(String),
    Located(OcrPage),
}

fn replay(log: &Path, states: &mut [OcrPageState]) -> std::io::Result<usize> {
    let file = std::fs::File::open(log)?;
    let mut entries = 0;
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        if let Ok((index, page)) = serde_json::from_slice::<(usize, CachedPage)>(&line)
            && let Some(slot) = states.get_mut(index)
        {
            // Preserve explicit empty results through compaction so they
            // continue to supersede any old text from the legacy cache.
            let mut page = match page {
                CachedPage::Legacy(text) => OcrPage::from(text),
                CachedPage::Located(page) => page,
            };
            if !page.valid_words() {
                page.words = Default::default();
            }
            *slot = OcrPageState::Done(page);
            entries += 1;
        }
    }
    Ok(entries)
}

fn append<T: Serialize + ?Sized>(log: &Path, page: usize, text: &T) -> std::io::Result<()> {
    // A leading separator isolates a torn last record after a crash.
    let mut record = vec![b'\n'];
    serde_json::to_writer(&mut record, &(page, text))?;
    record.push(b'\n');
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .create(true)
        .append(true)
        .open(log)?
        .write_all(&record)
}

fn compact(log: &Path, count: usize) -> std::io::Result<()> {
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let mut states = vec![OcrPageState::Idle; count];
    if replay(log, &mut states)? <= count {
        return Ok(());
    }
    crate::atomic_file::replace_with(log, |out| {
        for (page, state) in states.iter().enumerate() {
            if let OcrPageState::Done(text) = state {
                serde_json::to_writer(&mut *out, &(page, text))?;
                out.write_all(b"\n")?;
            }
        }
        Ok(())
    })
}

/// The OCR forwarding worker owns disk I/O. It sends a completed page to the
/// UI only after writing it, so even an immediate close preserves progress.
pub fn cached_events(
    revision: FileRevision,
    count: usize,
    destination: Sender<OcrEvent>,
    ctx: egui::Context,
) -> Sender<OcrEvent> {
    let (tx, rx) = crossbeam_channel::bounded::<OcrEvent>(16);
    thread::spawn(move || {
        let log = app_data_dir().map(|root| log_path(&root, &revision, count));
        let mut wrote = false;
        let mut warned = false;
        while let Ok(event) = rx.recv() {
            if let OcrPageState::Done(text) = &event.state
                && event.page_index < count
            {
                let result = log
                    .as_ref()
                    .ok_or_else(|| std::io::Error::other("No cache directory"))
                    .and_then(|path| append(path, event.page_index, text));
                match result {
                    Ok(()) => wrote = true,
                    Err(error) if !warned => {
                        warned = true;
                        let _ = destination.send(OcrEvent {
                            finished: false,
                            document_epoch: event.document_epoch,
                            path: event.path.clone(),
                            page_index: usize::MAX,
                            state: OcrPageState::Failed(format!(
                                "Could not save OCR cache: {error}"
                            )),
                            status: None,
                        });
                    }
                    Err(_) => {}
                }
            }
            if destination.send(event).is_err() {
                break;
            }
            ctx.request_repaint();
        }
        if wrote && let Some(log) = log {
            // Compaction is optional. Failed replacement leaves the log intact.
            let _ = compact(&log, count);
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn located_words_survive_compaction_and_damaged_boxes_keep_their_text() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("ocr.log");
        let mut page = OcrPage {
            text: "שלום".into(),
            bilingual: true,
            words: vec![
                crate::model::OcrWord::from_pixels(0..8, [25., 30., 20., 10.], (50., 100.))
                    .unwrap(),
            ]
            .into(),
        };
        append(&log, 0, "old").unwrap();
        append(&log, 0, &page).unwrap();
        append(&log, 1, "legacy").unwrap();
        std::sync::Arc::make_mut(&mut page.words)[0].end = 3;
        append(&log, 2, &page).unwrap();
        compact(&log, 3).unwrap();
        let mut states = vec![OcrPageState::Idle; 3];
        assert_eq!(replay(&log, &mut states).unwrap(), 3);
        let restored = states[0].page().unwrap();
        assert!(restored.bilingual && restored.valid_words() && restored.words.len() == 1);
        assert_eq!(states[1].text(), Some("legacy"));
        assert_eq!(states[2].text(), Some("שלום"));
        assert!(states[2].page().unwrap().words.is_empty());
    }

    #[test]
    fn compacted_empty_result_still_overrides_old_text() {
        let dir = tempfile::tempdir().unwrap();
        let log = log_path(dir.path(), &FileRevision::from_bytes(b"old text"), 1);
        append(&log, 0, "old").unwrap();
        append(&log, 0, "").unwrap();
        compact(&log, 1).unwrap();
        let mut states = [OcrPageState::Done("legacy".into())];
        assert_eq!(replay(&log, &mut states).unwrap(), 1);
        assert!(matches!(&states[0], OcrPageState::Done(text) if text.is_empty()));
    }

    #[test]
    fn partial_log_survives_interruption_and_retries_are_compacted() {
        let dir = tempfile::tempdir().unwrap();
        let log = log_path(dir.path(), &FileRevision::from_bytes(b"first"), 3);
        assert_ne!(
            log,
            log_path(dir.path(), &FileRevision::from_bytes(b"other"), 3)
        );
        append(&log, 0, "heading\ntext").unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"[1,\"interrupted")
            .unwrap();
        append(&log, 2, "last").unwrap();
        let mut states = vec![OcrPageState::Idle; 3];
        assert_eq!(replay(&log, &mut states).unwrap(), 2);
        assert_eq!(states[0].text(), Some("heading\ntext"));
        assert!(states[1].text().is_none());
        assert_eq!(states[2].text(), Some("last"));
        append(&log, 1, "middle").unwrap();
        append(&log, 2, "updated").unwrap();
        compact(&log, 3).unwrap();
        assert_eq!(replay(&log, &mut states).unwrap(), 3);
        assert_eq!(states[1].text(), Some("middle"));
        assert_eq!(states[2].text(), Some("updated"));
    }
}
