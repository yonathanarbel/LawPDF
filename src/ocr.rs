use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::model::{OcrPage, OcrPageState, OcrWord};
use crate::pdf_backend::{PdfEngine, save_with_ocr_text};
use crate::render_worker::RenderRequest;
use crate::settings::app_data_dir;
use crate::system_ocr::{self, SystemOcrError};

const OCR_CACHE_SCHEMA_VERSION: u32 = 1;
const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
// Let OpenRouter select a currently available free vision model. Individual
// free model IDs can disappear when their provider endpoint is retired.
const OPENROUTER_OCR_MODEL: &str = "openrouter/free";
const OCR_RENDER_SCALE: f32 = 2.2;
const LOCAL_TESSERACT_PSM: &str = "4";
const OPENROUTER_OCR_BATCH_PAGES: usize = 3;
const OPENROUTER_REQUEST_SPACING: Duration = Duration::from_millis(3200);
const OPENROUTER_MAX_RETRIES: usize = 3;
const LOCAL_TESSERACT_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone)]
pub struct OcrEvent {
    pub document_epoch: u64,
    pub path: PathBuf,
    pub page_index: usize,
    pub state: OcrPageState,
    pub status: Option<String>,
    pub finished: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct OcrCache {
    schema_version: u32,
    page_count: usize,
    pages: Vec<Option<String>>,
}

/// The on-device engine that reads page images. The operating system's own
/// recognizer comes first because it needs no installation; Tesseract remains
/// a fallback for platforms or machines without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalOcrEngine {
    System,
    Tesseract,
    Hebrew,
}

impl LocalOcrEngine {
    pub fn label(self) -> &'static str {
        match self {
            LocalOcrEngine::System => system_ocr::engine_name(),
            LocalOcrEngine::Tesseract => "Tesseract",
            LocalOcrEngine::Hebrew => "Hebrew + English OCR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnginePreference {
    Auto,
    System,
    Tesseract,
}

/// `LAWPDF_OCR_ENGINE=system|tesseract` pins one engine for diagnosis.
fn engine_preference() -> EnginePreference {
    match std::env::var("LAWPDF_OCR_ENGINE")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "system" | "windows" | "vision" => EnginePreference::System,
        "tesseract" => EnginePreference::Tesseract,
        _ => EnginePreference::Auto,
    }
}

/// Choose native OCR for ordinary pages. An explicit Hebrew request must
/// never silently use a machine's English-only recognizer.
pub fn local_ocr_engine() -> Result<LocalOcrEngine, String> {
    choose_engine(false)
}

#[cfg(test)]
pub(crate) fn can_test_bilingual_ocr() -> bool {
    match choose_engine(true) {
        Ok(_) => true,
        Err(message) => {
            assert!(
                !cfg!(windows) || std::env::var_os("LAWPDF_WINDOWS_OCR_DIR").is_none(),
                "The staged Windows OCR engine must support Hebrew: {message}"
            );
            eprintln!("Skipping optional Tesseract Hebrew integration check: {message}");
            false
        }
    }
}

fn choose_engine(bilingual: bool) -> Result<LocalOcrEngine, String> {
    if bilingual {
        return tesseract::available(true);
    }
    match engine_preference() {
        EnginePreference::Tesseract => tesseract::available(false),
        preference => match system_ocr::availability() {
            Ok(_) => Ok(LocalOcrEngine::System),
            Err(e) if preference == EnginePreference::System => Err(e.message().into()),
            Err(e) => tesseract::available(false).map_err(|detail| {
                let action = if cfg!(windows) {
                    "Repair LawPDF or add a Windows OCR language in Settings."
                } else {
                    "Install Tesseract OCR with English language data."
                };
                format!("{} {action} {detail}", e.message())
            }),
        },
    }
}

fn recognize(engine: LocalOcrEngine, image: &Path) -> Result<(OcrPage, bool), String> {
    if engine != LocalOcrEngine::System {
        return tesseract::recognize(image, engine == LocalOcrEngine::Hebrew)
            .map(|page| (page, false));
    }
    let result = system_ocr::recognize_image(image);
    fallback_on_empty(result, engine_preference(), || {
        tesseract::recognize(image, false)
    })
}

fn fallback_on_empty(
    result: Result<OcrPage, SystemOcrError>,
    preference: EnginePreference,
    fallback: impl FnOnce() -> Result<OcrPage, String>,
) -> Result<(OcrPage, bool), String> {
    match result {
        Ok(page) if !page.trim().is_empty() || preference == EnginePreference::System => {
            Ok((page, false))
        }
        Err(e) if preference == EnginePreference::System => Err(e.message().to_owned()),
        other => match fallback() {
            Ok(page) => Ok((page, true)),
            Err(detail) => match other {
                Ok(page) if !cfg!(windows) => Ok((page, false)),
                Ok(_) => Err(format!(
                    "No text from Windows OCR. Offline fallback failed: {detail}"
                )),
                Err(e) => Err(format!("{} Offline fallback failed: {detail}", e.message())),
            },
        },
    }
}

pub fn recognize_page_image(engine: LocalOcrEngine, path: &Path) -> Result<String, String> {
    let (page, _) = recognize(engine, path)?;
    if page.trim().is_empty() {
        Err("OCR found no recognizable text. Check the scan or try Hebrew + English.".into())
    } else {
        Ok(page.text.to_string())
    }
}

mod local;
mod tesseract;
pub use local::LocalJob;

fn load_legacy_cache(path: &Path, page_count: usize) -> Option<Vec<OcrPageState>> {
    let cache_path = ocr_cache_path(path)?;
    let bytes = std::fs::read(cache_path).ok()?;
    let cache = serde_json::from_slice::<OcrCache>(&bytes).ok()?;
    if cache.schema_version != OCR_CACHE_SCHEMA_VERSION
        || cache.page_count != page_count
        || cache.pages.len() != page_count
    {
        return None;
    }

    Some(
        cache
            .pages
            .into_iter()
            .map(|page| match page {
                Some(text) if !text.trim().is_empty() => OcrPageState::Done(text.into()),
                _ => OcrPageState::Idle,
            })
            .collect(),
    )
}

mod cache;
pub use cache::{cached_events, load_ocr_cache};

pub fn ocr_page_with_engine(
    engine: &PdfEngine,
    pdf_path: &Path,
    page_index: usize,
) -> Result<String, String> {
    ocr_page_with_engine_scale(engine, pdf_path, page_index, OCR_RENDER_SCALE)
}

pub fn ocr_page_with_engine_scale(
    engine: &PdfEngine,
    pdf_path: &Path,
    page_index: usize,
    scale: f32,
) -> Result<String, String> {
    let image_path = temp_image_path(page_index);
    let export_result = engine
        .export_page_png(pdf_path, page_index, &image_path, scale)
        .map_err(|error| format!("Could not render OCR page image: {error:#}"));
    if let Err(error) = export_result {
        let _ = std::fs::remove_file(&image_path);
        return Err(error);
    }

    let result = local_ocr_engine().and_then(|engine| recognize_page_image(engine, &image_path));
    let _ = std::fs::remove_file(&image_path);
    result
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_openrouter_ocr_save_job(
    document_epoch: u64,
    pdf_path: PathBuf,
    page_count: usize,
    page_sizes: Vec<(f32, f32)>,
    destination: PathBuf,
    initial_ocr_text: Vec<Option<String>>,
    openrouter_api_key: String,
    tx: Sender<OcrEvent>,
    render_tx: crate::render_worker::RenderSender,
) {
    thread::spawn(move || {
        let client = match reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                end_cloud_job(
                    true,
                    &tx,
                    document_epoch,
                    &pdf_path,
                    format!("Could not create OpenRouter OCR client: {error}"),
                );
                return;
            }
        };

        let status_target = OcrStatusTarget {
            tx: &tx,
            document_epoch,
            pdf_path: &pdf_path,
        };
        let mut ocr_text = initial_ocr_text
            .into_iter()
            .take(page_count)
            .map(|text| text.unwrap_or_default())
            .collect::<Vec<_>>();
        ocr_text.resize(page_count, String::new());
        let pages_to_ocr = ocr_text
            .iter()
            .enumerate()
            .filter_map(|(page_index, text)| {
                if text.trim().is_empty() {
                    Some(page_index)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        let cached = page_count.saturating_sub(pages_to_ocr.len());
        let mut failed = 0usize;
        let mut completed_requested = 0usize;
        let mut last_request_at = None;

        if cached > 0 {
            send_ocr_status(
                &tx,
                document_epoch,
                &pdf_path,
                format!(
                    "Using cached OCR for {cached} page(s); {} page(s) left.",
                    pages_to_ocr.len()
                ),
            );
        }

        for batch in pages_to_ocr.chunks(OPENROUTER_OCR_BATCH_PAGES) {
            for page_index in batch {
                let _ = tx.send(OcrEvent {
                    finished: false,
                    document_epoch,
                    path: pdf_path.clone(),
                    page_index: *page_index,
                    state: OcrPageState::Running,
                    status: Some(format!(
                        "Preparing OCR page {} of {}...",
                        page_index + 1,
                        page_count
                    )),
                });
            }

            match openrouter_ocr_pages(
                &client,
                &render_tx,
                &pdf_path,
                batch,
                &openrouter_api_key,
                &mut last_request_at,
                &status_target,
            ) {
                Ok(texts) => {
                    for (page_index, text) in batch.iter().copied().zip(texts) {
                        completed_requested += 1;
                        ocr_text[page_index] = text.clone();
                        let _ = tx.send(OcrEvent {
                            finished: false,
                            document_epoch,
                            path: pdf_path.clone(),
                            page_index,
                            state: OcrPageState::Done(text.into()),
                            status: Some(format!(
                                "OCR page {} ready ({}/{})",
                                page_index + 1,
                                completed_requested,
                                pages_to_ocr.len()
                            )),
                        });
                    }
                }
                Err(error) => {
                    for page_index in batch {
                        failed += 1;
                        let _ = tx.send(OcrEvent {
                            finished: false,
                            document_epoch,
                            path: pdf_path.clone(),
                            page_index: *page_index,
                            state: OcrPageState::Failed(error.clone()),
                            status: None,
                        });
                    }
                }
            }
        }

        if failed > 0 {
            end_cloud_job(
                true,
                &tx,
                document_epoch,
                &pdf_path,
                format!("OpenRouter OCR stopped; {failed} page(s) failed."),
            );
            return;
        }

        send_ocr_status(
            &tx,
            document_epoch,
            &pdf_path,
            format!("Embedding OCR text in {}", destination.display()),
        );
        match save_with_ocr_text(&pdf_path, &destination, &page_sizes, &ocr_text) {
            Ok(_report) => end_cloud_job(
                false,
                &tx,
                document_epoch,
                &pdf_path,
                format!("Saved OCR PDF {}", destination.display()),
            ),
            Err(error) => end_cloud_job(
                true,
                &tx,
                document_epoch,
                &pdf_path,
                format!("Could not save OCR PDF: {error}"),
            ),
        }
    });
}

fn export_ocr_image(
    render_tx: &crate::render_worker::RenderSender,
    pdf_path: PathBuf,
    page_index: usize,
    image_path: PathBuf,
) -> Result<(), String> {
    let (reply_tx, reply_rx) = crossbeam_channel::unbounded();
    render_tx
        .send(RenderRequest::ExportPagePng {
            path: pdf_path,
            page_index,
            destination: image_path,
            scale: OCR_RENDER_SCALE,
            reply: reply_tx,
        })
        .map_err(|error| format!("PDF worker is not available: {error}"))?;
    reply_rx
        .recv_timeout(Duration::from_secs(120))
        .map_err(|error| format!("timed out rendering OCR page image: {error}"))?
}

fn temp_image_path(page_index: usize) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();

    std::env::temp_dir().join(format!(
        "lawpdf_ocr_{}_{stamp}_p{}.png",
        std::process::id(),
        page_index + 1
    ))
}

struct OcrStatusTarget<'a> {
    tx: &'a Sender<OcrEvent>,
    document_epoch: u64,
    pdf_path: &'a PathBuf,
}

fn openrouter_ocr_pages(
    client: &reqwest::blocking::Client,
    render_tx: &crate::render_worker::RenderSender,
    pdf_path: &PathBuf,
    page_indices: &[usize],
    api_key: &str,
    last_request_at: &mut Option<Instant>,
    status_target: &OcrStatusTarget<'_>,
) -> Result<Vec<String>, String> {
    if page_indices.is_empty() {
        return Ok(Vec::new());
    }

    let page_list = page_indices
        .iter()
        .map(|page_index| (page_index + 1).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    send_ocr_status(
        status_target.tx,
        status_target.document_epoch,
        status_target.pdf_path,
        format!("OpenRouter OCR pages {page_list}..."),
    );

    let mut content = vec![json!({
        "type": "text",
        "text": format!(
            "Extract every readable word from each attached PDF page image. Preserve natural line breaks and reading order. Return only valid JSON in this exact shape: {{\"pages\":[{{\"page\":{},\"text\":\"...\"}}]}}. Include one object for each of these page numbers, in order: {page_list}. Do not summarize or add commentary.",
            page_indices[0] + 1
        )
    })];
    for page_index in page_indices {
        content.push(json!({
            "type": "text",
            "text": format!("PDF page {}", page_index + 1)
        }));
        content.push(json!({
            "type": "image_url",
            "image_url": { "url": page_data_url(render_tx, pdf_path, *page_index)? }
        }));
    }

    let body = openrouter_ocr_request_body(content);

    let response_text =
        post_openrouter_ocr(client, api_key, &body, last_request_at, Some(status_target))?;
    match parse_ocr_batch_response(&response_text, page_indices) {
        Ok(texts) => Ok(texts),
        Err(error) if page_indices.len() > 1 => {
            send_ocr_status(
                status_target.tx,
                status_target.document_epoch,
                status_target.pdf_path,
                format!("OCR batch parse failed; retrying pages one at a time. {error}"),
            );
            page_indices
                .iter()
                .map(|page_index| {
                    openrouter_ocr_single_page(
                        client,
                        render_tx,
                        pdf_path,
                        *page_index,
                        api_key,
                        last_request_at,
                        status_target,
                    )
                })
                .collect()
        }
        Err(error) => Err(error),
    }
}

fn openrouter_ocr_single_page(
    client: &reqwest::blocking::Client,
    render_tx: &crate::render_worker::RenderSender,
    pdf_path: &PathBuf,
    page_index: usize,
    api_key: &str,
    last_request_at: &mut Option<Instant>,
    status_target: &OcrStatusTarget<'_>,
) -> Result<String, String> {
    send_ocr_status(
        status_target.tx,
        status_target.document_epoch,
        status_target.pdf_path,
        format!("OpenRouter OCR page {}...", page_index + 1),
    );
    let body = openrouter_ocr_request_body(vec![
        json!({
            "type": "text",
            "text": "Extract every readable word from this PDF page. Preserve natural line breaks and reading order. Return only the OCR text, with no commentary."
        }),
        json!({
            "type": "image_url",
            "image_url": { "url": page_data_url(render_tx, pdf_path, page_index)? }
        }),
    ]);

    let response_text =
        post_openrouter_ocr(client, api_key, &body, last_request_at, Some(status_target))?;
    let response_json =
        serde_json::from_str::<serde_json::Value>(&response_text).map_err(|error| {
            format!(
                "OpenRouter OCR response was not JSON: {error}; {}",
                preview(&response_text, 1200)
            )
        })?;
    let content = response_json
        .pointer("/choices/0/message/content")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "OpenRouter OCR response did not include message content.".to_owned())?;

    Ok(strip_text_fence(content).trim().to_owned())
}

fn openrouter_ocr_request_body(content: Vec<serde_json::Value>) -> serde_json::Value {
    json!({
        "model": OPENROUTER_OCR_MODEL,
        "messages": [
            {
                "role": "user",
                "content": content
            }
        ],
        "temperature": 0
    })
}

fn page_data_url(
    render_tx: &crate::render_worker::RenderSender,
    pdf_path: &PathBuf,
    page_index: usize,
) -> Result<String, String> {
    let image_path = temp_image_path(page_index);
    export_ocr_image(render_tx, pdf_path.clone(), page_index, image_path.clone())?;
    let image_bytes = std::fs::read(&image_path)
        .map_err(|error| format!("Could not read rendered OCR image: {error}"))?;
    let _ = std::fs::remove_file(&image_path);

    Ok(format!(
        "data:image/png;base64,{}",
        base64_encode(&image_bytes)
    ))
}

fn post_openrouter_ocr(
    client: &reqwest::blocking::Client,
    api_key: &str,
    body: &serde_json::Value,
    last_request_at: &mut Option<Instant>,
    status_target: Option<&OcrStatusTarget<'_>>,
) -> Result<String, String> {
    for attempt in 0..=OPENROUTER_MAX_RETRIES {
        if let Some(last_request) = *last_request_at {
            let wait = OPENROUTER_REQUEST_SPACING.saturating_sub(last_request.elapsed());
            if !wait.is_zero() {
                if let Some(target) = status_target {
                    send_ocr_status(
                        target.tx,
                        target.document_epoch,
                        target.pdf_path,
                        format!(
                            "Waiting {:.1}s to respect OpenRouter free-model limits...",
                            wait.as_secs_f32()
                        ),
                    );
                }
                thread::sleep(wait);
            }
        }
        *last_request_at = Some(Instant::now());

        let response = client
            .post(OPENROUTER_URL)
            .bearer_auth(api_key)
            .header("Accept", "application/json")
            .header("Accept-Encoding", "identity")
            .header("HTTP-Referer", "https://github.com/yonathanarbel/LawPDF")
            .header("X-Title", "LawPDF")
            .json(body)
            .send()
            .map_err(|error| format!("OpenRouter OCR request failed: {error}"))?;

        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_secs);
        let response_text = response
            .text()
            .map_err(|error| format!("Could not read OpenRouter OCR response: {error}"))?;
        if status.is_success() {
            return Ok(response_text);
        }

        if status.as_u16() == 429 && attempt < OPENROUTER_MAX_RETRIES {
            let wait =
                retry_after.unwrap_or_else(|| Duration::from_secs(2_u64.pow((attempt + 1) as u32)));
            if let Some(target) = status_target {
                send_ocr_status(
                    target.tx,
                    target.document_epoch,
                    target.pdf_path,
                    format!(
                        "OpenRouter rate-limited OCR; retrying in {}...",
                        duration_label(wait)
                    ),
                );
            }
            thread::sleep(wait);
            continue;
        }

        return Err(format!(
            "OpenRouter OCR returned HTTP {status}: {}",
            preview(&response_text, 1200)
        ));
    }

    Err("OpenRouter OCR retry limit reached.".to_owned())
}

fn parse_ocr_batch_response(
    response_text: &str,
    page_indices: &[usize],
) -> Result<Vec<String>, String> {
    let response_json =
        serde_json::from_str::<serde_json::Value>(response_text).map_err(|error| {
            format!(
                "OpenRouter OCR response was not JSON: {error}; {}",
                preview(response_text, 1200)
            )
        })?;
    let content = response_json
        .pointer("/choices/0/message/content")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "OpenRouter OCR response did not include message content.".to_owned())?;
    let content = strip_text_fence(content);
    let value = serde_json::from_str::<serde_json::Value>(&content).map_err(|error| {
        format!(
            "OpenRouter OCR content was not JSON: {error}; {}",
            preview(&content, 1200)
        )
    })?;
    let pages = value
        .get("pages")
        .and_then(serde_json::Value::as_array)
        .or_else(|| value.as_array())
        .ok_or_else(|| "OpenRouter OCR JSON did not include a pages array.".to_owned())?;

    let mut texts = Vec::with_capacity(page_indices.len());
    for (ordinal, page_index) in page_indices.iter().enumerate() {
        let page_number = (*page_index + 1) as u64;
        let page_value = pages
            .iter()
            .find(|page| {
                page.get("page")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|value| value == page_number)
            })
            .or_else(|| pages.get(ordinal))
            .ok_or_else(|| format!("OpenRouter OCR JSON omitted page {}.", page_index + 1))?;
        let text = page_value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                format!(
                    "OpenRouter OCR JSON omitted text for page {}.",
                    page_index + 1
                )
            })?;
        texts.push(text.trim().to_owned());
    }
    Ok(texts)
}

fn end_cloud_job(
    failed: bool,
    tx: &Sender<OcrEvent>,
    document_epoch: u64,
    path: &Path,
    status: String,
) {
    let _ = tx.send(OcrEvent {
        document_epoch,
        path: path.to_path_buf(),
        page_index: usize::MAX,
        finished: true,
        state: if failed {
            OcrPageState::Failed(status.clone())
        } else {
            OcrPageState::Idle
        },
        status: Some(status),
    });
}

fn send_ocr_status(tx: &Sender<OcrEvent>, document_epoch: u64, pdf_path: &PathBuf, status: String) {
    let _ = tx.send(OcrEvent {
        finished: false,
        document_epoch,
        path: pdf_path.clone(),
        page_index: usize::MAX,
        state: OcrPageState::Idle,
        status: Some(status),
    });
}

fn strip_text_fence(content: &str) -> String {
    let trimmed = content.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_owned();
    }
    let mut without_start = trimmed.trim_start_matches("```").trim();
    if let Some(newline) = without_start.find('\n') {
        let language = without_start[..newline].trim();
        if !language.is_empty() && language.chars().all(|ch| ch.is_ascii_alphabetic()) {
            without_start = without_start[newline + 1..].trim();
        }
    }
    without_start.trim_end_matches("```").trim().to_owned()
}

fn preview(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut value = value.chars().take(max_chars).collect::<String>();
    value.push_str("...");
    value
}

fn duration_label(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);

    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);

        output.push(TABLE[(b0 >> 2) as usize] as char);
        output.push(TABLE[(((b0 & 0b0000_0011) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            output.push(TABLE[(((b1 & 0b0000_1111) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(TABLE[(b2 & 0b0011_1111) as usize] as char);
        } else {
            output.push('=');
        }
    }

    output
}

fn ocr_cache_path(path: &Path) -> Option<PathBuf> {
    app_data_dir().map(|dir| {
        dir.join("ocr-cache")
            .join(format!("{}.json", source_signature(path)))
    })
}

fn source_signature(path: &Path) -> String {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let metadata = std::fs::metadata(path).ok();
    let modified = metadata
        .as_ref()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    let len = metadata.map(|metadata| metadata.len()).unwrap_or_default();
    stable_hash(&format!(
        "ocr-v{OCR_CACHE_SCHEMA_VERSION}|{}|{modified}|{len}",
        canonical.display()
    ))
}

fn stable_hash(value: &str) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// A small printed sample compiled into the app, so an installed copy can
/// prove that recognition works without any document.
const SELF_TEST_IMAGE: &[u8] = include_bytes!("../assets/ocr-self-test.png");
const SELF_TEST_WORDS: [&str; 4] = ["consideration", "bargained", "promise", "enforceable"];

/// `--ocr-self-test [--hebrew] [--pdf <file> [--page <n>]] [--output <file>]`
///
/// Reports which local engine is available, recognizes the built-in sample,
/// and optionally one page of a PDF. Returns whether every check passed.
pub fn run_ocr_self_test(args: impl IntoIterator<Item = OsString>) -> Result<bool, String> {
    let mut pdf_path: Option<PathBuf> = None;
    let mut page_number = 1usize;
    let mut bilingual = false;
    let mut output_path: Option<PathBuf> = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == OsStr::new("--ocr-self-test") {
            continue;
        }
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        if arg == OsStr::new("--hebrew") {
            bilingual = true;
        } else if arg == OsStr::new("--pdf") {
            pdf_path = Some(PathBuf::from(value("--pdf")?));
        } else if arg == OsStr::new("--page") {
            page_number = value("--page")?
                .to_string_lossy()
                .parse::<usize>()
                .ok()
                .filter(|page| *page >= 1)
                .ok_or_else(|| "--page needs a page number starting at 1".to_owned())?;
        } else if arg == OsStr::new("--output") {
            output_path = Some(PathBuf::from(value("--output")?));
        } else {
            return Err(format!(
                "unknown OCR self-test argument {}",
                arg.to_string_lossy()
            ));
        }
    }

    let system = match system_ocr::availability() {
        Ok(language) => json!({ "available": true, "language": language }),
        Err(error) => json!({ "available": false, "detail": error.message() }),
    };
    let tesseract = match tesseract::version() {
        Ok(version) => json!({ "available": true, "version": version }),
        Err(error) => json!({ "available": false, "detail": error }),
    };
    let engine = choose_engine(bilingual);

    let sample = match &engine {
        Ok(engine) => {
            let image_path = temp_image_path(0)
                .with_file_name(format!("lawpdf_ocr_self_test_{}.png", std::process::id()));
            let result = std::fs::write(&image_path, SELF_TEST_IMAGE)
                .map_err(|error| format!("Could not write the OCR sample image: {error}"))
                .and_then(|_| recognize_page_image(*engine, &image_path));
            let _ = std::fs::remove_file(&image_path);
            match result {
                Ok(text) => {
                    let lower = text.to_lowercase();
                    let matched = SELF_TEST_WORDS
                        .iter()
                        .filter(|word| lower.contains(*word))
                        .count();
                    json!({
                        "passed": matched >= 3,
                        "matched_words": matched,
                        "expected_words": SELF_TEST_WORDS.len(),
                        "text": text,
                    })
                }
                Err(error) => json!({ "passed": false, "error": error }),
            }
        }
        Err(error) => json!({ "passed": false, "error": error }),
    };

    let pdf = match (&engine, &pdf_path) {
        (_, None) => serde_json::Value::Null,
        (Err(error), Some(path)) => json!({
            "path": path.display().to_string(),
            "passed": false,
            "error": error,
        }),
        (Ok(engine), Some(path)) => {
            let page_index = page_number - 1;
            let image_path = temp_image_path(page_index);
            let result = PdfEngine::new()
                .map_err(|error| format!("Could not start the PDF engine: {error:#}"))
                .and_then(|pdf_engine| {
                    pdf_engine
                        .export_page_png(path, page_index, &image_path, OCR_RENDER_SCALE)
                        .map_err(|error| format!("Could not render page {page_number}: {error:#}"))
                })
                .and_then(|_| recognize(*engine, &image_path));
            let _ = std::fs::remove_file(&image_path);
            match result {
                Ok((text, fallback)) => json!({
                    "path": path.display().to_string(),
                    "page": page_number,
                    "passed": !text.trim().is_empty() && text.valid_words() && (!bilingual
                        || (crate::hebrew::contains(&text) && !text.words.is_empty())),
                    "fallback_used": fallback,
                    "word_boxes": text.words.len(),
                    "characters": text.chars().filter(|ch| !ch.is_whitespace()).count(),
                    "words": text.split_whitespace().count(),
                    "preview": preview(&text, 600),
                }),
                Err(error) => json!({
                    "path": path.display().to_string(),
                    "page": page_number,
                    "passed": false,
                    "error": error,
                }),
            }
        }
    };

    let requirements_met = engine.is_ok()
        && sample["passed"].as_bool() == Some(true)
        && (pdf.is_null() || pdf["passed"].as_bool() == Some(true));
    let report = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "engine": engine.as_ref().map(|engine| engine.label()).ok(),
        "engine_error": engine.as_ref().err(),
        "system_engine": { "name": system_ocr::engine_name(), "status": system },
        "tesseract": tesseract,
        "sample": sample,
        "pdf": pdf,
        "requirements_met": requirements_met,
    });
    let text = serde_json::to_string_pretty(&report)
        .map_err(|error| format!("Could not encode the OCR report: {error}"))?;
    match output_path {
        Some(path) => std::fs::write(&path, text)
            .map_err(|error| format!("Could not write {}: {error}", path.display()))?,
        None => println!("{text}"),
    }
    Ok(requirements_met)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_unavailable_native_ocr_retries_offline_and_preserves_errors() {
        for result in [
            Ok(OcrPage::from("  ")),
            Err(SystemOcrError::Failed("Windows timeout".into())),
            Err(SystemOcrError::Unavailable("No language".into())),
        ] {
            let (text, used) = fallback_on_empty(result, EnginePreference::Auto, || {
                Ok(OcrPage::from("Recovered"))
            })
            .unwrap();
            assert_eq!(&*text, "Recovered");
            assert!(used);
        }
        let (_, used) = fallback_on_empty(
            Ok(OcrPage::from("Read locally")),
            EnginePreference::Auto,
            || panic!("unnecessary second pass"),
        )
        .unwrap();
        assert!(!used);
        let error = fallback_on_empty(
            Err(SystemOcrError::Failed("Windows timeout".into())),
            EnginePreference::Auto,
            || Err("missing models".into()),
        )
        .unwrap_err();
        assert!(error.contains("timeout") && error.contains("missing models"));
        assert!(
            fallback_on_empty(
                Err(SystemOcrError::Failed("failure".into())),
                EnginePreference::System,
                || panic!("pinned engine must stay pinned")
            )
            .is_err()
        );
    }

    #[test]
    fn bilingual_scan_job_saves_a_located_searchable_copy() {
        if !can_test_bilingual_ocr() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("פסק דין.pdf");
        let target = dir.path().join("חיפוש.pdf");
        let original = include_bytes!("../tests/fixtures/ocr/hebrew-scan.pdf");
        std::fs::write(&source, original).unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        LocalJob {
            epoch: 5,
            path: source.clone(),
            start_page: 0,
            bilingual: true,
            cached: vec![None],
            page_sizes: vec![(612., 792.)],
            save: Some(target.clone()),
            cancel: Default::default(),
        }
        .spawn(tx)
        .unwrap();
        let events: Vec<_> = rx.iter().collect();
        assert!(events.last().unwrap().finished, "{events:?}");
        assert!(
            matches!(events.last().unwrap().state, OcrPageState::Idle),
            "{events:?}"
        );
        let page = events.iter().find_map(|e| e.state.page()).unwrap();
        assert!(page.valid_words() && page.bilingual && page.words.len() > 10);
        let found =
            |text: &str, needle: &str| !crate::text_search::match_ranges(text, needle).is_empty();
        let pdf = PdfEngine::new().unwrap();
        let restored = pdf.load_page_text(&target, 0).unwrap();
        for needle in ["בית המשפט", "סעיף", "חוזה", "Contract law"] {
            assert!(
                found(page, needle),
                "Missing {needle} in OCR text: {:?}",
                page.text
            );
            assert!(
                found(&restored, needle),
                "Missing {needle} after saving: {restored:?}"
            );
        }
        let top = &page.words[0];
        assert!(
            top.bounds.right > 0.85 && top.bounds.bottom > 0.8,
            "{top:?}"
        );
        assert_eq!(
            pdf.render_page(&source, 0, 0.7).unwrap().rgba,
            pdf.render_page(&target, 0, 0.7).unwrap().rgba
        );
        assert_eq!(&std::fs::read(source).unwrap(), original);
    }

    #[test]
    fn blank_scan_reports_no_readable_text_and_leaves_the_destination_untouched() {
        if !can_test_bilingual_ocr() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("blank.pdf");
        let target = dir.path().join("existing.pdf");
        let mut doc =
            lopdf::Document::load_mem(include_bytes!("../tests/fixtures/ocr/hebrew-scan.pdf"))
                .unwrap();
        let id = doc.get_pages()[&1];
        doc.get_object_mut(id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .remove(b"Contents");
        doc.save(&source).unwrap();
        std::fs::write(&target, b"previous file").unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        LocalJob {
            epoch: 11,
            path: source,
            start_page: 0,
            bilingual: true,
            cached: vec![None],
            page_sizes: vec![(612., 792.)],
            save: Some(target.clone()),
            cancel: Default::default(),
        }
        .spawn(tx)
        .unwrap();
        let events: Vec<_> = rx.iter().collect();
        let last = events.last().unwrap();
        assert!(
            last.finished && matches!(last.state, OcrPageState::Failed(_)),
            "{events:?}"
        );
        assert!(
            last.status.as_deref().unwrap().contains("no readable text"),
            "{events:?}"
        );
        assert_eq!(std::fs::read(target).unwrap(), b"previous file");
    }

    #[test]
    fn cancelled_job_keeps_its_cache_and_never_writes_an_unfinished_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.pdf");
        std::fs::write(&target, b"untouched").unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        LocalJob {
            epoch: 10,
            path: dir.path().join("input.pdf"),
            start_page: 0,
            bilingual: false,
            cached: vec![Some("recognized text".into())],
            page_sizes: vec![(612., 792.)],
            save: Some(target.clone()),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
        .spawn(tx)
        .unwrap();
        let events: Vec<_> = rx.iter().collect();
        assert_eq!(events.len(), 1);
        assert!(events[0].finished && events[0].status.as_deref().unwrap().contains("stopped"));
        assert_eq!(std::fs::read(target).unwrap(), b"untouched");
    }

    #[test]
    fn local_engine_reads_the_built_in_sample() {
        let engine = match local_ocr_engine() {
            Ok(engine) => engine,
            Err(error) => {
                // A machine without any OCR language (or, off Windows and macOS,
                // without Tesseract) cannot run this check.
                assert!(
                    !cfg!(target_os = "macos"),
                    "macOS Vision should always be available: {error}"
                );
                eprintln!("skipping OCR sample check: {error}");
                return;
            }
        };
        let image_path =
            std::env::temp_dir().join(format!("lawpdf_ocr_unit_sample_{}.png", std::process::id()));
        std::fs::write(&image_path, SELF_TEST_IMAGE).unwrap();
        let text = recognize_page_image(engine, &image_path);
        let _ = std::fs::remove_file(&image_path);
        let text = text.unwrap_or_else(|error| panic!("{} failed: {error}", engine.label()));
        let lower = text.to_lowercase();
        let matched = SELF_TEST_WORDS
            .iter()
            .filter(|word| lower.contains(*word))
            .count();
        assert!(
            matched >= 3,
            "{} read only {matched} sample words: {text:?}",
            engine.label()
        );
    }

    #[test]
    fn scanned_pages_become_searchable_without_changing_the_source() {
        if let Err(error) = local_ocr_engine() {
            assert!(!cfg!(target_os = "macos"), "macOS OCR unavailable: {error}");
            eprintln!("skipping OCR round trip: {error}");
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("scan.pdf");
        let destination = directory.path().join("searchable.pdf");
        let original = include_bytes!("../tests/fixtures/ocr/scanned-law-review-sample.pdf");
        std::fs::write(&source, original).unwrap();
        let engine = PdfEngine::new().unwrap();
        let mut recognized = Vec::new();
        for page in 0..2 {
            assert!(
                engine
                    .load_page_text(&source, page)
                    .unwrap()
                    .trim()
                    .is_empty()
            );
            let text = ocr_page_with_engine(&engine, &source, page).unwrap();
            assert!(text.len() > 100, "page {} was not read: {text:?}", page + 1);
            recognized.push(text);
        }
        let all = recognized.join("\n").to_lowercase();
        assert!(all.contains("consideration") && all.contains("promise"));
        // Verify PDF font-code encoding independently of OCR punctuation accuracy.
        let symbols = "Legal symbols: § 79 — “bargained” ’49.";
        recognized[0].push_str(&format!("\n{symbols}"));
        save_with_ocr_text(&source, &destination, &[(612.0, 792.0); 2], &recognized).unwrap();
        for page in 0..2 {
            let extracted = engine.load_page_text(&destination, page).unwrap();
            assert!(extracted.len() > 100);
            assert!(!extracted.contains('\0') && !extracted.contains("þÿ"));
            if page == 0 {
                assert!(
                    extracted.contains(symbols),
                    "corrupt text layer: {extracted}"
                );
            }
        }
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }

    #[test]
    fn self_test_report_is_written_and_rejects_unknown_arguments() {
        let output = std::env::temp_dir().join(format!(
            "lawpdf_ocr_self_test_report_{}.json",
            std::process::id()
        ));
        let passed = run_ocr_self_test(
            ["--ocr-self-test", "--output", output.to_str().unwrap()]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
        let _ = std::fs::remove_file(&output);
        assert_eq!(report["requirements_met"].as_bool(), Some(passed));
        assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
        assert!(
            run_ocr_self_test(
                ["--ocr-self-test", "--bogus"]
                    .into_iter()
                    .map(OsString::from)
            )
            .is_err()
        );
    }

    #[test]
    fn openrouter_ocr_request_uses_dynamic_free_vision_router() {
        let body = openrouter_ocr_request_body(vec![json!({
            "type": "image_url",
            "image_url": { "url": "data:image/png;base64,AAAA" }
        })]);

        assert_eq!(body["model"], "openrouter/free");
        assert_eq!(
            body.pointer("/messages/0/content/0/type")
                .and_then(serde_json::Value::as_str),
            Some("image_url")
        );
    }

    #[test]
    fn batch_response_parser_preserves_requested_page_order() {
        let response = json!({
            "choices": [{
                "message": {
                    "content": "{\"pages\":[{\"page\":3,\"text\":\"third\"},{\"page\":1,\"text\":\"first\"}]}"
                }
            }]
        })
        .to_string();

        assert_eq!(
            parse_ocr_batch_response(&response, &[0, 2]).unwrap(),
            vec!["first", "third"]
        );
    }
}
