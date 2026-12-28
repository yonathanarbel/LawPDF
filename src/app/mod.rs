mod accessibility;
mod annotation_digest;
mod annotation_list;
mod annotation_saving;
mod annotation_session;
mod bidi;
mod chat_ui;
mod chrome;
mod citation_copy;
mod close_ui;
mod comments_ui;
mod comparison;
mod document_opening;
mod file_drop;
mod find_paint;
mod footnote_peek;
mod footnote_sources_ui;
mod foreign_annotations;
#[cfg(test)]
mod frame_bench;
mod journal;
mod jump_history;
mod motion;
mod ocr_ui;
#[cfg(target_os = "linux")]
mod platform_ui;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod print_ui;
#[cfg(target_os = "windows")]
#[path = "print_windows_ui.rs"]
mod print_ui;
mod reading_history;
mod reading_navigation;
mod recovery_ui;
mod review_intro;
mod review_layout;
mod review_margin_ui;
mod review_paragraph;
mod review_references;
mod review_reveal;
mod review_source;
mod save_as;
mod search_state;
mod selection_state;
mod settings_ui;
mod speech_ui;
mod support_ui;
mod thumbnail_layout;
mod theme;
mod tool_cursor;
mod tts_controller;
mod update_ui;

use chat_ui::{ChatState, ChatUi, estimate_tokens};
use chrome::ChromeState;
use close_ui::CloseTarget;
use motion::{ease_in_cubic, ease_out_cubic};
use review_margin_ui::ReviewMarginCollector;
use search_state::SearchState;
use selection_state::SelectionState;
use settings_ui::SettingsUi;
use tts_controller::TtsController;
use update_ui::UpdateUi;

use std::collections::{HashMap, HashSet, VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{
    self, Align, Align2, Color32, Context, CursorIcon, FontData, FontDefinitions, FontFamily,
    FontId, Margin, Pos2, Rect, RichText, Sense, Shadow, Stroke, TextFormat, TextureHandle,
    TextureId, TextureOptions, Vec2, text::LayoutJob,
};
use rfd::FileDialog;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::chat::{CHAT_MODELS, ChatEvent, ChatMessage, ChatRequest, ChatRole, spawn_chat_job};
use crate::layout_roles;
use crate::liquid::{
    DeepLiquidConfig, DocumentProfileKind, FootnoteMode, LiquidBlock, LiquidBlockRole,
    LiquidDocument, LiquidEvent, LiquidRequest, LiquidSourceLineRef, MarkdownOptions,
    liquid_document_markdown, should_hide_contents_block_for_display, should_prefer_ocr_page_text,
    spawn_liquid_job,
};
use crate::liquid2::{
    LiquidMode2Event, LiquidMode2Request, Lm2RuntimeChoice, load_fast_cached_liquid_mode2_document,
    spawn_liquid_mode2_job,
};
#[cfg(test)]
use crate::model::RenderedPage;
use crate::model::{
    AnnotationKind, EditorAnnotation, ForeignAnnotation, ForeignAnnotationKind, LoadedDocument,
    MarkerStyle, OcrPageState, PageLink, PageTextChar, PdfNavigation, PdfOutlineItem, PdfRect,
    SearchHit, SearchSource, Tool,
};
use crate::ocr::{OcrEvent, spawn_openrouter_ocr_save_job};
use crate::pdf_backend::{
    LAWPDF_COMMENT_ID_PREFIX, PdfEngine, export_text, sidecar_path_for_export,
};
use crate::render_worker::{
    PageRenderKey, PreparedPage, RenderEvent, RenderRequest, ThumbnailRenderKey,
    spawn_render_worker,
};
use crate::review_reading::{
    REVIEW_MARGIN_GAP, REVIEW_MARGIN_MIN_WIDTH, REVIEW_PARAGRAPH_GAP, ReviewPrepareAction,
    ReviewPrepareFlags, apply_live_review_correction, find_hits_in_review_blocks,
    is_review_note_display_block, opening_pages_ready_for_review, review_all_pages_ready,
    review_allows_automatic_full_prepare, review_column_layout, review_contents_navigation_entries,
    review_footnote_superscript, review_gate_automatic_full, review_hidden_display_mask,
    review_opening_page_count, review_paragraph_display_parts, review_prepare_flags_after_restart,
    review_prepare_next_action, review_skips_block_as_furniture, review_table_figure_crop,
    should_apply_review_event, should_precompute_review_on_open, split_fused_review_notes,
};
use crate::settings::{
    AppSettings, app_data_dir, effective_groq_api_key, effective_openrouter_api_key, load_settings,
    normalized_pdf_zoom, save_settings,
};
use crate::text_conversion;
use crate::updater::{self, UpdateEvent};

const CANVAS_FILL: Color32 = Color32::from_rgb(234, 227, 212);
const PANEL_FILL: Color32 = Color32::from_rgb(244, 239, 228);
const BAR_FILL: Color32 = Color32::from_rgb(251, 248, 241);
const APP_VERSION_LABEL: &str = concat!("LawPDF v", env!("CARGO_PKG_VERSION"));
const PAPER_FILL: Color32 = Color32::from_rgb(255, 253, 248);
const PAPER_STROKE: Color32 = Color32::from_rgb(205, 201, 192);
const INK: Color32 = Color32::from_rgb(42, 38, 32);
const MUTED_INK: Color32 = Color32::from_rgb(106, 99, 88);
const RENDER_POLL_INTERVAL: Duration = Duration::from_millis(16);
const LOCAL_OCR_HOVER: &str =
    "Recognize text on this computer for search, copying, and Review Mode. Nothing is uploaded.";
const LOCAL_OCR_SAVE_HOVER: &str =
    "Recognize text on this computer and save a searchable PDF copy. Nothing is uploaded.";
const CLOUD_OCR_SAVE_HOVER: &str = "Send page images to OpenRouter for recognition and save a \
    searchable PDF copy. Requires your OpenRouter key; do not use for confidential material.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OcrSaveBackend {
    Local,
    OpenRouter,
}
const ZOOM_RENDER_DEBOUNCE: Duration = Duration::from_millis(180);
const ZOOM_ANIMATION_EPSILON: f32 = 0.001;
const ZOOM_ANIMATION_SPEED: f32 = 18.0;
const TOOLBAR_ICON_SIZE: f32 = 30.0;
const MAX_LIQUID_OUTLINE_ITEMS: usize = 80;
const THUMBNAIL_SCROLL_SECONDS: f32 = 0.28;
const DOCUMENT_PAGE_GAP: f32 = 24.0;
const PAGE_MARKER_GUTTER: f32 = 96.0;
const PAGE_MARKER_GAP: f32 = 12.0;
const PAGE_MARKER_TOP_OFFSET: f32 = 12.0;
const PAGE_MARKER_COLLAPSED_WIDTH: f32 = 28.0;
const PAGE_MARKER_EXPANDED_WIDTH: f32 = 78.0;
const PAGE_MARKER_HEIGHT: f32 = 26.0;
const SBS_PANE_GAP: f32 = 8.0;
const SBS_PAGE_MARGIN: f32 = 20.0;
const SBS_TEXTURE_CACHE_CAP: usize = PAGE_TEXTURE_CACHE_CAP * 2;
const PAGE_PREFETCH_RADIUS: usize = 3;
const PAGE_TEXTURE_CACHE_CAP: usize = 32;
const TEXTURE_BUDGET_BYTES: usize = 256 * 1024 * 1024;
const NOTCHED_WHEEL_IMMEDIATE_SHARE: f32 = 0.60;
const NOTCHED_WHEEL_POINT_CHUNK: f32 = 6.0;
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
const UPDATE_RETRY_INTERVAL: Duration = Duration::from_secs(30 * 60);
const UPDATE_SUCCESS_NOTICE_DURATION: Duration = Duration::from_secs(15);
const NOTICE_CAPACITY: usize = 5;
const INFO_NOTICE_DURATION: Duration = Duration::from_secs(6);

/// Adapt legacy worker senders so a sleeping UI is notified after each result.
/// The relay exits as soon as the worker drops its last sender.
fn worker_waking_sender<T: Send + 'static>(destination: Sender<T>, ctx: Context) -> Sender<T> {
    let (tx, rx) = unbounded();
    std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            if destination.send(event).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
    tx
}

struct FrameStallTimer {
    started: Instant,
    phase_started: Instant,
    phase: &'static str,
    slowest: (&'static str, Duration),
}

impl FrameStallTimer {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            phase_started: now,
            phase: "poll",
            slowest: ("poll", Duration::ZERO),
        }
    }
    fn phase(&mut self, next: &'static str) {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.phase_started);
        if elapsed > self.slowest.1 {
            self.slowest = (self.phase, elapsed);
        }
        self.phase = next;
        self.phase_started = now;
    }
}

impl Drop for FrameStallTimer {
    fn drop(&mut self) {
        self.phase("finished");
        let elapsed = self.started.elapsed();
        if elapsed >= Duration::from_millis(100) {
            crate::diagnostics::slow_frame(elapsed, self.slowest.0, self.slowest.1);
        }
    }
}
const ANNOTATION_AUTOSAVE_DELAY: Duration = Duration::from_millis(650);
const COMMENT_CARD_WIDTH: f32 = 324.0;
const COMMENT_CARD_GAP: f32 = 14.0;
/// Canvas left showing on each side of the Review sheet.
const REVIEW_SHEET_GUTTER: f32 = 36.0;
/// Review column width: about seventy characters of body text.
const REVIEW_DEFAULT_MAX_WIDTH: f32 = 760.0;
/// Narrowest body column Review Mode accepts to keep notes in the margins.
const REVIEW_NARROW_BODY_MIN_WIDTH: f32 = 540.0;
// "Laying-down ink" highlight animation. The stroke wipes on left-to-right in
// reading direction, then a brief sheen relaxes as the ink "dries". Multi-line
// selections stagger so a paragraph fills like a hand sweeping down the page.
const MARKER_WIPE_DURATION: Duration = Duration::from_millis(260);
const MARKER_SETTLE_DURATION: Duration = Duration::from_millis(160);
const MARKER_STAGGER: Duration = Duration::from_millis(65);
const MARKER_CORNER_RADIUS: u8 = 2;

fn accelerate_notched_wheel(events: &mut Vec<egui::Event>, line_scroll_speed: f32) {
    let mut accelerated = Vec::with_capacity(events.len() + 4);
    for event in std::mem::take(events) {
        match event {
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta,
                modifiers,
            } if !modifiers.ctrl && !modifiers.command && delta != Vec2::ZERO => {
                let immediate = delta * line_scroll_speed * NOTCHED_WHEEL_IMMEDIATE_SHARE;
                let chunk_count = (immediate.length() / NOTCHED_WHEEL_POINT_CHUNK)
                    .ceil()
                    .max(1.0) as usize;
                let chunk = immediate / chunk_count as f32;
                for _ in 0..chunk_count {
                    accelerated.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: chunk,
                        modifiers,
                    });
                }
                accelerated.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: delta * (1.0 - NOTCHED_WHEEL_IMMEDIATE_SHARE),
                    modifiers,
                });
            }
            other => accelerated.push(other),
        }
    }
    *events = accelerated;
}
const MARKER_PRESETS: [MarkerPreset; 6] = [
    MarkerPreset {
        label: "Yellow",
        color_rgb: [1.0, 0.93, 0.45],
        opacity: 0.42,
        style: MarkerStyle::Highlight,
    },
    MarkerPreset {
        label: "Pink",
        color_rgb: [1.0, 0.72, 0.80],
        opacity: 0.38,
        style: MarkerStyle::Highlight,
    },
    MarkerPreset {
        label: "Mint",
        color_rgb: [0.68, 0.92, 0.75],
        opacity: 0.38,
        style: MarkerStyle::Highlight,
    },
    MarkerPreset {
        label: "Blue",
        color_rgb: [0.70, 0.84, 1.0],
        opacity: 0.38,
        style: MarkerStyle::Highlight,
    },
    MarkerPreset {
        label: "Lavender",
        color_rgb: [0.82, 0.76, 1.0],
        opacity: 0.38,
        style: MarkerStyle::Highlight,
    },
    MarkerPreset {
        label: "Crimson underline",
        color_rgb: [0.72, 0.05, 0.14],
        opacity: 1.0,
        style: MarkerStyle::Underline,
    },
];
const COMMENT_COLOR_PRESETS: [CommentColorPreset; 5] = [
    CommentColorPreset {
        label: "Amber",
        color_rgb: [1.0, 0.78, 0.28],
    },
    CommentColorPreset {
        label: "Rose",
        color_rgb: [1.0, 0.56, 0.64],
    },
    CommentColorPreset {
        label: "Sky",
        color_rgb: [0.46, 0.70, 1.0],
    },
    CommentColorPreset {
        label: "Mint",
        color_rgb: [0.42, 0.78, 0.58],
    },
    CommentColorPreset {
        label: "Violet",
        color_rgb: [0.66, 0.58, 1.0],
    },
];

fn install_eb_garamond(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    chrome::install_masthead_font(&mut fonts);
    if let Some(font_bytes) = eb_garamond_candidates()
        .into_iter()
        .find_map(|path| std::fs::read(path).ok())
    {
        fonts.font_data.insert(
            "EB Garamond".to_owned(),
            Arc::new(FontData::from_owned(font_bytes)),
        );
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "EB Garamond".to_owned());
    }
    fonts.font_data.insert(
        "Frank Hebrew".into(),
        Arc::new(FontData::from_static(crate::hebrew::FONT)),
    );
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("Frank Hebrew".into());
    }
    ctx.set_fonts(fonts);
}

fn eb_garamond_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("fonts").join("EBGaramond.ttf"));
            candidates.push(exe_dir.join("vendor").join("fonts").join("EBGaramond.ttf"));
        }
    }
    if let Ok(current_dir) = std::env::current_dir() {
        candidates.push(current_dir.join("fonts").join("EBGaramond.ttf"));
        candidates.push(
            current_dir
                .join("vendor")
                .join("fonts")
                .join("EBGaramond.ttf"),
        );
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("vendor")
            .join("fonts")
            .join("EBGaramond.ttf"),
    );
    candidates
}

fn install_paper_theme(ctx: &Context) {
    let mut style = (*ctx.style_of(egui::Theme::Light)).clone();
    style.visuals = egui::Visuals::light();
    style.visuals.panel_fill = PANEL_FILL;
    style.visuals.window_fill = BAR_FILL;
    style.visuals.extreme_bg_color = Color32::from_rgb(238, 236, 231);
    style.visuals.faint_bg_color = Color32::from_rgb(235, 232, 225);
    style.visuals.widgets.noninteractive.fg_stroke.color = INK;
    style.visuals.widgets.inactive.fg_stroke.color = INK;
    style.visuals.widgets.hovered.fg_stroke.color = INK;
    style.visuals.widgets.active.fg_stroke.color = INK;
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(242, 239, 232);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(232, 227, 216);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(220, 214, 202);
    style.visuals.selection.bg_fill = Color32::from_rgb(199, 165, 116);
    style.scroll_animation = egui::style::ScrollAnimation::duration(THUMBNAIL_SCROLL_SECONDS);
    style.spacing.scroll.bar_width = 13.0;
    style.spacing.scroll.floating_width = 3.5;
    style.spacing.scroll.active_handle_opacity = 0.75;
    style.spacing.scroll.interact_handle_opacity = 0.95;
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(9.0, 5.0);
    ctx.set_style_of(egui::Theme::Light, style.clone());

    let palette = theme::DARK;
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = palette.panel;
    style.visuals.window_fill = palette.bar;
    style.visuals.window_stroke = Stroke::new(1.0_f32, palette.rule);
    style.visuals.extreme_bg_color = Color32::from_rgb(22, 27, 36);
    style.visuals.faint_bg_color = Color32::from_rgb(39, 46, 57);
    style.visuals.hyperlink_color = palette.accent;
    style.visuals.weak_text_color = Some(palette.muted);
    style.visuals.widgets.noninteractive.fg_stroke.color = palette.ink;
    style.visuals.widgets.inactive.fg_stroke.color = palette.ink;
    style.visuals.widgets.hovered.fg_stroke.color = palette.ink;
    style.visuals.widgets.active.fg_stroke.color = palette.ink;
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(42, 49, 61);
    style.visuals.widgets.hovered.bg_fill = palette.hover;
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(68, 77, 90);
    style.visuals.selection.bg_fill = Color32::from_rgb(104, 77, 80);
    style.visuals.selection.stroke = Stroke::new(1.0_f32, palette.ink);
    ctx.set_style_of(egui::Theme::Dark, style);
    ctx.options_mut(|options| options.fallback_theme = egui::Theme::Light);
}

pub struct PdfEditorApp {
    repaint_context: Context,
    appearance_palette: theme::Palette,
    startup_error: Option<String>,
    tabs: Vec<DocumentTab>,
    active_tab: Option<usize>,
    next_document_epoch: u64,
    document: Option<LoadedDocument>,
    page_index: usize,
    document_epoch: u64,
    view_mode: DocumentViewMode,
    liquid_state: LiquidState,
    liquid_mode2_state: LiquidState,
    liquid_mode2_complete: bool,
    liquid_mode2_preview_spawned: bool,
    liquid_mode2_full_spawned: bool,
    liquid_mode2_allow_full: bool,
    review_pdf_split: bool,
    liquid_mode2_runtime_choice: Lm2RuntimeChoice,
    /// When the reflow first became readable while the reader was still on the
    /// original PDF. Drives the reveal, and is cleared once it has played.
    liquid_mode2_reveal_at: Option<f64>,
    /// The one-time reveal of how Review Mode rearranged the reader's page.
    review_reveal: Option<review_reveal::ReviewReveal>,
    /// The document the reveal has already played for, so it plays once.
    review_reveal_played_epoch: Option<u64>,
    /// The page the reader was on when they last left Review Mode for the
    /// original view. Review Mode follows the reader only when they moved.
    review_left_at_page: Option<usize>,
    /// Pages the original view drew last frame, so the reveal can measure
    /// the page the reader was looking at.
    pdf_page_placements: Vec<(usize, PagePlacement)>,
    /// The block drawing right now, so paragraph labels can be attributed.
    review_reveal_block: std::cell::Cell<Option<usize>>,
    /// Labels measured while drawing this frame, taken by the reveal after.
    review_reveal_labels: std::cell::RefCell<Vec<review_reveal::CapturedLabel>>,
    /// Retain shaped Review paragraphs while the document and width stay fixed.
    review_paragraph_cache: std::cell::RefCell<review_paragraph::ParagraphCache>,
    review_layout: Option<review_layout::ReviewLayout>,
    review_margin_rows: Option<review_margin_ui::ReviewMarginRows>,
    /// Scroll Review Mode without egui's scroll animation (the reveal is the
    /// animation).
    liquid_scroll_instant: bool,
    pending_markdown_copy: bool,
    pending_markdown_request: Option<PendingMarkdownRequest>,
    liquid_notice_dismissed: bool,
    review_feedback_dialog_open: bool,
    review_feedback_sending: bool,
    review_feedback_comment: String,
    review_feedback_tx: Sender<ReviewFeedbackEvent>,
    review_feedback_rx: Receiver<ReviewFeedbackEvent>,
    liquid_text_scale: f32,
    liquid_max_width: f32,
    liquid_theme: LiquidTheme,
    liquid_theme_follows_appearance: bool,
    liquid_tx: Sender<LiquidEvent>,
    liquid_rx: Receiver<LiquidEvent>,
    // Dropping the owner invalidates both preview and full results, including
    // events queued before an OCR restart or a switch back to the same runtime.
    review_jobs: HashMap<u64, review_source::Job>,
    liquid_mode2_tx: Sender<review_source::ReviewResult>,
    liquid_mode2_rx: Receiver<review_source::ReviewResult>,
    chat_ui: ChatUi,
    update_ui: UpdateUi,
    notices: VecDeque<Notice>,
    zoom: f32,
    target_zoom: f32,
    fit_width_on_first_draw: bool,
    document_layout_cache: Option<DocumentLayoutCache>,
    thumbnail_layout_cache: Option<Arc<thumbnail_layout::ThumbnailLayout>>,
    annotation_list_cache: Option<annotation_list::AnnotationListCache>,
    page_textures: HashMap<usize, PageTexture>,
    sbs_mode: Option<SbsModeState>,
    sbs_link: Option<comparison::ScrollLink>,
    sbs_pane_states: HashMap<u64, SbsPaneState>,
    sbs_layouts: HashMap<u64, Arc<comparison::Layout>>,
    sbs_render_errors: HashMap<(u64, usize), String>,
    sbs_page_textures: HashMap<(u64, usize), PageTexture>,
    sbs_pending_page_renders: HashMap<(u64, usize), PageRenderKey>,
    thumbnail_textures: HashMap<usize, ThumbnailTexture>,
    render_tx: crate::render_worker::RenderSender,
    render_rx: Receiver<RenderEvent>,
    deferred_render_events: VecDeque<RenderEvent>,
    texture_install_frame: Option<u64>,
    texture_installs_this_frame: usize,
    document_links_tx: Sender<DocumentLinksEvent>,
    document_links_rx: Receiver<DocumentLinksEvent>,
    pending_document_links: HashSet<(u64, PathBuf, u64)>,
    document_navigation_revisions: HashMap<u64, u64>,
    pdf_outlines: HashMap<u64, Arc<Vec<PdfOutlineItem>>>,
    failed_pdf_navigation: HashSet<u64>,
    jump_histories: HashMap<u64, jump_history::JumpHistory>,
    pending_document_enrichments: HashSet<(u64, PathBuf)>,
    incoming_paths_rx: Receiver<Vec<PathBuf>>,
    #[cfg(target_os = "macos")]
    _macos_open_files: Option<crate::macos_open_files::OpenDocumentsRegistration>,
    queued_open_paths: VecDeque<PathBuf>,
    pending_page_renders: HashMap<usize, PageRenderKey>,
    pending_thumbnail_renders: HashMap<usize, ThumbnailRenderKey>,
    pending_native_text: HashSet<usize>,
    pending_accessible_text: HashSet<(u64, usize)>,
    pending_text_chars: HashSet<usize>,
    text_char_errors: HashSet<(u64, usize)>,
    texture_access_counter: u64,
    last_zoom_change: Option<Instant>,
    annotations: Vec<EditorAnnotation>,
    annotations_dirty: bool,
    liquid_feedback: Vec<LiquidFeedback>,
    /// #27 footnote popovers: body superscript marker number -> footnote text,
    /// rebuilt each frame from the rendered document's Footnote/Marginalia blocks.
    liquid_footnote_index: HashMap<u16, String>,
    review_references: review_references::ReferenceIndex,
    pending_reference_note: Option<(usize, u16)>,
    footnote_sources_ui: footnote_sources_ui::FootnoteSourcesUi,
    /// Pending exact Review Mode block selected from the right-hand contents rail.
    liquid_scroll_to_block: Option<usize>,
    /// Heading currently nearest the top of the Review viewport.
    review_active_heading: Option<usize>,
    review_heading_screen_rects: Vec<(usize, Rect)>,
    /// #29 provenance dual-view: source bboxes (per page) to highlight in the
    /// fixed-layout view after the reader ⌘-clicks a reflowed block. Empty = none.
    liquid_provenance_highlight: Vec<(usize, PdfRect)>,
    pending_source_lines: Vec<(usize, usize)>,
    /// #29 show-hidden-furniture toggle: when true, the reader renders the blocks
    /// normally hidden for display (headers/footers/TOC/noise/tables) as dimmed,
    /// role-tagged lines instead of dropping them.
    liquid_show_hidden_furniture: bool,
    liquid_hide_footnotes: bool,
    tts_controller: TtsController,
    marker_animations: Vec<MarkerAnim>,
    pending_reading_scroll: Option<reading_navigation::ScrollCommand>,
    shortcuts_open: bool,
    pending_reading_resume: Option<crate::settings::RecentDocument>,
    pending_resume_fraction: Option<(usize, f32)>,
    pending_resume_review_block: Option<usize>,
    resume_notice: Option<reading_history::ResumeNotice>,
    recent_needs_touch: bool,
    recent_suppressed_epoch: Option<u64>,
    session_history_suppressed: bool,
    active_tool: Tool,
    #[cfg(target_os = "windows")]
    native_marker_cursor: Option<tool_cursor::NativeMarkerCursor>,
    sidebar_tab: SidebarTab,
    selection_state: SelectionState,
    selected_text_box: Option<usize>,
    editing_text_box: Option<usize>,
    text_box_focus_request: Option<usize>,
    text_box_action_rect: Option<Rect>,
    text_box_drag: Option<TextBoxDrag>,
    selected_comment: Option<usize>,
    editing_comment: Option<usize>,
    comment_focus_request: Option<usize>,
    comment_action_rect: Option<Rect>,
    comment_drag: Option<CommentDrag>,
    active_drag_page: Option<usize>,
    drag_start_pdf: Option<(f32, f32)>,
    drag_preview: Option<PdfRect>,
    active_signature_stroke: Vec<(f32, f32)>,
    context_menu_pdf: Option<(usize, (f32, f32))>,
    marker_opacity: f32,
    marker_preset_index: usize,
    comment_color_index: usize,
    journal: journal::JournalWriter,
    pending_annotation_saves: HashMap<PathBuf, PendingAnnotationSave>,
    active_annotation_saves: HashMap<PathBuf, PendingAnnotationSave>,
    annotation_save_generation: u64,
    comments_ui: comments_ui::CommentsUi,
    foreign_annotations_ui: foreign_annotations::ForeignAnnotationsUi,
    #[cfg(target_os = "linux")]
    platform_ui: platform_ui::PlatformUi,
    annotation_sessions: HashMap<u64, annotation_session::AnnotationSession>,
    pending_document_opens: HashMap<PathBuf, document_opening::OpenOptions>,
    pending_annotation_digest: Option<annotation_digest::PendingDigest>,
    annotation_digest_draft: Option<annotation_digest::DigestDraft>,
    citation_draft: Option<citation_copy::CitationDraft>,
    opening_preview_target: Option<PathBuf>,
    opening_preview: Option<document_opening::OpeningPreview>,
    first_page_open_started: Option<Instant>,
    open_into_sbs: Option<(u64, PathBuf)>,
    recovery_ui: recovery_ui::RecoveryUi,
    save_as: Option<save_as::SaveAsTask>,
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    print_ui: print_ui::PrintUi,
    page_rotation_in_flight: bool,
    text_box_text: String,
    signer_name: String,
    search_state: SearchState,
    ocr_states: Vec<OcrPageState>,
    ocr_progress: Option<OcrProgress>,
    ocr_bilingual: bool,
    local_ocr_jobs: HashMap<u64, ocr_ui::LocalRun>,
    ocr_tx: Sender<OcrEvent>,
    ocr_rx: Receiver<OcrEvent>,
    scroll_target_page: Option<usize>,
    thumbnail_scroll_target: Option<usize>,
    pending_document_scroll_offset: Option<Vec2>,
    document_viewport_state: Option<DocumentViewportState>,
    visible_page_ranges: Vec<VisiblePageRange>,
    settings: AppSettings,
    settings_ui: SettingsUi,
    status: String,
    #[cfg(target_os = "macos")]
    show_default_reader_prompt: bool,
    pending_close: Option<CloseTarget>,
    pending_close_others: VecDeque<u64>,
    allow_window_close: bool,
    review_derived: ReviewDerivedCache,
    review_source_geometry: Option<ReviewSourceGeometry>,
    /// Document epoch whose Review fast cache has already been probed on disk.
    settings_save_due: Option<Instant>,
    chrome: ChromeState,
}

#[derive(Debug, Clone, Copy)]
struct DocumentPageLayout {
    top: f32,
    page_width: f32,
    page_height: f32,
    display_size: Vec2,
}

#[derive(Debug, Clone, Copy)]
struct DocumentViewportState {
    viewport_width: f32,
    content_width: f32,
    offset_x: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SbsModeState {
    left_epoch: u64,
    right_epoch: u64,
}

impl SbsModeState {
    fn contains(self, document_epoch: u64) -> bool {
        self.left_epoch == document_epoch || self.right_epoch == document_epoch
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SbsPaneState {
    page_index: usize,
    zoom: f32,
    solo_zoom: f32,
    viewport: Option<comparison::Viewport>,
    settle_at: f64,
    linked_position: Option<f64>,
    scroll_target_page: Option<usize>,
    destination_fraction: Option<(usize, f32)>,
}

#[derive(Debug, Clone)]
struct SbsPaneDocument {
    document_epoch: u64,
    path: PathBuf,
    title: String,
    layout: Arc<comparison::Layout>,
}

impl SbsPaneDocument {
    fn page_count(&self) -> usize {
        self.layout.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SbsSide {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy)]
struct SbsPaneOutput {
    state: SbsPaneState,
    focus_requested: bool,
    replacement_epoch: Option<u64>,
    open_solo: bool,
    clicked_link: Option<(usize, usize)>,
}

fn horizontal_offset_after_viewport_resize(
    previous: Option<DocumentViewportState>,
    viewport_width: f32,
    content_width: f32,
) -> f32 {
    let viewport_width = viewport_width.max(1.0);
    let content_width = content_width.max(viewport_width);
    let max_offset = (content_width - viewport_width).max(0.0);
    if max_offset <= 0.5 {
        return 0.0;
    }

    let center_fraction = previous
        .map(|state| {
            if state.content_width <= state.viewport_width + 0.5 {
                0.5
            } else {
                ((state.offset_x + state.viewport_width * 0.5) / state.content_width.max(1.0))
                    .clamp(0.0, 1.0)
            }
        })
        .unwrap_or(0.5);
    (content_width * center_fraction - viewport_width * 0.5).clamp(0.0, max_offset)
}

impl DocumentPageLayout {
    fn bottom(self) -> f32 {
        self.top + self.display_size.y
    }
}

#[derive(Debug, Clone)]
struct DocumentLayoutCache {
    document_epoch: u64,
    zoom: f32,
    pages: Arc<[DocumentPageLayout]>,
    max_page_width: f32,
    content_height: f32,
}

#[derive(Debug)]
struct DocumentLinksEvent {
    document_epoch: u64,
    path: PathBuf,
    revision: u64,
    result: Result<PdfNavigation, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextSelection {
    start_page: usize,
    start: usize,
    end_page: usize,
    end: usize,
}

impl TextSelection {
    fn new(page_index: usize, start: usize, end: usize) -> Self {
        Self::range(page_index, start, page_index, end)
    }

    fn range(start_page: usize, start: usize, end_page: usize, end: usize) -> Self {
        if (start_page, start) <= (end_page, end) {
            Self {
                start_page,
                start,
                end_page,
                end,
            }
        } else {
            Self {
                start_page: end_page,
                start: end,
                end_page: start_page,
                end: start,
            }
        }
    }

    fn contains(self, page_index: usize) -> bool {
        self.start_page <= page_index && page_index <= self.end_page
    }

    fn action_page(self) -> usize {
        self.start_page
    }

    fn page_range(self) -> std::ops::RangeInclusive<usize> {
        self.start_page..=self.end_page
    }

    fn bounds_for_page(self, page_index: usize, page_len: usize) -> Option<(usize, usize)> {
        if !self.contains(page_index) || page_len == 0 {
            return None;
        }

        let last = page_len.saturating_sub(1);
        let start = if page_index == self.start_page {
            self.start.min(last)
        } else {
            0
        };
        let end = if page_index == self.end_page {
            self.end.min(last)
        } else {
            last
        };

        (start <= end).then_some((start, end))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DocumentViewMode {
    Pdf,
    Liquid,
    LiquidMode2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LiquidTheme {
    #[default]
    Paper,
    Sepia,
    Dark,
}

#[derive(Debug, Clone)]
enum LiquidState {
    Idle,
    PreparingText,
    Preparing,
    /// The finished document is shared, not owned: the draw loop and the
    /// per-tab snapshots clone this state every frame, and an `Arc` makes that
    /// a reference-count bump instead of a copy of every block and source line.
    Ready(Arc<LiquidDocument>),
    Failed(String),
}

/// Per-document values the Review Mode draw loop needs on every frame but that
/// only change when the document itself changes: the footnote popover index,
/// the hidden-contents mask, and the contents-rail outline. Keyed by the
/// `Arc` identity of the ready document; a `Weak` keeps the allocation from
/// being reused for a different document while the key is held.
#[derive(Default)]
struct ReviewDerivedCache {
    key: Option<std::sync::Weak<LiquidDocument>>,
    hidden_contents: Arc<Vec<bool>>,
    outline: Arc<Vec<LiquidOutlineItem>>,
    feedback_ids: Arc<Vec<String>>,
    note_indices: Arc<Vec<usize>>,
    needs_ocr: bool,
    low_confidence: Option<&'static str>,
}

impl ReviewDerivedCache {
    fn is_for(&self, document: &Arc<LiquidDocument>) -> bool {
        self.key
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|cached| Arc::ptr_eq(&cached, document))
    }

    fn feedback_id(&self, document: &LiquidDocument, index: usize) -> Option<&str> {
        let key = self.key.as_ref()?;
        if !std::ptr::eq(key.as_ptr(), document) {
            return None;
        }
        self.feedback_ids.get(index).map(String::as_str)
    }
}

#[derive(Debug, Clone, Default)]
struct ReviewSourceGeometry {
    // A replacement may not change the loaded page count. Track the exact
    // buffers used by each page, without keeping their glyphs alive.
    pages: HashMap<usize, std::sync::Weak<[PageTextChar]>>,
    rects: Arc<HashMap<(usize, usize), PdfRect>>,
}

/// Trailing debounce for settings writes triggered by continuous input
/// (zoom). Each write is an atomic replace with an fsync, which is far too
/// expensive to do on every wheel notch on the UI thread.
const SETTINGS_SAVE_DEBOUNCE: Duration = Duration::from_millis(750);

#[derive(Debug, Clone)]
enum MarkdownDestination {
    Clipboard,
    File(PathBuf),
}

#[derive(Debug, Clone)]
struct PendingMarkdownRequest {
    document_epoch: u64,
    path: PathBuf,
    options: MarkdownOptions,
    destination: MarkdownDestination,
    ocr_attempted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkdownPreparationOutcome {
    Wait,
    Ready,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiquidOutlineItem {
    block_index: usize,
    level: usize,
    text: String,
}

#[derive(Debug, Clone)]
enum UpdateUiState {
    Idle,
    Checking,
    Downloading,
    Ready,
    Restarting,
    Failed { shown_at: Instant },
}

impl UpdateUiState {
    fn is_busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Downloading | Self::Restarting)
    }

    fn has_ready_update(&self) -> bool {
        matches!(self, Self::Ready | Self::Restarting)
    }
}

#[derive(Debug, Clone)]
struct UpdateNotice {
    message: String,
    kind: UpdateNoticeKind,
    shown_at: Instant,
    duration: Option<Duration>,
}

impl UpdateNotice {
    fn new(message: impl Into<String>, kind: UpdateNoticeKind) -> Self {
        let duration = match kind {
            UpdateNoticeKind::Working | UpdateNoticeKind::Error => None,
            UpdateNoticeKind::Success => Some(UPDATE_SUCCESS_NOTICE_DURATION),
        };
        Self {
            message: message.into(),
            kind,
            shown_at: Instant::now(),
            duration,
        }
    }

    fn is_expired(&self) -> bool {
        self.duration
            .is_some_and(|duration| self.shown_at.elapsed() >= duration)
    }

    fn persistent(message: impl Into<String>, kind: UpdateNoticeKind) -> Self {
        Self {
            message: message.into(),
            kind,
            shown_at: Instant::now(),
            duration: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateNoticeKind {
    Working,
    Success,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
enum NoticeAction {
    RetryOpen { path: PathBuf, activate: bool },
    RetrySave { epoch: u64, path: PathBuf },
}

#[derive(Debug, Clone)]
struct Notice {
    message: String,
    severity: NoticeSeverity,
    created_at: Instant,
    hovered_at: Option<Instant>,
    paused: Duration,
    action: Option<NoticeAction>,
}

impl Notice {
    fn new(message: impl Into<String>, severity: NoticeSeverity) -> Self {
        Self {
            message: message.into(),
            severity,
            created_at: Instant::now(),
            hovered_at: None,
            paused: Duration::ZERO,
            action: None,
        }
    }

    fn age_at(&self, now: Instant) -> Duration {
        self.hovered_at
            .unwrap_or(now)
            .saturating_duration_since(self.created_at)
            .saturating_sub(self.paused)
    }

    fn set_hovered_at(&mut self, hovered: bool, now: Instant) {
        match (hovered, self.hovered_at) {
            (true, None) => self.hovered_at = Some(now),
            (false, Some(start)) => {
                self.paused += now.saturating_duration_since(start);
                self.hovered_at = None;
            }
            _ => {}
        }
    }

    fn is_expired_at(&self, now: Instant) -> bool {
        self.severity == NoticeSeverity::Info && self.age_at(now) >= INFO_NOTICE_DURATION
    }

    fn visibility_at(&self, now: Instant, reduce_motion: bool) -> f32 {
        if reduce_motion {
            return 1.0;
        }
        let enter = motion::ease_out_cubic(
            now.saturating_duration_since(self.created_at).as_secs_f32() / motion::SURFACE_SECONDS,
        );
        let exit = if self.severity == NoticeSeverity::Info && self.hovered_at.is_none() {
            let remaining = INFO_NOTICE_DURATION.saturating_sub(self.age_at(now));
            motion::ease_in_cubic(remaining.as_secs_f32() / motion::SURFACE_SECONDS)
        } else {
            1.0
        };
        enter.min(exit)
    }

    fn repaint_after(&self, now: Instant, reduce_motion: bool) -> Option<Duration> {
        let surface = Duration::from_secs_f32(motion::SURFACE_SECONDS);
        let enter_remaining =
            surface.saturating_sub(now.saturating_duration_since(self.created_at));
        let entrance = (!reduce_motion && !enter_remaining.is_zero())
            .then(|| Duration::from_millis(16).min(enter_remaining));
        let expiry =
            (self.severity == NoticeSeverity::Info && self.hovered_at.is_none()).then(|| {
                let remaining = INFO_NOTICE_DURATION.saturating_sub(self.age_at(now));
                let until_fade = remaining.saturating_sub(if reduce_motion {
                    Duration::ZERO
                } else {
                    surface
                });
                if until_fade.is_zero() && !reduce_motion {
                    Duration::from_millis(16).min(remaining)
                } else {
                    until_fade
                }
            });
        entrance.into_iter().chain(expiry).min()
    }
}

fn enqueue_notice(notices: &mut VecDeque<Notice>, notice: Notice) {
    while notices.len() >= NOTICE_CAPACITY {
        notices.pop_front();
    }
    notices.push_back(notice);
}

fn prune_notices_at(notices: &mut VecDeque<Notice>, now: Instant) {
    notices.retain(|notice| !notice.is_expired_at(now));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Pages,
    Outline,
    Search,
    Chat,
    Notes,
}

impl SidebarTab {
    const ALL: [Self; 5] = [
        Self::Pages,
        Self::Outline,
        Self::Search,
        Self::Chat,
        Self::Notes,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Pages => "Pages",
            Self::Outline => "Outline",
            Self::Search => "Search",
            Self::Chat => "Chat",
            Self::Notes => "Notes",
        }
    }
}

#[derive(Clone)]
struct PageTexture {
    _zoom: f32,
    render_scale: f32,
    last_used: u64,
    texture: TextureHandle,
    fade_started: Option<Instant>,
}

#[derive(Clone)]
struct ThumbnailTexture {
    texture: TextureHandle,
    render_scale: f32,
}

#[derive(Clone, Copy)]
struct ThumbnailTextureView {
    texture_id: TextureId,
}

#[derive(Clone, Copy)]
struct PageTextureView {
    texture_id: TextureId,
    fade_started: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct PagePlacement {
    rect: Rect,
    page_width: f32,
    page_height: f32,
}

#[derive(Debug, Clone, Copy)]
struct TextBoxDrag {
    annotation_index: usize,
    start_pdf: (f32, f32),
    original_rect: PdfRect,
}

#[derive(Debug, Clone, Copy)]
struct CommentDrag {
    annotation_index: usize,
    start_pdf: (f32, f32),
    original_rect: PdfRect,
}

#[derive(Debug, Clone, Copy)]
struct MarkerPreset {
    label: &'static str,
    color_rgb: [f32; 3],
    opacity: f32,
    style: MarkerStyle,
}

/// Transient state driving a single highlight's "laying-down" animation. Keyed
/// by page + rect rather than annotation index so it survives annotation
/// removal/reordering; entries are pruned once the animation finishes.
#[derive(Debug, Clone, Copy)]
struct MarkerAnim {
    page_index: usize,
    rect: PdfRect,
    born: Instant,
    delay: Duration,
}

#[derive(Debug, Clone, Copy)]
struct CommentColorPreset {
    label: &'static str,
    color_rgb: [f32; 3],
}

#[derive(Debug, Clone)]
struct PendingAnnotationSave {
    document_epoch: u64,
    path: PathBuf,
    generation: u64,
    annotations: Vec<EditorAnnotation>,
    due_at: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LiquidFeedback {
    id: String,
    document_path: PathBuf,
    document_title: String,
    source_signature: String,
    block_index: usize,
    original_role: LiquidBlockRole,
    expected_role: Option<LiquidBlockRole>,
    block_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_lines: Vec<LiquidSourceLineRef>,
    note: String,
    created_at: String,
    updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    submitted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LiquidFeedbackFile {
    document_path: PathBuf,
    document_title: String,
    entries: Vec<LiquidFeedback>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LiquidRetrainQueue {
    created_at: String,
    entries: Vec<LiquidFeedback>,
}

#[derive(Debug, Clone, Serialize)]
struct ReviewFeedbackSubmission {
    schema_version: u8,
    submitted_at: String,
    app_version: String,
    review_engine: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    user_feedback: String,
    review: LiquidDocument,
}

#[derive(Debug)]
struct ReviewFeedbackEvent {
    result: Result<(), String>,
}

#[derive(Debug, Clone, Copy)]
struct VisiblePageRange {
    page_index: usize,
    top_fraction: f32,
    bottom_fraction: f32,
    coverage: f32,
}

#[derive(Debug, Clone, Copy)]
struct OcrProgress {
    started_at: Instant,
    initial_completed: usize,
}

#[derive(Clone)]
struct DocumentTab {
    document: LoadedDocument,
    page_index: usize,
    pending_reading_resume: Option<crate::settings::RecentDocument>,
    pending_resume_fraction: Option<(usize, f32)>,
    pending_resume_review_block: Option<usize>,
    document_epoch: u64,
    view_mode: DocumentViewMode,
    liquid_state: LiquidState,
    liquid_mode2_state: LiquidState,
    liquid_mode2_complete: bool,
    liquid_mode2_preview_spawned: bool,
    liquid_mode2_full_spawned: bool,
    liquid_mode2_allow_full: bool,
    review_pdf_split: bool,
    liquid_mode2_runtime_choice: Lm2RuntimeChoice,
    liquid_notice_dismissed: bool,
    zoom: f32,
    target_zoom: f32,
    fit_width_on_first_draw: bool,
    page_textures: HashMap<usize, PageTexture>,
    thumbnail_textures: HashMap<usize, ThumbnailTexture>,
    texture_access_counter: u64,
    last_zoom_change: Option<Instant>,
    annotations: Vec<EditorAnnotation>,
    annotations_dirty: bool,
    liquid_feedback: Vec<LiquidFeedback>,
    text_selection: Option<TextSelection>,
    liquid_all_selected: bool,
    selection_anchor: Option<(usize, usize)>,
    selection_extend_anchor: Option<(usize, usize)>,
    selection_toolbar_rect: Option<Rect>,
    selected_text_box: Option<usize>,
    editing_text_box: Option<usize>,
    text_box_focus_request: Option<usize>,
    text_box_action_rect: Option<Rect>,
    text_box_drag: Option<TextBoxDrag>,
    selected_comment: Option<usize>,
    editing_comment: Option<usize>,
    comment_focus_request: Option<usize>,
    comment_action_rect: Option<Rect>,
    comment_drag: Option<CommentDrag>,
    active_drag_page: Option<usize>,
    drag_start_pdf: Option<(f32, f32)>,
    drag_preview: Option<PdfRect>,
    active_signature_stroke: Vec<(f32, f32)>,
    pending_select_all_text: bool,
    search_query: String,
    search_hits: Vec<SearchHit>,
    selected_hit: Option<usize>,
    show_search_highlights: bool,
    ocr_states: Vec<OcrPageState>,
    ocr_progress: Option<OcrProgress>,
    chat_state: ChatState,
    scroll_target_page: Option<usize>,
    thumbnail_scroll_target: Option<usize>,
    pending_document_scroll_offset: Option<Vec2>,
    visible_page_ranges: Vec<VisiblePageRange>,
    status: String,
    review_source_geometry: Option<ReviewSourceGeometry>,
}

impl DocumentTab {
    fn title(&self) -> String {
        tab_title(&self.document)
    }
}

impl PdfEditorApp {
    fn app_palette(&self) -> theme::Palette {
        self.appearance_palette
    }

    fn sync_review_appearance(&mut self, ctx: &Context) {
        self.appearance_palette = theme::for_context(ctx);
        if self.liquid_theme_follows_appearance {
            self.liquid_theme = if ctx.theme() == egui::Theme::Dark {
                LiquidTheme::Dark
            } else {
                LiquidTheme::Paper
            };
        }
    }

    pub fn new(
        ctx: &Context,
        startup_paths: Vec<PathBuf>,
        incoming_paths_rx: Receiver<Vec<PathBuf>>,
        #[cfg(target_os = "macos")] macos_open_files: Option<
            crate::macos_open_files::OpenDocumentsRegistration,
        >,
    ) -> Self {
        #[cfg(feature = "devtools")]
        let isolated = cfg!(test) || crate::shutdown_smoke::running();
        #[cfg(not(feature = "devtools"))]
        let isolated = cfg!(test);
        install_eb_garamond(ctx);
        install_paper_theme(ctx);

        let (ocr_tx, ocr_rx) = unbounded();
        let (render_tx, render_rx) = spawn_render_worker(Some(ctx.clone()));
        let (document_links_tx, document_links_rx) = unbounded();
        let (liquid_tx, liquid_rx) = unbounded();
        let (liquid_mode2_tx, liquid_mode2_rx) = unbounded();
        let (review_feedback_tx, review_feedback_rx) = unbounded();
        let chat_ui = ChatUi::new();
        let (update_tx, update_rx) = unbounded();
        let tts_controller = TtsController::new();
        if !isolated && !updater::managed_by_store() {
            updater::spawn_update_check(worker_waking_sender(update_tx.clone(), ctx.clone()));
        }
        let (installed_update, update_error) = if isolated {
            (None, None)
        } else {
            (
                updater::take_installed_update(),
                updater::take_update_error(),
            )
        };
        let update_notice = if let Some(version) = installed_update.as_ref() {
            Some(UpdateNotice::new(
                format!("LawPDF {version} installed successfully"),
                UpdateNoticeKind::Success,
            ))
        } else {
            update_error.as_ref().map(|message| {
                UpdateNotice::new(format!("Update failed: {message}"), UpdateNoticeKind::Error)
            })
        };
        let update_ui = UpdateUi::new(update_tx, update_rx, update_notice);
        let initial_status = if let Some(version) = installed_update {
            format!("LawPDF {version} installed successfully.")
        } else if update_error.is_some() {
            "The last LawPDF update failed.".to_owned()
        } else {
            "Ready".to_owned()
        };
        let settings = if isolated {
            AppSettings::default()
        } else {
            load_settings()
        };
        theme::set_preference(ctx, settings.appearance);
        if settings.reduce_motion {
            ctx.all_styles_mut(|style| style.scroll_animation = egui::style::ScrollAnimation::none());
        }
        let initial_liquid_theme = if ctx.theme() == egui::Theme::Dark {
            LiquidTheme::Dark
        } else {
            LiquidTheme::Paper
        };
        #[cfg(target_os = "macos")]
        let show_default_reader_prompt = !isolated && should_offer_macos_default_reader(&settings);
        let initial_zoom = normalized_pdf_zoom(settings.last_pdf_zoom);
        let settings_ui = SettingsUi::new(&settings);
        let mut app = Self {
            repaint_context: ctx.clone(),
            appearance_palette: theme::for_context(ctx),
            startup_error: None,
            tabs: Vec::new(),
            active_tab: None,
            next_document_epoch: 1,
            document: None,
            page_index: 0,
            document_epoch: 0,
            view_mode: DocumentViewMode::Pdf,
            liquid_state: LiquidState::Idle,
            liquid_mode2_state: LiquidState::Idle,
            liquid_mode2_complete: false,
            liquid_mode2_preview_spawned: false,
            liquid_mode2_full_spawned: false,
            liquid_mode2_allow_full: false,
            review_pdf_split: false,
            liquid_mode2_runtime_choice: Lm2RuntimeChoice::CatBoost,
            liquid_mode2_reveal_at: None,
            review_reveal: None,
            review_reveal_played_epoch: None,
            review_left_at_page: None,
            pdf_page_placements: Vec::new(),
            review_reveal_block: std::cell::Cell::new(None),
            review_reveal_labels: std::cell::RefCell::new(Vec::new()),
            review_paragraph_cache: std::cell::RefCell::new(
                review_paragraph::ParagraphCache::default(),
            ),
            review_layout: None,
            review_margin_rows: None,
            liquid_scroll_instant: false,
            pending_markdown_copy: false,
            pending_markdown_request: None,
            liquid_notice_dismissed: false,
            review_feedback_dialog_open: false,
            review_feedback_sending: false,
            review_feedback_comment: String::new(),
            review_feedback_tx,
            review_feedback_rx,
            liquid_text_scale: 1.0,
            liquid_max_width: REVIEW_DEFAULT_MAX_WIDTH,
            liquid_theme: initial_liquid_theme,
            liquid_theme_follows_appearance: true,
            liquid_tx,
            liquid_rx,
            review_jobs: HashMap::new(),
            liquid_mode2_tx,
            liquid_mode2_rx,
            chat_ui,
            update_ui,
            notices: VecDeque::new(),
            zoom: initial_zoom,
            target_zoom: initial_zoom,
            fit_width_on_first_draw: false,
            document_layout_cache: None,
            thumbnail_layout_cache: None,
            annotation_list_cache: None,
            page_textures: HashMap::new(),
            sbs_mode: None,
            sbs_link: None,
            sbs_pane_states: HashMap::new(),
            sbs_layouts: HashMap::new(),
            sbs_render_errors: HashMap::new(),
            sbs_page_textures: HashMap::new(),
            sbs_pending_page_renders: HashMap::new(),
            thumbnail_textures: HashMap::new(),
            render_tx,
            render_rx,
            deferred_render_events: VecDeque::new(),
            texture_install_frame: None,
            texture_installs_this_frame: 0,
            document_links_tx,
            document_links_rx,
            pending_document_links: HashSet::new(),
            document_navigation_revisions: HashMap::new(),
            pdf_outlines: HashMap::new(),
            failed_pdf_navigation: HashSet::new(),
            jump_histories: HashMap::new(),
            pending_document_enrichments: HashSet::new(),
            incoming_paths_rx,
            #[cfg(target_os = "macos")]
            _macos_open_files: macos_open_files,
            queued_open_paths: VecDeque::new(),
            pending_page_renders: HashMap::new(),
            pending_thumbnail_renders: HashMap::new(),
            pending_native_text: HashSet::new(),
            pending_accessible_text: HashSet::new(),
            pending_text_chars: HashSet::new(),
            text_char_errors: HashSet::new(),
            texture_access_counter: 0,
            last_zoom_change: None,
            annotations: Vec::new(),
            annotations_dirty: false,
            liquid_feedback: Vec::new(),
            liquid_footnote_index: HashMap::new(),
            review_references: review_references::ReferenceIndex::default(),
            pending_reference_note: None,
            footnote_sources_ui: footnote_sources_ui::FootnoteSourcesUi::default(),
            liquid_scroll_to_block: None,
            review_active_heading: None,
            review_heading_screen_rects: Vec::new(),
            liquid_provenance_highlight: Vec::new(),
            pending_source_lines: Vec::new(),
            liquid_show_hidden_furniture: false,
            liquid_hide_footnotes: false,
            tts_controller,
            marker_animations: Vec::new(),
            pending_reading_scroll: None,
            shortcuts_open: false,
            pending_reading_resume: None,
            pending_resume_fraction: None,
            pending_resume_review_block: None,
            resume_notice: None,
            recent_needs_touch: false,
            recent_suppressed_epoch: None,
            session_history_suppressed: false,
            active_tool: Tool::Select,
            #[cfg(target_os = "windows")]
            native_marker_cursor: None,
            sidebar_tab: SidebarTab::Pages,
            selection_state: SelectionState::default(),
            selected_text_box: None,
            editing_text_box: None,
            text_box_focus_request: None,
            text_box_action_rect: None,
            text_box_drag: None,
            selected_comment: None,
            editing_comment: None,
            comment_focus_request: None,
            comment_action_rect: None,
            comment_drag: None,
            active_drag_page: None,
            drag_start_pdf: None,
            drag_preview: None,
            active_signature_stroke: Vec::new(),
            context_menu_pdf: None,
            marker_opacity: 0.45,
            marker_preset_index: 0,
            comment_color_index: 0,
            journal: journal::JournalWriter::default(),
            pending_annotation_saves: HashMap::new(),
            active_annotation_saves: HashMap::new(),
            annotation_save_generation: 0,
            comments_ui: comments_ui::CommentsUi::default(),
            foreign_annotations_ui: foreign_annotations::ForeignAnnotationsUi::default(),
            #[cfg(target_os = "linux")]
            platform_ui: platform_ui::PlatformUi::default(),
            annotation_sessions: HashMap::new(),
            pending_document_opens: HashMap::new(),
            pending_annotation_digest: None,
            annotation_digest_draft: None,
            citation_draft: None,
            opening_preview_target: None,
            opening_preview: None,
            first_page_open_started: None,
            open_into_sbs: None,
            recovery_ui: recovery_ui::RecoveryUi::new(ctx, isolated),
            save_as: None,
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            print_ui: print_ui::PrintUi::default(),
            page_rotation_in_flight: false,
            text_box_text: String::new(),
            signer_name: String::new(),
            search_state: SearchState::default(),
            ocr_states: Vec::new(),
            ocr_progress: None,
            ocr_bilingual: false,
            local_ocr_jobs: HashMap::new(),
            ocr_tx,
            ocr_rx,
            scroll_target_page: Some(0),
            thumbnail_scroll_target: Some(0),
            pending_document_scroll_offset: None,
            document_viewport_state: None,
            visible_page_ranges: Vec::new(),
            settings,
            settings_ui,
            status: initial_status,
            #[cfg(target_os = "macos")]
            show_default_reader_prompt,
            pending_close: None,
            pending_close_others: VecDeque::new(),
            allow_window_close: false,
            review_derived: ReviewDerivedCache::default(),
            review_source_geometry: None,
            settings_save_due: None,
            chrome: ChromeState::default(),
        };

        let startup_paths = app.settings.startup_paths(startup_paths);
        if !startup_paths.is_empty() {
            app.open_paths_in_tabs(startup_paths, ctx, true);
        } else {
            #[cfg(all(target_os = "macos", not(test)))]
            crate::native_process::warm_idle_renderer();
        }

        if !cfg!(test) {
            app.apply_startup_view_mode(ctx);
        }
        if !isolated {
            app.start_storage_maintenance(false, ctx);
            if let Some(error) = app.settings.credential_error.clone() {
                app.push_error_notice(error);
            }
        }

        app
    }

    fn allocate_document_epoch(&mut self) -> u64 {
        let epoch = self.next_document_epoch;
        self.next_document_epoch = self.next_document_epoch.wrapping_add(1).max(1);
        epoch
    }

    fn cached_document_layout(&mut self) -> Option<DocumentLayoutCache> {
        let document = self.document.as_ref()?;
        let cache_is_current = self.document_layout_cache.as_ref().is_some_and(|cache| {
            cache.document_epoch == self.document_epoch
                && cache.zoom.to_bits() == self.zoom.to_bits()
                && cache.pages.len() == document.pages.len()
        });
        if !cache_is_current {
            let mut content_height = 0.0;
            let mut max_page_width: f32 = 0.0;
            let pages = document
                .pages
                .iter()
                .map(|page| {
                    content_height += DOCUMENT_PAGE_GAP;
                    let top = content_height;
                    let display_size = Vec2::new(page.width * self.zoom, page.height * self.zoom);
                    max_page_width = max_page_width.max(display_size.x);
                    content_height += display_size.y;
                    DocumentPageLayout {
                        top,
                        page_width: page.width,
                        page_height: page.height,
                        display_size,
                    }
                })
                .collect::<Vec<_>>();
            self.document_layout_cache = Some(DocumentLayoutCache {
                document_epoch: self.document_epoch,
                zoom: self.zoom,
                pages: pages.into(),
                max_page_width,
                content_height,
            });
        }
        self.document_layout_cache.clone()
    }

    fn active_tab_snapshot(&self, document: LoadedDocument) -> DocumentTab {
        let review_flags = self.review_prepare_flags();
        DocumentTab {
            document,
            page_index: self.page_index,
            pending_reading_resume: self.pending_reading_resume.clone(),
            pending_resume_fraction: self.pending_resume_fraction,
            pending_resume_review_block: self.pending_resume_review_block,
            document_epoch: self.document_epoch,
            view_mode: self.view_mode,
            liquid_state: self.liquid_state.clone(),
            liquid_mode2_state: self.liquid_mode2_state.clone(),
            liquid_mode2_complete: review_flags.complete,
            liquid_mode2_preview_spawned: review_flags.preview_spawned,
            liquid_mode2_full_spawned: review_flags.full_spawned,
            liquid_mode2_allow_full: self.liquid_mode2_allow_full,
            review_pdf_split: review_flags.pdf_split,
            liquid_mode2_runtime_choice: self.liquid_mode2_runtime_choice,
            liquid_notice_dismissed: self.liquid_notice_dismissed,
            zoom: self.zoom,
            target_zoom: self.target_zoom,
            fit_width_on_first_draw: self.fit_width_on_first_draw,
            page_textures: self.page_textures.clone(),
            thumbnail_textures: self.thumbnail_textures.clone(),
            texture_access_counter: self.texture_access_counter,
            last_zoom_change: self.last_zoom_change,
            annotations: self.annotations.clone(),
            annotations_dirty: self.annotations_dirty,
            liquid_feedback: self.liquid_feedback.clone(),
            text_selection: self.selection_state.text,
            liquid_all_selected: self.selection_state.liquid_all,
            selection_anchor: self.selection_state.anchor,
            selection_extend_anchor: self.selection_state.extend_anchor,
            selection_toolbar_rect: self.selection_state.toolbar_rect,
            selected_text_box: self.selected_text_box,
            editing_text_box: self.editing_text_box,
            text_box_focus_request: self.text_box_focus_request,
            text_box_action_rect: self.text_box_action_rect,
            text_box_drag: self.text_box_drag,
            selected_comment: self.selected_comment,
            editing_comment: self.editing_comment,
            comment_focus_request: self.comment_focus_request,
            comment_action_rect: self.comment_action_rect,
            comment_drag: self.comment_drag,
            active_drag_page: self.active_drag_page,
            drag_start_pdf: self.drag_start_pdf,
            drag_preview: self.drag_preview,
            active_signature_stroke: self.active_signature_stroke.clone(),
            pending_select_all_text: self.selection_state.pending_select_all,
            search_query: self.search_state.query.clone(),
            search_hits: self.search_state.hits.clone(),
            selected_hit: self.search_state.selected_hit,
            show_search_highlights: self.search_state.show_highlights,
            ocr_states: self.ocr_states.clone(),
            ocr_progress: self.ocr_progress,
            chat_state: self.chat_ui.state.clone(),
            scroll_target_page: self.scroll_target_page,
            thumbnail_scroll_target: self.thumbnail_scroll_target,
            pending_document_scroll_offset: self.pending_document_scroll_offset,
            visible_page_ranges: self.visible_page_ranges.clone(),
            status: self.status.clone(),
            review_source_geometry: self.review_source_geometry.clone(),
        }
    }

    fn save_active_tab_state(&mut self) {
        let Some(tab_index) = self.active_tab else {
            return;
        };
        let Some(document) = self.document.clone() else {
            return;
        };
        let mut snapshot = self.active_tab_snapshot(document);
        // A background tab can reconstruct other pages on demand. Keeping one
        // page prevents every inactive tab from retaining an entire GPU cache.
        snapshot
            .page_textures
            .retain(|page, _| *page == snapshot.page_index);
        if let Some(tab) = self.tabs.get_mut(tab_index) {
            *tab = snapshot;
        }
    }

    fn apply_tab_state(&mut self, tab: DocumentTab, ctx: &Context) {
        let tab_zoom = normalized_pdf_zoom(tab.zoom);
        let tab_target_zoom = normalized_pdf_zoom(tab.target_zoom);
        self.liquid_provenance_highlight.clear();
        self.pending_source_lines.clear();
        self.document = Some(tab.document);
        self.document_layout_cache = None;
        self.thumbnail_layout_cache = None;
        self.annotation_list_cache = None;
        self.page_index = tab.page_index;
        self.pending_reading_resume = tab.pending_reading_resume;
        self.pending_resume_fraction = tab.pending_resume_fraction;
        self.pending_resume_review_block = tab.pending_resume_review_block;
        self.resume_notice = None;
        self.recent_needs_touch = true;
        if let Some(mode) = &mut self.sbs_mode
            && !mode.contains(tab.document_epoch)
        {
            if self.document_epoch == mode.left_epoch {
                mode.left_epoch = tab.document_epoch;
            } else {
                mode.right_epoch = tab.document_epoch;
            }
        }
        self.document_epoch = tab.document_epoch;
        self.view_mode = tab.view_mode;
        self.liquid_state = tab.liquid_state;
        self.liquid_mode2_state = tab.liquid_mode2_state;
        self.liquid_mode2_complete = tab.liquid_mode2_complete;
        self.liquid_mode2_preview_spawned = tab.liquid_mode2_preview_spawned;
        self.liquid_mode2_full_spawned = tab.liquid_mode2_full_spawned;
        self.liquid_mode2_allow_full = tab.liquid_mode2_allow_full;
        self.review_pdf_split = tab.review_pdf_split;
        self.liquid_mode2_runtime_choice = tab.liquid_mode2_runtime_choice;
        self.liquid_notice_dismissed = tab.liquid_notice_dismissed;
        self.zoom = tab_zoom;
        self.target_zoom = tab_target_zoom;
        self.fit_width_on_first_draw = tab.fit_width_on_first_draw;
        self.remember_pdf_zoom(tab_target_zoom);
        self.page_textures = tab.page_textures;
        self.thumbnail_textures = tab.thumbnail_textures;
        self.pending_page_renders.clear();
        self.pending_thumbnail_renders.clear();
        self.pending_native_text.clear();
        self.pending_text_chars.clear();
        self.texture_access_counter = self.texture_access_counter.max(tab.texture_access_counter);
        self.last_zoom_change = tab.last_zoom_change;
        self.annotations = tab.annotations;
        self.annotations_dirty = tab.annotations_dirty;
        self.liquid_feedback = tab.liquid_feedback;
        self.selection_state.text = tab.text_selection;
        self.selection_state.extend_anchor = tab.selection_extend_anchor;
        self.selection_state.liquid_all = tab.liquid_all_selected;
        self.selection_state.anchor = tab.selection_anchor;
        self.selection_state.toolbar_rect = tab.selection_toolbar_rect;
        self.selected_text_box = tab.selected_text_box;
        self.editing_text_box = tab.editing_text_box;
        self.text_box_focus_request = tab.text_box_focus_request;
        self.text_box_action_rect = tab.text_box_action_rect;
        self.text_box_drag = tab.text_box_drag;
        self.selected_comment = tab.selected_comment;
        self.editing_comment = tab.editing_comment;
        self.comment_focus_request = tab.comment_focus_request;
        self.comment_action_rect = tab.comment_action_rect;
        self.comment_drag = tab.comment_drag;
        self.active_drag_page = tab.active_drag_page;
        self.drag_start_pdf = tab.drag_start_pdf;
        self.drag_preview = tab.drag_preview;
        self.active_signature_stroke = tab.active_signature_stroke;
        self.selection_state.pending_select_all = tab.pending_select_all_text;
        self.selection_state.pending_mark = None;
        self.selection_state.pending_copy = None;
        self.invalidate_search_results();
        self.search_state.query = tab.search_query;
        self.search_state.hits = tab.search_hits;
        self.search_state.selected_hit = tab.selected_hit;
        self.search_state.show_highlights = tab.show_search_highlights;
        self.search_state.pending_annotation = false;
        self.ocr_states = tab.ocr_states;
        self.ocr_progress = tab.ocr_progress;
        self.chat_ui.state = tab.chat_state;
        self.scroll_target_page = tab.scroll_target_page.or(Some(self.page_index));
        self.thumbnail_scroll_target = tab.thumbnail_scroll_target.or(Some(self.page_index));
        self.pending_document_scroll_offset = tab.pending_document_scroll_offset;
        self.document_viewport_state = None;
        self.visible_page_ranges = tab.visible_page_ranges;
        self.status = tab.status;
        self.review_source_geometry = tab.review_source_geometry;
        self.activate_comparison_pane();

        ctx.request_repaint();
    }

    fn switch_to_tab(&mut self, tab_index: usize, ctx: &Context) {
        if tab_index >= self.tabs.len() {
            return;
        }

        let target_epoch = self.tabs[tab_index].document_epoch;
        if let Some(mut mode) = self.sbs_mode
            && !mode.contains(target_epoch)
        {
            if mode.left_epoch == self.document_epoch {
                mode.left_epoch = target_epoch;
            } else {
                mode.right_epoch = target_epoch;
            }
            self.sbs_mode = Some(mode);
            self.seed_sbs_pane_state(target_epoch);
        }
        if self.active_tab == Some(tab_index) {
            return;
        }

        self.pending_reference_note = None;
        self.clear_speech_follow_scroll();

        let pending_for_current = self
            .pending_markdown_request
            .as_ref()
            .is_some_and(|request| self.is_current_document(request.document_epoch, &request.path));
        if pending_for_current {
            self.finish_pending_markdown_fallback(
                "source tab changed while layout analysis was running",
                ctx,
            );
        }
        self.save_active_tab_state();
        let pane_query = (self.sbs_mode.is_some() && self.search_state.open)
            .then(|| self.search_state.query.clone());
        let tab = self.tabs[tab_index].clone();
        self.active_tab = Some(tab_index);
        self.startup_error = None;
        self.apply_tab_state(tab, ctx);
        self.request_document_links();
        if let Some(query) = pane_query {
            self.invalidate_search_results();
            self.search_state.query = query;
            self.search_state.show_highlights = true;
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("lawpdf-find")));
        }
    }

    fn toggle_review_or_pdf_split(&mut self, ctx: &Context) {
        let review_ready = matches!(self.liquid_mode2_state, LiquidState::Ready(_));
        if self.review_pdf_split {
            self.review_pdf_split = false;
            ctx.request_repaint();
            return;
        }
        if self.sbs_mode.is_some() {
            self.exit_sbs_mode(ctx);
            return;
        }
        if self.view_mode == DocumentViewMode::LiquidMode2 || (review_ready && self.tabs.len() < 2)
        {
            let anchor = (self.view_mode == DocumentViewMode::LiquidMode2)
                .then_some(self.search_state.review_anchor)
                .flatten();
            self.set_view_mode(DocumentViewMode::LiquidMode2, ctx);
            self.review_reveal = None;
            self.review_pdf_split = true;
            if let LiquidState::Ready(document) = self.liquid_mode2_state.clone() {
                let block = anchor
                    .or_else(|| review_reveal::first_block_on_page(&document, self.page_index))
                    .unwrap_or(0);
                self.liquid_scroll_to_block = Some(block);
                self.liquid_scroll_instant = true;
                self.show_review_source(&document, block);
            }
            ctx.request_repaint();
            return;
        }
        self.toggle_sbs_mode(ctx);
    }

    fn toggle_sbs_mode(&mut self, ctx: &Context) {
        if self.sbs_mode.is_some() {
            self.exit_sbs_mode(ctx);
            return;
        }

        if self.tabs.len() < 2 {
            let Some(path) = FileDialog::new()
                .set_title("Choose a PDF for the second pane")
                .add_filter("PDF", &["pdf"])
                .pick_file()
            else {
                return;
            };
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            if self.tab_index_for_path(&path).is_some() {
                self.push_info_notice("Choose a different PDF for the second pane.");
            } else if self.request_document_open(path.clone(), ctx, false) {
                self.open_into_sbs = Some((self.document_epoch, path));
            }
            return;
        }

        let active_epoch = self.document_epoch;
        let Some(peer_epoch) = sbs_peer_epoch(&self.tabs, active_epoch) else {
            self.status = "SbS mode needs two different PDFs.".to_owned();
            return;
        };
        self.begin_comparison(active_epoch, peer_epoch, ctx);
    }

    fn begin_comparison(&mut self, active_epoch: u64, peer_epoch: u64, ctx: &Context) {
        self.save_active_tab_state();
        self.sbs_mode = Some(SbsModeState {
            left_epoch: active_epoch,
            right_epoch: peer_epoch,
        });
        self.seed_sbs_pane_state(active_epoch);
        self.seed_sbs_pane_state(peer_epoch);
        self.set_view_mode(DocumentViewMode::Pdf, ctx);
        self.activate_comparison_pane();
        self.status = "Click either PDF to use Find, page and zoom controls there.".to_owned();
        ctx.request_repaint();
    }

    fn exit_sbs_mode(&mut self, ctx: &Context) {
        self.forget_comparison();
        self.scroll_target_page = Some(self.page_index);
        self.pending_document_scroll_offset = None;
        self.document_viewport_state = None;
        self.status = "Returned to single-PDF view.".to_owned();
        ctx.request_repaint();
    }

    fn seed_sbs_pane_state(&mut self, document_epoch: u64) {
        if self.sbs_pane_states.contains_key(&document_epoch) {
            return;
        }
        let Some(tab) = self
            .tabs
            .iter()
            .find(|tab| tab.document_epoch == document_epoch)
        else {
            return;
        };
        self.sbs_pane_states.insert(
            document_epoch,
            SbsPaneState {
                page_index: tab.page_index,
                zoom: 1.,
                solo_zoom: normalized_pdf_zoom(tab.target_zoom),
                viewport: None,
                settle_at: 0.,
                linked_position: None,
                scroll_target_page: Some(tab.page_index),
                destination_fraction: tab.pending_resume_fraction.or_else(|| {
                    tab.visible_page_ranges
                        .iter()
                        .find(|v| v.page_index == tab.page_index)
                        .map(|v| (tab.page_index, v.top_fraction))
                }),
            },
        );
    }

    fn focus_sbs_document(&mut self, document_epoch: u64, ctx: &Context) {
        let Some(tab_index) = self
            .tabs
            .iter()
            .position(|tab| tab.document_epoch == document_epoch)
        else {
            return;
        };
        self.switch_to_tab(tab_index, ctx);
        self.status = format!("Reading {}.", self.tabs[tab_index].title());
    }

    fn repair_sbs_mode_after_tab_change(&mut self) {
        let Some(mode) = self.sbs_mode else {
            return;
        };
        if mode.left_epoch != mode.right_epoch
            && self
                .tabs
                .iter()
                .any(|t| t.document_epoch == mode.left_epoch)
            && self
                .tabs
                .iter()
                .any(|t| t.document_epoch == mode.right_epoch)
        {
            return;
        }
        let epochs = self
            .tabs
            .iter()
            .map(|tab| tab.document_epoch)
            .collect::<Vec<_>>();
        let Some(repaired) = repaired_sbs_mode(mode, &epochs) else {
            self.forget_comparison();
            self.scroll_target_page = Some(self.page_index);
            return;
        };
        self.sbs_mode = Some(repaired);
        self.seed_sbs_pane_state(repaired.left_epoch);
        self.seed_sbs_pane_state(repaired.right_epoch);
    }

    fn close_tab(&mut self, tab_index: usize, ctx: &Context) {
        if self.pending_close.is_some() {
            return;
        }
        self.save_active_tab_state();
        let Some(tab) = self.tabs.get(tab_index) else {
            return;
        };
        if tab.annotations_dirty
            || self.close_target_is_saving(CloseTarget::Tab(tab.document_epoch))
        {
            self.pending_close = Some(CloseTarget::Tab(tab.document_epoch));
            ctx.request_repaint();
            return;
        }
        self.close_tab_without_saving(tab_index, ctx);
    }

    fn close_tab_without_saving(&mut self, tab_index: usize, ctx: &Context) {
        if tab_index >= self.tabs.len() {
            return;
        }

        let closing_epoch = self.tabs[tab_index].document_epoch;
        self.document_navigation_revisions.remove(&closing_epoch);
        self.pdf_outlines.remove(&closing_epoch);
        self.failed_pdf_navigation.remove(&closing_epoch);
        self.jump_histories.remove(&closing_epoch);
        self.pending_document_links
            .retain(|(epoch, _, _)| *epoch != closing_epoch);
        self.annotation_sessions.remove(&closing_epoch);
        self.review_jobs.remove(&closing_epoch);
        self.local_ocr_jobs.remove(&closing_epoch);
        let closing_pending_markdown = self
            .pending_markdown_request
            .as_ref()
            .is_some_and(|request| request.document_epoch == closing_epoch);
        if closing_pending_markdown {
            self.finish_pending_markdown_fallback("source tab was closed", ctx);
        }
        let closing_active = self.active_tab == Some(tab_index);
        if !closing_active {
            self.save_active_tab_state();
        }

        self.tabs.remove(tab_index);
        self.render_tx
            .set_live_documents(self.tabs.iter().map(|tab| tab.document_epoch));
        self.sbs_pane_states.remove(&closing_epoch);
        self.sbs_layouts.remove(&closing_epoch);
        self.sbs_render_errors
            .retain(|(epoch, _), _| *epoch != closing_epoch);
        if self
            .open_into_sbs
            .as_ref()
            .is_some_and(|(epoch, _)| *epoch == closing_epoch)
        {
            self.open_into_sbs = None;
        }
        self.pending_accessible_text
            .retain(|(epoch, _)| *epoch != closing_epoch);
        self.text_char_errors
            .retain(|(epoch, _)| *epoch != closing_epoch);
        self.foreign_annotations_ui.forget(closing_epoch);
        self.sbs_page_textures
            .retain(|(document_epoch, _), _| *document_epoch != closing_epoch);
        self.sbs_pending_page_renders
            .retain(|(document_epoch, _), _| *document_epoch != closing_epoch);
        if self.tabs.is_empty() {
            self.sbs_mode = None;
            self.active_tab = None;
            self.clear_document_state();
            ctx.request_repaint();
            return;
        }

        if closing_active {
            let next_index = tab_index.min(self.tabs.len() - 1);
            let tab = self.tabs[next_index].clone();
            self.active_tab = Some(next_index);
            self.apply_tab_state(tab, ctx);
        } else if let Some(active_tab) = self.active_tab {
            self.active_tab = Some(if active_tab > tab_index {
                active_tab - 1
            } else {
                active_tab
            });
        }
        self.repair_sbs_mode_after_tab_change();
    }

    fn clear_document_state(&mut self) {
        let zoom = self.default_zoom_for_new_document();
        self.document = None;
        self.pending_reading_resume = None;
        self.pending_resume_fraction = None;
        self.pending_resume_review_block = None;
        self.resume_notice = None;
        self.recent_needs_touch = false;
        self.document_layout_cache = None;
        self.thumbnail_layout_cache = None;
        self.annotation_list_cache = None;
        self.page_index = 0;
        self.document_epoch = 0;
        self.view_mode = DocumentViewMode::Pdf;
        self.stop_liquid_tts();
        self.liquid_state = LiquidState::Idle;
        self.liquid_mode2_state = LiquidState::Idle;
        self.liquid_mode2_complete = false;
        self.liquid_mode2_preview_spawned = false;
        self.liquid_mode2_full_spawned = false;
        self.liquid_mode2_allow_full = false;
        self.review_pdf_split = false;
        self.liquid_mode2_runtime_choice = Lm2RuntimeChoice::CatBoost;
        self.liquid_mode2_reveal_at = None;
        self.review_reveal = None;
        self.review_left_at_page = None;
        self.pending_markdown_copy = false;
        self.pending_markdown_request = None;
        self.liquid_notice_dismissed = false;
        self.zoom = zoom;
        self.target_zoom = zoom;
        self.page_textures.clear();
        self.sbs_mode = None;
        self.sbs_link = None;
        self.sbs_pane_states.clear();
        self.sbs_layouts.clear();
        self.sbs_render_errors.clear();
        self.sbs_page_textures.clear();
        self.sbs_pending_page_renders.clear();
        self.thumbnail_textures.clear();
        self.pending_page_renders.clear();
        self.pending_thumbnail_renders.clear();
        self.pending_native_text.clear();
        self.pending_text_chars.clear();
        self.texture_access_counter = 0;
        self.last_zoom_change = None;
        self.annotations.clear();
        self.annotations_dirty = false;
        self.liquid_feedback.clear();
        self.selection_state.text = None;
        self.selection_state.liquid_all = false;
        self.selection_state.anchor = None;
        self.selection_state.extend_anchor = None;
        self.selection_state.toolbar_rect = None;
        self.clear_text_box_selection();
        self.text_box_drag = None;
        self.clear_comment_selection();
        self.comment_drag = None;
        self.active_drag_page = None;
        self.drag_start_pdf = None;
        self.drag_preview = None;
        self.active_signature_stroke.clear();
        self.selection_state.pending_select_all = false;
        self.search_state = SearchState::default();
        self.ocr_states.clear();
        self.ocr_progress = None;
        self.chat_ui.state = ChatState::default();
        self.scroll_target_page = Some(0);
        self.thumbnail_scroll_target = Some(0);
        self.pending_document_scroll_offset = None;
        self.document_viewport_state = None;
        self.visible_page_ranges.clear();
        self.status = "Ready".to_owned();
    }

    fn tab_index_for_path(&self, path: &Path) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.document.path == path)
    }

    fn pick_save_path(
        &self,
        title: &str,
        file_name: &str,
        filter_name: &str,
        extensions: &[&str],
    ) -> Option<PathBuf> {
        FileDialog::new()
            .set_title(title)
            .add_filter(filter_name, extensions)
            .set_file_name(file_name)
            .save_file()
    }

    fn open_dialog(&mut self, ctx: &Context) {
        if let Some(paths) = FileDialog::new()
            .add_filter(
                "Documents",
                &[
                    "pdf", "docx", "md", "markdown", "txt", "text", "log", "csv", "json",
                ],
            )
            .add_filter("PDF", &["pdf"])
            .add_filter(
                "Convertible text",
                &[
                    "docx", "md", "markdown", "txt", "text", "log", "csv", "json",
                ],
            )
            .pick_files()
        {
            self.open_paths_in_tabs(paths, ctx, true);
        }
    }

    fn open_paths_in_tabs(&mut self, paths: Vec<PathBuf>, ctx: &Context, defer_background: bool) {
        if paths.is_empty() {
            return;
        }
        if paths.len() > 256 {
            self.push_error_notice("Open at most 256 documents at a time.");
            return;
        }
        match self.render_tx.send(RenderRequest::PrepareSources { paths, defer_background }) {
            Ok(()) => { self.status = "Preparing documents…".to_owned(); ctx.request_repaint_after(RENDER_POLL_INTERVAL); }
            Err(_) => self.push_error_notice("The document queue is full. Let the current work finish, then open these files again."),
        }
    }

    fn open_prepared_paths_in_tabs(
        &mut self,
        mut paths: Vec<PathBuf>,
        converted: usize,
        conversion_errors: Vec<String>,
        ctx: &Context,
        defer_background: bool,
    ) {
        if !conversion_errors.is_empty() {
            self.status = conversion_errors.join("; ");
        } else if converted > 0 {
            self.status = format!("Converted {converted} document(s) to PDF.");
        }
        if paths.is_empty() {
            return;
        }

        let total = paths.len();
        let first = paths.remove(0);
        self.request_document_open(first, ctx, true);

        if defer_background {
            self.queued_open_paths.extend(paths);
            if total > 1 {
                self.status = format!("Opening {total} PDFs in tabs...");
                ctx.request_repaint_after(RENDER_POLL_INTERVAL);
            }
            return;
        }

        let mut opened = 1;
        for path in paths {
            if self.request_document_open(path, ctx, false) {
                opened += 1;
            }
        }
        if opened > 1 {
            self.status = format!("Opening {opened} PDFs in tabs…");
        }
    }

    fn poll_queued_open_paths(&mut self, ctx: &Context) {
        let Some(path) = self.queued_open_paths.pop_front() else {
            return;
        };

        self.request_document_open(path, ctx, false);
        let remaining = self.queued_open_paths.len();
        if remaining > 0 || !self.pending_document_opens.is_empty() {
            self.status = format!("Opening PDFs in tabs... {remaining} remaining");
            ctx.request_repaint_after(RENDER_POLL_INTERVAL);
        }
    }

    fn poll_incoming_paths(&mut self, ctx: &Context) {
        let mut saw_message = false;
        let mut paths = Vec::new();
        while let Ok(mut batch) = self.incoming_paths_rx.try_recv() {
            saw_message = true;
            paths.append(&mut batch);
        }

        if !saw_message {
            return;
        }

        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Informational,
        ));

        if paths.is_empty() {
            self.status = "LawPDF is already open.".to_owned();
            ctx.request_repaint();
        } else {
            self.open_paths_in_tabs(paths, ctx, true);
        }
    }

    fn poll_update_events(&mut self, ctx: &Context) {
        if updater::managed_by_store() {
            return;
        }
        while let Ok(event) = self.update_ui.rx.try_recv() {
            match event {
                UpdateEvent::Checking => {
                    self.update_ui.check_in_flight = true;
                    if !self.update_ui.state.has_ready_update() {
                        self.update_ui.state = UpdateUiState::Checking;
                    }
                }
                UpdateEvent::Detected { version } => {
                    self.update_ui.manual_download_version = None;
                    self.update_ui.manual_check = false;
                    self.update_ui.last_check_error = None;
                    self.update_ui.check_in_flight = true;
                    self.update_ui.state = UpdateUiState::Downloading;
                    self.update_ui.download_version = Some(version.clone());
                    self.update_ui.download_progress = Some((0, None));
                    self.update_ui.notice = Some(UpdateNotice::persistent(
                        format!("LawPDF {version} is available. Downloading…"),
                        UpdateNoticeKind::Working,
                    ));
                    self.status = format!("LawPDF {version} is available. Downloading…");
                    ctx.request_repaint();
                }
                UpdateEvent::CheckDeferred(message) => {
                    self.update_ui.check_in_flight = false;
                    self.update_ui.next_check = Some(Instant::now() + UPDATE_RETRY_INTERVAL);
                    self.update_ui.last_check_error = Some(message);
                    if self.update_ui.manual_check {
                        self.update_ui.manual_check = false;
                        self.update_ui.notice = Some(UpdateNotice::new(
                            "Could not reach the update service. You can keep reading; LawPDF will retry later.",
                            UpdateNoticeKind::Error,
                        ));
                    }
                    if matches!(self.update_ui.state, UpdateUiState::Checking) {
                        self.update_ui.state = UpdateUiState::Idle;
                    }
                }
                UpdateEvent::NotAvailable => {
                    self.update_ui.manual_download_version = None;
                    self.update_ui.last_check_error = None;
                    if self.update_ui.manual_check {
                        self.update_ui.manual_check = false;
                        self.update_ui.notice = Some(UpdateNotice::new(
                            "LawPDF is up to date.",
                            UpdateNoticeKind::Success,
                        ));
                    }
                    self.update_ui.check_in_flight = false;
                    self.update_ui.next_check = Some(Instant::now() + UPDATE_CHECK_INTERVAL);
                    if matches!(self.update_ui.state, UpdateUiState::Checking) {
                        self.update_ui.state = UpdateUiState::Idle;
                    }
                }
                UpdateEvent::ManualDownload { version } => {
                    self.update_ui.manual_check = false;
                    self.update_ui.check_in_flight = false;
                    self.update_ui.last_check_error = None;
                    self.update_ui.state = UpdateUiState::Idle;
                    self.update_ui.next_check = Some(Instant::now() + UPDATE_CHECK_INTERVAL);
                    self.update_ui.manual_download_version = Some(version.clone());
                    self.update_ui.notice = Some(UpdateNotice::persistent(
                        format!(
                            "LawPDF {version} is available on GitHub. This release requires a manual download."
                        ),
                        UpdateNoticeKind::Success,
                    ));
                }
                UpdateEvent::Downloading {
                    downloaded_bytes,
                    total_bytes,
                } => {
                    self.update_ui.check_in_flight = true;
                    self.update_ui.state = UpdateUiState::Downloading;
                    self.update_ui.download_progress = Some((downloaded_bytes, total_bytes));
                    let version = self
                        .update_ui
                        .download_version
                        .as_deref()
                        .unwrap_or("update");
                    self.update_ui.notice = Some(UpdateNotice::new(
                        format_download_progress(version, downloaded_bytes, total_bytes),
                        UpdateNoticeKind::Working,
                    ));
                }
                UpdateEvent::Ready(pending) => {
                    self.update_ui.check_in_flight = false;
                    self.update_ui.next_check = None;
                    self.update_ui.download_progress = None;
                    self.update_ui.pending = Some(pending.clone());
                    self.update_ui.state = UpdateUiState::Ready;
                    self.update_ui.notice = Some(UpdateNotice::persistent(
                        format!(
                            "LawPDF {} is ready. Restart to install it.",
                            pending.version
                        ),
                        UpdateNoticeKind::Success,
                    ));
                    self.status = format!(
                        "LawPDF {} is ready. Restart this window to install it.",
                        pending.version
                    );
                    ctx.request_repaint();
                }
                UpdateEvent::Failed(message) => {
                    self.update_ui.check_in_flight = false;
                    self.update_ui.next_check = Some(Instant::now() + UPDATE_RETRY_INTERVAL);
                    self.update_ui.download_progress = None;
                    self.update_ui.pending = None;
                    self.update_ui.notice = Some(UpdateNotice::new(
                        format!("Update failed: {message}"),
                        UpdateNoticeKind::Error,
                    ));
                    self.push_error_notice(message.clone());
                    if matches!(
                        self.update_ui.state,
                        UpdateUiState::Checking | UpdateUiState::Downloading
                    ) {
                        self.update_ui.state = UpdateUiState::Failed {
                            shown_at: Instant::now(),
                        };
                    }
                }
            }
        }

        if let UpdateUiState::Failed { shown_at, .. } = &self.update_ui.state {
            if shown_at.elapsed() < Duration::from_secs(12) {
                ctx.request_repaint_after(Duration::from_secs(1));
            } else {
                self.update_ui.state = UpdateUiState::Idle;
            }
        }

        if self
            .update_ui
            .notice
            .as_ref()
            .is_some_and(UpdateNotice::is_expired)
        {
            self.update_ui.notice = None;
            ctx.request_repaint();
        } else if let Some(notice) = &self.update_ui.notice
            && let Some(duration) = notice.duration
        {
            ctx.request_repaint_after(duration.saturating_sub(notice.shown_at.elapsed()));
        }

        if !self.update_ui.check_in_flight
            && !self.update_ui.state.is_busy()
            && !self.update_ui.state.has_ready_update()
            && self
                .update_ui
                .next_check
                .is_some_and(|next_check| Instant::now() >= next_check)
        {
            self.update_ui.check_in_flight = true;
            self.update_ui.next_check = None;
            updater::spawn_update_check(worker_waking_sender(
                self.update_ui.tx.clone(),
                ctx.clone(),
            ));
        }
        if let Some(next_check) = self.update_ui.next_check {
            ctx.request_repaint_after(next_check.saturating_duration_since(Instant::now()));
        }
    }

    fn install_ready_update(&mut self, pending: updater::PendingUpdate, ctx: &Context) {
        let save_in_flight = self.close_target_is_saving(CloseTarget::Window);
        if self.has_unsaved_annotations() || save_in_flight {
            self.status = format!(
                "LawPDF {} is ready and will install on next launch.",
                pending.version
            );
            self.update_ui.state = UpdateUiState::Ready;
            self.update_ui.notice = Some(UpdateNotice::persistent(
                format!(
                    "LawPDF {} downloaded. Save your work and restart to install it.",
                    pending.version
                ),
                UpdateNoticeKind::Success,
            ));
            ctx.request_repaint();
            return;
        }

        let relaunch_args = std::env::args_os().skip(1).collect::<Vec<_>>();
        match updater::start_update_helper(&pending, &relaunch_args) {
            Ok(()) => {
                self.status = format!("Restarting to install LawPDF {}.", pending.version);
                self.update_ui.notice = Some(UpdateNotice::new(
                    "Update downloaded; restarting to install",
                    UpdateNoticeKind::Working,
                ));
                self.update_ui.state = UpdateUiState::Restarting;
                self.allow_window_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(message) => {
                self.push_error_notice(message.clone());
                self.update_ui.notice = Some(UpdateNotice::new(
                    format!("Update failed: {message}"),
                    UpdateNoticeKind::Error,
                ));
                self.update_ui.next_check = Some(Instant::now() + UPDATE_RETRY_INTERVAL);
                self.update_ui.state = UpdateUiState::Failed {
                    shown_at: Instant::now(),
                };
                ctx.request_repaint();
            }
        }
    }

    fn tab_for_new_document(
        &mut self,
        opened: crate::render_worker::OpenedDocument,
    ) -> Result<DocumentTab, String> {
        let crate::render_worker::OpenedDocument {
            document,
            ocr_states,
            revision,
            annotations,
            recovery_pending,
            ..
        } = opened;
        let page_count = document.page_count;
        let pending_reading_resume = self
            .settings
            .recent_document_for_opened_path(&document.path)
            .cloned();
        let initial_page = pending_reading_resume
            .as_ref()
            .map_or(0, |saved| saved.page.min(page_count.saturating_sub(1)));
        let title = document.title.clone();
        let optimized = document.optimized;
        let fit_width_on_first_draw = self.settings.zoom_for_document(&document.path).is_none();
        let zoom = self.zoom_for_document(&document.path);
        let liquid_feedback = load_liquid_feedback(&document.path).unwrap_or_default();
        let comment_count = annotations
            .iter()
            .filter(|annotation| matches!(annotation.kind, AnnotationKind::Comment { .. }))
            .count();
        let feedback_count = liquid_feedback
            .iter()
            .filter(|entry| entry.submitted_at.is_none())
            .count();
        let cached_ocr_pages = ocr_states
            .iter()
            .filter(|state| matches!(state, OcrPageState::Done(_)))
            .count();
        let epoch = self.allocate_document_epoch();
        let mut session = annotation_session::AnnotationSession::new(revision, annotations.clone());
        session.recovery_pending = recovery_pending;
        self.annotation_sessions.insert(epoch, session);
        Ok(DocumentTab {
            document,
            page_index: initial_page,
            pending_reading_resume,
            pending_resume_fraction: None,
            pending_resume_review_block: None,
            document_epoch: epoch,
            view_mode: DocumentViewMode::Pdf,
            liquid_state: LiquidState::Idle,
            liquid_mode2_state: LiquidState::Idle,
            liquid_mode2_complete: false,
            liquid_mode2_preview_spawned: false,
            liquid_mode2_full_spawned: false,
            liquid_mode2_allow_full: false,
            review_pdf_split: false,
            liquid_mode2_runtime_choice: Lm2RuntimeChoice::CatBoost,
            liquid_notice_dismissed: false,
            zoom,
            target_zoom: zoom,
            fit_width_on_first_draw,
            page_textures: HashMap::new(),
            thumbnail_textures: HashMap::new(),
            texture_access_counter: 0,
            last_zoom_change: None,
            annotations,
            annotations_dirty: false,
            liquid_feedback,
            text_selection: None,
            liquid_all_selected: false,
            selection_anchor: None,
            selection_extend_anchor: None,
            selection_toolbar_rect: None,
            selected_text_box: None,
            editing_text_box: None,
            text_box_focus_request: None,
            text_box_action_rect: None,
            text_box_drag: None,
            selected_comment: None,
            editing_comment: None,
            comment_focus_request: None,
            comment_action_rect: None,
            comment_drag: None,
            active_drag_page: None,
            drag_start_pdf: None,
            drag_preview: None,
            active_signature_stroke: Vec::new(),
            pending_select_all_text: false,
            search_query: String::new(),
            search_hits: Vec::new(),
            selected_hit: None,
            show_search_highlights: true,
            ocr_states,
            ocr_progress: None,
            chat_state: ChatState::default(),
            scroll_target_page: Some(initial_page),
            thumbnail_scroll_target: Some(initial_page),
            pending_document_scroll_offset: None,
            visible_page_ranges: Vec::new(),
            status: document_opened_status(
                &title,
                cached_ocr_pages,
                comment_count,
                feedback_count,
                optimized,
            ),
            review_source_geometry: None,
        })
    }

    fn save_current_annotations(&mut self) -> Result<(), String> {
        self.normalize_document_comment_authors(self.document_epoch);
        let Some(document) = &self.document else {
            return Ok(());
        };
        if !self.annotations_dirty {
            return Ok(());
        }
        self.queue_annotation_save(
            self.document_epoch,
            document.path.clone(),
            self.annotations.clone(),
        )
    }

    fn rotate_current_page(&mut self, clockwise: bool) {
        if self.page_rotation_in_flight {
            return;
        }
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let path = document.path.clone();
        let page_index = self.page_index;
        if self.annotations_dirty
            || self.close_target_is_saving(CloseTarget::Tab(self.document_epoch))
        {
            if let Err(error) = self.save_current_annotations() {
                self.push_error_notice(error);
            } else {
                self.status =
                    "Saving annotations. Rotate the page after saving finishes.".to_owned();
            }
            return;
        }
        let Some(session) = self.annotation_sessions.get(&self.document_epoch) else {
            return;
        };
        if session.recovery_pending {
            self.push_error_notice("Resolve the recovered edits before rotating this PDF.");
            return;
        }
        match self.render_tx.send(RenderRequest::RotatePage {
            document_epoch: self.document_epoch,
            path,
            page_index,
            clockwise,
            expected_revision: session.revision.clone(),
        }) {
            Ok(()) => {
                self.page_rotation_in_flight = true;
                let direction = if clockwise { "right" } else { "left" };
                self.status = format!("Rotating page {} {direction}...", page_index + 1);
            }
            Err(error) => {
                self.push_error_notice(format!("Could not rotate page: {error}"));
            }
        }
    }

    fn save_all_dirty_annotations(&mut self) -> Result<(), String> {
        self.save_active_tab_state();
        let saves = self
            .tabs
            .iter()
            .filter(|tab| tab.annotations_dirty)
            .map(|tab| {
                (
                    tab.document_epoch,
                    tab.document.path.clone(),
                    tab.annotations.clone(),
                )
            })
            .collect::<Vec<_>>();
        for (epoch, path, annotations) in saves {
            self.queue_annotation_save(epoch, path, annotations)?;
        }
        Ok(())
    }

    fn has_unsaved_annotations(&self) -> bool {
        self.annotations_dirty || self.tabs.iter().any(|tab| tab.annotations_dirty)
    }

    fn export_text_dialog(&mut self, ctx: &Context) {
        if self.document.is_none() {
            return;
        }

        if !self.ensure_native_text_loaded_for_all(ctx, "Preparing PDF text for export") {
            self.status = "Preparing PDF text for export; export again when ready.".to_owned();
            return;
        }

        let Some(document) = self.document.as_ref() else {
            return;
        };

        let default = sidecar_path_for_export(&document.path, "text", "txt");
        let file_name = default
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("document-text.txt");

        if let Some(destination) =
            self.pick_save_path("Export document text", file_name, "Text", &["txt"])
        {
            let ocr_text = self.collect_ocr_text();
            match export_text(&destination, document, &ocr_text) {
                Ok(()) => self.status = format!("Exported {}", destination.display()),
                Err(error) => self.push_error_notice(error.to_string()),
            }
        }
    }

    fn export_review_text_dialog(&mut self, document: &LiquidDocument) {
        let Some(text) = liquid_document_copy_text(document) else {
            self.status = "Review Mode has no readable text to export.".to_owned();
            return;
        };
        let file_name = self
            .document
            .as_ref()
            .map(|source| default_output_name(&source.path, "review-mode", "txt"))
            .unwrap_or_else(|| "review-mode.txt".to_owned());
        if let Some(destination) =
            self.pick_save_path("Download Review Mode text", &file_name, "Text", &["txt"])
        {
            let contents = format!("{}\n", text.trim_end());
            match std::fs::write(&destination, contents) {
                Ok(()) => self.status = format!("Downloaded {}", destination.display()),
                Err(error) => {
                    self.push_error_notice(format!("Could not save Review Mode text: {error}"))
                }
            }
        }
    }

    fn markdown_options(&self) -> MarkdownOptions {
        MarkdownOptions {
            footnotes: self.settings.markdown_copy_footnotes,
            include_tables: self.settings.markdown_copy_include_tables,
            include_metadata: self.settings.markdown_copy_include_metadata,
        }
    }

    fn request_markdown_copy(&mut self, ctx: &Context) {
        self.request_markdown(MarkdownDestination::Clipboard, ctx);
    }

    fn export_markdown_dialog(&mut self, ctx: &Context) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let file_name = default_output_name(&document.path, "review-mode", "md");
        let Some(destination) =
            self.pick_save_path("Export Markdown", &file_name, "Markdown", &["md"])
        else {
            return;
        };
        self.request_markdown(MarkdownDestination::File(destination), ctx);
    }

    fn request_markdown(&mut self, destination: MarkdownDestination, ctx: &Context) {
        if self.pending_markdown_request.is_some() {
            self.status = "Markdown preparation is already in progress.".to_owned();
            return;
        }
        let Some(document) = self.document.as_ref() else {
            return;
        };
        self.pending_markdown_copy = matches!(destination, MarkdownDestination::Clipboard);
        self.pending_markdown_request = Some(PendingMarkdownRequest {
            document_epoch: self.document_epoch,
            path: document.path.clone(),
            options: self.markdown_options(),
            destination,
            ocr_attempted: false,
        });
        self.status = "Preparing document structure for Markdown...".to_owned();
        self.finish_pending_markdown_from_current_state(ctx);
        if self.pending_markdown_request.is_some() {
            self.request_full_review_prepare(ctx);
            self.finish_pending_markdown_from_current_state(ctx);
        }
        ctx.request_repaint_after(RENDER_POLL_INTERVAL);
    }

    fn finish_pending_markdown_from_current_state(&mut self, ctx: &Context) {
        let matches_current = self
            .pending_markdown_request
            .as_ref()
            .is_some_and(|request| self.is_current_document(request.document_epoch, &request.path));
        if !matches_current {
            return;
        }
        match markdown_preparation_outcome(&self.liquid_mode2_state, self.liquid_mode2_complete) {
            MarkdownPreparationOutcome::Ready => {
                if let LiquidState::Ready(document) = self.liquid_mode2_state.clone() {
                    self.handle_completed_markdown_document(&document, ctx);
                }
            }
            MarkdownPreparationOutcome::Failed => {
                if let LiquidState::Failed(error) = self.liquid_mode2_state.clone() {
                    self.finish_pending_markdown_fallback(&error, ctx);
                }
            }
            MarkdownPreparationOutcome::Wait => {}
        }
    }

    fn handle_completed_markdown_document(&mut self, document: &LiquidDocument, ctx: &Context) {
        if liquid_document_needs_ocr(document) {
            let Some((document_epoch, path, ocr_attempted)) =
                self.pending_markdown_request.as_ref().map(|request| {
                    (
                        request.document_epoch,
                        request.path.clone(),
                        request.ocr_attempted,
                    )
                })
            else {
                return;
            };
            if ocr_attempted {
                self.finish_pending_markdown_fallback(
                    "OCR did not produce readable document structure",
                    ctx,
                );
                return;
            }
            if let Some(request) = self.pending_markdown_request.as_mut() {
                request.ocr_attempted = true;
            }
            if !self.is_current_document(document_epoch, &path) {
                self.finish_pending_markdown_fallback(
                    "OCR preparation requires the source tab to remain open",
                    ctx,
                );
                return;
            }
            if has_usable_ocr_text(&self.ocr_states) {
                self.liquid_mode2_state = LiquidState::Idle;
                self.reset_liquid_mode2_jobs();
                self.status = "Rebuilding document structure from OCR text...".to_owned();
                self.ensure_liquid_mode2_started(ctx);
            } else if !self.ocr_is_active() {
                self.start_ocr();
                self.status = "No selectable text found; running OCR for Markdown...".to_owned();
            }
            return;
        }
        self.finish_pending_markdown_success(document, ctx);
    }

    fn finish_pending_markdown_success(&mut self, document: &LiquidDocument, ctx: &Context) {
        let Some(request) = self.pending_markdown_request.take() else {
            return;
        };
        self.pending_markdown_copy = false;
        let export = liquid_document_markdown(document, &request.options);
        let ocr_pages = self.markdown_ocr_page_count(request.document_epoch, &request.path);
        let summary = markdown_export_summary(
            export.word_count,
            estimate_tokens(&export.text),
            export.footnote_count,
            &export.warnings,
            ocr_pages,
        );
        match request.destination {
            MarkdownDestination::Clipboard => {
                self.copy_text_to_clipboard(ctx, export.text);
                let message = format!("Copied as Markdown — {summary}");
                self.status = message.clone();
                self.push_info_notice(message);
            }
            MarkdownDestination::File(destination) => {
                let contents = format!("{}\n", export.text.trim_end());
                match std::fs::write(&destination, contents) {
                    Ok(()) => {
                        let message =
                            format!("Exported Markdown — {summary} — {}", destination.display());
                        self.status = message.clone();
                        self.push_info_notice(message);
                    }
                    Err(error) => {
                        self.push_error_notice(format!("Could not save Markdown: {error}"));
                    }
                }
            }
        }
    }

    fn finish_pending_markdown_fallback(&mut self, reason: &str, ctx: &Context) {
        let Some(request) = self.pending_markdown_request.take() else {
            return;
        };
        self.pending_markdown_copy = false;
        let text = self
            .markdown_source_for(request.document_epoch, &request.path)
            .map(|(document, states)| {
                join_plain_text_pages(&collect_liquid_source_pages_for(&document, &states))
            })
            .unwrap_or_default();
        let warning = format!(
            "Copied as plain text — layout analysis unavailable ({})",
            compact_reason(reason)
        );
        match request.destination {
            MarkdownDestination::Clipboard => {
                self.copy_text_to_clipboard(ctx, text);
                self.status = warning.clone();
                self.push_warning_notice(warning);
            }
            MarkdownDestination::File(destination) => {
                let contents = format!("{}\n", text.trim_end());
                match std::fs::write(&destination, contents) {
                    Ok(()) => {
                        let message = format!(
                            "Exported plain text to {} — layout analysis unavailable ({})",
                            destination.display(),
                            compact_reason(reason)
                        );
                        self.status = message.clone();
                        self.push_warning_notice(message);
                    }
                    Err(error) => {
                        self.push_error_notice(format!(
                            "Could not save plain-text fallback: {error}"
                        ));
                    }
                }
            }
        }
    }

    fn markdown_source_for(
        &self,
        document_epoch: u64,
        path: &Path,
    ) -> Option<(LoadedDocument, Vec<OcrPageState>)> {
        if self.is_current_document(document_epoch, path) {
            return self
                .document
                .clone()
                .map(|document| (document, self.ocr_states.clone()));
        }
        self.tabs
            .iter()
            .find(|tab| tab.document_epoch == document_epoch && tab.document.path == path)
            .map(|tab| (tab.document.clone(), tab.ocr_states.clone()))
    }

    fn markdown_ocr_page_count(&self, document_epoch: u64, path: &Path) -> usize {
        self.markdown_source_for(document_epoch, path)
            .map(|(document, states)| markdown_ocr_page_count_for(&document, &states))
            .unwrap_or_default()
    }

    fn save_markdown_settings(&mut self) {
        if let Err(error) = save_settings(&self.settings) {
            self.push_error_notice(format!("Could not save Markdown settings: {error}"));
        }
    }

    fn start_openrouter_ocr_save(&mut self) {
        self.start_ocr_save(OcrSaveBackend::OpenRouter);
    }

    fn start_local_ocr_save(&mut self) {
        self.start_ocr_save(OcrSaveBackend::Local);
    }

    fn start_ocr_save(&mut self, backend: OcrSaveBackend) {
        if self.ocr_is_active() {
            return;
        }
        let Some(document) = self.document.as_ref() else {
            return;
        };

        let api_key = match backend {
            OcrSaveBackend::Local => None,
            OcrSaveBackend::OpenRouter => {
                let Some(api_key) = effective_openrouter_api_key(&self.settings) else {
                    self.status = "Cloud OCR needs an OpenRouter API key. Add one in Settings, \
                                   or use OCR on this computer instead."
                        .to_owned();
                    self.settings_ui.open = true;
                    return;
                };
                Some(api_key)
            }
        };

        let pdf_path = document.path.clone();
        let page_count = document.page_count;
        let default = sidecar_path_for_export(&pdf_path, "ocr", "pdf");
        let file_name = default
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("document-ocr.pdf");

        let Some(destination) =
            self.pick_save_path("Save searchable PDF", file_name, "PDF", &["pdf"])
        else {
            return;
        };

        let Some(api_key) = api_key else {
            self.start_local_for(
                self.document_epoch,
                self.local_bilingual(),
                Some(destination),
            );
            return;
        };
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let page_sizes = document
            .pages
            .iter()
            .map(|page| (page.width, page.height))
            .collect::<Vec<_>>();
        self.ocr_states.resize(page_count, OcrPageState::Idle);
        let initial_ocr_text = self
            .ocr_states
            .iter()
            .map(|state| state.text().map(str::to_owned))
            .collect::<Vec<_>>();
        let cached_pages = initial_ocr_text
            .iter()
            .filter(|text| text.is_some())
            .count();
        for state in &mut self.ocr_states {
            if !matches!(state, OcrPageState::Done(_)) {
                *state = OcrPageState::Pending;
            }
        }
        self.ocr_progress = Some(OcrProgress {
            started_at: Instant::now(),
            initial_completed: cached_pages,
        });
        spawn_openrouter_ocr_save_job(
            self.document_epoch,
            pdf_path,
            page_count,
            page_sizes,
            destination.clone(),
            initial_ocr_text,
            api_key,
            self.ocr_result_sender(self.document_epoch, page_count),
            self.render_tx.clone(),
        );
        let engine_label = "Cloud OCR (OpenRouter)";
        self.status = if cached_pages > 0 {
            format!(
                "{engine_label} started with {cached_pages} cached page(s); saving {}",
                destination.display()
            )
        } else {
            format!("{engine_label} started; saving {}", destination.display())
        };
    }

    fn poll_ocr(&mut self, ctx: &Context) {
        let mut current_ocr_text_changed = false;

        while let Ok(event) = self.ocr_rx.try_recv() {
            current_ocr_text_changed |= self.receive_ocr(ctx, event);
        }
        if current_ocr_text_changed
            && !self.ocr_is_active()
            && has_usable_ocr_text(&self.ocr_states)
        {
            let rebuild = self.view_mode == DocumentViewMode::LiquidMode2
                || liquid_state_needs_ocr(&self.liquid_mode2_state);
            let split = self.review_pdf_split;
            self.liquid_state = LiquidState::Idle;
            self.liquid_mode2_state = LiquidState::Idle;
            self.reset_liquid_mode2_jobs();
            self.review_pdf_split = split;
            self.liquid_notice_dismissed = false;
            if rebuild {
                self.ensure_liquid_mode2_started(ctx);
            } else if self.view_mode == DocumentViewMode::Liquid {
                self.ensure_liquid_started(ctx);
            }
        }
        let pending_ocr_finished = self
            .pending_markdown_request
            .as_ref()
            .is_some_and(|request| {
                request.ocr_attempted
                    && self.is_current_document(request.document_epoch, &request.path)
                    && !self.ocr_is_active()
                    && liquid_state_needs_ocr(&self.liquid_mode2_state)
            });
        if pending_ocr_finished {
            if has_usable_ocr_text(&self.ocr_states) {
                self.liquid_mode2_state = LiquidState::Idle;
                self.reset_liquid_mode2_jobs();
                self.status = "OCR ready; rebuilding document structure...".to_owned();
                self.ensure_liquid_mode2_started(ctx);
            } else {
                self.finish_pending_markdown_fallback("OCR did not produce readable text", ctx);
            }
        }
    }

    fn restart_render_worker(&mut self, ctx: &Context) {
        if !self.pending_document_opens.is_empty() {
            self.pending_document_opens.clear();
            self.opening_preview_target = None;
            self.opening_preview = None;
            self.open_into_sbs = None;
            self.push_error_notice(
                "The PDF worker stopped while opening a document. Your recovery files were kept.",
            );
        }
        if !self.active_annotation_saves.is_empty() {
            self.active_annotation_saves.clear();
            self.push_error_notice("The PDF worker stopped before confirming the save. Your annotations are still unsaved; keep the document open.");
        }
        self.page_rotation_in_flight = false;
        self.pending_page_renders.clear();
        self.sbs_pending_page_renders.clear();
        self.pending_thumbnail_renders.clear();
        self.pending_native_text.clear();
        self.pending_accessible_text.clear();
        self.pending_text_chars.clear();
        self.pending_document_enrichments.clear();
        self.deferred_render_events.clear();
        self.foreign_annotations_ui.worker_stopped();
        // Recovery journals retain any ambiguous save across a restart.
        (self.render_tx, self.render_rx) = spawn_render_worker(Some(ctx.clone()));
        self.render_tx
            .set_live_documents(self.tabs.iter().map(|tab| tab.document_epoch));
        self.push_error_notice("The document worker restarted. If a save or rotation was interrupted, reopen that PDF before editing; recovery copies were kept.");
        ctx.request_repaint();
    }

    fn poll_render_results(&mut self, ctx: &Context) {
        let frame = ctx.cumulative_frame_nr();
        if self.texture_install_frame != Some(frame) {
            self.texture_install_frame = Some(frame);
            self.texture_installs_this_frame = 0;
        }
        loop {
            let event = match self
                .deferred_render_events
                .pop_front()
                .map(Ok)
                .unwrap_or_else(|| self.render_rx.try_recv())
            {
                Ok(event) => event,
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.restart_render_worker(ctx);
                    break;
                }
            };
            if matches!(
                &event,
                RenderEvent::Page { result: Ok(_), .. }
                    | RenderEvent::Thumbnail { result: Ok(_), .. }
                    | RenderEvent::OpeningPreview { .. }
            ) {
                if self.texture_installs_this_frame >= 2 {
                    self.deferred_render_events.push_front(event);
                    ctx.request_repaint();
                    break;
                }
                self.texture_installs_this_frame += 1;
            }
            match event {
                RenderEvent::WorkerStopped => {
                    self.restart_render_worker(ctx);
                    break;
                }
                RenderEvent::OpeningPreview { path, page } => {
                    self.accept_opening_preview(path, page, ctx)
                }
                RenderEvent::DocumentOpened { path, result } => {
                    self.finish_document_open(path, result, ctx)
                }
                RenderEvent::SourcesPrepared {
                    paths,
                    converted,
                    errors,
                    defer_background,
                } => self.open_prepared_paths_in_tabs(
                    paths,
                    converted,
                    errors,
                    ctx,
                    defer_background,
                ),
                RenderEvent::DocumentEnriched {
                    document_epoch,
                    path,
                    result,
                } => {
                    self.pending_document_enrichments
                        .remove(&(document_epoch, path.clone()));
                    match result {
                        Ok(enriched) => {
                            self.sbs_layouts.remove(&document_epoch);
                            if let Some(tab) = self.tabs.iter_mut().find(|tab| {
                                tab.document_epoch == document_epoch && tab.document.path == path
                            }) {
                                tab.review_source_geometry = None;
                                if let Err(error) =
                                    merge_document_enrichment(&mut tab.document, &enriched)
                                {
                                    self.push_error_notice(error);
                                    continue;
                                }
                            }
                            if self.is_current_document(document_epoch, &path) {
                                let merge_result = self
                                    .document
                                    .as_mut()
                                    .ok_or_else(|| "Current PDF is unavailable.".to_owned())
                                    .and_then(|document| {
                                        merge_document_enrichment(document, &enriched)
                                    });
                                match merge_result {
                                    Ok(()) => {
                                        self.review_source_geometry = None;
                                        self.document_layout_cache = None;
                                        self.thumbnail_layout_cache = None;
                                        self.annotation_list_cache = None;
                                        match self.view_mode {
                                            DocumentViewMode::Pdf => {}
                                            DocumentViewMode::Liquid => {
                                                self.ensure_liquid_started(ctx)
                                            }
                                            DocumentViewMode::LiquidMode2 => {
                                                self.ensure_liquid_mode2_started(ctx)
                                            }
                                        }
                                        if matches!(
                                            self.liquid_mode2_state,
                                            LiquidState::PreparingText
                                        ) && self.view_mode != DocumentViewMode::LiquidMode2
                                        {
                                            self.ensure_liquid_mode2_started(ctx);
                                        }
                                        let pending_markdown = self
                                            .pending_markdown_request
                                            .as_ref()
                                            .is_some_and(|request| {
                                                request.document_epoch == document_epoch
                                                    && request.path == path
                                            });
                                        if pending_markdown
                                            && self.view_mode != DocumentViewMode::LiquidMode2
                                        {
                                            self.ensure_liquid_mode2_started(ctx);
                                        }
                                        ctx.request_repaint();
                                    }
                                    Err(error) => self.push_error_notice(error),
                                }
                            }
                        }
                        Err(error) => {
                            let message = format!("Could not prepare detailed PDF layout: {error}");
                            if self.is_current_document(document_epoch, &path) {
                                match self.view_mode {
                                    DocumentViewMode::Liquid => {
                                        self.liquid_state = LiquidState::Failed(message.clone())
                                    }
                                    DocumentViewMode::LiquidMode2 => {
                                        self.liquid_mode2_state =
                                            LiquidState::Failed(message.clone())
                                    }
                                    DocumentViewMode::Pdf => {}
                                }
                            }
                            let pending_matches = self
                                .pending_markdown_request
                                .as_ref()
                                .is_some_and(|request| {
                                    request.document_epoch == document_epoch && request.path == path
                                });
                            if pending_matches {
                                self.finish_pending_markdown_fallback(&message, ctx);
                            }
                            self.push_error_notice(message);
                        }
                    }
                }
                RenderEvent::PageSkipped { key } => {
                    if self.pending_page_renders.get(&key.page_index) == Some(&key) {
                        self.pending_page_renders.remove(&key.page_index);
                    }
                    let sbs_key = (key.document_epoch, key.page_index);
                    if self.sbs_pending_page_renders.get(&sbs_key) == Some(&key) {
                        self.sbs_pending_page_renders.remove(&sbs_key);
                    }
                }
                RenderEvent::Page {
                    key,
                    path,
                    _zoom: render_zoom,
                    render_scale,
                    result,
                } => {
                    let sbs_cache_key = (key.document_epoch, key.page_index);
                    if !key.editor_annotations {
                        if self.sbs_pending_page_renders.get(&sbs_cache_key) != Some(&key) {
                            continue;
                        }
                        self.sbs_pending_page_renders.remove(&sbs_cache_key);
                        if !self
                            .sbs_mode
                            .is_some_and(|mode| mode.contains(key.document_epoch))
                            || !self.tabs.iter().any(|tab| {
                                tab.document_epoch == key.document_epoch
                                    && tab.document.path == path
                            })
                        {
                            continue;
                        }
                        match result {
                            Ok(rendered) => self.install_sbs_page_texture(
                                ctx,
                                key.document_epoch,
                                rendered,
                                render_zoom,
                                render_scale,
                            ),
                            Err(error) => self.comparison_render_error(sbs_cache_key, error),
                        }
                        ctx.request_repaint();
                        continue;
                    }
                    if self
                        .pending_page_renders
                        .get(&key.page_index)
                        .is_some_and(|pending_key| *pending_key == key)
                    {
                        self.pending_page_renders.remove(&key.page_index);
                    }
                    if !self.is_current_document(key.document_epoch, &path) {
                        continue;
                    }

                    match result {
                        Ok(rendered) => {
                            let current_render_scale = self
                                .document
                                .as_ref()
                                .and_then(|document| document.pages.get(key.page_index))
                                .map(|page| self.page_render_scale(ctx, page.width, page.height))
                                .unwrap_or(render_scale);
                            let existing_render_scale = self
                                .page_textures
                                .get(&key.page_index)
                                .map(|texture| texture.render_scale);
                            let incoming_matches_current =
                                (render_scale - current_render_scale).abs() < f32::EPSILON;
                            if !incoming_matches_current
                                && existing_render_scale.is_some_and(|scale| {
                                    (scale - current_render_scale).abs() < f32::EPSILON
                                        || scale >= render_scale
                                })
                            {
                                continue;
                            }

                            self.install_page_texture(
                                ctx,
                                key.document_epoch,
                                rendered,
                                self.zoom,
                                render_scale,
                            );
                            ctx.request_repaint();
                        }
                        Err(error) => {
                            self.push_error_notice(error);
                            self.page_textures.remove(&key.page_index);
                        }
                    }
                }
                RenderEvent::Thumbnail { key, path, result } => {
                    if self
                        .pending_thumbnail_renders
                        .get(&key.page_index)
                        .is_some_and(|pending_key| *pending_key == key)
                    {
                        self.pending_thumbnail_renders.remove(&key.page_index);
                    }
                    if !self.is_current_document(key.document_epoch, &path) {
                        continue;
                    }

                    match result {
                        Ok(rendered) => {
                            let incoming_scale = thumbnail_scale_from_key(key.render_scale_key);
                            if self.thumbnail_textures.get(&key.page_index).is_some_and(
                                |existing| existing.render_scale + 0.001 >= incoming_scale,
                            ) {
                                continue;
                            }
                            let texture = ctx.load_texture(
                                format!(
                                    "thumb-e{}-{}-{}",
                                    key.document_epoch,
                                    rendered.page_index + 1,
                                    key.render_scale_key
                                ),
                                rendered.image,
                                TextureOptions::LINEAR,
                            );
                            self.thumbnail_textures.insert(
                                key.page_index,
                                ThumbnailTexture {
                                    texture,
                                    render_scale: incoming_scale,
                                },
                            );
                            self.prune_page_texture_cache();
                            ctx.request_repaint();
                        }
                        Err(error) => {
                            self.push_error_notice(error);
                        }
                    }
                }
                RenderEvent::TextChars {
                    document_epoch,
                    path,
                    page_index,
                    result,
                } => {
                    if !self.is_current_document(document_epoch, &path) {
                        continue;
                    }
                    self.pending_text_chars.remove(&page_index);
                    self.search_state.geometry.remove(&page_index);
                    self.annotation_list_cache = None;

                    match result {
                        Ok(chars) => {
                            self.text_char_errors.remove(&(document_epoch, page_index));
                            if let Some(document) = self.document.as_mut() {
                                if let Some(slot) = document.text_chars.get_mut(page_index) {
                                    *slot = Some(chars.into());
                                    if let Some(page) =
                                        self.ocr_states.get(page_index).and_then(OcrPageState::page)
                                    {
                                        selection_state::install_scan_chars(
                                            document, page_index, page, None,
                                        );
                                    }
                                    ctx.request_repaint();
                                }
                            }
                        }
                        Err(error) => {
                            self.text_char_errors.insert((document_epoch, page_index));
                            self.annotation_digest_text_failed(document_epoch, &path, page_index);
                            self.push_error_notice(error);
                            if let Some(document) = self.document.as_mut() {
                                if let Some(slot) = document.text_chars.get_mut(page_index) {
                                    *slot = Some(Arc::from([]));
                                }
                            }
                        }
                    }
                    if self.search_state.pending_annotation
                        && self.search_hit_geometry_missing_pages().is_empty()
                    {
                        self.add_search_highlights(ctx);
                    }
                    if matches!(self.liquid_mode2_state, LiquidState::PreparingText)
                        && self.pending_text_chars.is_empty()
                        && self.pending_native_text.is_empty()
                    {
                        self.liquid_mode2_state = LiquidState::Idle;
                        self.liquid_mode2_complete = false;
                        self.ensure_liquid_mode2_started(ctx);
                    }
                }
                RenderEvent::DocumentComments {
                    document_epoch,
                    path,
                    revision,
                    result,
                } => {
                    self.accept_document_comments(document_epoch, path, revision, result);
                }
                RenderEvent::ForeignAnnotations {
                    document_epoch,
                    path,
                    revision,
                    result,
                } => {
                    self.accept_foreign_annotations(document_epoch, path, revision, result);
                }
                RenderEvent::TextPage {
                    document_epoch,
                    path,
                    page_index,
                    result,
                } => {
                    self.pending_accessible_text
                        .remove(&(document_epoch, page_index));
                    if !self.is_current_document(document_epoch, &path) {
                        // A visible side-by-side pane, or a tab switched while
                        // text was loading, still owns its text result.
                        if let Some(tab) = self.tabs.iter_mut().find(|tab| {
                            tab.document_epoch == document_epoch && tab.document.path == path
                        }) {
                            if let Ok(text) = &result {
                                if let Some(slot) = tab.document.native_text.get_mut(page_index) {
                                    slot.clone_from(text);
                                }
                            }
                            if let Some(slot) = tab.document.native_text_loaded.get_mut(page_index)
                            {
                                *slot = true;
                            }
                            ctx.request_repaint();
                        }
                        continue;
                    }
                    self.pending_native_text.remove(&page_index);

                    match result {
                        Ok(text) => {
                            if let Some(document) = self.document.as_mut() {
                                if let Some(slot) = document.native_text.get_mut(page_index) {
                                    *slot = text;
                                }
                                if let Some(slot) = document.native_text_loaded.get_mut(page_index)
                                {
                                    *slot = true;
                                }
                            }
                            ctx.request_repaint();
                        }
                        Err(error) => {
                            self.push_error_notice(error);
                            if let Some(document) = self.document.as_mut() {
                                if let Some(slot) = document.native_text_loaded.get_mut(page_index)
                                {
                                    *slot = true;
                                }
                            }
                        }
                    }
                    self.update_search_page(ctx, page_index);
                    if matches!(self.liquid_state, LiquidState::PreparingText)
                        && self.pending_native_text.is_empty()
                    {
                        self.liquid_state = LiquidState::Idle;
                        self.ensure_liquid_started(ctx);
                    }
                    if matches!(self.liquid_mode2_state, LiquidState::PreparingText)
                        && self.pending_native_text.is_empty()
                    {
                        self.liquid_mode2_state = LiquidState::Idle;
                        self.liquid_mode2_complete = false;
                        self.ensure_liquid_mode2_started(ctx);
                    }
                }
                RenderEvent::AnnotationsSaved {
                    document_epoch,
                    path,
                    generation,
                    result,
                } => {
                    self.finish_annotation_autosave(document_epoch, path, generation, result, ctx);
                }
                RenderEvent::PageRotated {
                    document_epoch,
                    path,
                    page_index,
                    result,
                } => {
                    self.page_rotation_in_flight = false;
                    match result {
                        Ok((document, rotation, revision, annotations)) => {
                            if let Some(session) = self.annotation_sessions.get_mut(&document_epoch)
                            {
                                session.revision = revision;
                                session.current = annotations.clone();
                                session.undo.clear();
                                session.redo.clear();
                            }
                            if let Some(tab) = self
                                .tabs
                                .iter_mut()
                                .find(|tab| tab.document_epoch == document_epoch)
                            {
                                tab.annotations = annotations.clone();
                            }
                            if self.is_current_document(document_epoch, &path) {
                                self.annotations = annotations;
                            }
                            self.install_rotated_document(
                                document_epoch,
                                &path,
                                page_index,
                                document,
                                rotation,
                                ctx,
                            );
                        }
                        Err(error) => {
                            if let Some(session) = self.annotation_sessions.get_mut(&document_epoch)
                            {
                                session.recovery_pending = true;
                            }
                            self.push_error_notice(format!("Could not finish rotating this page: {error}. Close and reopen this PDF before editing again."));
                            ctx.request_repaint();
                        }
                    }
                }
            }
        }
    }

    fn poll_document_links(&mut self, ctx: &Context) {
        while let Ok(event) = self.document_links_rx.try_recv() {
            self.pending_document_links.remove(&(
                event.document_epoch,
                event.path.clone(),
                event.revision,
            ));
            if self
                .document_navigation_revisions
                .get(&event.document_epoch)
                .copied()
                .unwrap_or(0)
                != event.revision
                || !self.tabs.iter().any(|tab| {
                    tab.document_epoch == event.document_epoch && tab.document.path == event.path
                })
            {
                continue;
            }
            match event.result {
                Ok(navigation) => {
                    let PdfNavigation { links, outline } = navigation;
                    self.pdf_outlines
                        .insert(event.document_epoch, Arc::new(outline));
                    if let Some(tab) = self.tabs.iter_mut().find(|tab| {
                        tab.document_epoch == event.document_epoch
                            && tab.document.path == event.path
                    }) {
                        tab.document.links = links.clone();
                        tab.document.links_loaded = true;
                    }
                    if self.is_current_document(event.document_epoch, &event.path)
                        && let Some(document) = self.document.as_mut()
                    {
                        document.links = links;
                        document.links_loaded = true;
                        ctx.request_repaint();
                    }
                }
                Err(error) => {
                    eprintln!("Could not load PDF navigation: {error}");
                    self.failed_pdf_navigation.insert(event.document_epoch);
                    ctx.request_repaint();
                }
            }
        }
    }

    fn install_rotated_document(
        &mut self,
        document_epoch: u64,
        path: &Path,
        page_index: usize,
        document: LoadedDocument,
        rotation: i64,
        ctx: &Context,
    ) {
        let revision = self
            .document_navigation_revisions
            .entry(document_epoch)
            .or_default();
        *revision = revision.wrapping_add(1);
        self.pdf_outlines.remove(&document_epoch);
        self.failed_pdf_navigation.remove(&document_epoch);
        let message = format!(
            "Page {} rotation saved at {} degrees.",
            page_index + 1,
            rotation
        );
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.document_epoch == document_epoch && tab.document.path.as_path() == path)
        {
            self.review_jobs.remove(&document_epoch);
            tab.document = document.clone();
            tab.liquid_mode2_state = LiquidState::Idle;
            tab.liquid_mode2_complete = false;
            tab.liquid_mode2_preview_spawned = false;
            tab.liquid_mode2_full_spawned = false;
            tab.review_source_geometry = None;
            tab.page_textures.clear();
            tab.thumbnail_textures.clear();
            tab.scroll_target_page = Some(page_index);
            tab.thumbnail_scroll_target = Some(page_index);
            tab.visible_page_ranges.clear();
            tab.status = message.clone();
        }

        if self.is_current_document(document_epoch, path) {
            self.document = Some(document);
            self.liquid_mode2_state = LiquidState::Idle;
            self.reset_liquid_mode2_jobs();
            self.review_source_geometry = None;
            self.pending_source_lines.clear();
            self.liquid_provenance_highlight.clear();
            self.document_layout_cache = None;
            self.thumbnail_layout_cache = None;
            self.annotation_list_cache = None;
            self.page_textures.clear();
            self.thumbnail_textures.clear();
            self.pending_page_renders.clear();
            self.pending_thumbnail_renders.clear();
            self.pending_native_text.clear();
            self.pending_text_chars.clear();
            self.visible_page_ranges.clear();
            self.scroll_target_page = Some(page_index);
            self.thumbnail_scroll_target = Some(page_index);
            self.status = message;
        }
        self.sbs_layouts.remove(&document_epoch);
        self.sbs_render_errors
            .retain(|(epoch, _), _| *epoch != document_epoch);
        if let Some(state) = self.sbs_pane_states.get_mut(&document_epoch) {
            state.scroll_target_page = Some(state.page_index);
            state.viewport = None;
        }
        self.sbs_page_textures
            .retain(|(epoch, _), _| *epoch != document_epoch);
        self.sbs_pending_page_renders
            .retain(|(epoch, _), _| *epoch != document_epoch);
        if self.is_current_document(document_epoch, path) {
            self.request_document_links();
        }
        ctx.request_repaint();
    }

    fn request_document_links(&mut self) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let document_epoch = self.document_epoch;
        if self.pdf_outlines.contains_key(&document_epoch) {
            return;
        }
        let revision = self
            .document_navigation_revisions
            .get(&document_epoch)
            .copied()
            .unwrap_or(0);
        let path = document.path.clone();
        let page_count = document.page_count;
        if !self
            .pending_document_links
            .insert((document_epoch, path.clone(), revision))
        {
            return;
        }
        self.failed_pdf_navigation.remove(&document_epoch);
        let event_tx =
            worker_waking_sender(self.document_links_tx.clone(), self.repaint_context.clone());
        std::thread::spawn(move || {
            let result = PdfEngine::new()
                .and_then(|engine| engine.load_document_navigation(&path, page_count))
                .map_err(|error| error.to_string());
            let _ = event_tx.send(DocumentLinksEvent {
                document_epoch,
                path,
                revision,
                result,
            });
        });
    }

    fn next_texture_access(&mut self) -> u64 {
        self.texture_access_counter = self.texture_access_counter.wrapping_add(1);
        self.texture_access_counter
    }

    fn install_page_texture(
        &mut self,
        ctx: &Context,
        document_epoch: u64,
        rendered: PreparedPage,
        zoom: f32,
        render_scale: f32,
    ) {
        let max_texture_side = ctx.input(|input| input.max_texture_side);
        if rendered.width > max_texture_side || rendered.height > max_texture_side {
            self.status = format!(
                "Skipped oversized page texture {}x{}; max side is {}",
                rendered.width, rendered.height, max_texture_side
            );
            return;
        }

        let texture = ctx.load_texture(
            format!(
                "page-e{}-{}-z{:.3}-r{:.3}",
                document_epoch,
                rendered.page_index + 1,
                zoom,
                render_scale
            ),
            rendered.image,
            TextureOptions::LINEAR,
        );
        let fade_started = (!self.page_textures.contains_key(&rendered.page_index)
            && self.thumbnail_textures.contains_key(&rendered.page_index))
        .then(Instant::now);
        let last_used = self.next_texture_access();
        self.page_textures.insert(
            rendered.page_index,
            PageTexture {
                _zoom: zoom,
                render_scale,
                last_used,
                texture,
                fade_started,
            },
        );
        self.prune_page_texture_cache();
    }

    fn is_current_document(&self, document_epoch: u64, path: &Path) -> bool {
        self.document_epoch == document_epoch
            && self
                .document
                .as_ref()
                .is_some_and(|document| document.path == path)
    }

    fn collect_ocr_text(&self) -> Vec<String> {
        self.ocr_states
            .iter()
            .map(|state| state.text().unwrap_or_default().to_owned())
            .collect()
    }

    fn collect_liquid_source_pages(&self, document: &LoadedDocument) -> Vec<String> {
        collect_liquid_source_pages_for(document, &self.ocr_states)
    }

    fn set_view_mode(&mut self, mode: DocumentViewMode, ctx: &Context) {
        // #29: returning to a reading view clears any stale source-provenance highlight.
        if mode != DocumentViewMode::Pdf {
            self.liquid_provenance_highlight.clear();
            self.pending_source_lines.clear();
        }
        if self.view_mode == mode {
            if mode == DocumentViewMode::Liquid {
                self.sidebar_tab = SidebarTab::Outline;
                self.ensure_liquid_started(ctx);
            } else if mode == DocumentViewMode::LiquidMode2 {
                self.sidebar_tab = SidebarTab::Outline;
                self.ensure_liquid_mode2_started(ctx);
            }
            return;
        }
        self.pending_reference_note = None;
        self.clear_speech_follow_scroll();
        self.clear_text_selection();
        if mode == DocumentViewMode::Pdf && self.view_mode == DocumentViewMode::LiquidMode2 {
            // Arm the switch back: Review Mode follows the reader to a new page.
            self.liquid_mode2_reveal_at = None;
            self.review_left_at_page = Some(self.page_index);
            self.review_reveal = None;
        }
        self.view_mode = mode;
        self.liquid_scroll_to_block = None;
        if matches!(
            mode,
            DocumentViewMode::Liquid | DocumentViewMode::LiquidMode2
        ) {
            self.sidebar_tab = SidebarTab::Outline;
        } else if self.sidebar_tab == SidebarTab::Outline {
            self.sidebar_tab = SidebarTab::Pages;
            self.thumbnail_scroll_target = Some(self.page_index);
        }
        if mode == DocumentViewMode::Pdf {
            self.review_feedback_dialog_open = false;
        }
        match mode {
            DocumentViewMode::Pdf => {
                self.status = "PDF view".to_owned();
            }
            DocumentViewMode::Liquid => {
                self.ensure_liquid_started(ctx);
            }
            DocumentViewMode::LiquidMode2 => {
                self.ensure_liquid_mode2_started(ctx);
            }
        }
        ctx.request_repaint();
    }

    fn set_review_runtime_choice(&mut self, choice: Lm2RuntimeChoice, ctx: &Context) {
        if self.liquid_mode2_runtime_choice != choice {
            self.stop_liquid_tts();
            self.review_jobs.remove(&self.document_epoch);
            self.liquid_mode2_runtime_choice = choice;
            self.liquid_mode2_state = LiquidState::Idle;
            self.liquid_mode2_complete = false;
            self.liquid_mode2_preview_spawned = false;
            self.liquid_mode2_full_spawned = false;
            self.liquid_mode2_allow_full = false;
            self.liquid_mode2_reveal_at = None;
            self.liquid_scroll_to_block = None;
            self.status = match choice {
                Lm2RuntimeChoice::CatBoost => "Switching Review Mode to CatBoost...",
                Lm2RuntimeChoice::FastTab => "Switching Review Mode to FastTab neural...",
                Lm2RuntimeChoice::Automatic => "Switching Review Mode runtime...",
            }
            .to_owned();
        }
        self.set_view_mode(DocumentViewMode::LiquidMode2, ctx);
    }

    fn apply_startup_view_mode(&mut self, ctx: &Context) {
        let Ok(value) = std::env::var("LAWPDF_START_VIEW") else {
            return;
        };
        let mode = match value.trim().to_ascii_lowercase().as_str() {
            "liquid" | "lm2" | "liquid2" | "liquidmode2" => DocumentViewMode::LiquidMode2,
            "legacy-liquid" => DocumentViewMode::Liquid,
            _ => return,
        };
        if self.document.is_some() {
            self.set_view_mode(mode, ctx);
        }
    }

    fn ensure_review_document_enriched(&mut self, ctx: &Context) -> bool {
        let Some(document) = self.document.as_ref() else {
            return false;
        };
        if !document.optimized {
            return true;
        }

        let key = (self.document_epoch, document.path.clone());
        if self.pending_document_enrichments.insert(key.clone()) {
            let request = RenderRequest::EnrichDocument {
                document_epoch: key.0,
                path: key.1.clone(),
            };
            if let Err(error) = self.render_tx.send(request) {
                self.pending_document_enrichments.remove(&key);
                let message = format!("Could not prepare detailed PDF layout: {error}");
                self.push_error_notice(message.clone());
                self.finish_pending_markdown_fallback(&message, ctx);
                return false;
            }
        }

        self.status = "Preparing detailed PDF layout for Review Mode...".to_owned();
        ctx.request_repaint_after(RENDER_POLL_INTERVAL);
        false
    }

    fn ensure_liquid_started(&mut self, ctx: &Context) {
        if !matches!(
            self.liquid_state,
            LiquidState::Idle | LiquidState::PreparingText
        ) {
            return;
        }

        if self.document.is_none() {
            return;
        }

        if !self.ensure_review_document_enriched(ctx) {
            return;
        }

        if !self.ensure_native_text_loaded_for_all(ctx, "Preparing PDF text for Review Mode") {
            self.liquid_state = LiquidState::PreparingText;
            self.liquid_notice_dismissed = false;
            self.status = "Preparing PDF text for Review Mode...".to_owned();
            return;
        }

        if !self.ensure_text_chars_loaded_for_all(ctx, "Preparing PDF layout for Review Mode") {
            self.liquid_state = LiquidState::PreparingText;
            self.liquid_notice_dismissed = false;
            self.status = "Preparing PDF layout for Review Mode...".to_owned();
            return;
        }

        let Some(document) = self.document.as_ref() else {
            return;
        };
        let (pages, selected_text_overrides) = review_source::select_text(
            &document.pages,
            &document.text_chars,
            &document.native_text,
            &self.ocr_states,
        );
        let (layout_hints, source_line_hints) =
            layout_roles::layout_hints_and_source_lines_for_pages(
                &document.pages,
                &document.text_chars,
            );
        let deep_source_lines = layout_roles::deep_source_lines_for_pages_with_text_overrides(
            &document.pages,
            &document.text_chars,
            &pages,
            &selected_text_overrides,
        );
        let request = LiquidRequest {
            document_epoch: self.document_epoch,
            path: document.path.clone(),
            title: document.title.clone(),
            pages,
            layout_hints,
            source_line_hints,
            deep_source_lines,
            deep_liquid: effective_deep_liquid_config(&self.settings),
            groq_api_key: effective_groq_api_key(&self.settings),
            openrouter_api_key: effective_openrouter_api_key(&self.settings),
        };
        self.liquid_state = LiquidState::Preparing;
        self.liquid_notice_dismissed = false;
        self.status = "Preparing Review Mode...".to_owned();
        spawn_liquid_job(request, self.liquid_tx.clone(), ctx.clone());
        ctx.request_repaint_after(RENDER_POLL_INTERVAL);
    }

    fn poll_liquid_results(&mut self, ctx: &Context) {
        while let Ok(event) = self.liquid_rx.try_recv() {
            let mut error_notice = None;
            let next_state = match event.result {
                Ok(document) => {
                    let status = if let Some(warning) = document
                        .warnings
                        .first()
                        .filter(|warning| warning.contains("No selectable text found"))
                    {
                        warning.clone()
                    } else if document.llm_used || document.deep_liquid_used {
                        format!(
                            "Review Mode ready; {} noise line(s) removed.",
                            document.noise_lines_removed
                        )
                    } else {
                        format!(
                            "Review Mode ready locally; {} noise line(s) removed.",
                            document.noise_lines_removed
                        )
                    };
                    (LiquidState::Ready(Arc::new(document)), status)
                }
                Err(error) => {
                    error_notice = Some(format!("Review Mode failed: {error}"));
                    (LiquidState::Failed(error.clone()), error)
                }
            };

            if self.is_current_document(event.document_epoch, &event.path) {
                self.liquid_state = next_state.0;
                self.liquid_notice_dismissed = false;
                self.status = next_state.1;
                ctx.request_repaint();
            } else if let Some(tab) = self.tabs.iter_mut().find(|tab| {
                tab.document_epoch == event.document_epoch && tab.document.path == event.path
            }) {
                tab.liquid_state = next_state.0;
                tab.liquid_notice_dismissed = false;
                tab.status = next_state.1;
            }
            if let Some(error) = error_notice {
                self.push_error_notice(error);
            }
        }
    }

    fn review_prepare_flags(&self) -> ReviewPrepareFlags {
        ReviewPrepareFlags {
            preview_spawned: self.liquid_mode2_preview_spawned,
            full_spawned: self.liquid_mode2_full_spawned,
            complete: self.liquid_mode2_complete,
            pdf_split: self.review_pdf_split,
        }
    }

    fn apply_review_prepare_flags(&mut self, flags: ReviewPrepareFlags) {
        self.liquid_mode2_preview_spawned = flags.preview_spawned;
        self.liquid_mode2_full_spawned = flags.full_spawned;
        self.liquid_mode2_complete = flags.complete;
        self.review_pdf_split = flags.pdf_split;
    }

    fn reset_liquid_mode2_jobs(&mut self) {
        self.review_jobs.remove(&self.document_epoch);
        self.apply_review_prepare_flags(review_prepare_flags_after_restart());
        self.liquid_mode2_allow_full = false;
    }

    fn ensure_liquid_mode2_started(&mut self, ctx: &Context) {
        if self.liquid_mode2_complete {
            return;
        }
        if matches!(self.liquid_mode2_state, LiquidState::Failed(_)) {
            return;
        }
        if self.document.is_none() {
            return;
        }

        let rebuilding_from_ocr = self
            .pending_markdown_request
            .as_ref()
            .is_some_and(|request| {
                request.ocr_attempted
                    && self.is_current_document(request.document_epoch, &request.path)
            });
        if !rebuilding_from_ocr && self.checking_review_cache(ctx) {
            self.liquid_mode2_state = LiquidState::PreparingText;
            return;
        }

        let Some(page_count) = self.document.as_ref().map(|document| document.page_count) else {
            return;
        };
        let opening_count = review_opening_page_count(page_count);
        let allow_full =
            self.liquid_mode2_allow_full || review_allows_automatic_full_prepare(page_count);
        self.enqueue_review_extract_pages(opening_count);
        if allow_full && (self.liquid_mode2_preview_spawned || opening_count == page_count) {
            self.enqueue_review_extract_pages(page_count);
        }

        let (native_flags, char_flags) = self.review_extract_ready_flags();
        let opening_ready = opening_pages_ready_for_review(&native_flags, &char_flags, page_count);
        let all_ready = review_all_pages_ready(&native_flags, &char_flags, page_count);
        let preview_ready = matches!(self.liquid_mode2_state, LiquidState::Ready(_));
        match review_gate_automatic_full(
            review_prepare_next_action(
                page_count,
                opening_ready,
                all_ready,
                preview_ready,
                self.liquid_mode2_preview_spawned,
                self.liquid_mode2_full_spawned,
            ),
            page_count,
            allow_full,
        ) {
            ReviewPrepareAction::WaitForPages => {
                if !matches!(self.liquid_mode2_state, LiquidState::Ready(_)) {
                    self.liquid_mode2_state = LiquidState::PreparingText;
                    self.status = "Preparing Review Mode...".to_owned();
                }
            }
            ReviewPrepareAction::SpawnPreview { page_count: pages } => {
                self.spawn_liquid_mode2_request(ctx, pages, true);
            }
            ReviewPrepareAction::SpawnFull { page_count: pages } => {
                if !self.ensure_review_document_enriched(ctx) {
                    return;
                }
                self.spawn_liquid_mode2_request(ctx, pages, false);
            }
            ReviewPrepareAction::Nothing => {}
        }
    }

    fn review_extract_ready_flags(&self) -> (Vec<bool>, Vec<bool>) {
        let Some(document) = self.document.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let native = document.native_text_loaded.clone();
        let chars = document
            .text_chars
            .iter()
            .map(Option::is_some)
            .collect::<Vec<_>>();
        (native, chars)
    }

    /// Text-extraction attempts, not the later classification stage.
    fn review_text_preparation_progress(&self) -> Option<(usize, usize)> {
        let document = self.document.as_ref()?;
        let total = document.page_count;
        if total == 0 {
            return None;
        }
        let checked = (0..total)
            .filter(|page| {
                document
                    .native_text_loaded
                    .get(*page)
                    .copied()
                    .unwrap_or(false)
                    && document.text_chars.get(*page).is_some_and(Option::is_some)
            })
            .count();
        Some((checked, total))
    }

    fn enqueue_review_extract_pages(&mut self, page_limit: usize) {
        let Some((path, page_count)) = self
            .document
            .as_ref()
            .map(|document| (document.path.clone(), document.page_count))
        else {
            return;
        };
        let limit = page_limit.min(page_count);
        for page_index in 0..limit {
            let _ = self.enqueue_native_text(&path, page_index);
            let _ = self.enqueue_text_chars(&path, page_index);
        }
    }

    fn spawn_liquid_mode2_request(&mut self, ctx: &Context, page_limit: usize, preview_only: bool) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let limit = page_limit.min(document.page_count);
        let input = review_source::ReviewInput::capture(document, &self.ocr_states, limit);
        let generation = Arc::downgrade(
            &self
                .review_jobs
                .entry(self.document_epoch)
                .or_default()
                .token,
        );
        // When a separate opening-pages preview job already exists, the full
        // job must not repeat that preview before its full pass.
        let skip_progressive_preview = !preview_only && self.liquid_mode2_preview_spawned;
        let request = LiquidMode2Request {
            document_epoch: self.document_epoch,
            path: document.path.clone(),
            title: document.title.clone(),
            pages: Vec::new(),
            deep_source_lines: Vec::new(),
            use_pymupdf_blocks: self.settings.liquid_mode2_use_pymupdf_blocks,
            use_pp_footnote_regions: self.settings.liquid_mode2_use_pp_footnote_regions,
            external_emissions_path: None,
            runtime_choice: self.liquid_mode2_runtime_choice,
            preview_only,
            skip_progressive_preview,
        };
        if preview_only {
            self.liquid_mode2_preview_spawned = true;
            self.status = format!("Preparing Review Mode (first {limit} page(s))...");
        } else {
            self.liquid_mode2_full_spawned = true;
            self.liquid_mode2_preview_spawned = true;
            self.status = "Preparing Review Mode...".to_owned();
        }
        if !matches!(self.liquid_mode2_state, LiquidState::Ready(_)) {
            self.liquid_mode2_state = LiquidState::Preparing;
        }
        self.liquid_mode2_complete = false;
        let tx = self.liquid_mode2_tx.clone();
        let repaint = ctx.clone();
        spawn_liquid_mode2_job(
            request,
            generation,
            move |request| input.prepare(request),
            move |event| {
                if event.generation.strong_count() == 0 {
                    return;
                }
                let indexes = event.result.as_ref().ok().map(review_source::Indexes::new);
                let _ = tx.send(review_source::ReviewResult::Finished(event, indexes));
                repaint.request_repaint();
            },
        );
        ctx.request_repaint_after(RENDER_POLL_INTERVAL);
    }

    fn start_review_precompute_if_eligible(&mut self, ctx: &Context) {
        let Some(page_count) = self.document.as_ref().map(|document| document.page_count) else {
            return;
        };
        if !matches!(self.liquid_mode2_state, LiquidState::Idle) {
            return;
        }
        self.checking_review_cache(ctx);
        if should_precompute_review_on_open(page_count) {
            self.liquid_mode2_state = LiquidState::PreparingText;
            self.liquid_mode2_complete = false;
            self.ensure_liquid_mode2_started(ctx);
        }
    }

    fn request_full_review_prepare(&mut self, ctx: &Context) {
        self.liquid_mode2_allow_full = true;
        self.ensure_liquid_mode2_started(ctx);
    }

    fn poll_liquid_mode2_results(&mut self, ctx: &Context) {
        use review_source::ReviewResult;
        while let Ok(message) = self.liquid_mode2_rx.try_recv() {
            let (event, indexes) = match message {
                ReviewResult::CacheMiss(epoch, token) => {
                    if token.strong_count() > 0 {
                        self.finish_review_cache_probe(epoch);
                    }
                    continue;
                }
                ReviewResult::Finished(event, indexes) => (event, indexes),
            };
            if event.generation.strong_count() == 0 {
                continue;
            }
            self.finish_review_cache_probe(event.document_epoch);
            let event_targets_current_document =
                self.is_current_document(event.document_epoch, &event.path);
            let event_is_current = event_targets_current_document
                && event.runtime_choice == self.liquid_mode2_runtime_choice;
            let event_tab_index = (!event_targets_current_document).then(|| {
                self.tabs.iter().position(|tab| {
                    tab.document_epoch == event.document_epoch
                        && tab.document.path == event.path
                        && tab.liquid_mode2_runtime_choice == event.runtime_choice
                })
            });
            let event_tab_index = event_tab_index.flatten();
            if !event_is_current && event_tab_index.is_none() {
                continue;
            }
            let already_complete = if event_is_current {
                self.liquid_mode2_complete
            } else {
                event_tab_index
                    .and_then(|index| self.tabs.get(index).map(|tab| tab.liquid_mode2_complete))
                    .unwrap_or(false)
            };
            if !should_apply_review_event(already_complete, event.complete) {
                continue;
            }
            let complete = event.complete;
            let preview_page_count = event.preview_page_count;
            let review_name = match event.runtime_choice {
                Lm2RuntimeChoice::CatBoost => "Review Fast",
                Lm2RuntimeChoice::FastTab => "Review Full",
                Lm2RuntimeChoice::Automatic => "Review Mode",
            };
            let mut error_notice = None;
            let mut completed_document = None;
            let next_state = match event.result {
                Ok(document) => {
                    let status = if complete {
                        document
                            .warnings
                            .iter()
                            .find(|warning| {
                                warning.contains("Promoted native CatBoost runtime failed")
                                    || warning.contains("Promoted context two-pass model failed")
                                    || warning.contains("learned note-head scorer failed")
                                    || warning.contains("footnote link ranker failed")
                            })
                            .cloned()
                            .unwrap_or_else(|| "Ready".to_owned())
                    } else {
                        format!(
                            "{review_name}: first {} page(s) ready.",
                            preview_page_count.unwrap_or(0)
                        )
                    };
                    let document = Arc::new(document);
                    if complete {
                        completed_document = Some(Arc::clone(&document));
                    }
                    (LiquidState::Ready(document), status)
                }
                Err(error) => {
                    error_notice = Some(format!("{review_name} failed: {error}"));
                    (LiquidState::Failed(error.clone()), error)
                }
            };

            if event_is_current {
                // A preview's animation targets no longer match the final layout.
                if complete {
                    self.review_reveal = None;
                }
                self.liquid_mode2_state = next_state.0;
                if let (LiquidState::Ready(document), Some(indexes)) =
                    (&self.liquid_mode2_state, indexes)
                {
                    self.install_review_indexes(&Arc::clone(document), indexes);
                }
                self.liquid_mode2_complete = complete && completed_document.is_some();
                if self.liquid_mode2_complete {
                    self.liquid_mode2_preview_spawned = true;
                    self.liquid_mode2_full_spawned = true;
                }

                self.status = next_state.1;
                ctx.request_repaint();
            } else if let Some(tab) = event_tab_index.and_then(|index| self.tabs.get_mut(index)) {
                tab.liquid_mode2_state = next_state.0;
                tab.liquid_mode2_complete = complete && completed_document.is_some();
                if tab.liquid_mode2_complete {
                    tab.liquid_mode2_preview_spawned = true;
                    tab.liquid_mode2_full_spawned = true;
                }
                tab.status = next_state.1;
            }
            let pending_matches = self
                .pending_markdown_request
                .as_ref()
                .is_some_and(|request| {
                    request.document_epoch == event.document_epoch && request.path == event.path
                });
            if pending_matches {
                if let Some(document) = completed_document {
                    self.handle_completed_markdown_document(&document, ctx);
                } else if let Some(error) = error_notice.as_deref() {
                    self.finish_pending_markdown_fallback(error, ctx);
                }
            }
            if let Some(error) = error_notice {
                self.push_error_notice(error);
            }
        }
    }

    fn handle_find_shortcuts(&mut self, ctx: &Context) {
        if consume_command_shortcut(ctx, egui::Key::F) {
            self.focus_search(ctx);
        }
        if self.search_state.open
            && (!focused_widget_is_text_edit(ctx)
                || ctx.memory(|m| m.has_focus(egui::Id::new("lawpdf-find"))))
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.dismiss_search(ctx);
        }
    }

    fn focus_search(&mut self, ctx: &Context) {
        if self.document.is_none() {
            return;
        }
        self.search_state.open = true;
        self.search_state.focus_request = true;
        self.search_state.show_highlights = true;
        ctx.request_repaint();
    }

    fn dismiss_search(&mut self, ctx: &Context) {
        if self.search_state.close_sidebar {
            self.set_sidebar_visible(false);
        }
        if self.sidebar_tab == SidebarTab::Search {
            self.sidebar_tab = SidebarTab::Pages;
        }
        self.search_state.close_sidebar = false;
        self.search_state.split_results_open = false;
        self.search_state.open = false;
        self.search_state.show_highlights = false;
        self.search_state.focus_request = false;
        self.invalidate_search_results();
        ctx.memory_mut(|m| m.surrender_focus(egui::Id::new("lawpdf-find")));
        ctx.request_repaint();
    }

    fn invalidate_search_results(&mut self) {
        self.search_state.session = None;
        self.search_state.hits.clear();
        self.search_state.selected_hit = None;
        self.search_state.pending_step = None;
        self.search_state.pending_annotation = false;
        self.search_state.landing = false;
        self.search_state.geometry.clear();
        self.search_state.review_ranges.clear();
        self.search_state.density.clear();
        self.search_state.wrapped = false;
        self.search_state.due = None;
    }

    fn find_step(&mut self, ctx: &Context, backwards: bool) {
        if self.search_state.query.trim().is_empty() {
            return;
        }
        self.search_state.pending_step = Some(backwards);
        self.search_state.due = None;
        let Some(session) = self.search_state.session.as_ref() else {
            ctx.request_repaint();
            return;
        };
        let scope = self.find_scope();
        if session.scope != scope || session.query != self.search_state.query.trim() {
            ctx.request_repaint();
            return;
        }
        let selected = self.search_state.selected_hit;
        let hits = &self.search_state.hits;
        if hits.is_empty() {
            return;
        }
        let current = self.page_index;
        let top = self
            .visible_range_for_page(current)
            .map_or(0., |v| v.top_fraction);
        let doc = self.document.as_ref().unwrap();
        if selected.is_none()
            && scope == search_state::FindScope::Original
            && top > 0.
            && hits
                .iter()
                .any(|h| h.page_index == current && h.source == SearchSource::NativeText)
            && doc.text_chars.get(current).is_some_and(Option::is_none)
        {
            let path = doc.path.clone();
            self.request_text_chars(ctx, &path, current);
            return;
        }
        let anchor = |h: &SearchHit| {
            if scope == search_state::FindScope::Review {
                return (h.block_index.unwrap_or(0), h.match_start).cmp(&(
                    self.search_state.review_anchor.unwrap_or(0),
                    self.search_state.review_anchor_byte,
                ));
            }
            let order = h.page_index.cmp(&current);
            if order != std::cmp::Ordering::Equal {
                return order;
            }
            if let Some(rect) = self.search_hit_rects(doc, h).first() {
                let height = doc.pages[current].height.max(1.);
                return (1. - rect.bottom / height).total_cmp(&top);
            }
            std::cmp::Ordering::Equal
        };
        let (index, wrapped) = search_state::next_hit(hits.len(), selected, backwards, || {
            if backwards {
                hits.iter().rposition(|h| anchor(h).is_le())
            } else {
                hits.iter().position(|h| anchor(h).is_ge())
            }
        });
        if scope == search_state::FindScope::Original {
            // An undiscovered page can contain a nearer occurrence. Do not wrap
            // past it just because a later page's extraction finished first.
            let from = selected.map_or(current, |i| hits[i].page_index);
            let to = hits[index].page_index;
            if session.scanned.len() < doc.page_count {
                let missing = (0..doc.page_count).any(|p| {
                    let crossed = if wrapped {
                        if backwards {
                            p <= from || p >= to
                        } else {
                            p >= from || p <= to
                        }
                    } else {
                        p >= from.min(to) && p <= from.max(to)
                    };
                    crossed && !session.scanned.contains(&p)
                });
                if missing {
                    return;
                }
            }
        }
        self.select_search_hit(ctx, index);
        self.search_state.wrapped = wrapped;
    }

    fn select_search_hit(&mut self, ctx: &Context, index: usize) {
        let Some(hit) = self.search_state.hits.get(index).cloned() else {
            return;
        };
        if self.search_state.selected_hit != Some(index) {
            self.record_jump_origin();
        }
        self.search_state.selected_hit = Some(index);
        self.search_state.pending_step = None;
        self.search_state.show_highlights = true;
        self.search_state.wrapped = false;
        self.search_state.landing = true;
        self.search_state.follow_result = true;
        self.search_state.activated = None;
        self.search_state.block_landed = false;
        if hit.source != SearchSource::ReviewText {
            if hit.source == SearchSource::NativeText
                && let Some(path) = self.document.as_ref().map(|d| d.path.clone())
            {
                self.request_text_chars(ctx, &path, hit.page_index);
            }
            if self.review_pdf_split {
                self.page_index = hit.page_index;
                self.liquid_provenance_highlight.clear();
                self.pending_source_lines.clear();
            }
        }
        ctx.request_repaint();
    }

    fn add_search_highlights(&mut self, ctx: &Context) {
        let missing_pages = self.search_hit_geometry_missing_pages();
        if !missing_pages.is_empty() {
            let Some(path) = self.document.as_ref().map(|document| document.path.clone()) else {
                return;
            };
            for page_index in &missing_pages {
                self.request_text_chars(ctx, &path, *page_index);
            }
            self.search_state.pending_annotation = true;
            self.status = format!(
                "Preparing exact highlight geometry for {} page(s)...",
                missing_pages.len()
            );
            return;
        }

        let Some(document) = self.document.as_ref() else {
            return;
        };

        let preset = self.marker_preset();
        let mut added = 0usize;
        for hit in &self.search_state.hits {
            for rect in self.search_hit_rects(document, hit) {
                self.annotations.push(EditorAnnotation {
                    page_index: hit.page_index,
                    rect,
                    kind: AnnotationKind::Marker {
                        color_rgb: preset.color_rgb,
                        opacity: self.marker_opacity_for(preset),
                        style: preset.style,
                    },
                });
                added += 1;
            }
        }

        self.search_state.pending_annotation = false;
        if added > 0 {
            self.mark_annotations_changed();
        }
        self.status = format!("Added {added} highlight annotation(s)");
    }

    fn search_hit_geometry_missing_pages(&self) -> Vec<usize> {
        let Some(document) = self.document.as_ref() else {
            return Vec::new();
        };
        let mut pages = self
            .search_state
            .hits
            .iter()
            .filter(|hit| hit.source == SearchSource::NativeText)
            .filter(|hit| {
                document
                    .text_chars
                    .get(hit.page_index)
                    .is_none_or(Option::is_none)
            })
            .map(|hit| hit.page_index)
            .collect::<Vec<_>>();
        pages.sort_unstable();
        pages.dedup();
        pages
    }

    fn ocr_hit_rects(&self, hit: &SearchHit, width: f32, height: f32) -> Vec<PdfRect> {
        let Some(page) = self
            .ocr_states
            .get(hit.page_index)
            .and_then(OcrPageState::page)
        else {
            return Vec::new();
        };
        let first = page
            .words
            .partition_point(|word| word.end <= hit.match_start);
        merge_text_rects(
            page.words[first..]
                .iter()
                .take_while(|word| word.start < hit.match_end)
                .map(|word| word.page_rect(width, height)),
        )
    }

    fn search_hit_rects(&self, document: &LoadedDocument, hit: &SearchHit) -> Vec<PdfRect> {
        if hit.source == SearchSource::OcrText
            && let Some(page) = document.pages.get(hit.page_index)
        {
            return self.ocr_hit_rects(hit, page.width, page.height);
        }
        if hit.source != SearchSource::NativeText {
            return Vec::new();
        }
        let Some(text) = document.native_text.get(hit.page_index) else {
            return Vec::new();
        };
        let Some(chars) = document
            .text_chars
            .get(hit.page_index)
            .and_then(Option::as_ref)
        else {
            return Vec::new();
        };
        search_hit_rects_for_chars(text, chars, hit)
    }

    fn ensure_page_texture(
        &mut self,
        ctx: &Context,
        path: &Path,
        page_index: usize,
    ) -> Option<PageTextureView> {
        let render_scale = self
            .document
            .as_ref()
            .and_then(|document| document.pages.get(page_index))
            .map(|page| self.page_render_scale(ctx, page.width, page.height))
            .unwrap_or_else(|| self.render_scale(ctx));
        let is_current = self
            .page_textures
            .get(&page_index)
            .is_some_and(|texture| (texture.render_scale - render_scale).abs() < f32::EPSILON);

        if !is_current {
            let has_stale_texture = self.page_textures.contains_key(&page_index);
            if !has_stale_texture || !self.zoom_render_is_debounced() {
                self.request_page_render(ctx, path, page_index, render_scale);
            } else {
                ctx.request_repaint_after(ZOOM_RENDER_DEBOUNCE);
            }
        }

        let last_used = self.next_texture_access();
        self.page_textures.get_mut(&page_index).map(|texture| {
            texture.last_used = last_used;
            PageTextureView {
                texture_id: texture.texture.id(),
                fade_started: texture.fade_started,
            }
        })
    }

    // The title and sidebar are laid out before the document. Their jobs share
    // the render queue and cannot be preempted once the worker picks them up.
    fn awaiting_first_page_request(&self) -> bool {
        self.first_page_open_started.is_some()
            && self.view_mode == DocumentViewMode::Pdf
            && self.sbs_mode.is_none()
            && self.page_textures.is_empty()
            && self.pending_page_renders.is_empty()
    }

    fn ensure_thumbnail_texture(
        &mut self,
        ctx: &Context,
        path: &Path,
        page_index: usize,
        page_width: f32,
    ) -> Option<ThumbnailTextureView> {
        if self.awaiting_first_page_request() {
            return None;
        }
        let preview_scale = thumbnail_preview_scale(page_width);
        let sharp_scale = thumbnail_sharp_scale(page_width, ctx.pixels_per_point());
        match self.thumbnail_textures.get(&page_index) {
            None => {
                self.request_thumbnail_render(ctx, path, page_index, preview_scale);
            }
            Some(existing) if existing.render_scale + 0.04 < sharp_scale => {
                self.request_thumbnail_render(ctx, path, page_index, sharp_scale);
            }
            Some(_) => {}
        }

        self.thumbnail_textures
            .get(&page_index)
            .map(|texture| ThumbnailTextureView {
                texture_id: texture.texture.id(),
            })
    }

    fn render_scale(&self, ctx: &Context) -> f32 {
        let device_pixels_per_point = ctx.pixels_per_point().max(1.0);
        let raw = (self.zoom * device_pixels_per_point * 1.25).clamp(0.75, 3.25);
        ((raw * 8.0).round() / 8.0).clamp(0.75, 3.25)
    }

    fn page_render_scale(&self, ctx: &Context, page_width: f32, page_height: f32) -> f32 {
        let base_scale = self.render_scale(ctx);
        let max_texture_side = ctx.input(|input| input.max_texture_side);
        let safe_texture_side = max_texture_side.saturating_sub(16).max(256) as f32;
        let page_side = page_width.max(page_height).max(1.0);
        let max_scale = ((safe_texture_side / page_side) * 8.0).floor() / 8.0;
        base_scale.min(max_scale.max(0.25))
    }

    fn zoom_is_animating(&self) -> bool {
        (self.target_zoom - self.zoom).abs() > ZOOM_ANIMATION_EPSILON
    }

    fn request_page_render(
        &mut self,
        ctx: &Context,
        path: &Path,
        page_index: usize,
        render_scale: f32,
    ) {
        let key = PageRenderKey::new(self.document_epoch, page_index, render_scale);
        if self
            .pending_page_renders
            .get(&page_index)
            .is_some_and(|pending_key| *pending_key == key)
        {
            return;
        }
        self.pending_page_renders.insert(page_index, key);

        let request = RenderRequest::Page {
            key,
            path: path.to_path_buf(),
            zoom: self.zoom,
            render_scale,
            fast: false,
        };
        if let Err(error) = self.render_tx.send(request) {
            if self
                .pending_page_renders
                .get(&page_index)
                .is_some_and(|pending_key| *pending_key == key)
            {
                self.pending_page_renders.remove(&page_index);
            }
            if !error.is_full() {
                self.push_error_notice("PDF render worker stopped.");
            }
        } else {
            ctx.request_repaint_after(RENDER_POLL_INTERVAL);
        }
    }

    fn request_thumbnail_render(
        &mut self,
        ctx: &Context,
        path: &Path,
        page_index: usize,
        render_scale: f32,
    ) {
        let key = ThumbnailRenderKey::new(self.document_epoch, page_index, render_scale);
        if self
            .pending_thumbnail_renders
            .get(&page_index)
            .is_some_and(|pending_key| *pending_key == key)
        {
            return;
        }
        self.pending_thumbnail_renders.insert(page_index, key);

        let request = RenderRequest::Thumbnail {
            key,
            path: path.to_path_buf(),
            render_scale,
        };
        if let Err(error) = self.render_tx.send(request) {
            if self
                .pending_thumbnail_renders
                .get(&page_index)
                .is_some_and(|pending_key| *pending_key == key)
            {
                self.pending_thumbnail_renders.remove(&page_index);
            }
            if !error.is_full() {
                self.push_error_notice("PDF render worker stopped.");
            }
        } else {
            ctx.request_repaint_after(RENDER_POLL_INTERVAL);
        }
    }

    fn request_text_chars(&mut self, ctx: &Context, path: &Path, page_index: usize) {
        if self.enqueue_text_chars(path, page_index) {
            ctx.request_repaint_after(RENDER_POLL_INTERVAL);
        }
    }

    fn ensure_native_text_loaded_for_all(&mut self, ctx: &Context, status: &str) -> bool {
        let Some((path, page_count)) = self
            .document
            .as_ref()
            .map(|document| (document.path.clone(), document.page_count))
        else {
            return false;
        };

        let loaded_flags = self
            .document
            .as_ref()
            .map(|document| document.native_text_loaded.clone())
            .unwrap_or_default();
        let mut waiting = 0usize;
        let mut requested = 0usize;
        for page_index in 0..page_count {
            let is_loaded = loaded_flags.get(page_index).copied().unwrap_or(false);
            if is_loaded {
                continue;
            }
            waiting += 1;
            if self.enqueue_native_text(&path, page_index) {
                requested += 1;
            }
        }

        if waiting > 0 {
            if requested == 0
                && self.pending_native_text.is_empty()
                && self
                    .pending_markdown_request
                    .as_ref()
                    .is_some_and(|request| {
                        self.is_current_document(request.document_epoch, &request.path)
                    })
            {
                self.finish_pending_markdown_fallback("PDF text worker is unavailable", ctx);
            }
            self.status = if requested > 0 {
                format!("{status} ({requested} page(s) queued)")
            } else {
                format!("{status} ({waiting} page(s) pending)")
            };
            false
        } else {
            true
        }
    }

    fn ensure_text_chars_loaded_for_all(&mut self, ctx: &Context, status: &str) -> bool {
        let Some((path, page_count)) = self
            .document
            .as_ref()
            .map(|document| (document.path.clone(), document.page_count))
        else {
            return false;
        };

        let loaded_flags = self
            .document
            .as_ref()
            .map(|document| {
                document
                    .text_chars
                    .iter()
                    .map(Option::is_some)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut waiting = 0usize;
        let mut requested = 0usize;
        for page_index in 0..page_count {
            let is_loaded = loaded_flags.get(page_index).copied().unwrap_or(false);
            if is_loaded {
                continue;
            }
            waiting += 1;
            if self.enqueue_text_chars(&path, page_index) {
                requested += 1;
            }
        }

        if waiting > 0 {
            if requested == 0
                && self.pending_text_chars.is_empty()
                && self
                    .pending_markdown_request
                    .as_ref()
                    .is_some_and(|request| {
                        self.is_current_document(request.document_epoch, &request.path)
                    })
            {
                self.finish_pending_markdown_fallback("PDF layout worker is unavailable", ctx);
            }
            self.status = if requested > 0 {
                format!("{status} ({requested} page(s) queued)")
            } else {
                format!("{status} ({waiting} page(s) pending)")
            };
            false
        } else {
            true
        }
    }

    fn enqueue_native_text(&mut self, path: &Path, page_index: usize) -> bool {
        let should_request = self
            .document
            .as_ref()
            .and_then(|document| document.native_text_loaded.get(page_index))
            .is_some_and(|loaded| !*loaded);
        if !should_request || !self.pending_native_text.insert(page_index) {
            return false;
        }

        let request = RenderRequest::TextPageAsync {
            document_epoch: self.document_epoch,
            path: path.to_path_buf(),
            page_index,
        };
        if let Err(error) = self.render_tx.send(request) {
            self.pending_native_text.remove(&page_index);
            if !error.is_full() {
                self.push_error_notice("PDF render worker stopped.");
            }
            false
        } else {
            true
        }
    }

    fn enqueue_text_chars(&mut self, path: &Path, page_index: usize) -> bool {
        let should_request = self
            .document
            .as_ref()
            .and_then(|document| document.text_chars.get(page_index))
            .is_some_and(Option::is_none);
        if !should_request || !self.pending_text_chars.insert(page_index) {
            return false;
        }

        let request = RenderRequest::TextCharsAsync {
            document_epoch: self.document_epoch,
            path: path.to_path_buf(),
            page_index,
        };
        if let Err(error) = self.render_tx.send(request) {
            self.pending_text_chars.remove(&page_index);
            if !error.is_full() {
                self.pending_source_lines.clear();
                self.push_error_notice("PDF render worker stopped.");
            }
            false
        } else {
            true
        }
    }

    fn zoom_render_is_debounced(&self) -> bool {
        if self.zoom_is_animating() {
            return true;
        }

        self.last_zoom_change
            .is_some_and(|changed_at| changed_at.elapsed() < ZOOM_RENDER_DEBOUNCE)
    }

    fn ensure_text_chars(&mut self, page_index: usize) -> Option<&[PageTextChar]> {
        let needs_load = {
            let document = self.document.as_ref()?;
            document
                .text_chars
                .get(page_index)
                .is_some_and(Option::is_none)
        };

        if needs_load {
            if let Some(path) = self.document.as_ref().map(|document| document.path.clone()) {
                self.enqueue_text_chars(&path, page_index);
            }
            return None;
        }

        self.document
            .as_ref()?
            .text_chars
            .get(page_index)?
            .as_deref()
    }

    fn default_zoom_for_new_document(&self) -> f32 {
        zoom_for_new_document(
            self.document.as_ref().map(|_| self.target_zoom),
            &self.settings,
        )
    }

    fn zoom_for_document(&self, path: &Path) -> f32 {
        zoom_for_document(
            path,
            self.document.as_ref().map(|_| self.target_zoom),
            &self.settings,
        )
    }

    fn remember_pdf_zoom(&mut self, zoom: f32) {
        // Comparison zoom is relative to a pane, not the solo PDF.
        if self.sbs_mode.is_some() {
            return;
        }
        let zoom = normalized_pdf_zoom(zoom);
        let document_path = self.document.as_ref().map(|document| document.path.clone());
        let mut changed = false;
        if (self.settings.last_pdf_zoom - zoom).abs() > f32::EPSILON {
            self.settings.last_pdf_zoom = zoom;
            changed = true;
        }
        if let Some(path) = document_path {
            changed |= self.settings.remember_document_zoom(&path, zoom);
        }
        if !changed {
            return;
        }
        self.queue_settings_save();
    }

    /// Persist settings shortly after the last change rather than on every
    /// change. `flush_settings_if_due` runs each frame and on exit.
    fn queue_settings_save(&mut self) {
        self.settings_save_due = Some(Instant::now() + SETTINGS_SAVE_DEBOUNCE);
    }

    fn flush_settings_if_due(&mut self, ctx: &Context) {
        let Some(due) = self.settings_save_due else {
            return;
        };
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due - now);
            return;
        }
        self.flush_settings_now();
    }

    fn flush_settings_now(&mut self) {
        if self.settings_save_due.take().is_none() {
            return;
        }
        if let Err(error) = save_settings(&self.settings) {
            self.push_error_notice(format!("Could not save settings: {error}"));
        }
    }

    fn set_zoom(&mut self, zoom: f32) {
        let zoom = normalized_pdf_zoom(zoom);
        if (self.target_zoom - zoom).abs() > f32::EPSILON {
            self.target_zoom = zoom;
            self.remember_pdf_zoom(zoom);
            self.last_zoom_change = Some(Instant::now());
        }
    }

    fn fit_current_page(&mut self, viewport: Vec2, whole_page: bool) {
        if self.sbs_mode.is_some() {
            let zoom = self
                .sbs_pane_states
                .get(&self.document_epoch)
                .and_then(|s| s.viewport)
                .zip(self.sbs_layouts.get(&self.document_epoch))
                .filter(|(_, layout)| whole_page && self.page_index < layout.len())
                .map_or(1., |(v, layout)| {
                    let width = layout.display_width(v.size.x, 1.);
                    let height = layout.page(self.page_index, width).display_size.y;
                    ((v.size.y - 2. * SBS_PAGE_MARGIN) / height).min(1.)
                });
            self.set_pointer_zoom(zoom);
            if whole_page {
                self.scroll_target_page = Some(self.page_index);
            }
            return;
        }
        let Some(page) = self
            .document
            .as_ref()
            .and_then(|document| document.pages.get(self.page_index))
        else {
            return;
        };
        let zoom = fit_page_zoom(viewport, page.width, page.height, whole_page);
        if self.settings.reduce_motion {
            self.set_pointer_zoom(zoom);
        } else {
            self.set_zoom(zoom);
        }
    }

    /// Pointer-anchored wheel zoom must update geometry atomically. Animating
    /// between a current zoom and a newer target makes the anchor calculation
    /// stale on the next wheel event and produces lateral drift.
    fn set_pointer_zoom(&mut self, zoom: f32) {
        let zoom = normalized_pdf_zoom(zoom);
        if (self.zoom - zoom).abs() > f32::EPSILON || (self.target_zoom - zoom).abs() > f32::EPSILON
        {
            self.zoom = zoom;
            self.target_zoom = zoom;
            self.remember_pdf_zoom(zoom);
            self.last_zoom_change = Some(Instant::now());
        }
    }

    fn advance_zoom_animation(&mut self, ctx: &Context) {
        if self.settings.reduce_motion {
            self.zoom = self.target_zoom;
            return;
        }
        if !self.zoom_is_animating() {
            self.zoom = self.target_zoom;
            return;
        }

        let dt = ctx
            .input(|input| input.stable_dt)
            .clamp(1.0 / 240.0, 1.0 / 20.0);
        let blend = 1.0 - (-ZOOM_ANIMATION_SPEED * dt).exp();
        self.zoom += (self.target_zoom - self.zoom) * blend;

        if !self.zoom_is_animating() {
            self.zoom = self.target_zoom;
        }

        ctx.request_repaint_after(RENDER_POLL_INTERVAL);
    }

    fn go_to_page(&mut self, page_index: usize) {
        let Some(document) = self.document.as_ref() else {
            return;
        };

        self.pending_source_lines.clear();
        self.liquid_provenance_highlight.clear();
        self.pending_resume_fraction = None;
        if let Some(state) = self.sbs_pane_states.get_mut(&self.document_epoch) {
            state.destination_fraction = None;
        }
        self.page_index = page_index.min(document.page_count.saturating_sub(1));
        self.scroll_target_page = Some(self.page_index);
        self.thumbnail_scroll_target = Some(self.page_index);
        let review = match self.view_mode {
            DocumentViewMode::Liquid => &self.liquid_state,
            DocumentViewMode::LiquidMode2 => &self.liquid_mode2_state,
            DocumentViewMode::Pdf => return,
        };
        if let LiquidState::Ready(review) = review
            && let Some(block) = review_reveal::first_block_on_page(review, self.page_index)
        {
            self.liquid_scroll_to_block = Some(block);
            self.liquid_scroll_instant = self.settings.reduce_motion;
        }
    }

    fn visible_range_for_page(&self, page_index: usize) -> Option<VisiblePageRange> {
        self.visible_page_ranges
            .iter()
            .copied()
            .find(|range| range.page_index == page_index)
    }

    fn marker_preset(&self) -> MarkerPreset {
        MARKER_PRESETS[self.marker_preset_index.min(MARKER_PRESETS.len() - 1)]
    }

    fn choose_marker_preset(&mut self, index: usize) {
        let index = index.min(MARKER_PRESETS.len() - 1);
        if self.active_tool == Tool::Marker && self.marker_preset_index == index {
            self.active_tool = Tool::Select;
            self.status = "Selection tool active.".to_owned();
            return;
        }
        self.selection_state.pending_copy = None;
        self.marker_preset_index = index;
        self.active_tool = Tool::Marker;
        let preset = self.marker_preset();
        if self.view_mode == DocumentViewMode::Pdf
            && (self.selection_state.text.is_some() || self.selection_state.pending_select_all)
        {
            self.mark_selection_when_ready(preset);
        } else {
            self.status = format!("Marker set to {}", preset.label);
        }
    }

    fn mark_selection_when_ready(&mut self, preset: MarkerPreset) {
        if self.selection_state.text.is_none() {
            if self.selection_state.pending_select_all {
                self.selection_state.pending_mark = Some(preset);
                self.status = "Preparing selected text for highlighting…".to_owned();
            }
            return;
        }
        if self.selected_text().is_some() {
            self.mark_selection(preset);
        } else {
            self.selection_state.pending_mark = Some(preset);
            self.status = "Preparing selected text for highlighting…".to_owned();
        }
    }

    fn finish_pending_mark(&mut self) {
        if !self.selection_state.pending_select_all && self.selection_state.text.is_none() {
            self.selection_state.pending_mark = None;
            return;
        }
        if let Some(preset) = self.selection_state.pending_mark
            && self.selected_text().is_some()
        {
            self.selection_state.pending_mark = None;
            self.mark_selection(preset);
        }
    }

    fn marker_opacity_for(&self, preset: MarkerPreset) -> f32 {
        match preset.style {
            MarkerStyle::Highlight => self.marker_opacity,
            MarkerStyle::Underline => preset.opacity,
        }
    }

    fn add_text_box_annotation(&mut self, page_index: usize, rect: PdfRect) {
        let annotation_index = self.annotations.len();
        self.annotations.push(EditorAnnotation {
            page_index,
            rect,
            kind: AnnotationKind::TextBox {
                text: self.text_box_text.trim().to_owned(),
                font_size: 12.0,
                color_rgb: [0.05, 0.05, 0.05],
            },
        });
        self.mark_annotations_changed();
        self.start_text_box_edit(annotation_index);
        self.status = "Text box added. Type in the box.".to_owned();
    }

    fn add_comment_annotation(
        &mut self,
        ctx: &Context,
        page_index: usize,
        anchor_pdf: (f32, f32),
        page_width: f32,
        page_height: f32,
    ) {
        if self.settings.comment_author_name.trim().is_empty() {
            self.comments_ui.pending_comment = Some((
                self.document_epoch,
                page_index,
                anchor_pdf,
                page_width,
                page_height,
            ));
            self.open_comment_profile();
            return;
        }
        if let Err(error) = self.ensure_comment_author_id() {
            self.push_error_notice(error);
            return;
        }
        let color =
            crate::comments::author_color(&format!("id:{}", self.settings.comment_author_id));
        let now = comment_timestamp();
        let annotation_index = self.annotations.len();
        // Alternate margins so stacked comments don't pile onto one side.
        let comments_on_page = self
            .annotations
            .iter()
            .filter(|annotation| {
                annotation.page_index == page_index
                    && matches!(annotation.kind, AnnotationKind::Comment { .. })
            })
            .count();
        let side = if comments_on_page % 2 == 0 {
            CommentSide::Right
        } else {
            CommentSide::Left
        };
        self.annotations.push(EditorAnnotation {
            page_index,
            rect: comment_card_rect(page_height, page_width, anchor_pdf, side),
            kind: AnnotationKind::Comment {
                id: new_comment_id(),
                text: String::new(),
                author: self.settings.comment_author_name.clone(),
                author_id: self.settings.comment_author_id.clone(),
                color_rgb: color,
                created_at: now.clone(),
                updated_at: now,
                anchor: anchor_pdf,
            },
        });
        self.start_comment_edit(annotation_index);
        self.schedule_annotation_autosave_now(ctx);
        self.status = "Comment added.".to_owned();
    }

    fn select_comment(&mut self, annotation_index: usize) {
        self.clear_text_box_selection();
        self.selected_comment = Some(annotation_index);
        self.clear_text_selection();
    }

    fn start_comment_edit(&mut self, annotation_index: usize) {
        self.select_comment(annotation_index);
        self.editing_comment = Some(annotation_index);
        self.comment_focus_request = Some(annotation_index);
    }

    fn finish_comment_edit(&mut self) {
        self.editing_comment = None;
        self.comment_focus_request = None;
        self.status = "Comment updated.".to_owned();
    }

    fn clear_comment_selection(&mut self) {
        self.selected_comment = None;
        self.editing_comment = None;
        self.comment_focus_request = None;
        self.comment_action_rect = None;
        self.comment_drag = None;
    }

    fn delete_comment(&mut self, ctx: &Context, annotation_index: usize) {
        if annotation_index >= self.annotations.len()
            || !matches!(
                self.annotations[annotation_index].kind,
                AnnotationKind::Comment { .. }
            )
        {
            return;
        }

        self.annotations.remove(annotation_index);
        self.clear_comment_selection();
        self.clear_text_box_selection();
        self.schedule_annotation_autosave_now(ctx);
        self.status = "Comment deleted.".to_owned();
    }

    fn select_text_box(&mut self, annotation_index: usize) {
        self.clear_comment_selection();
        self.selected_text_box = Some(annotation_index);
        self.clear_text_selection();
    }

    fn start_text_box_edit(&mut self, annotation_index: usize) {
        self.select_text_box(annotation_index);
        self.editing_text_box = Some(annotation_index);
        self.text_box_focus_request = Some(annotation_index);
        self.status = "Editing text box.".to_owned();
    }

    fn finish_text_box_edit(&mut self) {
        self.editing_text_box = None;
        self.text_box_focus_request = None;
        self.status = "Text box updated.".to_owned();
    }

    fn clear_text_box_selection(&mut self) {
        self.selected_text_box = None;
        self.editing_text_box = None;
        self.text_box_focus_request = None;
        self.text_box_action_rect = None;
        self.text_box_drag = None;
    }

    fn delete_selected_text_box(&mut self) {
        if let Some(annotation_index) = self.selected_text_box {
            self.delete_text_box(annotation_index);
        }
    }

    fn delete_text_box(&mut self, annotation_index: usize) {
        if annotation_index >= self.annotations.len()
            || !matches!(
                self.annotations[annotation_index].kind,
                AnnotationKind::TextBox { .. }
            )
        {
            return;
        }

        self.annotations.remove(annotation_index);
        self.mark_annotations_changed();
        self.clear_text_box_selection();
        self.status = "Text box deleted.".to_owned();
    }

    #[cfg(target_os = "macos")]
    fn draw_default_reader_prompt(&mut self, ctx: &Context) {
        if !self.show_default_reader_prompt {
            return;
        }

        egui::Window::new("Make LawPDF your default?")
            .anchor(Align2::RIGHT_TOP, [-16.0, 150.0])
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(self.app_palette().bar)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(14, 12)),
            )
            .show(ctx, |ui| {
                ui.set_max_width(300.0);
                ui.label(RichText::new("Make LawPDF your default PDF reader?").strong());
                ui.label(
                    RichText::new("You can change this later from the toolbar or Finder.")
                        .small()
                        .color(self.app_palette().muted),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("Make default").clicked() {
                        match set_macos_default_pdf_reader() {
                            Ok(()) => {
                                self.show_default_reader_prompt = false;
                                self.status =
                                    "LawPDF is now the default PDF reader on macOS.".to_owned();
                            }
                            Err(error) => self.push_error_notice(format!(
                                "Could not make LawPDF the default PDF reader: {error}"
                            )),
                        }
                    }
                    if ui.button("Not now").clicked() {
                        self.show_default_reader_prompt = false;
                        self.settings.macos_default_reader_prompt_dismissed = true;
                        if let Err(error) = save_settings(&self.settings) {
                            self.push_error_notice(error);
                        }
                    }
                });
            });
    }

    #[cfg(not(target_os = "macos"))]
    fn draw_default_reader_prompt(&mut self, _ctx: &Context) {}

    fn draw_side_panel(&mut self, ctx: &Context) {
        egui::SidePanel::left("side_panel")
            .resizable(true)
            .default_width(292.0)
            .width_range(248.0..=430.0)
            .frame(
                egui::Frame::NONE
                    .fill(self.app_palette().panel)
                    .inner_margin(Margin::symmetric(10, 10))
                    .stroke(Stroke::new(1.0_f32, self.app_palette().rule)),
            )
            .show(ctx, |ui| {
                if self.sbs_mode.is_some() {
                    self.draw_search_tab(ui);
                    return;
                }
                ui.horizontal(|ui| {
                    for tab in SidebarTab::ALL {
                        if ui
                            .selectable_label(self.sidebar_tab == tab, tab.label())
                            .clicked()
                        {
                            self.sidebar_tab = tab;
                            if tab == SidebarTab::Search {
                                self.focus_search(ctx);
                            }
                            if tab == SidebarTab::Pages {
                                self.thumbnail_scroll_target = Some(self.page_index);
                            }
                        }
                    }
                });
                ui.add_space(8.0);

                match self.sidebar_tab {
                    SidebarTab::Pages => self.draw_pages_tab(ui, ctx),
                    SidebarTab::Outline => self.draw_outline_tab(ui),
                    SidebarTab::Search => self.draw_search_tab(ui),
                    SidebarTab::Chat => self.draw_chat_tab(ui),
                    SidebarTab::Notes => self.draw_notes_tab(ui),
                }
            });
    }

    fn update_review_active_heading(&mut self, clip: Rect) {
        let threshold = clip.top() + 56.0;
        let mut current = None;
        for (index, rect) in &self.review_heading_screen_rects {
            if rect.top() <= threshold {
                current = Some(*index);
            }
        }
        self.review_active_heading = current.or_else(|| {
            self.review_heading_screen_rects
                .first()
                .map(|(index, _)| *index)
        });
    }

    fn draw_outline_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Contents");
        ui.add_space(4.0);

        if self.view_mode == DocumentViewMode::Pdf {
            if let Some(outline) = self.pdf_outlines.get(&self.document_epoch).cloned() {
                if outline.is_empty() {
                    ui.label(
                        RichText::new(
                            "This PDF has no bookmarks. Open Review Mode to build a contents list.",
                        )
                        .color(self.app_palette().muted),
                    );
                    return;
                }
                let mut target = None;
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for item in outline.iter() {
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(14.0 * item.level.min(8) as f32);
                            let button = egui::Button::new(RichText::new(&item.title).size(13.0))
                                .frame(false)
                                .wrap();
                            if ui.add_enabled(item.page_index.is_some(), button).clicked() {
                                target = item.page_index.map(|page| (page, item.page_fraction));
                            }
                        });
                    }
                });
                if let Some((page, fraction)) = target {
                    self.jump_to_pdf_destination(page, fraction);
                }
            } else if self.failed_pdf_navigation.contains(&self.document_epoch) {
                ui.label(RichText::new("Could not load PDF bookmarks.").color(self.app_palette().muted));
                if ui.button("Retry").clicked() {
                    self.request_document_links();
                }
            } else {
                ui.label(RichText::new("Loading PDF bookmarks…").color(self.app_palette().muted));
            }
            return;
        }

        // The sidebar and masthead must share the same index. Rebuilding the
        // outline on each split-view frame costs more than drawing the text.
        let state = match self.view_mode {
            DocumentViewMode::Liquid => &self.liquid_state,
            _ => &self.liquid_mode2_state,
        };
        let ready = if let LiquidState::Ready(document) = state {
            let document = Arc::clone(document);
            self.refresh_review_derived(&document);
            Some((
                document.title.clone(),
                Arc::clone(&self.review_derived.outline),
            ))
        } else {
            None
        };

        let Some((title, outline)) = ready else {
            if matches!(
                self.view_mode,
                DocumentViewMode::Liquid | DocumentViewMode::LiquidMode2
            ) {
                motion::busy(ui, self.settings.reduce_motion);
                ui.label(RichText::new("Finding sections...").color(self.app_palette().muted));
            } else {
                ui.label(
                    RichText::new("Open Review Mode to build a clickable contents list.")
                        .color(self.app_palette().muted),
                );
            }
            return;
        };

        ui.label(RichText::new(title).strong());
        ui.add_space(7.0);
        if outline.is_empty() {
            ui.label(RichText::new("No section headings detected.").color(self.app_palette().muted));
            return;
        }

        let mut clicked_target = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for item in outline.iter() {
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(14.0 * item.level.saturating_sub(1) as f32);
                    let response = ui
                        .add(
                            egui::Label::new(
                                RichText::new(&item.text)
                                    .size(if item.level == 1 { 13.0 } else { 12.0 })
                                    .strong()
                                    .color(if item.level == 1 { self.app_palette().ink } else { self.app_palette().muted }),
                            )
                            .wrap()
                            .sense(Sense::click()),
                        )
                        .on_hover_text("Jump to this section")
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if response.clicked() {
                        clicked_target = Some(item.block_index);
                    }
                });
                ui.add_space(3.0);
            }
        });
        if let Some(block_index) = clicked_target {
            self.jump_to_review_block(block_index);
        }
    }

    fn draw_search_tab(&mut self, ui: &mut egui::Ui) {
        let has_document = self.document.is_some();

        ui.horizontal(|ui| {
            if ui.small_button("Edit query").clicked() {
                self.focus_search(ui.ctx());
            }
            ui.checkbox(&mut self.search_state.show_highlights, "Show hits");
            if ui
                .add_enabled(
                    has_document
                        && self.sbs_mode.is_none()
                        && self.search_state.hits.iter().any(|h| {
                            h.source == SearchSource::NativeText
                                || (h.source == SearchSource::OcrText
                                    && self
                                        .ocr_states
                                        .get(h.page_index)
                                        .and_then(OcrPageState::page)
                                        .is_some_and(|p| !p.words.is_empty()))
                        }),
                    egui::Button::new("Annotate"),
                )
                .on_hover_text(
                    "Highlight matches on the PDF. OCR matches highlight the recognized words.",
                )
                .on_disabled_hover_text("Open Solo to annotate a PDF with located matches.")
                .clicked()
            {
                self.add_search_highlights(ui.ctx());
            }
        });
        ui.label(RichText::new(self.find_progress()).color(self.app_palette().muted));
        let row_height = 52.;
        let chosen = self.search_state.selected_hit;
        let mut clicked = None;
        let mut list = egui::ScrollArea::vertical()
            .id_salt("find-results")
            .max_height(280.);
        if let Some(index) = chosen
            && std::mem::take(&mut self.search_state.follow_result)
        {
            list = list
                .vertical_scroll_offset(index as f32 * (row_height + ui.spacing().item_spacing.y));
        }
        list.show_rows(ui, row_height, self.search_state.hits.len(), |ui, rows| {
            for i in rows {
                let hit = &self.search_state.hits[i];
                let active = chosen == Some(i);
                let (rect, response) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), row_height),
                    Sense::click(),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Button,
                        true,
                        active,
                        format!(
                            "Page {}, {}: {}",
                            hit.page_index + 1,
                            hit.source.label(),
                            hit.snippet
                        ),
                    )
                });
                if active || response.hovered() {
                    ui.painter().rect_filled(
                        rect,
                        3.,
                        if active && ui.visuals().dark_mode {
                            self.app_palette().hover
                        } else if active {
                            Color32::from_rgb(234, 222, 199)
                        } else {
                            self.app_palette().bar
                        },
                    );
                }
                if active {
                    ui.painter().vline(
                        rect.left() + 1.,
                        rect.y_range(),
                        Stroke::new(2.0_f32, self.app_palette().accent),
                    );
                }
                let at = rect.left_top() + Vec2::new(7., 2.);
                ui.painter().text(
                    at,
                    Align2::LEFT_TOP,
                    format!("PAGE {}   ·   {}", hit.page_index + 1, hit.source.label()),
                    FontId::proportional(10.),
                    self.app_palette().muted,
                );
                let mut job = LayoutJob::default();
                job.wrap.max_width = (rect.width() - 14.).max(12.);
                job.wrap.max_rows = 2;
                let fmt = TextFormat {
                    font_id: FontId::proportional(13.),
                    color: self.app_palette().ink,
                    ..Default::default()
                };
                job.append(&hit.snippet[..hit.snippet_match.start], 0., fmt.clone());
                job.append(
                    &hit.snippet[hit.snippet_match.clone()],
                    0.,
                    TextFormat {
                        font_id: chrome::masthead_font(13.),
                        ..fmt.clone()
                    },
                );
                job.append(&hit.snippet[hit.snippet_match.end..], 0., fmt);
                let galley = bidi::layout(ui, job);
                ui.painter()
                    .with_clip_rect(rect.intersect(ui.clip_rect()))
                    .galley(at + Vec2::new(0., 14.), galley, self.app_palette().ink);
                if response
                    .on_hover_text(crate::hebrew::visual_line(&hit.snippet).as_ref())
                    .clicked()
                {
                    clicked = Some(i);
                }
            }
        });
        if let Some(i) = clicked {
            self.select_search_hit(ui.ctx(), i);
            ui.memory_mut(|m| m.request_focus(egui::Id::new("lawpdf-find")));
        }
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        let ocr_active = self.ocr_is_active();
        self.ocr_language_control(ui);
        self.draw_local_ocr_button(ui, "Run OCR");
        if ui
            .add_enabled(has_document && !ocr_active, egui::Button::new("OCR PDF"))
            .on_hover_text(LOCAL_OCR_SAVE_HOVER)
            .clicked()
        {
            self.start_local_ocr_save();
        }
        if ui
            .add_enabled(
                has_document && !ocr_active,
                egui::Button::new("Cloud OCR PDF"),
            )
            .on_hover_text(CLOUD_OCR_SAVE_HOVER)
            .clicked()
        {
            self.start_openrouter_ocr_save();
        }
        self.draw_ocr_status(ui);
    }

    fn draw_notes_tab(&mut self, ui: &mut egui::Ui) {
        self.draw_annotation_list(ui);
        ui.add_space(8.0);
        ui.separator();
        egui::CollapsingHeader::new("Tools").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for tool in Tool::ALL {
                    ui.selectable_value(&mut self.active_tool, tool, tool.label());
                }
            });
            ui.add_space(8.0);
            ui.label("Marker opacity");
            ui.add(egui::Slider::new(&mut self.marker_opacity, 0.1..=0.9));
            ui.add_space(8.0);
            ui.label("Comment color");
            ui.horizontal(|ui| {
                for (index, preset) in COMMENT_COLOR_PRESETS.iter().enumerate() {
                    let selected = self.comment_color_index == index;
                    let stroke = if selected {
                        Stroke::new(2.0_f32, Color32::from_rgb(72, 48, 26))
                    } else {
                        Stroke::new(1.0_f32, Color32::from_rgb(210, 200, 184))
                    };
                    let response = ui
                        .add(
                            egui::Button::new("")
                                .fill(color_from_rgb(preset.color_rgb, 235))
                                .stroke(stroke)
                                .min_size(Vec2::splat(20.0)),
                        )
                        .on_hover_text(preset.label);
                    accessibility::name_color_choice(&response, preset.label, selected);
                    if response.clicked() {
                        self.comment_color_index = index;
                    }
                }
            });
            ui.add_space(8.0);
            ui.label("Text box");
            ui.add(
                egui::TextEdit::multiline(&mut self.text_box_text)
                    .desired_rows(3)
                    .lock_focus(true),
            );
            ui.add_space(8.0);
            ui.label("Signer");
            ui.text_edit_singleline(&mut self.signer_name);
        });
        if let Some(document) = self.document.as_ref() {
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!(
                    "{} page(s) · {} annotation(s)",
                    document.page_count,
                    self.annotations.len()
                ))
                .color(self.app_palette().muted),
            );
        }
    }

    fn draw_ocr_status(&self, ui: &mut egui::Ui) {
        if self.ocr_states.is_empty() {
            ui.label("OCR idle");
            return;
        }

        let total = self.ocr_states.len();
        let (mut done, mut empty, mut running, mut queued, mut failed) = (0, 0, 0, 0, 0);
        for state in &self.ocr_states {
            match state {
                OcrPageState::Done(page) if !page.trim().is_empty() => done += 1,
                OcrPageState::Done(_) | OcrPageState::Empty => empty += 1,
                OcrPageState::Running => running += 1,
                OcrPageState::Pending => queued += 1,
                OcrPageState::Failed(_) => failed += 1,
                OcrPageState::Idle => {}
            }
        }
        let completed = done + failed + empty;
        if completed + running + queued == 0 {
            ui.label("OCR idle");
            return;
        }
        let progress = completed as f32 / total.max(1) as f32;
        let eta = if running > 0 || queued > 0 {
            self.ocr_eta_label(completed, total)
        } else if failed > 0 {
            "retry failed pages".to_owned()
        } else if done == 0 && empty > 0 {
            "no text found".to_owned()
        } else if self.ocr_progress.is_some() {
            "finishing…".to_owned()
        } else if completed >= total {
            "complete".to_owned()
        } else {
            "cached".to_owned()
        };

        ui.add(
            egui::ProgressBar::new(progress)
                .desired_width(ui.available_width())
                .show_percentage()
                .text(format!("{completed}/{total} pages - {eta}")),
        );
        ui.label(
            RichText::new(format!(
                "{done} with text, {empty} without text, {running} running, {queued} queued, {failed} failed"
            ))
            .color(self.app_palette().muted),
        );

        if let Some(state) = self.ocr_states.get(self.page_index) {
            ui.label(format!("Current page: {}", state.label()));
        }

        let completed_pages = self
            .ocr_states
            .iter()
            .enumerate()
            .filter_map(|(page_index, state)| state.text().map(|text| (page_index, text)))
            .rev()
            .take(8)
            .collect::<Vec<_>>();
        if completed_pages.is_empty() {
            return;
        }

        ui.add_space(8.0);
        ui.label(RichText::new("Recognized text").strong().color(self.app_palette().ink));
        egui::ScrollArea::vertical()
            .max_height(220.0)
            .show(ui, |ui| {
                for (page_index, text) in completed_pages.iter().rev() {
                    ui.collapsing(
                        format!("Page {} - {} chars", page_index + 1, text.chars().count()),
                        |ui| {
                            let job = LayoutJob::simple(
                                text_preview(text, 900),
                                FontId::proportional(13.),
                                self.app_palette().ink,
                                ui.available_width(),
                            );
                            ui.add(egui::Label::new(bidi::layout(ui, job)).wrap());
                        },
                    );
                }
            });
    }

    fn push_notice(&mut self, message: impl Into<String>, severity: NoticeSeverity) {
        enqueue_notice(&mut self.notices, Notice::new(message, severity));
    }

    fn push_error_notice(&mut self, message: impl Into<String>) {
        self.push_notice(message, NoticeSeverity::Error);
    }

    fn push_info_notice(&mut self, message: impl Into<String>) {
        self.push_notice(message, NoticeSeverity::Info);
    }

    fn push_warning_notice(&mut self, message: impl Into<String>) {
        self.push_notice(message, NoticeSeverity::Warning);
    }

    fn push_retry_open_notice(
        &mut self,
        message: impl Into<String>,
        path: PathBuf,
        activate: bool,
    ) {
        let mut notice = Notice::new(message, NoticeSeverity::Error);
        notice.action = Some(NoticeAction::RetryOpen { path, activate });
        enqueue_notice(&mut self.notices, notice);
    }

    fn push_retry_save_notice(&mut self, message: impl Into<String>, epoch: u64, path: PathBuf) {
        let mut notice = Notice::new(message, NoticeSeverity::Error);
        notice.action = Some(NoticeAction::RetrySave { epoch, path });
        enqueue_notice(&mut self.notices, notice);
    }

    fn draw_notices(&mut self, ctx: &Context) {
        let now = Instant::now();
        prune_notices_at(&mut self.notices, now);
        if self.notices.is_empty() {
            return;
        }

        let reduce_motion = self.settings.reduce_motion;
        let notices = self.notices.iter().cloned().collect::<Vec<_>>();
        let mut dismiss = None;
        let mut requested_action = None;
        let mut hovered = vec![false; notices.len()];
        let entrance = notices.last().map_or(1.0, |notice| {
            if reduce_motion {
                1.0
            } else {
                motion::ease_out_cubic(
                    now.saturating_duration_since(notice.created_at)
                        .as_secs_f32()
                        / motion::SURFACE_SECONDS,
                )
            }
        });
        egui::Area::new(egui::Id::new("general_notices"))
            .order(egui::Order::Foreground)
            .anchor(
                Align2::RIGHT_BOTTOM,
                Vec2::new(-24.0, -56.0 + 12.0 * (1.0 - entrance)),
            )
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    for (index, notice) in notices.iter().enumerate().rev() {
                        let visibility = notice.visibility_at(now, reduce_motion);
                        let accent = match (ctx.theme(), notice.severity) {
                            (egui::Theme::Dark, NoticeSeverity::Info) => Color32::from_rgb(150, 198, 226),
                            (egui::Theme::Dark, NoticeSeverity::Warning) => Color32::from_rgb(237, 190, 115),
                            (egui::Theme::Dark, NoticeSeverity::Error) => Color32::from_rgb(245, 156, 150),
                            (_, NoticeSeverity::Info) => Color32::from_rgb(55, 104, 137),
                            (_, NoticeSeverity::Warning) => Color32::from_rgb(166, 105, 24),
                            (_, NoticeSeverity::Error) => Color32::from_rgb(164, 54, 54),
                        };
                        let response = ui
                            .scope(|ui| {
                                ui.multiply_opacity(visibility);
                                egui::Frame::NONE
                                    .fill(self.app_palette().bar)
                                    .stroke(Stroke::new(1.0_f32, accent))
                                    .corner_radius(8)
                                    .inner_margin(Margin::symmetric(14, 10))
                                    .show(ui, |ui| {
                                        ui.set_width(360.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(match notice.severity {
                                                    NoticeSeverity::Info => "i",
                                                    NoticeSeverity::Warning => "⚠",
                                                    NoticeSeverity::Error => "!",
                                                })
                                                .strong()
                                                .color(accent),
                                            );
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&notice.message)
                                                        .color(self.app_palette().ink)
                                                        .size(13.5),
                                                )
                                                .wrap(),
                                            );
                                            if ui
                                                .small_button(RichText::new("x").color(self.app_palette().muted))
                                                .on_hover_text("Dismiss")
                                                .clicked()
                                            {
                                                dismiss = Some(index);
                                            }
                                        });
                                        if let Some(action) = &notice.action {
                                            ui.add_space(4.0);
                                            let label = match action {
                                                NoticeAction::RetryOpen { .. } => "Retry opening",
                                                NoticeAction::RetrySave { .. } => "Retry saving",
                                            };
                                            if ui.small_button(label).clicked() {
                                                requested_action = Some((index, action.clone()));
                                            }
                                        }
                                    })
                                    .response
                            })
                            .inner;
                        // Egui keeps the last interaction position for a frame
                        // after PointerGone; only pause for a live pointer in the
                        // focused window.
                        hovered[index] = ctx
                            .input(|input| input.focused && input.pointer.hover_pos().is_some())
                            && ui.rect_contains_pointer(response.rect);
                        ui.add_space(6.0);
                    }
                });
            });

        for (notice, is_hovered) in self.notices.iter_mut().zip(hovered) {
            let hover_changed = is_hovered != notice.hovered_at.is_some();
            notice.set_hovered_at(is_hovered, now);
            if hover_changed && notice.severity == NoticeSeverity::Info && !reduce_motion {
                ctx.request_repaint();
            }
        }
        if let Some((index, action)) = requested_action {
            self.notices.remove(index);
            match action {
                NoticeAction::RetryOpen { path, activate } => {
                    if activate || self.tabs.is_empty() {
                        self.startup_error = None;
                    }
                    self.request_document_open(path, ctx, activate);
                }
                NoticeAction::RetrySave { epoch, path } => {
                    self.retry_annotation_save(epoch, path, ctx);
                }
            }
        } else if let Some(index) = dismiss {
            self.notices.remove(index);
        }
        for notice in &self.notices {
            if let Some(delay) = notice.repaint_after(now, reduce_motion) {
                ctx.request_repaint_after(delay);
            }
        }
    }

    fn draw_update_notice(&mut self, ctx: &Context) {
        let Some(notice) = self.update_ui.notice.clone() else {
            return;
        };
        if notice.is_expired() {
            return;
        }

        let mut dismiss = false;
        let mut restart = false;
        egui::Area::new(egui::Id::new("update_notice"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-24.0, 24.0))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(self.app_palette().bar)
                    .stroke(Stroke::new(1.0_f32, self.app_palette().rule))
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_width(330.0);
                        ui.horizontal(|ui| {
                            if matches!(notice.kind, UpdateNoticeKind::Working) {
                                motion::busy(ui, self.settings.reduce_motion);
                            } else {
                                let (symbol, color) = match notice.kind {
                                    UpdateNoticeKind::Success => {
                                        ("✓", if ui.visuals().dark_mode { Color32::from_rgb(147, 218, 165) } else { Color32::from_rgb(45, 118, 73) })
                                    }
                                    UpdateNoticeKind::Error => {
                                        ("!", ui.visuals().error_fg_color)
                                    }
                                    UpdateNoticeKind::Working => unreachable!(),
                                };
                                ui.label(RichText::new(symbol).strong().color(color));
                            }
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&notice.message)
                                        .strong()
                                        .size(15.0)
                                        .color(self.app_palette().ink),
                                )
                                .wrap(),
                            );
                            if !matches!(notice.kind, UpdateNoticeKind::Working)
                                && !matches!(self.update_ui.state, UpdateUiState::Ready)
                                && ui
                                    .small_button(RichText::new("x").color(self.app_palette().muted))
                                    .on_hover_text("Dismiss")
                                    .clicked()
                            {
                                dismiss = true;
                            }
                        });
                        if matches!(self.update_ui.state, UpdateUiState::Downloading)
                            && let Some((downloaded, Some(total))) =
                                self.update_ui.download_progress
                            && total > 0
                        {
                            ui.add_space(6.0);
                            ui.add(
                                egui::ProgressBar::new(downloaded as f32 / total as f32)
                                    .desired_width(298.0),
                            );
                        }
                        if self.update_ui.manual_download_version.is_some() {
                            ui.hyperlink_to("Download from GitHub", updater::RELEASES_PAGE);
                        }
                        if matches!(self.update_ui.state, UpdateUiState::Ready)
                            && self.update_ui.pending.is_some()
                        {
                            ui.add_space(8.0);
                            if ui.button("Restart to install").clicked() {
                                restart = true;
                            }
                        }
                    });
            });

        if restart {
            if let Some(pending) = self.update_ui.pending.clone() {
                self.install_ready_update(pending, ctx);
            }
        }
        if dismiss {
            self.update_ui.notice = None;
        }
    }

    fn draw_liquid_status_popover(&mut self, ctx: &Context) {
        if self.document.is_none() || self.view_mode != DocumentViewMode::Pdf {
            return;
        }

        let state = self.liquid_state.clone();
        let should_show = matches!(state, LiquidState::PreparingText | LiquidState::Preparing)
            || (!self.liquid_notice_dismissed
                && matches!(state, LiquidState::Ready(_) | LiquidState::Failed(_)));
        if !should_show {
            return;
        }

        let mut open_liquid = false;
        let mut retry = false;
        let mut dismiss = false;
        egui::Area::new(egui::Id::new("liquid_status_popover"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-24.0, 118.0))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(self.app_palette().bar)
                    .stroke(Stroke::new(1.0_f32, self.app_palette().rule))
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(310.0);
                        match state {
                            LiquidState::PreparingText => {
                                ui.horizontal(|ui| {
                                    motion::busy(ui, self.settings.reduce_motion);
                                    ui.label(RichText::new("Preparing PDF Text").strong());
                                });
                                ui.add_space(8.0);
                                ui.add(
                                    egui::ProgressBar::new(0.30)
                                        .animate(true)
                                        .desired_width(286.0)
                                        .text("Loading page text..."),
                                );
                                ui.label(
                                    RichText::new("The LLM request has not been sent yet.")
                                        .color(self.app_palette().muted)
                                        .size(13.0),
                                );
                            }
                            LiquidState::Preparing => {
                                ui.horizontal(|ui| {
                                    motion::busy(ui, self.settings.reduce_motion);
                                    ui.label(RichText::new("Preparing Review Mode").strong());
                                });
                                ui.add_space(8.0);
                                ui.add(
                                    egui::ProgressBar::new(0.55)
                                        .animate(true)
                                        .desired_width(286.0)
                                        .text("LLM layout running..."),
                                );
                                ui.label(
                                    RichText::new("You can keep reading the PDF.")
                                        .color(self.app_palette().muted)
                                        .size(13.0),
                                );
                            }
                            LiquidState::Ready(document) => {
                                let engine =
                                    document.llm_provider.as_deref().unwrap_or_else(|| {
                                        if document.llm_used {
                                            "LLM"
                                        } else {
                                            "local fallback"
                                        }
                                    });
                                ui.label(RichText::new("Review Mode Ready").strong().color(self.app_palette().ink));
                                ui.label(
                                    RichText::new(format!("Prepared with {engine}."))
                                        .color(self.app_palette().muted)
                                        .size(13.0),
                                );
                                if let Some(warning) = document.warnings.first() {
                                    ui.label(
                                        RichText::new(text_preview(warning, 160))
                                            .color(ui.visuals().warn_fg_color)
                                            .size(12.5),
                                    );
                                }
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if ui.button("Open").clicked() {
                                        open_liquid = true;
                                    }
                                    if ui.button("Hide").clicked() {
                                        dismiss = true;
                                    }
                                });
                            }
                            LiquidState::Failed(error) => {
                                ui.label(
                                    RichText::new("Review Mode Failed")
                                        .strong()
                                        .color(ui.visuals().error_fg_color),
                                );
                                ui.label(
                                    RichText::new(text_preview(&error, 180))
                                        .color(self.app_palette().muted)
                                        .size(12.5),
                                );
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if ui.button("Retry").clicked() {
                                        retry = true;
                                    }
                                    if ui.button("Hide").clicked() {
                                        dismiss = true;
                                    }
                                });
                            }
                            LiquidState::Idle => {}
                        }
                    });
            });

        if open_liquid {
            self.set_view_mode(DocumentViewMode::Liquid, ctx);
        }
        if retry {
            self.liquid_state = LiquidState::Idle;
            self.liquid_notice_dismissed = false;
            self.ensure_liquid_started(ctx);
        }
        if dismiss {
            self.liquid_notice_dismissed = true;
        }
    }

    fn draw_empty_state(&mut self, ui: &mut egui::Ui, ctx: &Context) {
        let available = ui.available_rect_before_wrap();
        let has_recent = !self.settings.recent_documents.is_empty();
        let card_height = if has_recent { 142.0 } else { 260.0 };
        let center = if has_recent {
            Pos2::new(
                available.center().x,
                available.top() + card_height * 0.5 + 14.0,
            )
        } else {
            available.center()
        };
        let drop_rect =
            Rect::from_center_size(center, Vec2::new(available.width().min(520.0), card_height));
        let response = ui.allocate_rect(drop_rect, Sense::click());
        if response.clicked() {
            self.open_dialog(ctx);
        }

        let hovering_drop = ctx.input(|input| !input.raw.hovered_files.is_empty());
        let fill = if ctx.theme() == egui::Theme::Dark && hovering_drop {
            self.app_palette().hover
        } else if ctx.theme() == egui::Theme::Dark {
            self.app_palette().bar
        } else if hovering_drop {
            Color32::from_rgb(246, 241, 229)
        } else {
            Color32::from_rgb(250, 248, 242)
        };
        let stroke = if hovering_drop {
            Stroke::new(1.8_f32, Color32::from_rgb(164, 119, 63))
        } else {
            Stroke::new(1.0_f32, self.app_palette().rule)
        };

        let painter = ui.painter();
        painter.add(
            Shadow {
                offset: [0, 10],
                blur: 28,
                spread: 0,
                color: Color32::from_black_alpha(32),
            }
            .as_shape(drop_rect, 8),
        );
        painter.rect_filled(drop_rect, 8, fill);
        painter.rect_stroke(drop_rect, 8, stroke, egui::StrokeKind::Inside);
        painter.text(
            drop_rect.center_top() + Vec2::new(0.0, if has_recent { 44.0 } else { 74.0 }),
            Align2::CENTER_CENTER,
            "Drop PDF here",
            FontId::proportional(30.0),
            self.app_palette().ink,
        );
        painter.text(
            drop_rect.center_top() + Vec2::new(0.0, if has_recent { 82.0 } else { 118.0 }),
            Align2::CENTER_CENTER,
            "or click to open",
            FontId::proportional(18.0),
            self.app_palette().muted,
        );

        if let Some(error) = self.startup_error.as_ref() {
            painter.text(
                drop_rect.center_top() + Vec2::new(0.0, if has_recent { 120.0 } else { 170.0 }),
                Align2::CENTER_CENTER,
                error,
                FontId::proportional(14.0),
                ui.visuals().error_fg_color,
            );
        }
        if has_recent {
            let list = Rect::from_min_max(
                Pos2::new(drop_rect.left(), drop_rect.bottom() + 18.0),
                Pos2::new(drop_rect.right(), available.bottom() - 8.0),
            );
            if list.height() > 30.0 {
                self.draw_recent_documents(ui, ctx, list);
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &Context) {
        let dropped_files = ctx.input(|input| input.raw.dropped_files.clone());
        let paths = dropped_files
            .into_iter()
            .filter_map(|file| file.path)
            .collect::<Vec<_>>();
        if !paths.is_empty() {
            self.open_paths_in_tabs(paths, ctx, true);
        }
    }

    fn ocr_summary(&self) -> String {
        let (mut done, mut empty, mut failed) = (0, 0, 0);
        for state in &self.ocr_states {
            match state {
                OcrPageState::Done(_) => done += 1,
                OcrPageState::Empty => empty += 1,
                OcrPageState::Failed(_) => failed += 1,
                _ => {}
            }
        }
        if done + empty + failed == 0 && !self.ocr_is_active() {
            return "OCR idle".to_owned();
        }
        let mut status = format!("OCR {done}/{} pages with text", self.ocr_states.len());
        if empty != 0 {
            status.push_str(&format!(", {empty} without text"));
        }
        if failed != 0 {
            status.push_str(&format!(", {failed} failed"));
        }
        status
    }

    fn ocr_is_active(&self) -> bool {
        self.ocr_progress.is_some()
            || self
                .ocr_states
                .iter()
                .any(|state| matches!(state, OcrPageState::Pending | OcrPageState::Running))
    }

    fn ocr_eta_label(&self, completed: usize, total: usize) -> String {
        if total == 0 || completed >= total {
            return "complete".to_owned();
        }

        let Some(progress) = self.ocr_progress else {
            return "ETA calculating".to_owned();
        };
        let newly_completed = completed.saturating_sub(progress.initial_completed);
        if newly_completed == 0 {
            return "ETA calculating".to_owned();
        }

        let elapsed = progress.started_at.elapsed().as_secs_f64();
        if elapsed <= 0.0 {
            return "ETA calculating".to_owned();
        }

        let seconds_per_page = elapsed / newly_completed as f64;
        let remaining = total.saturating_sub(completed) as f64;
        format!("ETA {}", human_duration(seconds_per_page * remaining))
    }

    fn draw_liquid_document(&mut self, ui: &mut egui::Ui, ctx: &Context) {
        self.auto_copy_review_selection(ui, ctx);
        ui.set_style(ctx.style_of(if self.liquid_theme == LiquidTheme::Dark { egui::Theme::Dark } else { egui::Theme::Light }));
        ui.painter().rect_filled(ui.max_rect(), 0.0, self.review_sheet_colors().0);
        let state = self.liquid_state.clone();
        egui::ScrollArea::vertical()
            .id_salt("liquid_document")
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                let available = ui.available_width();
                let width = available
                    .min(self.liquid_max_width)
                    .max(360.0)
                    .min(available.max(360.0));
                let side = ((available - width) * 0.5).max(0.0);
                ui.horizontal(|ui| {
                    ui.add_space(side);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.add_space(28.0);
                        match state {
                            LiquidState::Idle => {
                                ui.label(RichText::new("Review Mode").size(26.0).strong());
                                if ui.button("Prepare").clicked() {
                                    self.ensure_liquid_started(ctx);
                                }
                            }
                            LiquidState::PreparingText => {
                                ui.add_space(80.0);
                                motion::busy(ui, self.settings.reduce_motion);
                                ui.label(RichText::new("Preparing PDF text").size(20.0));
                                ui.label(
                                    RichText::new("The LLM request will send after text loads.")
                                        .color(self.liquid_muted_color()),
                                );
                            }
                            LiquidState::Preparing => {
                                ui.add_space(80.0);
                                motion::busy(ui, self.settings.reduce_motion);
                                ui.label(RichText::new("Preparing Review Mode").size(20.0));
                                ui.label(
                                    RichText::new("Formatting text...")
                                        .color(self.liquid_muted_color()),
                                );
                            }
                            LiquidState::Failed(error) => {
                                ui.add_space(48.0);
                                ui.label(
                                    RichText::new("Review Mode unavailable")
                                        .size(22.0)
                                        .strong()
                                        .color(ui.visuals().error_fg_color),
                                );
                                ui.label(RichText::new(error).color(self.liquid_muted_color()));
                                if ui.button("Retry").clicked() {
                                    self.liquid_state = LiquidState::Idle;
                                    self.ensure_liquid_started(ctx);
                                }
                            }
                            LiquidState::Ready(document) => {
                                // Fade and settle in, so arriving from the
                                // original page reads as a transition rather
                                // than a jump cut.
                                let reveal =
                                    self.liquid_mode2_reveal_progress(ui.input(|input| input.time));
                                if reveal < 1.0 {
                                    ui.set_opacity(reveal);
                                    ui.add_space(20.0 * (1.0 - reveal));
                                    ctx.request_repaint();
                                }
                                self.draw_liquid_controls(ui, &document);
                                self.draw_liquid_tts_controls(ui, &document);
                                self.refresh_review_derived(&document);
                                if self.review_derived.needs_ocr {
                                    self.draw_liquid_ocr_actions(ui, ctx, false);
                                } else if let Some(hint) = self.review_derived.low_confidence {
                                    // #23: confidence-gated fallback affordance.
                                    self.draw_liquid_reflow_gate(ui, ctx, hint);
                                }
                                let notes = Arc::clone(&self.review_derived.note_indices);
                                let hidden_contents =
                                    Arc::clone(&self.review_derived.hidden_contents);
                                self.chrome.margin_notes_live = false;
                                self.draw_review_blocks(
                                    ui,
                                    &document,
                                    &hidden_contents,
                                    0.0,
                                    width,
                                    None,
                                    &comments_ui::ReviewComments::default(),
                                );
                                if !self.liquid_mode2_complete {
                                    self.draw_liquid_deciphering(ui, ctx);
                                }
                                self.draw_liquid_notes(ui, &document, &notes);
                                ui.add_space(40.0);
                            }
                        }
                    });
                });
                if let Some(command) = self.pending_reading_scroll.take() {
                    reading_navigation::apply(ui, viewport, command, self.settings.reduce_motion);
                }
            });
    }

    fn draw_review_source_page(&mut self, ui: &mut egui::Ui, ctx: &Context) {
        if self.search_state.split_original
            && let Some(command) = self.pending_reading_scroll.take()
            && let Some(page_count) = self.document.as_ref().map(|document| document.page_count)
        {
            let current = self
                .liquid_provenance_highlight
                .first()
                .map_or(self.page_index, |(page, _)| *page);
            let target = command.page_target(current, page_count);
            self.liquid_provenance_highlight.clear();
            self.pending_source_lines.clear();
            self.go_to_page(target);
        }
        let highlights = self.liquid_provenance_highlight.clone();
        let page_index = highlights
            .first()
            .map(|(page, _)| *page)
            .unwrap_or(self.page_index);
        self.render_tx.set_viewport(
            self.document_epoch,
            page_index.saturating_sub(PAGE_PREFETCH_RADIUS),
            page_index.saturating_add(PAGE_PREFETCH_RADIUS),
            page_index,
        );
        let path = self.document.as_ref().map(|document| document.path.clone());
        let page = self
            .document
            .as_ref()
            .and_then(|document| document.pages.get(page_index))
            .cloned();
        if let Some(path) = path.as_ref() {
            let _ = self.ensure_page_texture(ctx, path, page_index);
        }
        ui.label(
            RichText::new(format!("Source · page {}", page_index + 1))
                .strong()
                .color(self.liquid_ink_color()),
        );
        ui.add_space(6.0);
        let available = ui.available_size();
        let (response, painter) = ui.allocate_painter(available, Sense::hover());
        if let Some(path) = path.as_ref() {
            self.expose_page_text(&response, self.document_epoch, path, page_index);
        }
        if let Some(texture) = self.page_textures.get(&page_index) {
            let dest = if let Some(page) = page.as_ref() {
                let scale = (response.rect.width() / page.width)
                    .min(response.rect.height() / page.height)
                    .max(0.05);
                Rect::from_min_size(
                    response.rect.min,
                    Vec2::new(page.width * scale, page.height * scale),
                )
            } else {
                response.rect
            };
            painter.image(
                texture.texture.id(),
                dest,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                self.original_page_tint(),
            );
            if let Some(page) = page.as_ref() {
                if self.search_state.split_original {
                    self.draw_find_page(
                        ui,
                        &painter,
                        PagePlacement {
                            rect: dest,
                            page_width: page.width,
                            page_height: page.height,
                        },
                        page_index,
                    );
                }
                for (_, pdf_rect) in highlights
                    .iter()
                    .filter(|(page_i, _)| *page_i == page_index)
                {
                    let x0 = dest.left() + pdf_rect.left / page.width * dest.width();
                    let x1 = dest.left() + pdf_rect.right / page.width * dest.width();
                    let y0 = dest.bottom() - pdf_rect.top / page.height * dest.height();
                    let y1 = dest.bottom() - pdf_rect.bottom / page.height * dest.height();
                    let rect = Rect::from_min_max(
                        Pos2::new(x0.min(x1), y0.min(y1)),
                        Pos2::new(x0.max(x1), y0.max(y1)),
                    );
                    painter.rect_filled(
                        rect,
                        2.0,
                        Color32::from_rgba_unmultiplied(56, 132, 200, 56),
                    );
                    painter.rect_stroke(
                        rect,
                        2.0,
                        Stroke::new(1.5_f32, Color32::from_rgba_unmultiplied(38, 92, 158, 190)),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        } else {
            ui.label(RichText::new("Loading source page…").color(self.app_palette().muted));
        }
    }

    fn draw_liquid_mode2_document(&mut self, ui: &mut egui::Ui, ctx: &Context) {
        self.auto_copy_review_selection(ui, ctx);
        ui.set_style(ctx.style_of(if self.liquid_theme == LiquidTheme::Dark { egui::Theme::Dark } else { egui::Theme::Light }));
        let state = self.liquid_mode2_state.clone();
        let ready_document = match &state {
            LiquidState::Ready(document) => Some(Arc::clone(document)),
            _ => None,
        };
        let (canvas, sheet_fill, sheet_edge) = self.review_sheet_colors();
        ui.painter().rect_filled(ui.max_rect(), 0.0, canvas);
        let review_scroll = egui::ScrollArea::vertical()
            .id_salt("liquid_mode2_document")
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                // Keep a gutter of canvas around the sheet.
                let available = (ui.available_width() - 2.0 * REVIEW_SHEET_GUTTER).max(360.0);
                // Margin notes are worth a narrower column: give up body width,
                // down to a floor, before giving up the margins.
                let body_width = if self.liquid_hide_footnotes && !self.review_shows_comments() {
                    self.liquid_max_width
                } else {
                    self.liquid_max_width.min(
                        (available - 2.0 * (REVIEW_MARGIN_MIN_WIDTH + REVIEW_MARGIN_GAP))
                            .max(REVIEW_NARROW_BODY_MIN_WIDTH),
                    )
                };
                let column = review_column_layout(
                    available,
                    body_width,
                    !self.liquid_hide_footnotes || self.review_shows_comments(),
                );
                let width = column.body_width;
                let margin_width = column.margin_width;
                ui.horizontal(|ui| {
                    ui.add_space(column.side + REVIEW_SHEET_GUTTER);
                    ui.vertical(|ui| {
                        ui.set_width(column.row_width);
                        let row_left = ui.max_rect().left();
                        // The sheet is painted behind the content once its height is known.
                        let sheet = ui.painter().add(egui::Shape::Noop);
                        let sheet_top = ui.cursor().top() + 14.0;
                        ui.add_space(40.0);
                        match state {
                            LiquidState::Idle => {
                                ui.label(RichText::new("Review Mode").size(26.0).strong());
                                if ui.button("Prepare Review Mode").clicked() {
                                    self.request_full_review_prepare(ctx);
                                }
                            }
                            LiquidState::PreparingText => {
                                ui.add_space(80.0);
                                motion::busy(ui, self.settings.reduce_motion);
                                ui.label(RichText::new("Preparing PDF layout").size(20.0));
                                ui.label(
                                    RichText::new("Review Mode is extracting line geometry.")
                                        .color(self.liquid_muted_color()),
                                );
                                self.draw_liquid_loading_fallback(ui, ctx);
                            }
                            LiquidState::Preparing => {
                                ui.add_space(80.0);
                                motion::busy(ui, self.settings.reduce_motion);
                                ui.label(RichText::new("Preparing Review Mode").size(20.0));
                                ui.label(
                                    RichText::new("Decoding page-level reading flow...")
                                        .color(self.liquid_muted_color()),
                                );
                                self.draw_liquid_loading_fallback(ui, ctx);
                            }
                            LiquidState::Failed(error) => {
                                ui.add_space(48.0);
                                ui.label(
                                    RichText::new("Review Mode unavailable")
                                        .size(22.0)
                                        .strong()
                                        .color(ui.visuals().error_fg_color),
                                );
                                ui.label(RichText::new(error).color(self.liquid_muted_color()));
                                if ui.button("Retry Review Mode").clicked() {
                                    self.liquid_mode2_state = LiquidState::Idle;
                                    self.reset_liquid_mode2_jobs();
                                    self.request_full_review_prepare(ctx);
                                }
                            }
                            LiquidState::Ready(document) => {
                                self.review_heading_screen_rects.clear();
                                ui.horizontal(|ui| {
                                    ui.add_space(column.body_indent);
                                    ui.vertical(|ui| {
                                        ui.set_width(width);
                                        self.draw_review_full_prepare_prompt(ui, ctx);
                                    });
                                });
                                self.refresh_review_derived(&document);
                                let comments = self.review_comments(&document, ctx);
                                if self.review_shows_comments() {
                                    self.draw_comment_load_status(ui);
                                    if margin_width <= 0.0 {
                                        self.draw_narrow_comments(ui, &comments);
                                    } else {
                                        self.draw_unanchored_comments(ui, &comments);
                                    }
                                }
                                if self.review_derived.needs_ocr {
                                    self.draw_liquid_ocr_actions(ui, ctx, true);
                                } else if let Some(hint) = self.review_derived.low_confidence {
                                    // #23: confidence-gated fallback affordance.
                                    self.draw_liquid_reflow_gate(ui, ctx, hint);
                                }
                                let notes = Arc::clone(&self.review_derived.note_indices);
                                let hidden_contents =
                                    Arc::clone(&self.review_derived.hidden_contents);
                                let margins_live = margin_width > 0.0;
                                self.chrome.margin_notes_live = margins_live;
                                let mut margin = ReviewMarginCollector::default();
                                self.draw_review_blocks(
                                    ui,
                                    &document,
                                    &hidden_contents,
                                    column.body_indent,
                                    width,
                                    margins_live.then_some(&mut margin),
                                    &comments,
                                );
                                self.update_review_active_heading(ui.clip_rect());
                                if margins_live {
                                    let right_notes =
                                        row_left + column.body_indent + width + REVIEW_MARGIN_GAP;
                                    self.draw_review_margin_notes(
                                        ui,
                                        margin,
                                        right_notes,
                                        row_left,
                                        margin_width,
                                    );
                                }
                                if !self.liquid_mode2_complete {
                                    ui.horizontal(|ui| {
                                        ui.add_space(column.body_indent);
                                        ui.vertical(|ui| {
                                            ui.set_width(width);
                                            self.draw_liquid_deciphering(ui, ctx);
                                        });
                                    });
                                }
                                if !self.liquid_hide_footnotes && !self.review_shows_comments() {
                                    ui.horizontal(|ui| {
                                        ui.add_space(column.body_indent);
                                        ui.vertical(|ui| {
                                            ui.set_width(width);
                                            self.draw_liquid_notes(ui, &document, &notes);
                                        });
                                    });
                                }
                            }
                        }
                        ui.add_space(96.0);
                        let sheet_rect = Rect::from_min_max(
                            Pos2::new(row_left - 28.0, sheet_top),
                            Pos2::new(row_left + column.row_width + 28.0, ui.cursor().top()),
                        );
                        ui.painter().set(
                            sheet,
                            egui::Shape::Vec(vec![
                                egui::Shape::rect_filled(
                                    sheet_rect.translate(Vec2::new(0.0, 6.0)).expand(6.0),
                                    4.0,
                                    Color32::from_rgba_unmultiplied(42, 38, 32, 10),
                                ),
                                egui::Shape::rect_filled(sheet_rect, 2.0, sheet_fill),
                                egui::Shape::rect_stroke(
                                    sheet_rect,
                                    2.0,
                                    Stroke::new(1.0_f32, sheet_edge),
                                    egui::StrokeKind::Inside,
                                ),
                            ]),
                        );
                    });
                });
                if (!self.review_pdf_split || !self.search_state.split_original)
                    && let Some(command) = self.pending_reading_scroll.take()
                {
                    reading_navigation::apply(ui, viewport, command, self.settings.reduce_motion);
                }
            });
        if self.find_scope() == search_state::FindScope::Review {
            self.find_rail(
                ui.painter(),
                review_scroll.inner_rect,
                self.document.as_ref().map_or(0, |d| d.page_count),
            );
        }
        if let Some(document) = ready_document {
            self.draw_review_reveal(ui, ctx, &document);
            self.draw_review_intro(ctx, ui.max_rect());
        }
    }

    /// Canvas, sheet, and sheet edge for the current reading theme.
    fn review_sheet_colors(&self) -> (Color32, Color32, Color32) {
        match self.liquid_theme {
            LiquidTheme::Paper => (CANVAS_FILL, PAPER_FILL, Color32::from_rgb(224, 215, 198)),
            LiquidTheme::Sepia => (
                Color32::from_rgb(226, 214, 190),
                Color32::from_rgb(248, 239, 220),
                Color32::from_rgb(214, 196, 160),
            ),
            LiquidTheme::Dark => (
                Color32::from_rgb(16, 21, 31),
                Color32::from_rgb(24, 32, 48),
                Color32::from_rgb(38, 50, 74),
            ),
        }
    }

    /// Draw the article's blocks in reading order. With a collector, notes go to
    /// the margin instead of the column and callouts are recorded for placement.
    fn draw_review_blocks(
        &mut self,
        ui: &mut egui::Ui,
        document: &LiquidDocument,
        hidden_contents: &[bool],
        indent: f32,
        width: f32,
        mut margin: Option<&mut ReviewMarginCollector>,
        comments: &comments_ui::ReviewComments,
    ) {
        let ready = match self.view_mode {
            DocumentViewMode::Liquid => Some(&self.liquid_state),
            DocumentViewMode::LiquidMode2 => Some(&self.liquid_mode2_state),
            DocumentViewMode::Pdf => None,
        };
        let document_arc = match ready {
            Some(LiquidState::Ready(arc)) if std::ptr::eq(arc.as_ref(), document) => {
                Some(Arc::clone(arc))
            }
            _ => None,
        };
        let selecting = ui
            .ctx()
            .plugin::<egui::text_selection::LabelSelectionState>()
            .lock()
            .has_selection()
            || ui.input(|input| {
                input.pointer.primary_down()
                    && input
                        .pointer
                        .press_origin()
                        .is_some_and(|point| ui.clip_rect().contains(point))
            });
        let eligible = document_arc.is_some()
            && !selecting
            && !self.search_state.open
            && !self.review_shows_comments()
            && !self.liquid_show_hidden_furniture
            && self.liquid_scroll_to_block.is_none()
            && self.review_reveal.is_none()
            && !ui.ctx().memory(|memory| memory.options.screen_reader);
        let has_margin = margin.is_some();
        let pixels_per_point = ui.ctx().pixels_per_point();
        let mut cached = self.review_layout.take();
        if let Some(layout) = cached.as_mut() {
            layout.active_this_frame = false;
        }
        let now = ui.input(|input| input.time);
        let mut cache_matches = false;
        let mut restore_resize_anchor = None;
        if eligible
            && let Some(layout) = cached.as_mut()
            && layout.is_compatible(
                document_arc.as_ref().unwrap(),
                width,
                indent,
                self.liquid_text_scale,
                pixels_per_point,
                self.liquid_theme,
                self.liquid_hide_footnotes,
                has_margin,
            )
        {
            let previous_factor = layout.resize_factor;
            if layout.width == width.to_bits() {
                layout.observed_width = width.to_bits();
                layout.width_changed_at = None;
                layout.resize_factor = 1.0;
                layout.resize_anchor = None;
                cache_matches = true;
            } else {
                if layout.observed_width != width.to_bits() {
                    if layout.width_changed_at.is_none() {
                        layout.resize_anchor = self.search_state.review_anchor;
                    }
                    layout.observed_width = width.to_bits();
                    layout.width_changed_at = Some(now);
                }
                if ui.input(|input| input.raw_scroll_delta != Vec2::ZERO) {
                    layout.resize_anchor = self.search_state.review_anchor;
                }
                let elapsed = (now - layout.width_changed_at.unwrap_or(now)).max(0.0);
                if elapsed < 0.12 {
                    layout.resize_factor =
                        (f32::from_bits(layout.width) / width.max(1.0)).clamp(0.5, 2.0);
                    cache_matches = true;
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f64(0.12 - elapsed));
                } else {
                    restore_resize_anchor = layout.resize_anchor;
                }
            }
            layout.previous_resize_factor = previous_factor;
        }
        let scope_id = (
            "review-body",
            self.document_epoch,
            self.view_mode == DocumentViewMode::LiquidMode2,
        );
        ui.scope_builder(egui::UiBuilder::new().id(scope_id), |ui| {
            if cache_matches {
                let layout = cached.as_mut().unwrap();
                layout.active_this_frame = true;
                self.draw_virtual_review_blocks(ui, document, hidden_contents, indent, width, margin.as_deref_mut(), layout);
                return;
            }
            let origin = ui.cursor().min;
            let mut rows = Vec::new();
            self.draw_review_blocks_full(ui, document, hidden_contents, indent, width, margin.as_deref_mut(), comments, origin, &mut rows);
            if let Some(anchor) = restore_resize_anchor
                && let Some(row) = rows.iter().find(|row| matches!(row.kind, review_layout::RowKind::Block(index) if index == anchor))
            {
                let delta = ui.clip_rect().top() - (origin.y + row.top);
                if delta.abs() > 0.5 {
                    ui.scroll_with_delta_animation(Vec2::new(0.0, delta), egui::style::ScrollAnimation::none());
                }
            }
            if eligible && !document.blocks.iter().any(|block| matches!(block.role, LiquidBlockRole::Table | LiquidBlockRole::Caption)) {
                cached = Some(review_layout::ReviewLayout {
                    id: review_layout::next_layout_id(), active_this_frame: true,
                    document: Arc::downgrade(document_arc.as_ref().unwrap()), width: width.to_bits(), indent: indent.to_bits(),
                    observed_width: width.to_bits(), width_changed_at: None, resize_factor: 1.0, previous_resize_factor: 1.0, resize_anchor: None,
                    scale: self.liquid_text_scale.to_bits(), pixels_per_point: pixels_per_point.to_bits(), theme: self.liquid_theme,
                    hide_notes: self.liquid_hide_footnotes, has_margin, origin,
                    height: (ui.cursor().top() - origin.y).max(0.0), rows,
                    margin: margin.as_deref().cloned(),
                });
            }
        });
        self.review_layout = cached;
    }

    fn draw_review_blocks_full(
        &mut self,
        ui: &mut egui::Ui,
        document: &LiquidDocument,
        hidden_contents: &[bool],
        indent: f32,
        width: f32,
        mut margin: Option<&mut ReviewMarginCollector>,
        comments: &comments_ui::ReviewComments,
        origin: Pos2,
        rows: &mut Vec<review_layout::Row>,
    ) {
        self.search_state.review_anchor = None;
        self.search_state.review_anchor_byte = 0;
        let mut block_index = 0usize;
        while block_index < document.blocks.len() {
            let row_top = ui.cursor().top() - origin.y;
            let block = &document.blocks[block_index];
            if self.review_shows_comments()
                && let Some(margin) = margin.as_deref_mut()
                && let Some(indices) = comments.anchors.get(&block_index)
            {
                for &index in indices {
                    if let Some(thread) = comments.threads.get(index) {
                        margin.add_comment_thread(
                            Arc::clone(thread),
                            ui.cursor().top(),
                            &self.settings.comment_author_id,
                            &self.settings.comment_author_name,
                            &comments.colors,
                        );
                    }
                }
            }
            // A note or metadata record can live in a margin or a collapsed group.
            // Reveal the chosen passage at its source position instead of guessing
            // coordinates in a different paragraph.
            if (is_review_note_display_block(block) || block.role == LiquidBlockRole::Metadata)
                && self.active_review_block() == Some(block_index)
            {
                self.draw_find_excerpt(ui, block_index);
            }
            if review_skips_block_as_furniture(
                block,
                hidden_contents.get(block_index).copied().unwrap_or(false),
            ) {
                // #29: reveal hidden furniture (dimmed) when toggled on.
                if self.liquid_show_hidden_furniture {
                    in_review_column(ui, indent, width, |ui| {
                        self.draw_liquid_hidden_furniture_block(ui, block);
                    });
                }
                block_index += 1;
                continue;
            }
            if is_review_note_display_block(block) {
                // Notes never interrupt the column. With a margin they sit beside
                // their callouts; without one they open from the callout and
                // appear in the notes list at the end.
                if !self.liquid_hide_footnotes
                    && !self.review_shows_comments()
                    && let Some(margin) = margin.as_deref_mut()
                {
                    margin.add_note_block(block_index, &block.text, ui.cursor().top());
                }
                block_index += 1;
                continue;
            }
            if block.role == LiquidBlockRole::Metadata {
                let start = block_index;
                while block_index < document.blocks.len()
                    && document.blocks[block_index].role == LiquidBlockRole::Metadata
                {
                    block_index += 1;
                }
                if let Some(active) = self.active_review_block()
                    && active > start
                    && active < block_index
                {
                    self.draw_find_excerpt(ui, active);
                }
                let visible_metadata = document.blocks[start..block_index]
                    .iter()
                    .enumerate()
                    .filter(|(offset, block)| {
                        !hidden_contents
                            .get(start + offset)
                            .copied()
                            .unwrap_or(false)
                            && !should_hide_contents_block_for_display(block)
                    })
                    .map(|(_, block)| block.clone())
                    .collect::<Vec<_>>();
                if !visible_metadata.is_empty() {
                    self.draw_review_metadata_row(ui, indent, width, start, &visible_metadata);
                    rows.push(review_layout::Row {
                        top: row_top,
                        bottom: ui.cursor().top() - origin.y,
                        kind: review_layout::RowKind::Metadata {
                            start,
                            end: block_index,
                        },
                    });
                }
                continue;
            }
            let hits = self.draw_review_block_row(ui, document, block_index, indent, width);
            rows.push(review_layout::Row {
                top: row_top,
                bottom: ui.cursor().top() - origin.y,
                kind: review_layout::RowKind::Block(block_index),
            });
            if !self.review_shows_comments()
                && let Some(margin) = margin.as_deref_mut()
            {
                margin.add_callouts(&hits, &self.liquid_footnote_index);
            }
            block_index += 1;
        }
    }

    fn review_row_id(&self, index: usize) -> egui::Id {
        egui::Id::new((
            "review-row",
            self.document_epoch,
            self.view_mode == DocumentViewMode::LiquidMode2,
            index,
        ))
    }

    fn draw_review_block_row(
        &mut self,
        ui: &mut egui::Ui,
        document: &LiquidDocument,
        index: usize,
        indent: f32,
        width: f32,
    ) -> Vec<(Rect, u16)> {
        let id = self.review_row_id(index);
        in_review_column(ui, indent, width, |ui| {
            ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
                self.draw_liquid_feedback_block(ui, document, index, &document.blocks[index])
            })
            .inner
        })
    }

    fn draw_review_metadata_row(
        &self,
        ui: &mut egui::Ui,
        indent: f32,
        width: f32,
        start: usize,
        metadata: &[LiquidBlock],
    ) {
        let id = self.review_row_id(start);
        in_review_column(ui, indent, width, |ui| {
            ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
                self.draw_liquid_metadata_group(ui, metadata)
            });
        });
    }

    fn draw_virtual_review_blocks(
        &mut self,
        ui: &mut egui::Ui,
        document: &LiquidDocument,
        hidden_contents: &[bool],
        indent: f32,
        width: f32,
        margin: Option<&mut ReviewMarginCollector>,
        layout: &review_layout::ReviewLayout,
    ) {
        self.search_state.review_anchor = None;
        self.search_state.review_anchor_byte = 0;
        let origin = ui.cursor().min;
        let factor = layout.resize_factor;
        if let (Some(target), Some(saved)) = (margin, layout.margin.as_ref()) {
            let mut delta = origin - layout.origin;
            delta.x += indent - f32::from_bits(layout.indent);
            *target = saved.transformed(delta, factor, layout.origin.y);
        }
        if layout.height <= 0.0 {
            return;
        }
        let (_, body_rect) = ui.allocate_space(Vec2::new(
            indent + width,
            (layout.height * factor - ui.spacing().item_spacing.y).max(0.0),
        ));
        let origin = body_rect.min;
        if (factor - layout.previous_resize_factor).abs() > 0.0001 {
            let current_offset = (ui.clip_rect().top() - origin.y).max(0.0);
            let delta = current_offset * (1.0 - factor / layout.previous_resize_factor.max(0.01));
            if delta.abs() > 0.5 {
                ui.scroll_with_delta_animation(
                    Vec2::new(0.0, delta),
                    egui::style::ScrollAnimation::none(),
                );
            }
        }
        let clip = ui.clip_rect().expand2(Vec2::new(
            0.0,
            if (factor - 1.0).abs() > 0.0001 {
                600.0
            } else {
                200.0
            },
        ));
        let first = layout
            .rows
            .partition_point(|row| origin.y + row.bottom * factor < clip.top());
        let last = layout
            .rows
            .partition_point(|row| origin.y + row.top * factor <= clip.bottom());
        if let Some(index) = layout.rows[..first]
            .iter()
            .rev()
            .find_map(|row| match row.kind {
                review_layout::RowKind::Block(index)
                    if matches!(
                        document.blocks[index].role,
                        LiquidBlockRole::Title
                            | LiquidBlockRole::Heading
                            | LiquidBlockRole::Subheading
                    ) =>
                {
                    Some(index)
                }
                _ => None,
            })
        {
            self.review_heading_screen_rects.push((
                index,
                Rect::from_min_size(Pos2::new(origin.x, clip.top() - 1.0), Vec2::ZERO),
            ));
        }
        let mut next_top = None;
        for row in &layout.rows[first..last] {
            let index = match row.kind {
                review_layout::RowKind::Block(index) => index,
                review_layout::RowKind::Metadata { start, .. } => start,
            };
            let estimated_top = origin.y + row.top * factor;
            let top = if (factor - 1.0).abs() > 0.0001 {
                next_top.unwrap_or(estimated_top)
            } else {
                estimated_top
            };
            let rect = Rect::from_min_size(
                Pos2::new(origin.x, top),
                Vec2::new(indent + width, ((row.bottom - row.top) * factor).max(1.0)),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .id(("review-row-container", self.document_epoch, index))
                    .max_rect(rect)
                    .layout(egui::Layout::top_down(Align::LEFT)),
            );
            match row.kind {
                review_layout::RowKind::Block(index) => {
                    self.draw_review_block_row(&mut child, document, index, indent, width);
                }
                review_layout::RowKind::Metadata { start, end } => {
                    let metadata = document.blocks[start..end]
                        .iter()
                        .enumerate()
                        .filter(|(offset, block)| {
                            !hidden_contents
                                .get(start + offset)
                                .copied()
                                .unwrap_or(false)
                                && !should_hide_contents_block_for_display(block)
                        })
                        .map(|(_, block)| block.clone())
                        .collect::<Vec<_>>();
                    self.draw_review_metadata_row(&mut child, indent, width, start, &metadata);
                }
            }
            next_top = Some(child.cursor().top());
        }
    }

    /// The first time a document opens in Review Mode from the original page,
    /// measure that page so the reveal can show where its words went, and
    /// open Review Mode at that page. Later switches keep Review Mode's own
    /// scroll position and play nothing.
    fn begin_review_reveal(&mut self, ctx: &Context, panel: Rect) {
        let epoch = self.document_epoch;
        let page_index = self.page_index;
        if self.liquid_scroll_to_block.is_some() || self.review_left_at_page == Some(page_index) {
            return;
        }
        let LiquidState::Ready(document) = &self.liquid_mode2_state else {
            return;
        };
        let document = Arc::clone(document);
        // The page's blocks may not be prepared yet; then Review Mode opens
        // where it was and the reveal waits for a later switch.
        let Some(block_index) = review_reveal::first_block_on_page(&document, page_index) else {
            return;
        };
        self.liquid_scroll_to_block = Some(block_index);
        self.liquid_scroll_instant = true;
        ctx.request_repaint();
        if self.review_reveal_played_epoch == Some(epoch)
            || self.settings.reduce_motion
            || self.review_pdf_split
            || self.sbs_mode.is_some()
        {
            return;
        }
        let Some((_, placement)) = self
            .pdf_page_placements
            .iter()
            .find(|(index, _)| *index == page_index)
            .copied()
        else {
            return;
        };
        let Some(path) = self.document.as_ref().map(|document| document.path.clone()) else {
            return;
        };
        let texture = self
            .ensure_page_texture(ctx, &path, page_index)
            .map(|view| view.texture_id);
        let Some(chars) = self
            .document
            .as_ref()
            .and_then(|document| document.text_chars.get(page_index))
            .and_then(Option::as_ref)
        else {
            return;
        };
        self.review_reveal =
            review_reveal::ReviewReveal::plan(page_index, &placement, texture, chars, panel);
        if self.review_reveal.is_some() {
            self.review_reveal_played_epoch = Some(epoch);
            ctx.request_repaint();
        }
    }

    /// Add a Review paragraph label. While the reveal is measuring (its
    /// first frames, under the printed page) the label is laid out and
    /// painted by hand so the galley egui actually produced can be recorded
    /// word by word; otherwise this is `ui.add(label)`.
    fn add_review_label(&self, ui: &mut egui::Ui, label: egui::Label, size: f32) -> egui::Response {
        let capturing = self
            .review_reveal
            .as_ref()
            .is_some_and(|reveal| reveal.is_capturing());
        let Some(block_index) = self.review_reveal_block.get().filter(|_| capturing) else {
            return ui.add(label);
        };
        let (pos, galley, response) = label.layout_in_ui(ui);
        if ui.is_rect_visible(response.rect) {
            ui.painter().add(egui::epaint::TextShape::new(
                pos,
                Arc::clone(&galley),
                ui.style().visuals.text_color(),
            ));
        }
        self.review_reveal_labels
            .borrow_mut()
            .push(review_reveal::CapturedLabel {
                block_index,
                rect: response.rect,
                style: review_reveal::LandingStyle {
                    size,
                    line_height: None,
                },
                words: review_reveal::galley_words(&galley, pos, None),
            });
        response
    }

    /// Paint the reveal over Review Mode, or finish it. Called after the
    /// Review scroll area has drawn, in the same layer, so the flight sits
    /// above the settled text and below the floating tool bar.
    fn draw_review_reveal(&mut self, ui: &mut egui::Ui, ctx: &Context, document: &LiquidDocument) {
        let captured = std::mem::take(&mut *self.review_reveal_labels.borrow_mut());
        let (canvas, sheet_fill, _) = self.review_sheet_colors();
        let ink = self.liquid_ink_color();
        let page_tint = self.original_page_tint();
        let Some(reveal) = self.review_reveal.as_mut() else {
            return;
        };
        let now = ctx.input(|input| input.time);
        let panel = ui.max_rect();
        if reveal.is_capturing() {
            reveal.labels.extend(captured);
            let (source_lines, note_lines) =
                review_reveal::source_maps(document, reveal.page_index);
            reveal.settle(now, panel, &source_lines, &note_lines);
        }
        // Any new input ends it: a press, a scroll, a key. A key still held
        // from the shortcut that opened Review Mode does not count.
        let interrupted = ctx.input(|input| {
            input.pointer.any_pressed()
                || input.raw_scroll_delta != Vec2::ZERO
                || input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key { pressed: true, .. } | egui::Event::Text(_)
                    )
                })
        });
        if self.settings.reduce_motion || interrupted || reveal.finished(now) || !reveal.is_active()
        {
            self.review_reveal = None;
            ctx.request_repaint();
            return;
        }
        let Some(p) = reveal.progress(now) else {
            self.review_reveal = None;
            return;
        };
        let painter = ui.painter().with_clip_rect(panel);
        let page_alpha = review_reveal::page_alpha(p);
        // Destinations exist only once the flight has started; lay the
        // landed words out then, once.
        if !reveal.is_capturing() && reveal.galleys.is_empty() {
            reveal.galleys = ui.fonts_mut(|fonts| {
                reveal
                    .words
                    .iter()
                    .map(|word| {
                        word.to.map(|landing| {
                            fonts.layout_job(review_reveal::landing_job(&word.text, landing.style))
                        })
                    })
                    .collect()
            });
        }
        let flights = reveal
            .words
            .iter()
            .zip(&reveal.galleys)
            .filter_map(|(word, galley)| {
                let galley = galley.as_ref()?;
                let landing = word.to?;
                let end = review_reveal::landing_origin(&landing, galley);
                let flight = review_reveal::flight(word, end, p)?;
                Some((word, landing, galley, flight))
            })
            .collect::<Vec<_>>();
        // Bottom to top: paper over each word's place in the reflow until it
        // arrives (the rest of the reflow stays visible, so the words are
        // seen taking their places in it); the canvas and the printed page
        // over everything while the words lift; the words in flight above.
        for (_, landing, _, f) in &flights {
            if review_reveal::hide_landing(f, page_alpha) {
                painter.rect_filled(landing.rect.expand2(Vec2::new(1.0, 0.0)), 0.0, sheet_fill);
            }
        }
        if page_alpha > 0.0 {
            painter.rect_filled(panel, 0.0, review_reveal::with_alpha(canvas, page_alpha));
            painter.rect_filled(
                reveal.page_rect,
                3.0,
                review_reveal::with_alpha(page_tint, page_alpha),
            );
            if let Some(texture) = reveal.texture {
                painter.image(
                    texture,
                    reveal.page_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    review_reveal::with_alpha(page_tint, page_alpha),
                );
            }
        }
        // A lifting word fades out of the print and in as type, in place,
        // then leaves blank paper behind.
        if page_alpha > 0.0 {
            for (word, _, _, f) in &flights {
                if f.departed > 0.0 {
                    painter.rect_filled(
                        word.from.expand(1.5),
                        0.0,
                        review_reveal::with_alpha(page_tint, page_alpha * f.alpha),
                    );
                }
            }
        }
        for (_, _, galley, f) in &flights {
            // An early word can arrive while the printed page still covers
            // its destination. Keep it visible on top until that page fades.
            if !review_reveal::show_flight(f, page_alpha) {
                continue;
            }
            let mut shape = egui::epaint::TextShape::new(Pos2::ZERO, Arc::clone(galley), ink)
                .with_opacity_factor(f.alpha);
            shape.transform(egui::emath::TSTransform::new(f.pos.to_vec2(), f.scale));
            painter.add(egui::Shape::Text(shape));
        }
        ctx.request_repaint();
    }

    /// Eased 0..1 progress of the reveal that plays when the reflow replaces the
    /// original page. Returns 1.0 when there is nothing to animate.
    fn liquid_mode2_reveal_progress(&self, now: f64) -> f32 {
        if self.settings.reduce_motion {
            return 1.0;
        }
        const REVEAL_SECONDS: f64 = 0.55;
        match self.liquid_mode2_reveal_at {
            Some(started) => {
                let linear = ((now - started) / REVEAL_SECONDS).clamp(0.0, 1.0);
                // Ease-out cubic: quick to become legible, gentle as it settles.
                (1.0 - (1.0 - linear).powi(3)) as f32
            }
            None => 1.0,
        }
    }

    /// Placeholder for the part of the article still being prepared.
    ///
    /// Review Mode paints the opening pages as soon as they are ready and keeps
    /// working on the rest in the background. Without a marker the article
    /// simply appears to stop, and a reader cannot tell a short paper from an
    /// unfinished one.
    fn draw_liquid_deciphering(&self, ui: &mut egui::Ui, ctx: &Context) {
        if self.settings.reduce_motion {
            ui.label(
                RichText::new("Preparing the rest of the article…")
                    .color(self.liquid_muted_color()),
            );
            if let Some((checked, total)) = self.review_text_preparation_progress() {
                ui.label(
                    RichText::new(format!("Page text checked: {checked} of {total}"))
                        .color(self.liquid_muted_color()),
                );
            }
            return;
        }
        // Ragged widths so the block reads as prose rather than a progress bar.
        const LINE_FILL: [f32; 4] = [1.0, 0.96, 0.99, 0.58];

        let time = ui.input(|input| input.time);
        let muted = self.liquid_muted_color();
        let size = egui::TextStyle::Monospace.resolve(ui.style()).size;

        ui.add_space(22.0);
        Self::draw_scrambled_rows(ui, time, &LINE_FILL, muted, size);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            motion::busy(ui, self.settings.reduce_motion);
            ui.label(
                RichText::new("Deciphering the rest of the article\u{2026}")
                    .color(muted)
                    .italics(),
            );
        });
        if let Some((checked, total)) = self.review_text_preparation_progress() {
            ui.label(
                RichText::new(format!("Page text checked: {checked} of {total}")).color(muted),
            );
        }
        ui.add_space(10.0);
        // Drive the animation without pinning the UI at full frame rate.
        ctx.request_repaint_after(std::time::Duration::from_millis(70));
    }

    /// Small card floated over the original page while the reflow is prepared.
    ///
    /// The reader keeps the real document and can scroll it; this only says that
    /// work is happening and that the switch will be automatic. It is
    /// non-interactive on purpose so it cannot swallow clicks meant for the page.
    fn draw_liquid_pending_overlay(&self, ctx: &Context) {
        let time = if self.settings.reduce_motion {
            0.0
        } else {
            ctx.input(|input| input.time)
        };
        let dark = matches!(self.liquid_theme, LiquidTheme::Dark);
        let (fill, stroke, ink, muted) = if dark {
            (
                Color32::from_rgba_unmultiplied(28, 30, 36, 238),
                Color32::from_rgb(78, 84, 96),
                Color32::from_rgb(226, 230, 238),
                Color32::from_rgb(150, 158, 172),
            )
        } else {
            (
                Color32::from_rgba_unmultiplied(252, 252, 250, 242),
                Color32::from_rgb(206, 202, 192),
                Color32::from_rgb(38, 40, 46),
                Color32::from_rgb(122, 122, 128),
            )
        };

        egui::Area::new(egui::Id::new("liquid_mode2_pending_overlay"))
            .order(egui::Order::Foreground)
            .interactable(false)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-22.0, -22.0))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(fill)
                    .stroke(Stroke::new(1.0_f32, stroke))
                    .corner_radius(10)
                    .inner_margin(Margin::symmetric(14, 12))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(if dark { 120 } else { 38 }),
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(268.0);
                        ui.horizontal(|ui| {
                            if !self.settings.reduce_motion { motion::busy(ui, self.settings.reduce_motion); }
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new("Review Mode engaged")
                                    .size(13.0)
                                    .strong()
                                    .color(ink),
                            );
                        });
                        ui.add_space(7.0);
                        // Two short scrambled rows: the same "not yet deciphered"
                        // language as the placeholder at the end of the article.
                        Self::draw_scrambled_rows(ui, time, &[0.92, 0.55], muted, 11.0);
                        ui.add_space(7.0);
                        ui.label(
                            RichText::new("Deciphering this paper. Keep reading \u{2014} it switches over on its own.")
                                .size(11.0)
                                .color(muted),
                        );
                        if let Some((checked, total)) = self.review_text_preparation_progress() {
                            ui.label(RichText::new(format!("Page text checked: {checked} of {total}")).size(11.0).color(muted));
                        }
                    });
            });
        if !self.settings.reduce_motion {
            ctx.request_repaint_after(std::time::Duration::from_millis(70));
        }
    }

    /// Rows of glyphs that reshuffle in place, used by both the overlay and the
    /// placeholder at the end of a partially prepared article.
    fn draw_scrambled_rows(ui: &mut egui::Ui, time: f64, fills: &[f32], color: Color32, size: f32) {
        const GLYPHS: &[char] = &[
            '#', '%', '&', '@', '$', '*', '?', '\u{00A7}', '\u{2261}', '\u{2206}', '\u{03BB}',
            '\u{03BE}', '\u{03C8}', '\u{03C9}', '\u{25CA}', '\u{00B6}', '\u{221E}', '\u{2248}',
        ];
        const GLYPH_HZ: f64 = 9.0;
        const WAVE_HZ: f64 = 0.55;

        let bucket = (time * GLYPH_HZ) as u64;
        let font_id = egui::FontId::monospace(size);
        let char_width = ui
            .painter()
            .layout_no_wrap("\u{2261}".to_owned(), font_id.clone(), Color32::PLACEHOLDER)
            .rect
            .width()
            .max(1.0);
        let available = ui.available_width();

        for (row, fill) in fills.iter().enumerate() {
            let columns = ((available * fill) / char_width).floor().max(1.0) as usize;
            let line: String = (0..columns)
                .map(|column| {
                    // Deterministic scramble: no rng dependency, and each column
                    // advances on its own so a row does not pulse as one piece.
                    let mut hash = bucket
                        .wrapping_add(row as u64 * 0x9E37_79B9)
                        .wrapping_add(column as u64 * 0x85EB_CA6B);
                    hash ^= hash >> 33;
                    hash = hash.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
                    hash ^= hash >> 29;
                    GLYPHS[(hash % GLYPHS.len() as u64) as usize]
                })
                .collect();
            let phase = time * WAVE_HZ * std::f64::consts::TAU - row as f64 * 0.9;
            let alpha = (0.34 + 0.3 * (0.5 + 0.5 * phase.sin())) as f32;
            ui.label(
                RichText::new(line)
                    .font(font_id.clone())
                    .color(color.gamma_multiply(alpha)),
            );
        }
    }

    fn draw_liquid_review_details(&self, ui: &mut egui::Ui, document: &LiquidDocument) {
        ui.label(RichText::new("Review details").strong());
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let engine = document
                .llm_provider
                .as_deref()
                .unwrap_or_else(|| if document.llm_used { "LLM" } else { "Local" });
            ui.label(
                RichText::new(format!("Review Mode · {engine}"))
                    .strong()
                    .color(self.liquid_ink_color()),
            );
            ui.separator();
            ui.label(
                RichText::new(format!(
                    "{} noise line(s) removed",
                    document.noise_lines_removed
                ))
                .color(self.liquid_muted_color()),
            );
            if let Some(profile) = &document.profile {
                ui.separator();
                ui.label(
                    RichText::new(format!(
                        "{} · {:.0}%",
                        profile_display_name(profile.kind),
                        profile.confidence * 100.0
                    ))
                    .color(self.liquid_muted_color()),
                );
            }
            if let Some(integrity) = &document.footnote_link_integrity {
                ui.separator();
                let color = if integrity.ambiguous == 0 && integrity.landing_rate >= 0.95 {
                    self.liquid_muted_color()
                } else {
                    ui.visuals().warn_fg_color
                };
                ui.label(
                    RichText::new(format!(
                        "{} / {} note markers linked",
                        integrity.landed, integrity.detectable_markers
                    ))
                    .color(color),
                );
            }
        });
        for warning in &document.warnings {
            ui.label(RichText::new(warning).color(ui.visuals().warn_fg_color));
        }
    }

    fn draw_liquid_feedback_block(
        &mut self,
        ui: &mut egui::Ui,
        document: &LiquidDocument,
        block_index: usize,
        block: &LiquidBlock,
    ) -> Vec<(Rect, u16)> {
        let feedback_id = self
            .review_derived
            .feedback_id(document, block_index)
            .map(str::to_owned)
            .unwrap_or_else(|| liquid_feedback_id(&document.source_signature, block_index, block));
        if matches!(
            block.role,
            LiquidBlockRole::Table | LiquidBlockRole::Caption
        ) {
            self.draw_review_table_figure(ui, document, block_index, block);
        }
        let find_start = self
            .search_state
            .review_ranges
            .contains_key(&block_index)
            .then(|| {
                ui.ctx()
                    .graphics(|g| g.get(ui.layer_id()).map_or(0, |p| p.next_idx().0))
            });
        let speaking = self.speech_follow_matches_current()
            && self.tts_controller.speaking_block == Some(block_index);
        let speech_underlay = speaking.then(|| ui.painter().add(egui::Shape::Noop));
        self.review_reveal_block.set(Some(block_index));
        let continued_abstract = block.role == LiquidBlockRole::Abstract
            && block_index > 0
            && document.blocks[block_index - 1].role == LiquidBlockRole::Abstract;
        let inner = egui::Frame::NONE.show(ui, |ui| {
            self.draw_liquid_block(ui, block, continued_abstract)
        });
        self.review_reveal_block.set(None);
        if let Some(shape) = speech_underlay {
            let accent = self.liquid_footnote_marker_color();
            ui.painter().set(
                shape,
                egui::Shape::rect_filled(
                    inner.response.rect.expand2(Vec2::new(5.0, 2.0)),
                    3.0,
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 28),
                ),
            );
        }
        if self.search_state.review_anchor.is_none()
            && ui.clip_rect().intersects(inner.response.rect)
        {
            self.search_state.review_anchor = Some(block_index);
        }
        if let Some(start) = find_start {
            self.draw_review_find_marks(ui, block_index, block, start, inner.response.rect);
        }

        if matches!(
            block.role,
            LiquidBlockRole::Title | LiquidBlockRole::Heading | LiquidBlockRole::Subheading
        ) {
            self.review_heading_screen_rects
                .push((block_index, inner.response.rect));
        }
        let response = inner.response;
        if let Some((target, number)) = self.pending_reference_note
            && target == block_index
            && ui.clip_rect().intersects(response.rect)
        {
            if self.chrome.margin_notes_live {
                self.chrome.expanded_note = Some(number.to_string());
            } else {
                egui::Popup::open_id(ui.ctx(), liquid_footnote_popup_id(&feedback_id, number));
            }
            self.pending_reference_note = None;
        }
        // #27: footnote marker rects (in screen space) collected while drawing the body text.
        let marker_hits = inner.inner;
        // #30: right-click a block for a quick correction menu that feeds the label pipeline.
        let mut pending_correction: Option<(LiquidBlockRole, &'static str, &'static str)> = None;
        let mut read_from_here = false;
        let mut cite_this_passage = false;
        response.context_menu(|ui| {
            if ui.button("Copy this passage with citation…").clicked() {
                cite_this_passage = true;
                ui.close();
            }
            if ui.button("Read aloud from here").on_hover_text(if self.settings.speech_provider == crate::tts::SpeechProvider::System {
                    "Read from this passage using the installed voice. Starting mid-document includes linked footnotes only."
            } else {
                    "Send text from this passage to the selected speech provider. Charges apply; starting mid-document includes linked footnotes only."
            }).clicked() {
                read_from_here = true;
                ui.close();
            }
            ui.separator();
            ui.label(
                RichText::new("Teach the reader")
                    .size(10.0)
                    .color(self.liquid_muted_color()),
            );
            if ui.button("This is a footnote").clicked() {
                pending_correction = Some((LiquidBlockRole::Marginalia, "footnote", "marginalia"));
                ui.close();
            }
            if ui.button("Keep as body text").clicked() {
                pending_correction = Some((LiquidBlockRole::Paragraph, "body", "keep"));
                ui.close();
            }
            if ui.button("Hide this (furniture)").clicked() {
                pending_correction = Some((LiquidBlockRole::Noise, "header_footer", "hide_noise"));
                ui.close();
            }
        });
        if cite_this_passage {
            self.start_review_quote_citation(citation_copy::review_display_text(
                &block.text,
                self.liquid_hide_footnotes,
            ));
        }
        if read_from_here {
            self.start_liquid_tts_from(document, block_index);
            ui.ctx().request_repaint();
        }
        if let Some((role, gold_role, action)) = pending_correction {
            self.apply_reader_correction(document, block_index, block, role, gold_role, action);
        }
        // Exact block identity makes repeated headings navigate deterministically.
        if self.liquid_scroll_to_block == Some(block_index) {
            let following_speech = self.speech_follow_matches_current()
                && self.tts_controller.follow_target == Some(block_index);
            if following_speech {
                if !ui.clip_rect().contains_rect(response.rect) {
                    let clip = ui.clip_rect();
                    let distance = if response.rect.top() < clip.top() {
                        response.rect.top() - clip.top()
                    } else {
                        response.rect.bottom() - clip.bottom()
                    };
                    response.scroll_to_me_animation(
                        None,
                        motion::jump_animation(
                            distance,
                            clip.height(),
                            self.liquid_scroll_instant || self.settings.reduce_motion,
                        ),
                    );
                }
                self.tts_controller.follow_target = None;
            } else {
                let clip = ui.clip_rect();
                response.scroll_to_me_animation(
                    Some(Align::TOP),
                    motion::jump_animation(
                        response.rect.top() - clip.top(),
                        clip.height(),
                        self.liquid_scroll_instant || self.settings.reduce_motion,
                    ),
                );
            }
            self.liquid_scroll_to_block = None;
            self.liquid_scroll_instant = false;
        }
        // Keep ordinary Review Mode text inert. The block-wide overlay only becomes clickable for
        // an explicit provenance gesture or while the pointer is over a footnote marker. Because
        // that overlay contains the inline markers, resolve marker taps here against `marker_hits`.
        let command_active = ui.input(|input| input.modifiers.command);
        let hovered_marker = ui
            .input(|input| input.pointer.hover_pos())
            .and_then(|position| {
                marker_hits
                    .iter()
                    .find(|(rect, _)| rect.contains(position))
                    .map(|(_, number)| *number)
            });
        let click_enabled =
            liquid_block_click_enabled(command_active, hovered_marker) || self.review_pdf_split;
        let sense = if click_enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let toggle = ui.interact(
            response.rect,
            ui.id().with(("liquid-block-action", feedback_id.as_str())),
            sense,
        );
        let toggle = if click_enabled {
            toggle.on_hover_cursor(CursorIcon::PointingHand)
        } else {
            toggle
        };
        // Give each marker its own persistent click target. The selectable
        // paragraph otherwise captures a press that arrives in the same frame
        // as the pointer enters the marker.
        let mut clicked_marker = None;
        for (ordinal, (rect, number)) in marker_hits.iter().enumerate() {
            let marker = ui
                .interact(
                    *rect,
                    ui.id()
                        .with(("review-marker-action", feedback_id.as_str(), ordinal)),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            if marker.clicked() {
                clicked_marker = Some(*number);
            }
        }
        if toggle.clicked() || clicked_marker.is_some() {
            // #29: ⌘/Ctrl-click a reflowed block jumps to the fixed-layout page view and
            // highlights the source bboxes this block was assembled from.
            if command_active && !self.review_pdf_split {
                if review_source::page_for_block(document, block_index).is_some() {
                    self.record_jump_origin();
                    self.show_review_source(document, block_index);
                    self.set_view_mode(DocumentViewMode::Pdf, ui.ctx());
                }
            } else if self.review_pdf_split || command_active {
                self.record_jump_origin();
                self.show_review_source(document, block_index);
            } else if let Some(number) = clicked_marker.or(hovered_marker) {
                if self.chrome.margin_notes_live {
                    // The note is already beside the line; the callout opens it in full.
                    let key = number.to_string();
                    self.chrome.expanded_note =
                        if self.chrome.expanded_note.as_deref() == Some(key.as_str()) {
                            None
                        } else {
                            Some(key)
                        };
                } else {
                    let popup_id = liquid_footnote_popup_id(&feedback_id, number);
                    egui::Popup::toggle_id(ui.ctx(), popup_id);
                }
            }
        }
        if !self.chrome.margin_notes_live {
            // Narrow windows have no margin: notes open as popovers at their markers.
            for (rect, number) in &marker_hits {
                let popup_id = liquid_footnote_popup_id(&feedback_id, *number);
                if !egui::Popup::is_id_open(ui.ctx(), popup_id) {
                    continue;
                }
                if let Some(body) = self.liquid_footnote_index.get(number).cloned() {
                    self.draw_liquid_footnote_popover(ui, popup_id, *rect, *number, &body);
                }
            }
        }
        marker_hits
    }

    /// #29: source bboxes (paired with their page index) for a reflowed block, joined from the
    /// block's source-line refs to freshly extracted per-line geometry. Empty if the loaded
    /// document or its geometry is unavailable.
    fn draw_review_table_figure(
        &mut self,
        ui: &mut egui::Ui,
        document: &LiquidDocument,
        block_index: usize,
        block: &LiquidBlock,
    ) {
        let rects = self.liquid_block_provenance_rects(document, block_index);
        let crop_rects = rects
            .iter()
            .map(|(page, rect)| (*page, rect.left, rect.bottom, rect.right, rect.top))
            .collect::<Vec<_>>();
        let Some(crop) = review_table_figure_crop(block.role, &crop_rects) else {
            return;
        };
        let path = self.document.as_ref().map(|loaded| loaded.path.clone());
        let page = self
            .document
            .as_ref()
            .and_then(|loaded| loaded.pages.get(crop.page_index))
            .cloned();
        if let Some(path) = path.as_ref() {
            let _ = self.ensure_page_texture(ui.ctx(), path, crop.page_index);
        }
        let Some(page) = page else {
            return;
        };
        let Some(texture) = self.page_textures.get(&crop.page_index) else {
            return;
        };
        let page_w = page.width.max(1.0);
        let page_h = page.height.max(1.0);
        let uv = Rect::from_min_max(
            Pos2::new(crop.left / page_w, 1.0 - crop.top / page_h),
            Pos2::new(crop.right / page_w, 1.0 - crop.bottom / page_h),
        );
        let dest_width = ui.available_width().min(self.liquid_max_width);
        let aspect = ((crop.right - crop.left).max(1.0)) / ((crop.top - crop.bottom).max(1.0));
        let dest_height = (dest_width / aspect).clamp(72.0, 420.0);
        let (response, painter) =
            ui.allocate_painter(Vec2::new(dest_width, dest_height), Sense::hover());
        painter.image(texture.texture.id(), response.rect, uv, Color32::WHITE);
        ui.add_space(6.0);
    }

    fn show_review_source(&mut self, document: &LiquidDocument, block: usize) {
        let lines = liquid_block_source_lines(document, block);
        let Some(first) = lines.first() else { return };
        self.page_index = first.page_index;
        self.scroll_target_page = Some(first.page_index);
        self.liquid_provenance_highlight.clear();
        self.pending_source_lines = lines
            .iter()
            .map(|line| (line.page_index, line.line_index))
            .collect();
        self.finish_source_highlight();
    }

    /// Cached Review documents can be ready before any native character boxes.
    /// Keep the requested jump until those pages arrive, including after a
    /// queue-full retry. A later selection or tab change replaces the request.
    fn finish_source_highlight(&mut self) {
        if self.pending_source_lines.is_empty() {
            return;
        }
        let Some(loaded) = &self.document else { return };
        let mut missing: Vec<_> = self
            .pending_source_lines
            .iter()
            .map(|&(page, _)| page)
            .filter(|&page| loaded.text_chars.get(page).is_some_and(Option::is_none))
            .collect();
        if !missing.is_empty() {
            missing.sort_unstable();
            missing.dedup();
            let path = loaded.path.clone();
            for page in missing {
                self.enqueue_text_chars(&path, page);
            }
            return;
        }
        let lines = std::mem::take(&mut self.pending_source_lines);
        if let Some(geometry) =
            self.review_source_geometry_for_pages(lines.iter().map(|&(page, _)| page))
        {
            self.liquid_provenance_highlight = lines
                .iter()
                .filter_map(|line| geometry.get(line).map(|rect| (line.0, *rect)))
                .collect();
        }
    }

    fn liquid_block_provenance_rects(
        &mut self,
        document: &LiquidDocument,
        block_index: usize,
    ) -> Vec<(usize, PdfRect)> {
        let refs = liquid_block_source_lines(document, block_index);
        if refs.is_empty() {
            return Vec::new();
        }
        let Some(geometry) =
            self.review_source_geometry_for_pages(refs.iter().map(|line| line.page_index))
        else {
            return Vec::new();
        };
        refs.iter()
            .filter_map(|source| {
                geometry
                    .get(&(source.page_index, source.line_index))
                    .map(|rect| (source.page_index, *rect))
            })
            .collect()
    }

    fn review_source_geometry_for_pages(
        &mut self,
        pages: impl IntoIterator<Item = usize>,
    ) -> Option<Arc<HashMap<(usize, usize), PdfRect>>> {
        let loaded = self.document.as_ref()?;
        let cache = self
            .review_source_geometry
            .get_or_insert_with(Default::default);
        for index in pages {
            let buffer = loaded.text_chars.get(index).and_then(Option::as_ref);
            let Some(page) = loaded.pages.get(index) else {
                continue;
            };
            if let Some(previous) = cache.pages.get(&index) {
                if buffer.is_some_and(|chars| previous.ptr_eq(&Arc::downgrade(chars))) {
                    continue;
                }
                cache.pages.remove(&index);
                Arc::make_mut(&mut cache.rects).retain(|(p, _), _| *p != index);
            }
            if let Some(chars) = buffer {
                let rects = layout_roles::source_line_rects(index, page, chars);
                Arc::make_mut(&mut cache.rects)
                    .extend(rects.into_iter().map(|(line, rect)| ((index, line), rect)));
                cache.pages.insert(index, Arc::downgrade(chars));
            }
        }
        Some(Arc::clone(&cache.rects))
    }

    /// Rebuild the per-document Review caches when the ready document changes.
    fn refresh_review_derived(&mut self, document: &Arc<LiquidDocument>) {
        if self.review_derived.is_for(document) {
            return;
        }
        self.install_review_indexes(document, review_source::Indexes::new(document));
    }

    fn install_review_indexes(
        &mut self,
        document: &Arc<LiquidDocument>,
        mut indexes: review_source::Indexes,
    ) {
        if self.tts_controller.follow_epoch == Some(self.document_epoch)
            && self.tts_controller.follow_view == Some(self.view_mode)
            && !self.speech_follow_matches_current()
        {
            self.clear_speech_follow();
        }
        self.pending_reference_note = None;
        self.liquid_footnote_index = indexes.footnotes;
        self.review_references = indexes.references;
        indexes.derived.key = Some(Arc::downgrade(document));
        self.review_derived = indexes.derived;
    }

    /// #29: render a normally-hidden "furniture" block (header/footer/TOC/noise/table) as a
    /// dimmed, role-tagged line, so the reader can see what the reflow dropped.
    fn draw_liquid_hidden_furniture_block(&self, ui: &mut egui::Ui, block: &LiquidBlock) {
        let text = block.text.trim();
        if text.is_empty() {
            return;
        }
        let scale = self.liquid_text_scale;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add(egui::Label::new(
                RichText::new(format!("[{}]", block.role.prompt_name()))
                    .size(10.0 * scale)
                    .monospace()
                    .color(self.liquid_footnote_marker_color()),
            ));
            ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .size(12.0 * scale)
                        .italics()
                        .color(self.liquid_muted_color()),
                )
                .wrap()
                .selectable(true),
            );
        });
        ui.add_space(4.0);
    }

    /// #29: paint the provenance source-line highlights on `page_index` in the fixed-layout view.
    fn draw_liquid_provenance_overlay(
        &self,
        painter: &egui::Painter,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        for (_, pdf_rect) in self
            .liquid_provenance_highlight
            .iter()
            .filter(|(page, _)| *page == page_index)
        {
            let rect = placement.pdf_rect_to_screen(*pdf_rect);
            painter.rect_filled(rect, 2.0, Color32::from_rgba_unmultiplied(56, 132, 200, 56));
            painter.rect_stroke(
                rect,
                2.0,
                Stroke::new(1.5_f32, Color32::from_rgba_unmultiplied(38, 92, 158, 190)),
                egui::StrokeKind::Inside,
            );
        }
    }

    fn current_review_feedback_submission(&self) -> Option<ReviewFeedbackSubmission> {
        let (review_engine, review) = match self.view_mode {
            DocumentViewMode::Liquid => (
                "legacy_liquid",
                match &self.liquid_state {
                    LiquidState::Ready(document) => LiquidDocument::clone(document),
                    _ => return None,
                },
            ),
            DocumentViewMode::LiquidMode2 => (
                "liquid_mode2",
                match &self.liquid_mode2_state {
                    LiquidState::Ready(document) => LiquidDocument::clone(document),
                    _ => return None,
                },
            ),
            DocumentViewMode::Pdf => return None,
        };
        Some(ReviewFeedbackSubmission {
            schema_version: 1,
            submitted_at: comment_timestamp(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            review_engine: review_engine.to_owned(),
            user_feedback: self.review_feedback_comment.trim().to_owned(),
            review,
        })
    }

    fn submit_current_review_feedback(&mut self, ctx: &Context) {
        let Some(submission) = self.current_review_feedback_submission() else {
            self.push_error_notice(
                "Review Mode is not ready yet. Try again once the review is visible.".to_owned(),
            );
            return;
        };
        let tx = worker_waking_sender(self.review_feedback_tx.clone(), ctx.clone());
        self.review_feedback_sending = true;
        std::thread::spawn(move || {
            let result = send_review_feedback(&submission);
            let _ = tx.send(ReviewFeedbackEvent { result });
        });
        ctx.request_repaint_after(RENDER_POLL_INTERVAL);
    }

    fn poll_review_feedback(&mut self, ctx: &Context) {
        while let Ok(event) = self.review_feedback_rx.try_recv() {
            self.review_feedback_sending = false;
            match event.result {
                Ok(()) => {
                    self.review_feedback_dialog_open = false;
                    self.review_feedback_comment.clear();
                    self.status = "Review sent. Thank you for helping improve LawPDF.".to_owned();
                    self.push_info_notice(
                        "Review sent. Thank you for helping improve LawPDF.".to_owned(),
                    );
                }
                Err(error) => self.push_error_notice(error),
            }
            ctx.request_repaint();
        }
    }

    fn draw_review_feedback_ui(&mut self, ctx: &Context) {
        if !matches!(
            self.view_mode,
            DocumentViewMode::Liquid | DocumentViewMode::LiquidMode2
        ) {
            return;
        }

        if self.review_feedback_dialog_open {
            let mut open = true;
            let mut send = false;
            let mut cancel = false;
            egui::Window::new("Send Review Mode feedback")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.set_max_width(440.0);
                    ui.label(
                        "If you aren't happy with the review reading quality, send it to us for future improvement. Do not send any private information.",
                    );
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(
                            "Sending includes the generated review text and its layout metadata.",
                        )
                        .color(self.liquid_muted_color()),
                    );
                    ui.add_space(12.0);
                    ui.label("What didn't you like? (optional)");
                    ui.add(
                        egui::TextEdit::multiline(&mut self.review_feedback_comment)
                            .hint_text("For example: headings were wrong, footnotes were mixed into the text, or paragraphs were out of order.")
                            .desired_rows(4)
                            .desired_width(420.0)
                            .char_limit(4_000),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.review_feedback_sending,
                                egui::Button::new(if self.review_feedback_sending {
                                    "Sending..."
                                } else {
                                    "Send review"
                                }),
                            )
                            .clicked()
                        {
                            send = true;
                        }
                        if ui
                            .add_enabled(
                                !self.review_feedback_sending,
                                egui::Button::new("Cancel"),
                            )
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                });
            self.review_feedback_dialog_open = open && !cancel;
            if send {
                self.submit_current_review_feedback(ctx);
            }
        }
    }

    /// #32: while the (non-blocking, background) reflow finishes, give the reader instant
    /// one-click access to the original layout so opening a document never strands them on a
    /// blank spinner. NOTE: true per-page streaming reflow (first page paints, rest streams in)
    /// requires the LM2 job to emit partial documents — a bounded pipeline/event change in
    /// liquid2.rs, outside this src/app.rs UI lane; flagged to the coordinator.
    fn draw_liquid_loading_fallback(&mut self, ui: &mut egui::Ui, ctx: &Context) {
        ui.add_space(14.0);
        if ui
            .button("Read the original layout while this loads")
            .clicked()
        {
            self.set_view_mode(DocumentViewMode::Pdf, ctx);
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new("The reflow keeps processing in the background — switch back to Review Mode anytime.")
                .size(11.0)
                .color(self.liquid_muted_color()),
        );
    }

    /// #23: warn when a document is low-confidence to reflow, and offer the fixed layout —
    /// a wrong reflow costs more trust than no reflow. Non-blocking: the reflow still renders
    /// below, but the reader is told and given a one-click escape.
    fn draw_liquid_reflow_gate(&mut self, ui: &mut egui::Ui, ctx: &Context, hint: &str) {
        let scale = self.liquid_text_scale;
        let (fill, stroke, ink) = match self.liquid_theme {
            LiquidTheme::Dark => (
                Color32::from_rgb(58, 48, 30),
                Color32::from_rgb(140, 112, 58),
                Color32::from_rgb(232, 205, 150),
            ),
            _ => (
                Color32::from_rgb(252, 244, 222),
                Color32::from_rgb(219, 190, 122),
                Color32::from_rgb(122, 88, 28),
            ),
        };
        let muted = self.liquid_muted_color();
        let mut go_fixed = false;
        egui::Frame::NONE
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, stroke))
            .corner_radius(6)
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("This document may not reflow cleanly")
                        .size(13.0 * scale)
                        .strong()
                        .color(ink),
                );
                ui.add_space(3.0);
                ui.label(RichText::new(hint).size(11.5 * scale).color(muted));
                ui.add_space(7.0);
                if ui
                    .button(RichText::new("View fixed layout").size(11.5 * scale))
                    .on_hover_text("Open the original page layout instead")
                    .clicked()
                {
                    go_fixed = true;
                }
            });
        ui.add_space(10.0);
        if go_fixed {
            self.set_view_mode(DocumentViewMode::Pdf, ctx);
        }
    }

    fn draw_liquid_ocr_actions(&mut self, ui: &mut egui::Ui, ctx: &Context, mode2: bool) {
        ui.horizontal_wrapped(|ui| {
            let ocr_active = self.ocr_is_active();
            self.ocr_language_control(ui);
            if self.draw_local_ocr_button(ui, "Run OCR") {
                ctx.request_repaint_after(RENDER_POLL_INTERVAL);
            }
            if ui
                .add_enabled(!ocr_active, egui::Button::new("OCR PDF"))
                .on_hover_text(LOCAL_OCR_SAVE_HOVER)
                .clicked()
            {
                self.start_local_ocr_save();
                ctx.request_repaint_after(RENDER_POLL_INTERVAL);
            }
            if ui
                .add_enabled(!ocr_active, egui::Button::new("Cloud OCR PDF"))
                .on_hover_text(CLOUD_OCR_SAVE_HOVER)
                .clicked()
            {
                self.start_openrouter_ocr_save();
                ctx.request_repaint_after(RENDER_POLL_INTERVAL);
            }
            if has_usable_ocr_text(&self.ocr_states) && ui.button("Rebuild Review").clicked() {
                if mode2 {
                    self.liquid_mode2_state = LiquidState::Idle;
                    self.reset_liquid_mode2_jobs();
                    self.ensure_liquid_mode2_started(ctx);
                } else {
                    self.liquid_state = LiquidState::Idle;
                    self.ensure_liquid_started(ctx);
                }
                self.liquid_notice_dismissed = false;
            }
            if ocr_active {
                motion::busy(ui, self.settings.reduce_motion);
                ui.label(RichText::new(self.ocr_summary()).color(self.liquid_muted_color()));
            }
        });
        ui.add_space(12.0);
    }

    /// Draws a body paragraph. Inline footnote markers (wrapped in CALLOUT sentinels
    /// during extraction) are rendered as raised superscripts; those whose number
    /// resolves against `liquid_footnote_index` are drawn as tappable links and their
    /// screen rects are returned so the caller can anchor a footnote popover.
    fn draw_liquid_paragraph(
        &self,
        ui: &mut egui::Ui,
        text: &str,
        size: f32,
        color: Color32,
        strong: bool,
    ) -> Vec<(Rect, u16)> {
        let body_text = |value: &str| {
            let mut rich = RichText::new(value).size(size).color(color);
            if strong {
                rich = rich.strong();
            }
            rich
        };
        let has_callout = text.contains(crate::layout_roles::CALLOUT_START);
        if self.liquid_hide_footnotes && has_callout {
            let stripped = strip_liquid_footnote_callouts(text);
            ui.add(
                egui::Label::new(body_text(&stripped))
                    .wrap()
                    .selectable(true),
            );
            return Vec::new();
        }
        if !has_callout && !crate::hebrew::contains(text) {
            self.add_review_label(
                ui,
                egui::Label::new(body_text(text)).wrap().selectable(true),
                size,
            );
            return Vec::new();
        }

        // A single selectable galley preserves normal word wrapping and kerning
        // across callouts. Hit rectangles come from its actual laid-out cursors.
        let marker_color = self.liquid_footnote_marker_color();
        let muted_color = self.liquid_muted_color();
        let document = match self.view_mode {
            DocumentViewMode::Liquid => Some(&self.liquid_state),
            DocumentViewMode::LiquidMode2 => Some(&self.liquid_mode2_state),
            DocumentViewMode::Pdf => None,
        };
        let cached = match (document, self.review_reveal_block.get()) {
            (Some(LiquidState::Ready(document)), Some(block)) => {
                self.review_paragraph_cache.borrow_mut().get_or_layout(
                    document,
                    block,
                    text,
                    size,
                    color,
                    marker_color,
                    muted_color,
                    strong,
                    &self.liquid_footnote_index,
                    ui,
                )
            }
            _ => None,
        };
        let (galley, markers) = cached.unwrap_or_else(|| {
            let (job, markers) = review_paragraph::layout_job(
                text,
                size,
                color,
                marker_color,
                muted_color,
                strong,
                &self.liquid_footnote_index,
                ui.style(),
                ui.available_width(),
            );
            (bidi::layout(ui, job), markers)
        });
        let response = self.add_review_label(
            ui,
            egui::Label::new(Arc::clone(&galley)).selectable(true),
            size,
        );
        review_paragraph::marker_rects(&galley, response.rect.min, &markers)
    }

    /// Theme-aware accent for tappable footnote markers in the Liquid view.
    fn liquid_footnote_marker_color(&self) -> Color32 {
        match self.liquid_theme {
            LiquidTheme::Paper => chrome::OXBLOOD,
            LiquidTheme::Sepia => Color32::from_rgb(120, 74, 38),
            LiquidTheme::Dark => Color32::from_rgb(126, 176, 222),
        }
    }

    /// Renders an open footnote popover anchored at a body marker's rect. Open state
    /// lives in egui memory (keyed by `popup_id`); it closes on a click outside.
    fn draw_liquid_footnote_popover(
        &mut self,
        ui: &egui::Ui,
        popup_id: egui::Id,
        anchor: Rect,
        number: u16,
        body: &str,
    ) {
        let (fill, stroke, label_color, body_color) = match self.liquid_theme {
            LiquidTheme::Paper => (
                Color32::from_rgb(252, 249, 242),
                Color32::from_rgb(213, 202, 181),
                self.liquid_footnote_marker_color(),
                Color32::from_rgb(60, 55, 48),
            ),
            LiquidTheme::Sepia => (
                Color32::from_rgb(245, 235, 214),
                Color32::from_rgb(201, 179, 139),
                self.liquid_footnote_marker_color(),
                Color32::from_rgb(70, 54, 36),
            ),
            LiquidTheme::Dark => (
                Color32::from_rgb(45, 43, 39),
                Color32::from_rgb(96, 88, 73),
                self.liquid_footnote_marker_color(),
                Color32::from_rgb(210, 205, 196),
            ),
        };
        let scale = self.liquid_text_scale;
        egui::Popup::new(popup_id, ui.ctx().clone(), anchor, ui.layer_id())
            .open_memory(None)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .gap(4.0)
            .width(320.0)
            .frame(
                egui::Frame::popup(ui.style())
                    .fill(fill)
                    .stroke(Stroke::new(1.0_f32, stroke)),
            )
            .show(|ui| {
                ui.set_max_width(320.0);
                ui.label(
                    RichText::new(format!("Footnote {number}"))
                        .size(11.0 * scale)
                        .strong()
                        .color(label_color),
                );
                ui.add_space(3.0);
                self.draw_note_reference_text(
                    ui,
                    number,
                    body,
                    13.0 * scale,
                    body_color,
                    label_color,
                );
                ui.separator();
                self.draw_footnote_sources(ui, &number.to_string(), body);
            });
    }

    fn draw_review_heading(
        &self,
        ui: &mut egui::Ui,
        text: &str,
        primary: bool,
        scale: f32,
        ink: Color32,
    ) {
        let kind = liquid_outline_marker_kind(text);
        let canonical = liquid_outline_canonical_unnumbered_heading(text);
        let part = primary
            && (matches!(
                kind,
                Some(LiquidOutlineMarkerKind::Roman | LiquidOutlineMarkerKind::Section)
            ) || canonical);
        let display = if canonical {
            liquid_outline_canonical_name(text).to_ascii_uppercase()
        } else {
            // The body font lacks U+2217, a common author-note marker.
            text.replace('∗', "*")
        };
        if part {
            ui.add_space(36.0);
            ui.add(
                bidi::label(
                    ui,
                    RichText::new(display)
                        .size(if canonical { 21.0 } else { 23.0 } * scale)
                        .strong()
                        .color(ink),
                )
                .wrap(),
            );
            ui.add_space(7.0);
            let width = ui
                .available_width()
                .min(if canonical { 56.0 } else { 88.0 });
            let (rule, _) = ui.allocate_exact_size(Vec2::new(width, 1.5), Sense::hover());
            ui.painter().rect_filled(
                rule,
                0.5,
                Color32::from_rgba_unmultiplied(164, 119, 63, 190),
            );
            ui.add_space(12.0);
        } else if primary {
            ui.add_space(26.0);
            ui.add(
                bidi::label(
                    ui,
                    RichText::new(display)
                        .size(18.5 * scale)
                        .strong()
                        .color(ink),
                )
                .wrap(),
            );
            ui.add_space(9.0);
        } else {
            ui.add_space(18.0);
            ui.add(
                bidi::label(
                    ui,
                    RichText::new(display)
                        .size(15.5 * scale)
                        .strong()
                        .color(ink.linear_multiply(0.78)),
                )
                .wrap(),
            );
            ui.add_space(7.0);
        }
    }

    /// Returns footnote-marker hit rects (screen space) so the caller can drive
    /// tap-to-view popovers; empty for blocks with no clickable markers.
    fn draw_liquid_block(
        &self,
        ui: &mut egui::Ui,
        block: &LiquidBlock,
        continued_abstract: bool,
    ) -> Vec<(Rect, u16)> {
        let s = self.liquid_text_scale; // scale factor for all body text in Liquid view
        let ink = self.liquid_ink_color();
        let muted = self.liquid_muted_color();
        let mut marker_hits = Vec::new();
        match block.role {
            LiquidBlockRole::Title => {
                ui.add_space(8.0);
                marker_hits = self.draw_liquid_paragraph(ui, &block.text, 30.0 * s, ink, true);
                ui.add_space(14.0);
            }
            LiquidBlockRole::Heading => {
                self.draw_review_heading(ui, &block.text, true, s, ink);
            }
            LiquidBlockRole::Subheading => {
                self.draw_review_heading(ui, &block.text, false, s, ink);
            }
            LiquidBlockRole::Definition => {
                self.draw_liquid_callout_block(
                    ui,
                    block.label.as_deref().unwrap_or("Definition"),
                    &block.text,
                    Color32::from_rgb(116, 77, 30),
                    Color32::from_rgb(255, 248, 232),
                    Color32::from_rgb(224, 183, 102),
                );
            }
            LiquidBlockRole::KeyClause => {
                self.draw_liquid_callout_block(
                    ui,
                    block.label.as_deref().unwrap_or("Key clause"),
                    &block.text,
                    Color32::from_rgb(53, 95, 58),
                    Color32::from_rgb(239, 249, 239),
                    Color32::from_rgb(148, 194, 151),
                );
            }
            LiquidBlockRole::Marginalia => {
                self.draw_liquid_marginalia_block(
                    ui,
                    block.label.as_deref().unwrap_or("Note"),
                    &block.text,
                );
            }
            LiquidBlockRole::Explainer => {
                self.draw_liquid_callout_block(
                    ui,
                    block.label.as_deref().unwrap_or("Explainer"),
                    &block.text,
                    Color32::from_rgb(42, 84, 131),
                    Color32::from_rgb(238, 246, 255),
                    Color32::from_rgb(148, 188, 229),
                );
            }
            LiquidBlockRole::Takeaway => {
                self.draw_liquid_callout_block(
                    ui,
                    block.label.as_deref().unwrap_or("Takeaway"),
                    &block.text,
                    Color32::from_rgb(45, 102, 81),
                    Color32::from_rgb(236, 249, 244),
                    Color32::from_rgb(127, 193, 168),
                );
            }
            LiquidBlockRole::Holding => {
                self.draw_liquid_callout_block(
                    ui,
                    block.label.as_deref().unwrap_or("Holding"),
                    &block.text,
                    Color32::from_rgb(111, 76, 37),
                    Color32::from_rgb(255, 244, 224),
                    Color32::from_rgb(222, 172, 98),
                );
            }
            LiquidBlockRole::Issue => {
                self.draw_liquid_callout_block(
                    ui,
                    block.label.as_deref().unwrap_or("Issue"),
                    &block.text,
                    Color32::from_rgb(122, 55, 72),
                    Color32::from_rgb(254, 240, 244),
                    Color32::from_rgb(222, 148, 166),
                );
            }
            LiquidBlockRole::Clause => {
                self.draw_liquid_list_item(ui, &block.text);
            }
            LiquidBlockRole::ListItem => {
                self.draw_liquid_list_item(ui, &block.text);
            }
            LiquidBlockRole::Quote => {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.separator();
                    ui.add_space(10.0);
                    if block.text.contains(crate::layout_roles::CALLOUT_START) {
                        ui.vertical(|ui| {
                            marker_hits.extend(self.draw_liquid_paragraph(
                                ui,
                                &block.text,
                                17.0 * s,
                                ink,
                                false,
                            ));
                        });
                    } else {
                        ui.add(
                            bidi::label(
                                ui,
                                RichText::new(&block.text)
                                    .size(17.0 * s)
                                    .italics()
                                    .color(self.liquid_ink_color()),
                            )
                            .wrap(),
                        );
                    }
                });
                ui.add_space(6.0);
            }
            LiquidBlockRole::Caption => {
                self.draw_liquid_caption_block(
                    ui,
                    block.label.as_deref().unwrap_or("Caption"),
                    &block.text,
                );
            }
            LiquidBlockRole::Table => {
                self.draw_liquid_caption_block(ui, "Table", &block.text);
            }
            LiquidBlockRole::Paragraph => {
                for (index, part) in review_paragraph_display_parts(&block.text)
                    .into_iter()
                    .enumerate()
                {
                    if index > 0 {
                        ui.add_space(REVIEW_PARAGRAPH_GAP);
                    }
                    marker_hits.extend(self.draw_liquid_paragraph(ui, part, 17.0 * s, ink, false));
                }
                ui.add_space(REVIEW_PARAGRAPH_GAP);
            }
            LiquidBlockRole::Lead => {
                ui.add_space(2.0);
                ui.add(
                    bidi::label(
                        ui,
                        RichText::new(&block.text)
                            .size(20.0 * s)
                            .color(self.liquid_ink_color()),
                    )
                    .wrap()
                    .selectable(true),
                );
                ui.add_space(14.0);
            }
            LiquidBlockRole::Abstract => {
                self.draw_liquid_callout_block(
                    ui,
                    if continued_abstract { "" } else { "Abstract" },
                    &block.text,
                    Color32::from_rgb(50, 80, 130),
                    Color32::from_rgb(240, 244, 250),
                    Color32::from_rgb(176, 196, 222),
                );
            }
            LiquidBlockRole::Syllabus => {
                self.draw_liquid_callout_block(
                    ui,
                    "Syllabus",
                    &block.text,
                    Color32::from_rgb(50, 80, 130),
                    Color32::from_rgb(240, 244, 250),
                    Color32::from_rgb(176, 196, 222),
                );
            }
            LiquidBlockRole::AuthorInfo => {
                ui.add_space(4.0);
                ui.add(
                    bidi::label(
                        ui,
                        RichText::new(&block.text)
                            .size(15.0 * s)
                            .italics()
                            .color(muted),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
            }
            LiquidBlockRole::Metadata => {
                self.draw_liquid_metadata_group(ui, std::slice::from_ref(block));
            }
            LiquidBlockRole::Header
            | LiquidBlockRole::Footer
            | LiquidBlockRole::Footnote
            | LiquidBlockRole::Contents
            | LiquidBlockRole::Noise => {}
            LiquidBlockRole::SectionBreak => {
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 120.0).max(0.0) / 2.0);
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(120.0, 1.0), egui::Sense::hover());
                    ui.painter().hline(
                        rect.x_range(),
                        rect.center().y,
                        Stroke::new(1.0_f32, muted),
                    );
                });
                ui.add_space(16.0);
            }
        }
        marker_hits
    }

    fn draw_liquid_caption_block(&self, ui: &mut egui::Ui, label: &str, text: &str) {
        let s = self.liquid_text_scale;
        ui.add_space(2.0);
        ui.horizontal_top(|ui| {
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(label)
                        .size(11.0 * s)
                        .strong()
                        .color(self.liquid_muted_color()),
                );
                ui.add_space(1.0);
                ui.add(
                    bidi::label(
                        ui,
                        RichText::new(text)
                            .size(14.0 * s)
                            .italics()
                            .color(self.liquid_muted_color()),
                    )
                    .wrap()
                    .selectable(true),
                );
            });
        });
        ui.add_space(8.0);
    }

    fn draw_liquid_marginalia_block(&self, ui: &mut egui::Ui, label: &str, text: &str) {
        let body = callout_body_text(label, text);
        ui.add_space(2.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(128.0, 18.0),
                egui::Layout::top_down(Align::RIGHT),
                |ui| {
                    ui.add(
                        bidi::label(
                            ui,
                            RichText::new(label)
                                .size(12.0 * self.liquid_text_scale)
                                .strong()
                                .color(self.liquid_muted_color()),
                        )
                        .wrap(),
                    );
                },
            );
            ui.add_space(12.0);
            ui.add(
                bidi::label(
                    ui,
                    RichText::new(body)
                        .size(16.0 * self.liquid_text_scale)
                        .color(self.liquid_ink_color()),
                )
                .wrap()
                .selectable(true),
            );
        });
        ui.add_space(6.0);
    }

    fn draw_liquid_list_item(&self, ui: &mut egui::Ui, text: &str) {
        let item = liquid_list_item_parts(text);
        ui.horizontal_top(|ui| {
            ui.add_space((item.indent_level as f32) * 22.0);
            ui.allocate_ui_with_layout(
                Vec2::new(42.0, 18.0),
                egui::Layout::top_down(Align::RIGHT),
                |ui| {
                    ui.label(
                        RichText::new(item.marker)
                            .size(16.0)
                            .strong()
                            .color(self.liquid_muted_color()),
                    );
                },
            );
            ui.add_space(8.0);
            ui.add(
                bidi::label(
                    ui,
                    RichText::new(item.body)
                        .size(17.0 * self.liquid_text_scale)
                        .color(self.liquid_ink_color()),
                )
                .wrap()
                .selectable(true),
            );
        });
        ui.add_space(5.0);
    }

    fn draw_liquid_callout_block(
        &self,
        ui: &mut egui::Ui,
        label: &str,
        text: &str,
        label_color: Color32,
        fill: Color32,
        stroke_color: Color32,
    ) {
        let body_text = callout_body_text(label, text);
        let dark = self.liquid_theme == LiquidTheme::Dark;
        let fill = if dark { Color32::from_rgb(38, 45, 57) } else { fill };
        let stroke_color = if dark { Color32::from_rgb(103, 117, 137) } else { stroke_color };
        let label_color = if dark { Color32::from_rgb(183, 205, 225) } else { label_color };
        egui::Frame::NONE
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, stroke_color))
            .corner_radius(6)
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                if !label.is_empty() {
                    ui.label(
                        RichText::new(label)
                            .size(12.0 * self.liquid_text_scale)
                            .strong()
                            .color(label_color),
                    );
                    ui.add_space(3.0);
                }
                ui.add(
                    bidi::label(
                        ui,
                        RichText::new(body_text)
                            .size(17.0 * self.liquid_text_scale)
                            .color(self.liquid_ink_color()),
                    )
                    .wrap()
                    .selectable(true),
                );
            });
        ui.add_space(10.0);
    }

    fn draw_liquid_metadata_group(&self, ui: &mut egui::Ui, metadata: &[LiquidBlock]) {
        let parts = compact_liquid_metadata_parts(metadata);
        if parts.is_empty() {
            return;
        }

        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Context")
                    .size(12.0 * self.liquid_text_scale)
                    .strong()
                    .color(self.liquid_muted_color()),
            );
            for (index, part) in parts.iter().enumerate() {
                if index > 0 {
                    ui.label(
                        RichText::new("·")
                            .size(13.0 * self.liquid_text_scale)
                            .color(self.liquid_muted_color()),
                    );
                }
                ui.label(
                    RichText::new(part)
                        .size(14.0 * self.liquid_text_scale)
                        .color(self.liquid_muted_color()),
                );
            }
        });
        ui.add_space(7.0);
    }

    fn draw_liquid_notes(&mut self, ui: &mut egui::Ui, document: &LiquidDocument, notes: &[usize]) {
        if notes.is_empty() {
            return;
        }

        ui.add_space(22.0);
        ui.separator();
        ui.add_space(6.0);
        egui::CollapsingHeader::new(
            RichText::new(format!("Notes ({})", notes.len())).color(self.liquid_ink_color()),
        )
        .default_open(false)
        .show(ui, |ui| {
            ui.add_space(4.0);
            for (index, &block_index) in notes.iter().enumerate() {
                let note = &document.blocks[block_index];
                let parts = split_fused_review_notes(&note.text);
                let entries = if parts.is_empty() {
                    vec![((index + 1).to_string(), note.text.trim().to_owned())]
                } else {
                    parts
                };
                for (marker, body) in entries {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(52.0, 18.0),
                            egui::Layout::top_down(Align::RIGHT),
                            |ui| {
                                ui.label(
                                    RichText::new(&marker)
                                        .size(11.0)
                                        .strong()
                                        .color(self.liquid_muted_color()),
                                );
                            },
                        );
                        ui.add_space(8.0);
                        if let Ok(number) = marker.parse::<u16>() {
                            self.draw_note_reference_text(
                                ui,
                                number,
                                &body,
                                14.0,
                                self.liquid_muted_color(),
                                self.liquid_footnote_marker_color(),
                            );
                        } else {
                            ui.add(
                                bidi::label(
                                    ui,
                                    RichText::new(&body)
                                        .size(14.0)
                                        .color(self.liquid_muted_color()),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        }
                    });
                    self.draw_footnote_sources(ui, &format!("list-{index}-{marker}"), &body);
                    ui.add_space(7.0);
                }
            }
        });
    }

    /// Theme-aware main text color for Liquid view reading controls and body text.
    fn liquid_ink_color(&self) -> Color32 {
        match self.liquid_theme {
            LiquidTheme::Paper => INK,
            LiquidTheme::Sepia => Color32::from_rgb(65, 48, 32),
            LiquidTheme::Dark => Color32::from_rgb(232, 228, 220),
        }
    }

    /// Theme-aware secondary text color for Liquid view.
    fn liquid_muted_color(&self) -> Color32 {
        match self.liquid_theme {
            LiquidTheme::Paper => MUTED_INK,
            LiquidTheme::Sepia => Color32::from_rgb(125, 100, 75),
            LiquidTheme::Dark => Color32::from_rgb(170, 165, 155),
        }
    }

    fn draw_review_full_prepare_prompt(&mut self, ui: &mut egui::Ui, ctx: &Context) {
        let Some(page_count) = self.document.as_ref().map(|document| document.page_count) else {
            return;
        };
        if self.liquid_mode2_complete
            || self.liquid_mode2_full_spawned
            || review_allows_automatic_full_prepare(page_count)
            || page_count <= review_opening_page_count(page_count)
        {
            return;
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new(format!(
                "Showing the first {} pages of {}. Preparing the rest can pause the app for a few seconds.",
                review_opening_page_count(page_count),
                page_count
            ))
            .size(12.0)
            .color(self.liquid_muted_color()),
        );
        if ui
            .button(format!("Prepare entire {page_count}-page document"))
            .clicked()
        {
            self.request_full_review_prepare(ctx);
        }
        ui.add_space(6.0);
    }

    fn draw_liquid_controls(&mut self, ui: &mut egui::Ui, document: &LiquidDocument) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Text size")
                    .size(11.0)
                    .color(self.liquid_muted_color()),
            );
            let mut scale = self.liquid_text_scale;
            let scale_label = format!("{:.0}%", scale * 100.0);
            if ui
                .add(
                    egui::Slider::new(&mut scale, 0.65..=1.85)
                        .step_by(0.05)
                        .show_value(false)
                        .text(scale_label),
                )
                .changed()
            {
                self.liquid_text_scale = scale.clamp(0.65, 1.85);
            }
            ui.add_space(12.0);

            ui.label(
                RichText::new("Max width")
                    .size(11.0)
                    .color(self.liquid_muted_color()),
            );
            let mut w = self.liquid_max_width;
            if ui
                .add(
                    egui::Slider::new(&mut w, 480.0..=1280.0)
                        .step_by(20.0)
                        .show_value(true)
                        .text("px"),
                )
                .changed()
            {
                self.liquid_max_width = w.clamp(480.0, 1280.0);
            }
            ui.add_space(12.0);

            let theme_label = match self.liquid_theme {
                LiquidTheme::Paper => "Paper",
                LiquidTheme::Sepia => "Sepia",
                LiquidTheme::Dark => "Dark",
            };
            if ui
                .button(
                    RichText::new(format!("Theme: {}", theme_label))
                        .size(11.0)
                        .color(self.liquid_ink_color()),
                )
                .clicked()
            {
                self.liquid_theme = match self.liquid_theme {
                    LiquidTheme::Paper => LiquidTheme::Sepia,
                    LiquidTheme::Sepia => LiquidTheme::Dark,
                    LiquidTheme::Dark => LiquidTheme::Paper,
                };
                self.liquid_theme_follows_appearance = false;
            }
            if ui.button(RichText::new("Reset").size(11.0)).clicked() {
                self.liquid_text_scale = 1.0;
                self.liquid_max_width = REVIEW_DEFAULT_MAX_WIDTH;
                self.liquid_theme_follows_appearance = true;
                self.liquid_theme = if ui.ctx().theme() == egui::Theme::Dark { LiquidTheme::Dark } else { LiquidTheme::Paper };
            }
            let details = ui.menu_button(
                RichText::new(if document.warnings.is_empty() {
                    "ⓘ"
                } else {
                    "ⓘ!"
                })
                .size(14.0),
                |ui| {
                    ui.set_max_width(520.0);
                    self.draw_liquid_review_details(ui, document);
                },
            );
            details
                .response
                .on_hover_text("Review engine, cleanup, linking, and warning details");
            ui.add_space(12.0);
            if ui
                .button(RichText::new("☹").size(17.0))
                .on_hover_text("Unhappy with the review? Send it to our server to help improve future updates.")
                .clicked()
            {
                self.review_feedback_dialog_open = true;
            }
            ui.add_space(12.0);
            let footnotes_label = if self.liquid_hide_footnotes {
                "Show footnotes"
            } else {
                "Hide footnotes"
            };
            if ui
                .button(
                    RichText::new(footnotes_label)
                        .size(11.0)
                        .color(self.liquid_ink_color()),
                )
                .on_hover_text("Hide footnote markers, margin notes, and the notes list")
                .clicked()
            {
                self.liquid_hide_footnotes = !self.liquid_hide_footnotes;
            }
            ui.add_space(12.0);
            // #29: reveal normally-hidden furniture (headers/footers/TOC/noise/tables).
            let furniture_label = if self.liquid_show_hidden_furniture {
                "Hide furniture"
            } else {
                "Show furniture"
            };
            if ui
                .button(
                    RichText::new(furniture_label)
                        .size(11.0)
                        .color(self.liquid_ink_color()),
                )
                .on_hover_text(
                    "Reveal headers, page numbers, TOC, and other hidden furniture as dimmed lines",
                )
                .clicked()
            {
                self.liquid_show_hidden_furniture = !self.liquid_show_hidden_furniture;
            }
            ui.add_space(12.0);
            let pending = self.pending_liquid_feedback_count();
            if ui
                .add_enabled(
                    pending > 0,
                    egui::Button::new(
                        RichText::new(format!("Retrain Liquid ({pending})")).size(11.0),
                    ),
                )
                .on_hover_text("Export pending Liquid annotations into the retraining queue")
                .clicked()
            {
                self.queue_pending_liquid_feedback_for_retraining();
            }
        });
        ui.add_space(6.0);
    }

    fn pending_liquid_feedback_count(&self) -> usize {
        self.liquid_feedback
            .iter()
            .filter(|entry| entry.submitted_at.is_none())
            .count()
    }

    fn upsert_liquid_feedback(
        &mut self,
        liquid_document: &LiquidDocument,
        block_index: usize,
        block: &LiquidBlock,
        expected_role: Option<LiquidBlockRole>,
    ) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let id = liquid_feedback_id(&liquid_document.source_signature, block_index, block);
        let now = comment_timestamp();
        if let Some(entry) = self.liquid_feedback.iter_mut().find(|entry| entry.id == id) {
            entry.expected_role = expected_role;
            entry.original_role = block.role;
            entry.block_text = block.text.clone();
            entry.source_lines = liquid_block_source_lines(liquid_document, block_index).to_vec();
            entry.updated_at = now;
            entry.submitted_at = None;
        } else {
            self.liquid_feedback.push(LiquidFeedback {
                id,
                document_path: document.path.clone(),
                document_title: document.title.clone(),
                source_signature: liquid_document.source_signature.clone(),
                block_index,
                original_role: block.role,
                expected_role,
                block_text: block.text.clone(),
                source_lines: liquid_block_source_lines(liquid_document, block_index).to_vec(),
                note: String::new(),
                created_at: now.clone(),
                updated_at: now,
                submitted_at: None,
            });
        }
        self.save_current_liquid_feedback();
        self.status = format!(
            "{} Liquid annotation(s) pending.",
            self.pending_liquid_feedback_count()
        );
    }

    /// #30: apply a reader's quick correction — records the block-level feedback (existing
    /// retrain path) AND appends per-source-line records in the human-gold audit schema
    /// (path/page_index/line_index/text/gold_role) so reader corrections feed the label pipeline.
    fn apply_reader_correction(
        &mut self,
        liquid_document: &LiquidDocument,
        block_index: usize,
        block: &LiquidBlock,
        expected_role: LiquidBlockRole,
        gold_role: &str,
        action: &str,
    ) {
        match &mut self.liquid_mode2_state {
            LiquidState::Ready(document) => {
                let _ = apply_live_review_correction(
                    Arc::make_mut(document),
                    block_index,
                    expected_role,
                );
                self.review_derived = ReviewDerivedCache::default();
            }
            _ => {}
        }
        match &mut self.liquid_state {
            LiquidState::Ready(document) => {
                let _ = apply_live_review_correction(
                    Arc::make_mut(document),
                    block_index,
                    expected_role,
                );
            }
            _ => {}
        }
        self.upsert_liquid_feedback(liquid_document, block_index, block, Some(expected_role));
        let source_lines = liquid_block_source_lines(liquid_document, block_index);
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let ts = comment_timestamp();
        match append_reader_corrections(document, source_lines, gold_role, action, &ts) {
            Ok(count) => {
                self.status = format!("Correction logged ({action}, {count} line(s)).");
            }
            Err(error) => {
                self.push_error_notice(format!("Correction saved; audit log failed: {error}"));
            }
        }
    }

    /// #30: log a doc-level "reflow rejected" signal when the reader leaves a Liquid view for
    /// the fixed layout — a cheap negative signal about reflow quality for the whole document.
    fn log_reflow_rejected(&mut self, from: DocumentViewMode) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let ts = comment_timestamp();
        let from = match from {
            DocumentViewMode::Liquid => "liquid",
            DocumentViewMode::LiquidMode2 => "liquid_mode2",
            DocumentViewMode::Pdf => "pdf",
        };
        if let Err(error) = append_reader_event(document, "reflow_rejected", from, &ts) {
            self.push_error_notice(format!("Could not log reflow feedback: {error}"));
        }
    }

    fn save_current_liquid_feedback(&mut self) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        match save_liquid_feedback(document, &self.liquid_feedback) {
            Ok(()) => {}
            Err(error) => {
                self.push_error_notice(error);
            }
        }
    }

    fn queue_pending_liquid_feedback_for_retraining(&mut self) {
        let pending = self
            .liquid_feedback
            .iter()
            .filter(|entry| entry.submitted_at.is_none())
            .cloned()
            .collect::<Vec<_>>();
        if pending.is_empty() {
            return;
        }
        let submitted_at = comment_timestamp();
        match save_liquid_retrain_queue(&pending, &submitted_at) {
            Ok(path) => {
                for entry in &mut self.liquid_feedback {
                    if entry.submitted_at.is_none() {
                        entry.submitted_at = Some(submitted_at.clone());
                        entry.updated_at = submitted_at.clone();
                    }
                }
                self.save_current_liquid_feedback();
                self.status = format!(
                    "Queued {} Liquid annotation(s) for retraining: {}",
                    pending.len(),
                    path.display()
                );
            }
            Err(error) => {
                self.push_error_notice(error);
            }
        }
    }

    fn draw_document(&mut self, ctx: &Context) {
        self.text_box_action_rect = None;
        self.comment_action_rect = None;
        if self.sbs_mode.is_some() {
            self.draw_comparison_controls(ctx);
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(self.app_palette().canvas))
            .show(ctx, |ui| {
                self.chrome.document_rect = Some(ui.max_rect());
                if self.document.is_none() {
                    if self.opening_preview.is_some() {
                        self.draw_opening_preview(ui);
                    } else {
                        self.draw_empty_state(ui, ctx);
                    }
                    return;
                }

                // CentralPanel sets its minimum size to the whole available
                // area. Use a child with the reader's actual scroll extent.
                let mut reader;
                let ui =
                    if self.view_mode == DocumentViewMode::LiquidMode2 && self.sbs_mode.is_none() {
                        let viewport = self.review_viewport(ui.max_rect());
                        reader = ui.new_child(egui::UiBuilder::new().max_rect(viewport));
                        reader.set_clip_rect(ui.clip_rect().intersect(viewport));
                        &mut reader
                    } else {
                        ui
                    };
                if self.fit_width_on_first_draw && self.sbs_mode.is_none() {
                    self.fit_width_on_first_draw = false;
                    if let Some(page) = self
                        .document
                        .as_ref()
                        .and_then(|document| document.pages.first())
                    {
                        let zoom =
                            fit_page_zoom(ui.available_size(), page.width, page.height, false);
                        self.set_pointer_zoom(zoom);
                    }
                }

                if self.sbs_mode.is_some() {
                    self.draw_sbs_document(ui, ctx);
                    return;
                }

                if self.review_pdf_split && matches!(self.liquid_mode2_state, LiquidState::Ready(_))
                {
                    self.ensure_liquid_mode2_started(ctx);
                    ui.columns(2, |columns| {
                        if let Some(pos) = ctx
                            .input(|i| i.pointer.press_origin().filter(|_| i.pointer.any_pressed()))
                        {
                            let original = if columns[0].max_rect().contains(pos) {
                                Some(false)
                            } else if columns[1].max_rect().contains(pos) {
                                Some(true)
                            } else {
                                None
                            };
                            if let Some(original) = original
                                && self.search_state.split_original != original
                            {
                                self.search_state.split_original = original;
                                if self.search_state.open {
                                    ctx.memory_mut(|m| {
                                        m.request_focus(egui::Id::new("lawpdf-find"))
                                    });
                                }
                            }
                        }
                        self.draw_liquid_mode2_document(&mut columns[0], ctx);
                        self.draw_review_source_page(&mut columns[1], ctx);
                    });
                    return;
                }

                if self.view_mode == DocumentViewMode::Liquid {
                    self.ensure_liquid_started(ctx);
                    self.draw_liquid_document(ui, ctx);
                    return;
                }
                if self.view_mode == DocumentViewMode::LiquidMode2 {
                    self.ensure_liquid_mode2_started(ctx);
                    // Preparing the reflow used to replace the document with a
                    // spinner, which stops the reader dead for as long as it
                    // takes. Keep the original page up and float a small card
                    // over it instead; the switch happens by itself below.
                    if matches!(
                        self.liquid_mode2_state,
                        LiquidState::PreparingText | LiquidState::Preparing
                    ) {
                        self.liquid_mode2_reveal_at = None;
                        self.draw_liquid_pending_overlay(ctx);
                    } else {
                        if self.liquid_mode2_reveal_at.is_none()
                            && matches!(self.liquid_mode2_state, LiquidState::Ready(_))
                        {
                            self.liquid_mode2_reveal_at = Some(ctx.input(|input| input.time));
                            self.begin_review_reveal(ctx, ui.max_rect());
                        }
                        self.draw_liquid_mode2_document(ui, ctx);
                        return;
                    }
                }

                let Some(document_layout) = self.cached_document_layout() else {
                    return;
                };
                let Some(path) = self.document.as_ref().map(|document| document.path.clone())
                else {
                    return;
                };

                let document_scroll_style = &mut ui.style_mut().spacing.scroll;
                document_scroll_style.floating = false;
                document_scroll_style.bar_width = 10.0;
                document_scroll_style.handle_min_length = 48.0;
                document_scroll_style.dormant_background_opacity = 0.18;
                document_scroll_style.dormant_handle_opacity = 0.62;

                let resume_offset =
                    self.pending_resume_fraction
                        .take()
                        .and_then(|(page, fraction)| {
                            document_layout.pages.get(page).map(|layout| {
                                self.scroll_target_page = None;
                                Vec2::new(
                                    0.0,
                                    layout.top + layout.display_size.y * fraction.clamp(0.0, 1.0),
                                )
                            })
                        });
                let requested_scroll_offset =
                    resume_offset.or_else(|| self.pending_document_scroll_offset.take());
                let mut document_scroll_area = egui::ScrollArea::both()
                    .id_salt("document_pages")
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(
                        egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible,
                    );
                if let Some(offset) = requested_scroll_offset {
                    document_scroll_area = document_scroll_area.scroll_offset(offset);
                }

                let document_scroll_output =
                    document_scroll_area.show_viewport(ui, |ui, viewport| {
                        let requested_scroll_target = self.scroll_target_page;
                        let mut closest_visible_page =
                            requested_scroll_target.unwrap_or(self.page_index);
                        let mut closest_visible_distance = f32::MAX;

                        let content_width =
                            document_canvas_width(viewport.width(), document_layout.max_page_width);
                        let content_height = document_layout.content_height;
                        let page_layouts = &document_layout.pages;

                        let (content_rect, _) = ui.allocate_exact_size(
                            Vec2::new(content_width, content_height),
                            Sense::hover(),
                        );

                        let zoom_delta = ctx.input(|input| {
                            if input.modifiers.ctrl {
                                input.zoom_delta()
                            } else {
                                1.0
                            }
                        });
                        let clip_rect = ui.clip_rect();
                        if (zoom_delta - 1.0).abs() > f32::EPSILON {
                            if let Some(pointer) = ctx.input(|input| input.pointer.hover_pos()) {
                                if clip_rect.contains(pointer) && !page_layouts.is_empty() {
                                    let pointer_in_viewport = pointer - clip_rect.min;
                                    let anchor_content = Pos2::new(
                                        viewport.left() + pointer_in_viewport.x,
                                        viewport.top() + pointer_in_viewport.y,
                                    );
                                    let mut anchor_page = 0usize;
                                    let mut anchor_distance = f32::MAX;
                                    for (page_index, page_layout) in page_layouts.iter().enumerate()
                                    {
                                        let top = page_layout.top;
                                        let bottom = page_layout.bottom();
                                        if anchor_content.y >= top && anchor_content.y <= bottom {
                                            anchor_page = page_index;
                                            break;
                                        }
                                        let distance = (anchor_content.y - top)
                                            .abs()
                                            .min((anchor_content.y - bottom).abs());
                                        if distance < anchor_distance {
                                            anchor_distance = distance;
                                            anchor_page = page_index;
                                        }
                                    }

                                    let old_size = page_layouts[anchor_page].display_size;
                                    let old_top = page_layouts[anchor_page].top;
                                    let old_left = (content_width - old_size.x).max(0.0) * 0.5;
                                    let y_fraction = if old_size.y > 0.0 {
                                        ((anchor_content.y - old_top) / old_size.y).clamp(0.0, 1.0)
                                    } else {
                                        0.0
                                    };
                                    let x_fraction = if old_size.x > 0.0 {
                                        ((anchor_content.x - old_left) / old_size.x).clamp(0.0, 1.0)
                                    } else {
                                        0.5
                                    };

                                    let new_zoom =
                                        normalized_pdf_zoom(self.target_zoom * zoom_delta);
                                    let mut new_content_width =
                                        document_canvas_width(viewport.width(), 0.0);
                                    let mut new_content_height = 0.0;
                                    let mut new_page_top = 0.0;
                                    let mut new_page_size = Vec2::ZERO;
                                    for (page_index, page_layout) in page_layouts.iter().enumerate()
                                    {
                                        new_content_height += DOCUMENT_PAGE_GAP;
                                        let display_size = Vec2::new(
                                            page_layout.page_width * new_zoom,
                                            page_layout.page_height * new_zoom,
                                        );
                                        if page_index == anchor_page {
                                            new_page_top = new_content_height;
                                            new_page_size = display_size;
                                        }
                                        new_content_width = document_canvas_width(
                                            new_content_width,
                                            display_size.x,
                                        );
                                        new_content_height += display_size.y;
                                    }
                                    let new_page_left =
                                        (new_content_width - new_page_size.x).max(0.0) * 0.5;
                                    let desired_anchor = Pos2::new(
                                        new_page_left + new_page_size.x * x_fraction,
                                        new_page_top + new_page_size.y * y_fraction,
                                    );
                                    let max_offset = Vec2::new(
                                        (new_content_width - clip_rect.width()).max(0.0),
                                        (new_content_height - clip_rect.height()).max(0.0),
                                    );
                                    self.pending_document_scroll_offset =
                                        Some(cursor_anchored_scroll_offset(
                                            desired_anchor,
                                            pointer_in_viewport,
                                            max_offset,
                                        ));
                                    self.scroll_target_page = None;
                                    self.set_pointer_zoom(new_zoom);
                                    self.status = format!("{:.0}% zoom", self.target_zoom * 100.0);
                                    ctx.request_repaint_after(RENDER_POLL_INTERVAL);
                                }
                            }
                        }

                        let render_window = viewport.expand2(Vec2::new(220.0, 900.0));
                        let render_start = page_layouts
                            .partition_point(|page| page.bottom() < render_window.top());
                        let render_end =
                            page_layouts.partition_point(|page| page.top <= render_window.bottom());
                        let mut visible_pages = (render_start..render_end).collect::<Vec<_>>();
                        if let Some(page_index) = self.landing_page().or(requested_scroll_target)
                            && page_index < page_layouts.len()
                            && !visible_pages.contains(&page_index)
                        {
                            visible_pages.push(page_index);
                        }
                        let mut visible_page_ranges = Vec::new();
                        let visible_start =
                            page_layouts.partition_point(|page| page.bottom() < viewport.top());
                        let visible_end =
                            page_layouts.partition_point(|page| page.top <= viewport.bottom());
                        for page_index in visible_start..visible_end {
                            let page_layout = page_layouts[page_index];
                            let top = page_layout.top;
                            let bottom = page_layout.bottom();
                            let visible_top = top.max(viewport.top());
                            let visible_bottom = bottom.min(viewport.bottom());
                            let visible_height = (visible_bottom - visible_top).max(0.0);
                            if visible_height > 0.5 && page_layout.display_size.y > 0.0 {
                                visible_page_ranges.push(VisiblePageRange {
                                    page_index,
                                    top_fraction: ((visible_top - top)
                                        / page_layout.display_size.y)
                                        .clamp(0.0, 1.0),
                                    bottom_fraction: ((visible_bottom - top)
                                        / page_layout.display_size.y)
                                        .clamp(0.0, 1.0),
                                    coverage: (visible_height / page_layout.display_size.y)
                                        .clamp(0.0, 1.0),
                                });
                            }
                            if requested_scroll_target.is_none() {
                                let distance = ((top + page_layout.display_size.y * 0.5)
                                    - viewport.center().y)
                                    .abs();
                                if distance < closest_visible_distance {
                                    closest_visible_distance = distance;
                                    closest_visible_page = page_index;
                                }
                            }
                        }

                        let target = requested_scroll_target.or_else(|| self.landing_page());
                        let first = target.map_or(visible_start, |page| visible_start.min(page));
                        let last_visible = visible_end.saturating_sub(1);
                        let last = target.map_or(last_visible, |page| last_visible.max(page));
                        let focus = target.unwrap_or(closest_visible_page);
                        self.render_tx.set_viewport(
                            self.document_epoch,
                            first.saturating_sub(PAGE_PREFETCH_RADIUS),
                            last.saturating_add(PAGE_PREFETCH_RADIUS),
                            focus,
                        );
                        // The paint loop starts above the viewport on a resumed page.
                        // Queue the focus first without changing the order of painting.
                        if !self.page_textures.contains_key(&focus)
                            && let Some(page) = page_layouts.get(focus)
                        {
                            let scale =
                                self.page_render_scale(ctx, page.page_width, page.page_height);
                            self.request_page_render(ctx, &path, focus, scale);
                        }
                        self.pdf_page_placements.clear();
                        for page_index in visible_pages {
                            let page_layout = page_layouts[page_index];
                            let display_size = page_layout.display_size;
                            let left = content_rect.left()
                                + (content_width - display_size.x).max(0.0) * 0.5;
                            let top = content_rect.top() + page_layout.top;
                            let rect = Rect::from_min_size(Pos2::new(left, top), display_size);
                            let placement = PagePlacement {
                                rect,
                                page_width: page_layout.page_width,
                                page_height: page_layout.page_height,
                            };
                            self.pdf_page_placements.push((page_index, placement));
                            let response = ui.interact(
                                rect,
                                ui.id()
                                    .with(("document-page", self.document_epoch, page_index)),
                                Sense::click_and_drag(),
                            );
                            self.expose_page_text(
                                &response,
                                self.document_epoch,
                                &path,
                                page_index,
                            );
                            let hovered_link = self
                                .hovered_web_link(&response, &placement, page_index)
                                .cloned();
                            let response = if let Some(link) = hovered_link {
                                let peek = self.original_footnote_peek(page_index, &link);
                                let response = response.on_hover_cursor(CursorIcon::PointingHand);
                                if let Some((number, body)) = peek {
                                    response.on_hover_ui(|ui| {
                                        ui.set_max_width(420.0);
                                        ui.label(
                                            RichText::new(format!("Footnote {number}")).strong(),
                                        );
                                        ui.label(body);
                                    })
                                } else {
                                    let label = link.destination_page.map_or_else(
                                        || link.url.clone(),
                                        |page| format!("Go to page {}", page + 1),
                                    );
                                    response.on_hover_text(label)
                                }
                            } else {
                                let peek = if self.active_tool == Tool::Select {
                                    response.hover_pos()
                                        .and_then(|pos| placement.screen_to_pdf(pos))
                                        .and_then(|point| self.original_unlinked_footnote_peek(page_index, point))
                                } else {
                                    None
                                };
                                let response = response.on_hover_cursor(tool_cursor(self.active_tool));
                                if let Some((number, body)) = peek {
                                    response.on_hover_ui(|ui| {
                                        ui.set_max_width(420.0);
                                        ui.label(RichText::new(format!("Footnote {number}")).strong());
                                        ui.label(body);
                                    })
                                } else {
                                    response
                                }
                            };
                            if requested_scroll_target == Some(page_index) {
                                let clip = ui.clip_rect();
                                response.scroll_to_me_animation(
                                    Some(Align::Center),
                                    motion::jump_animation(
                                        response.rect.center().y - clip.center().y,
                                        clip.height(),
                                        self.settings.reduce_motion,
                                    ),
                                );
                            }

                            let painter = ui.painter();
                            let page_shadow = Shadow {
                                offset: [0, 8],
                                blur: 24,
                                spread: 0,
                                color: Color32::from_black_alpha(48),
                            };
                            painter.add(page_shadow.as_shape(rect, 3));
                            painter.rect_filled(rect, 3, self.original_page_fill());
                            painter.rect_stroke(
                                rect,
                                3,
                                Stroke::new(1.0_f32, PAPER_STROKE),
                                egui::StrokeKind::Inside,
                            );

                            if let Some(page_texture) =
                                self.ensure_page_texture(ctx, &path, page_index)
                            {
                                if rect.intersects(ui.clip_rect())
                                    && let Some(started) = self.first_page_open_started.take()
                                {
                                    crate::diagnostics::timing(
                                        "document_first_page",
                                        "open_to_visible_page",
                                        started.elapsed(),
                                    );
                                }
                                self.paint_page_texture(
                                    ctx,
                                    painter,
                                    rect,
                                    page_index,
                                    page_texture,
                                    true,
                                );
                            } else {
                                self.draw_page_loading_placeholder(ctx, painter, rect, page_index);
                            }
                            if self.active_tool == Tool::Select || self.active_tool == Tool::Marker
                            {
                                self.request_text_chars(ctx, &path, page_index);
                            }

                            let chip_state_id = ui.id().with((
                                "page-chip-collapsed",
                                self.document_epoch,
                                page_index,
                            ));
                            let mut chip_collapsed = ctx
                                .data_mut(|data| data.get_temp::<bool>(chip_state_id))
                                .unwrap_or(false);
                            let chip_animation_id = ui.id().with((
                                "page-chip-animation",
                                self.document_epoch,
                                page_index,
                            ));
                            let expanded_t = if self.settings.reduce_motion {
                                if chip_collapsed { 0.0 } else { 1.0 }
                            } else {
                                ctx.animate_bool_with_time(
                                    chip_animation_id,
                                    !chip_collapsed,
                                    motion::SURFACE_SECONDS,
                                )
                            };
                            let chip_width = egui::lerp(
                                PAGE_MARKER_COLLAPSED_WIDTH..=PAGE_MARKER_EXPANDED_WIDTH,
                                expanded_t,
                            );
                            let chip_rect = page_marker_rect(rect, chip_width);
                            let chip_response = ui
                                .interact(
                                    chip_rect,
                                    ui.id().with(("page-chip", self.document_epoch, page_index)),
                                    Sense::click(),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(if chip_collapsed {
                                    "Expand page label"
                                } else {
                                    "Collapse page label"
                                });
                            let page_chip_clicked = chip_response.clicked();
                            if page_chip_clicked {
                                chip_collapsed = !chip_collapsed;
                                ctx.data_mut(|data| {
                                    data.insert_temp(chip_state_id, chip_collapsed);
                                });
                                ctx.request_repaint();
                            }
                            let chip_painter = painter.with_clip_rect(chip_rect);
                            chip_painter.rect_filled(
                                chip_rect,
                                13,
                                Color32::from_rgba_unmultiplied(45, 39, 32, 168),
                            );
                            let expanded_alpha = (expanded_t * 255.0).round() as u8;
                            let compact_alpha = ((1.0 - expanded_t) * 255.0).round() as u8;
                            chip_painter.text(
                                chip_rect.center(),
                                Align2::CENTER_CENTER,
                                format!("Page {}", page_index + 1),
                                FontId::proportional(14.0),
                                Color32::from_rgba_unmultiplied(255, 252, 244, expanded_alpha),
                            );
                            chip_painter.text(
                                chip_rect.center(),
                                Align2::CENTER_CENTER,
                                format!("{}", page_index + 1),
                                FontId::proportional(14.0),
                                Color32::from_rgba_unmultiplied(255, 252, 244, compact_alpha),
                            );

                            let painter = ui.painter_at(rect);
                            self.draw_find_page(ui, &painter, placement, page_index);
                            self.draw_liquid_provenance_overlay(&painter, &placement, page_index);
                            self.draw_text_selection(&painter, &placement, page_index);
                            self.draw_annotations(&painter, &placement, page_index);
                            self.draw_drag_preview(&painter, &placement, page_index);
                            self.draw_hovered_web_link(&painter, &response, &placement, page_index);
                            let mut annotation_interacted = page_chip_clicked;
                            annotation_interacted |=
                                self.draw_text_box_controls(ui, ctx, &placement, page_index);
                            annotation_interacted |=
                                self.draw_text_box_action_palette(ctx, &placement, page_index);
                            annotation_interacted |=
                                self.draw_comment_controls(ui, ctx, &placement, page_index);
                            self.handle_page_interaction(
                                ctx,
                                &response,
                                &placement,
                                page_index,
                                annotation_interacted,
                            );
                            if !annotation_interacted {
                                self.draw_page_context_menu(ctx, &response, &placement, page_index);
                            }
                            self.draw_selection_action_palette(ctx, &placement, page_index);
                        }

                        self.update_cross_page_selection(ui, ctx, &path);
                        self.visible_page_ranges = visible_page_ranges;
                        self.prune_marker_animations();

                        let previous_page = self.page_index;
                        if self.scroll_target_page == requested_scroll_target {
                            self.page_index = closest_visible_page;
                        }
                        if self.page_index != previous_page {
                            self.thumbnail_scroll_target = Some(self.page_index);
                            self.prune_page_texture_cache();
                        }
                        self.prefetch_neighbor_pages(ctx, &path);
                        if requested_scroll_target.is_some()
                            && self.scroll_target_page == requested_scroll_target
                        {
                            self.scroll_target_page = None;
                        }
                        if let Some(command) = self.pending_reading_scroll.take() {
                            reading_navigation::apply(
                                ui,
                                viewport,
                                command,
                                self.settings.reduce_motion,
                            );
                        }
                    });

                self.find_rail(
                    ui.painter(),
                    document_scroll_output.inner_rect,
                    document_layout.pages.len(),
                );
                let viewport_width = document_scroll_output.inner_rect.width().max(1.0);
                let content_width =
                    document_canvas_width(viewport_width, document_layout.max_page_width);
                let viewport_resized = self.document_viewport_state.map_or(true, |previous| {
                    (previous.viewport_width - viewport_width).abs() > 0.5
                });
                let mut observed_offset_x = document_scroll_output.state.offset.x;
                if requested_scroll_offset.is_none() && viewport_resized {
                    let desired_offset = horizontal_offset_after_viewport_resize(
                        self.document_viewport_state,
                        viewport_width,
                        content_width,
                    );
                    if (desired_offset - observed_offset_x).abs() > 0.5 {
                        self.pending_document_scroll_offset = Some(Vec2::new(
                            desired_offset,
                            document_scroll_output.state.offset.y,
                        ));
                        observed_offset_x = desired_offset;
                        ctx.request_repaint();
                    }
                }
                self.document_viewport_state = Some(DocumentViewportState {
                    viewport_width,
                    content_width,
                    offset_x: observed_offset_x,
                });
            });
        self.draw_liquid_status_popover(ctx);
    }

    fn draw_sbs_document(&mut self, ui: &mut egui::Ui, ctx: &Context) {
        // The live pane owns its document. Snapshot it only on transition, not on every repaint.
        self.repair_sbs_mode_after_tab_change();
        let Some(mode) = self.sbs_mode else {
            return;
        };

        let Some(left_document) = self.comparison_document(mode.left_epoch) else {
            return;
        };
        let Some(right_document) = self.comparison_document(mode.right_epoch) else {
            return;
        };

        self.seed_sbs_pane_state(mode.left_epoch);
        self.seed_sbs_pane_state(mode.right_epoch);
        let mut left_state = self.sbs_pane_states[&mode.left_epoch];
        let mut right_state = self.sbs_pane_states[&mode.right_epoch];
        if self.document_epoch == mode.left_epoch {
            left_state.page_index = self.page_index;
            left_state.zoom = self.zoom;
            left_state.scroll_target_page = self.scroll_target_page;
        } else if self.document_epoch == mode.right_epoch {
            right_state.page_index = self.page_index;
            right_state.zoom = self.zoom;
            right_state.scroll_target_page = self.scroll_target_page;
        }

        ui.spacing_mut().item_spacing.x = SBS_PANE_GAP;
        let mut left_output = None;
        let mut right_output = None;
        ui.columns(2, |columns| {
            columns[0].set_min_height(columns[0].available_height());
            columns[1].set_min_height(columns[1].available_height());
            left_output = Some(self.draw_sbs_pane(
                &mut columns[0],
                ctx,
                SbsSide::Left,
                &left_document,
                left_state,
                mode.right_epoch,
                self.document_epoch == mode.left_epoch,
            ));
            right_output = Some(self.draw_sbs_pane(
                &mut columns[1],
                ctx,
                SbsSide::Right,
                &right_document,
                right_state,
                mode.left_epoch,
                self.document_epoch == mode.right_epoch,
            ));
        });

        let (Some(mut left_output), Some(mut right_output)) = (left_output, right_output) else {
            return;
        };
        self.follow_comparison_scroll(
            ctx,
            mode,
            [left_state, right_state],
            [&mut left_output.state, &mut right_output.state],
        );
        self.apply_sbs_pane_output(mode.left_epoch, left_output);
        self.apply_sbs_pane_output(mode.right_epoch, right_output);

        let mut updated_mode = mode;
        let mut focus_epoch = None;
        if let Some(replacement_epoch) = left_output.replacement_epoch
            && replacement_epoch != updated_mode.right_epoch
        {
            updated_mode.left_epoch = replacement_epoch;
            self.seed_sbs_pane_state(replacement_epoch);
            focus_epoch = Some(replacement_epoch);
        }
        if let Some(replacement_epoch) = right_output.replacement_epoch
            && replacement_epoch != updated_mode.left_epoch
        {
            updated_mode.right_epoch = replacement_epoch;
            self.seed_sbs_pane_state(replacement_epoch);
            focus_epoch = Some(replacement_epoch);
        }
        self.sbs_mode = Some(updated_mode);

        if left_output.focus_requested {
            focus_epoch = Some(updated_mode.left_epoch);
        }
        if right_output.focus_requested {
            focus_epoch = Some(updated_mode.right_epoch);
        }
        let solo_epoch = if left_output.open_solo {
            Some(updated_mode.left_epoch)
        } else if right_output.open_solo {
            Some(updated_mode.right_epoch)
        } else {
            None
        };

        if let Some(document_epoch) = solo_epoch {
            self.focus_sbs_document(document_epoch, ctx);
            self.exit_sbs_mode(ctx);
        } else if let Some(document_epoch) = focus_epoch
            && document_epoch != self.document_epoch
        {
            self.focus_sbs_document(document_epoch, ctx);
        }
        let clicked_link = left_output
            .clicked_link
            .map(|link| (mode.left_epoch, link))
            .or_else(|| {
                right_output
                    .clicked_link
                    .map(|link| (mode.right_epoch, link))
            });
        if let Some((epoch, (page, index))) = clicked_link {
            if self.document_epoch != epoch {
                self.focus_sbs_document(epoch, ctx);
            }
            let link = self
                .document
                .as_ref()
                .and_then(|document| document.links.get(page))
                .and_then(|links| links.get(index))
                .cloned();
            if let Some(link) = link {
                self.activate_page_link(ctx, link);
            }
        }
    }

    fn apply_sbs_pane_output(&mut self, document_epoch: u64, output: SbsPaneOutput) {
        self.sbs_pane_states.insert(document_epoch, output.state);
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.document_epoch == document_epoch)
        {
            tab.page_index = output.state.page_index;
            tab.scroll_target_page = output.state.scroll_target_page;
        }
        if document_epoch == self.document_epoch {
            if self.page_index != output.state.page_index {
                self.thumbnail_scroll_target = Some(output.state.page_index);
            }
            self.page_index = output.state.page_index;
            self.scroll_target_page = output.state.scroll_target_page;
            if (self.zoom - output.state.zoom).abs() > f32::EPSILON {
                self.set_pointer_zoom(output.state.zoom);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sbs_pane(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &Context,
        side: SbsSide,
        document: &SbsPaneDocument,
        mut state: SbsPaneState,
        other_epoch: u64,
        focused: bool,
    ) -> SbsPaneOutput {
        let mut replacement_epoch = None;
        let mut open_solo = false;
        let mut page_clicked = false;
        let mut fit_clicked = false;
        let mut clicked_link = None;
        let pane_stroke = if focused {
            Stroke::new(1.0_f32, self.app_palette().accent)
        } else {
            Stroke::new(1.0_f32, self.app_palette().rule)
        };
        let pane = egui::Frame::NONE
            .fill(if ctx.theme() == egui::Theme::Dark { self.app_palette().panel } else { Color32::from_rgb(237, 235, 229) })
            .stroke(pane_stroke)
            .corner_radius(8)
            .inner_margin(Margin::same(5))
            .show(ui, |ui| {
                ui.set_min_height(ui.available_height());
                ui.horizontal(|ui| {
                    let progress = self
                        .local_ocr_jobs
                        .get(&document.document_epoch)
                        .map(|job| job.completed);
                    let available = ui.available_width();
                    ui.spacing_mut().item_spacing.x = 4.;
                    let show_count = available >= 260.;
                    let show_fit = available >= 186.;
                    let reserve = 51.
                        + (if show_fit { 34. } else { 0. })
                        + (if show_count { 88. } else { 0. })
                        + if progress.is_some() {
                            if available >= 470. { 102. } else { 42. }
                        } else if available >= 470. {
                            55.
                        } else {
                            0.
                        };
                    let picker_width = (available - reserve).clamp(44., 320.);
                    let mut selected_epoch = document.document_epoch;
                    // ComboBox::width is a minimum. Bound its layout so a long
                    // title cannot push the second scan outside a narrow pane.
                    let picker = ui
                        .allocate_ui_with_layout(
                            Vec2::new(picker_width, 24.),
                            egui::Layout::left_to_right(Align::Center),
                            |ui| {
                                egui::ComboBox::from_id_salt(("sbs-document", side))
                                    .width(picker_width)
                                    .truncate()
                                    .selected_text(crate::hebrew::file_label(&compact_sbs_title(
                                        &document.title,
                                    )))
                                    .show_ui(ui, |ui| {
                                        for candidate in &self.tabs {
                                            if candidate.document_epoch == other_epoch {
                                                continue;
                                            }
                                            ui.selectable_value(
                                                &mut selected_epoch,
                                                candidate.document_epoch,
                                                crate::hebrew::file_label(&compact_sbs_title(
                                                    &candidate.title(),
                                                )),
                                            )
                                            .on_hover_text(
                                                candidate.document.path.display().to_string(),
                                            );
                                        }
                                    })
                            },
                        )
                        .inner;
                    picker.response.on_hover_text(format!(
                        "Choose an open PDF\n{}",
                        crate::hebrew::file_label(&document.title)
                    ));
                    if selected_epoch != document.document_epoch {
                        replacement_epoch = Some(selected_epoch);
                    }

                    if show_count {
                    ui.label(
                        RichText::new(format!(
                            "{} / {}",
                            state
                                .page_index
                                .saturating_add(1)
                                .min(document.page_count()),
                            document.page_count()
                        ))
                        .color(self.app_palette().muted),
                    )
                    .on_hover_text("Current page in this pane");
                    }
                    if let Some(completed) = progress {
                        let label = if available >= 470. {
                            format!("OCR {completed}/{}", document.page_count())
                        } else {
                            "OCR".to_owned()
                        };
                        if ui
                            .small_button(label)
                            .on_hover_text(
                                "Click to stop OCR after this page and keep recognized text",
                            )
                            .clicked()
                        {
                            self.stop_local_ocr(document.document_epoch);
                        }
                    } else if available >= 470. && focused {
                        ui.label(
                            RichText::new("ACTIVE")
                                .small()
                                .strong()
                                .color(self.app_palette().accent),
                        )
                        .on_hover_text("Toolbar controls apply to this pane");
                    }
                    if show_fit
                        && ui
                            .small_button("Fit")
                            .on_hover_text("Fit each page to this pane (Ctrl+2)")
                            .clicked()
                    {
                        state.zoom = 1.;
                        fit_clicked = true;
                    }
                    if ui
                        .small_button("Solo")
                        .on_hover_text("Open this PDF by itself for editing and annotation")
                        .clicked()
                    {
                        open_solo = true;
                    }
                });
                ui.separator();
                // Global, document-specific identity keeps the scroll state when panes swap.
                (page_clicked, clicked_link) = ui
                    .scope_builder(
                        egui::UiBuilder::new().id(("comparison", document.document_epoch)),
                        |ui| self.draw_sbs_pages(ui, ctx, document, &mut state),
                    )
                    .inner;
            });

        let pane_pressed = ctx.input(|input| {
            input.pointer.primary_pressed()
                && input
                    .pointer
                    .interact_pos()
                    .is_some_and(|p| pane.response.rect.contains(p))
        }) && ui.rect_contains_pointer(pane.response.rect);
        SbsPaneOutput {
            state,
            focus_requested: page_clicked
                || pane_pressed
                || fit_clicked
                || replacement_epoch.is_some(),
            replacement_epoch,
            open_solo,
            clicked_link,
        }
    }

    fn draw_sbs_pages(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &Context,
        document: &SbsPaneDocument,
        state: &mut SbsPaneState,
    ) -> (bool, Option<(usize, usize)>) {
        let scroll_style = &mut ui.style_mut().spacing.scroll;
        scroll_style.floating = false;
        scroll_style.bar_width = 9.0;
        scroll_style.handle_min_length = 42.0;
        let bar_width = scroll_style.allocated_width();
        let mut size = (ui.available_size() - Vec2::new(bar_width, 0.)).max(Vec2::splat(1.));
        let layout = &document.layout;
        let epoch = document.document_epoch;
        let focused = epoch == self.document_epoch;
        let under_pointer = ui.rect_contains_pointer(ui.available_rect_before_wrap());
        let (now, pointer, delta) = ctx.input(|i| (i.time, i.pointer.hover_pos(), i.zoom_delta()));
        let pointer_zoom = under_pointer && (delta - 1.).abs() > f32::EPSILON;
        if pointer_zoom {
            state.zoom = normalized_pdf_zoom(state.zoom * delta);
        }
        let width = layout.display_width(size.x, state.zoom);
        let horizontal = width + 2. * SBS_PAGE_MARGIN > size.x + 0.5;
        if horizontal {
            size.y = (size.y - bar_width).max(1.);
        }
        let mut scroll = egui::ScrollArea::both()
            .hscroll(horizontal)
            .id_salt(("sbs-pages", epoch))
            .auto_shrink([false, false])
            .scroll_bar_visibility(
                egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible,
            );
        let mut anchor = None;
        let mut target = state.scroll_target_page.take();
        let destination = state.destination_fraction.take();
        if let Some(old) = state.viewport {
            if focused
                && let Some(page) = self.landing_page()
                && !layout
                    .visible(
                        Rect::from_min_size(old.offset.to_pos2(), old.size),
                        old.width,
                    )
                    .contains(&page)
            {
                target = Some(page);
            }
            if (width - old.width).abs() > 0.1 || (old.size - size).length_sq() > 0.1 {
                let pointer = pointer
                    .filter(|_| pointer_zoom)
                    .map(|p| p - ui.min_rect().min);
                anchor = Some(layout.reanchor(old, size, width, pointer));
                state.settle_at = now + 0.14;
            }
        }
        if let Some(pos) = state.linked_position.take()
            && !pointer_zoom
        {
            let y = layout.offset_for_position(pos, width);
            anchor = Some(
                Vec2::new(state.viewport.map_or(0., |v| v.offset.x), y)
                    .clamp(Vec2::ZERO, layout.size(width, size) - size),
            );
        }
        if let Some(page) = target.filter(|&i| i < layout.len()) {
            // Jump directly to a page instead of queuing all the intervening scans.
            let metrics = layout.page(page, width);
            let y = if let Some((_, fraction)) = destination.filter(|(i, _)| *i == page) {
                metrics.top + fraction.clamp(0., 1.) * metrics.display_size.y
            } else {
                metrics.top - SBS_PAGE_MARGIN
            };
            let x = state.viewport.map_or(0., |v| v.offset.x);
            anchor = Some(Vec2::new(x, y).clamp(Vec2::ZERO, layout.size(width, size) - size));
        }
        if let Some(offset) = anchor {
            // A pending fling or earlier Find animation must not undo a jump.
            let id = ui.make_persistent_id(egui::Id::new(("sbs-pages", epoch)));
            egui::scroll_area::State::default().store(ctx, id);
            scroll = scroll.scroll_offset(offset);
        }

        let mut page_clicked = pointer_zoom;
        let mut clicked_link = None;
        let mut find_visible = vec![];
        let mut actual_width = width;
        let output = scroll.show_viewport(ui, |ui, viewport| {
            let width = layout.display_width(viewport.width(), state.zoom);
            actual_width = width;
            let content = layout.size(width, viewport.size());
            let (content_rect, _) = ui.allocate_exact_size(content, Sense::hover());
            let visible = layout.visible(viewport, width);
            let focus = target.filter(|i| visible.contains(i)).unwrap_or_else(|| {
                visible
                    .clone()
                    .min_by_key(|&i| {
                        let p = layout.page(i, width);
                        let y = viewport.center().y;
                        ((y - p.bottom()).max(p.top - y).max(0.) * 16.) as u32
                    })
                    .unwrap_or_else(|| state.page_index.min(layout.len() - 1))
            });
            state.page_index = focus;
            let moving = now < state.settle_at
                || state.viewport.is_some_and(|v| {
                    target.is_none() && (viewport.min.to_vec2() - v.offset).length_sq() > 1.
                });
            let prefetch =
                usize::from(!moving && self.texture_bytes() < TEXTURE_BUDGET_BYTES * 9 / 10);
            let start = visible.start.saturating_sub(prefetch);
            let end = visible.end.saturating_add(prefetch).min(layout.len());
            self.render_tx
                .set_viewport(epoch, start, end.saturating_sub(1).max(start), focus);

            for page_index in visible.clone() {
                let metrics = layout.page(page_index, width);
                let (page_width, page_height) = (metrics.page_width, metrics.page_height);
                let display_zoom = width / page_width;
                let left = content_rect.left() + (content.x - width).max(0.) * 0.5;
                let rect = Rect::from_min_size(
                    Pos2::new(left, content_rect.top() + metrics.top),
                    metrics.display_size,
                );
                if focused && rect.intersects(ui.clip_rect()) {
                    let overlap = rect.intersect(ui.clip_rect());
                    find_visible.push(VisiblePageRange {
                        page_index,
                        top_fraction: (overlap.top() - rect.top()) / rect.height(),
                        bottom_fraction: (overlap.bottom() - rect.top()) / rect.height(),
                        coverage: overlap.height() / rect.height(),
                    });
                }

                let response = ui.interact(
                    rect,
                    ui.id()
                        .with(("sbs-page", document.document_epoch, page_index)),
                    Sense::click(),
                );
                self.expose_page_text(
                    &response,
                    document.document_epoch,
                    &document.path,
                    page_index,
                );
                let placement = PagePlacement {
                    rect,
                    page_width,
                    page_height,
                };
                let link_at_pointer = response
                    .hover_pos()
                    .and_then(|pos| placement.screen_to_pdf(pos))
                    .and_then(|point| {
                        self.page_link_at_pdf_for_epoch(document.document_epoch, page_index, point)
                    })
                    .map(|(index, link)| {
                        (
                            index,
                            link.destination_page.map_or_else(
                                || link.url.clone(),
                                |page| format!("Go to page {}", page + 1),
                            ),
                        )
                    });
                if response.clicked() && self.active_tool == Tool::Select {
                    clicked_link = link_at_pointer
                        .as_ref()
                        .map(|(index, _)| (page_index, *index));
                }
                let response = if let Some((_, tooltip)) = link_at_pointer {
                    response
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(tooltip)
                } else {
                    response
                };
                page_clicked |= response.clicked();
                let painter = ui.painter();
                let shadow = Shadow {
                    offset: [0, 5],
                    blur: 18,
                    spread: 0,
                    color: Color32::from_black_alpha(42),
                };
                painter.add(shadow.as_shape(rect, 2));
                painter.rect_filled(rect, 2, self.original_page_fill());
                painter.rect_stroke(
                    rect,
                    2,
                    Stroke::new(1.0_f32, PAPER_STROKE),
                    egui::StrokeKind::Inside,
                );
                let key = (epoch, page_index);
                let texture = self.ensure_sbs_page_texture(
                    ctx,
                    document,
                    page_index,
                    display_zoom,
                    page_width,
                    page_height,
                    moving,
                );
                let has_preview = texture.is_some();
                if let Some(texture) = texture {
                    self.paint_page_texture(ctx, painter, rect, page_index, texture, focused);
                }
                if let Some(error) = self.sbs_render_errors.get(&key) {
                    let retry = Rect::from_center_size(
                        rect.intersect(ui.clip_rect()).center(),
                        Vec2::new(128., 28.),
                    );
                    let response = ui
                        .interact(retry, ui.id().with(("retry", key)), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(error);
                    painter.rect_filled(retry, 5., self.original_page_fill());
                    painter.text(
                        retry.center(),
                        Align2::CENTER_CENTER,
                        "Retry page",
                        FontId::proportional(16.),
                        self.app_palette().accent,
                    );
                    if response.clicked() {
                        self.sbs_render_errors.remove(&key);
                        ctx.request_repaint();
                    }
                } else if !has_preview {
                    self.draw_page_loading_placeholder(ctx, painter, rect, page_index);
                }
                if focused {
                    self.draw_find_page(ui, painter, placement, page_index);
                }
            }
            // One neighbor on each side at rest. While moving, spend
            // the render budget exclusively on pages actually on screen.
            for i in (start..visible.start).chain(visible.end..end) {
                let p = layout.page(i, width);
                self.ensure_sbs_page_texture(
                    ctx,
                    document,
                    i,
                    width / p.page_width,
                    p.page_width,
                    p.page_height,
                    false,
                );
            }
            if focused && let Some(command) = self.pending_reading_scroll.take() {
                reading_navigation::apply(ui, viewport, command, self.settings.reduce_motion);
            }
        });

        if focused {
            self.visible_page_ranges = find_visible;
            self.find_rail(ui.painter(), output.inner_rect, document.page_count());
        }
        let next = comparison::Viewport {
            width: actual_width,
            size: output.inner_rect.size(),
            offset: output.state.offset,
        };
        if target.is_none()
            && state
                .viewport
                .is_some_and(|v| (v.offset - next.offset).length_sq() > 1.)
        {
            state.settle_at = now + 0.12;
        }
        if state.settle_at > now {
            ctx.request_repaint_after(Duration::from_secs_f64((state.settle_at - now).min(0.14)));
        }
        state.viewport = Some(next);
        (page_clicked, clicked_link)
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_sbs_page_texture(
        &mut self,
        ctx: &Context,
        document: &SbsPaneDocument,
        page_index: usize,
        display_zoom: f32,
        page_width: f32,
        page_height: f32,
        moving: bool,
    ) -> Option<PageTextureView> {
        let full = page_render_scale_for_zoom(ctx, display_zoom, page_width, page_height);
        let cache_key = (document.document_epoch, page_index);
        let cached = self.sbs_page_textures.get(&cache_key);
        let is_current = cached.is_some_and(|t| (t.render_scale - full).abs() < f32::EPSILON);
        // Reuse existing pixels during a gesture. On a newly revealed page a
        // small preview is enough until scrolling stops; replace it once.
        if !(is_current
            || self.sbs_render_errors.contains_key(&cache_key)
            || (moving
                && (cached.is_some() || self.sbs_pending_page_renders.contains_key(&cache_key))))
        {
            let fast = moving && page_width.max(page_height) * full > 920.;
            let scale = if fast {
                800. / page_width.max(page_height)
            } else {
                full
            };
            self.request_sbs_page_render(ctx, document, page_index, display_zoom, scale, fast);
        }
        let last_used = self.next_texture_access();
        self.sbs_page_textures.get_mut(&cache_key).map(|texture| {
            texture.last_used = last_used;
            PageTextureView {
                texture_id: texture.texture.id(),
                fade_started: texture.fade_started,
            }
        })
    }

    fn request_sbs_page_render(
        &mut self,
        ctx: &Context,
        document: &SbsPaneDocument,
        page_index: usize,
        zoom: f32,
        render_scale: f32,
        fast: bool,
    ) {
        let cache_key = (document.document_epoch, page_index);
        let mut key = PageRenderKey::new(document.document_epoch, page_index, render_scale);
        key.editor_annotations = false;
        if self
            .sbs_pending_page_renders
            .get(&cache_key)
            .is_some_and(|pending| *pending == key)
        {
            return;
        }
        self.sbs_pending_page_renders.insert(cache_key, key);
        let request = RenderRequest::Page {
            key,
            path: document.path.clone(),
            zoom,
            render_scale,
            fast,
        };
        if let Err(error) = self.render_tx.send(request) {
            self.sbs_pending_page_renders.remove(&cache_key);
            if error.is_full() {
                ctx.request_repaint_after(RENDER_POLL_INTERVAL);
            } else {
                self.comparison_render_error(
                    cache_key,
                    "The PDF render worker stopped.".to_owned(),
                );
            }
        } else {
            ctx.request_repaint_after(RENDER_POLL_INTERVAL);
        }
    }

    fn install_sbs_page_texture(
        &mut self,
        ctx: &Context,
        document_epoch: u64,
        rendered: PreparedPage,
        zoom: f32,
        render_scale: f32,
    ) {
        let max_texture_side = ctx.input(|input| input.max_texture_side);
        if rendered.width > max_texture_side || rendered.height > max_texture_side {
            self.comparison_render_error(
                (document_epoch, rendered.page_index),
                "This image exceeds the graphics limit. Zoom out and retry.".into(),
            );
            return;
        }
        let texture = ctx.load_texture(
            format!(
                "sbs-page-e{}-{}-z{:.3}-r{:.3}",
                document_epoch,
                rendered.page_index + 1,
                zoom,
                render_scale
            ),
            rendered.image,
            TextureOptions::LINEAR,
        );
        let key = (document_epoch, rendered.page_index);
        let fade_started = (document_epoch == self.document_epoch
            && !self.sbs_page_textures.contains_key(&key)
            && self.thumbnail_textures.contains_key(&rendered.page_index))
        .then(Instant::now);
        let last_used = self.next_texture_access();
        self.sbs_page_textures.insert(
            key,
            PageTexture {
                _zoom: zoom,
                render_scale,
                last_used,
                texture,
                fade_started,
            },
        );
        while self.sbs_page_textures.len() > SBS_TEXTURE_CACHE_CAP {
            let Some(victim) = self
                .sbs_page_textures
                .iter()
                .min_by_key(|(_, texture)| texture.last_used)
                .map(|(key, _)| *key)
            else {
                break;
            };
            self.sbs_page_textures.remove(&victim);
        }
        self.prune_page_texture_cache();
    }

    /// Tint only the on-screen image, leaving source and export pixels intact.
    fn original_page_tint(&self) -> Color32 {
        if self.settings.dim_original_pages {
            Color32::from_rgb(190, 180, 162)
        } else {
            Color32::WHITE
        }
    }

    fn original_page_fill(&self) -> Color32 {
        if self.settings.dim_original_pages {
            Color32::from_rgb(190, 179, 158)
        } else {
            PAPER_FILL
        }
    }

    fn paint_page_texture(
        &self,
        ctx: &Context,
        painter: &egui::Painter,
        rect: Rect,
        page_index: usize,
        page: PageTextureView,
        use_thumbnail: bool,
    ) {
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let thumbnail = use_thumbnail
            .then(|| self.thumbnail_textures.get(&page_index))
            .flatten();
        let opacity = match (page.fade_started, thumbnail) {
            (Some(started), Some(thumbnail)) => {
                let opacity = motion::page_opacity(ctx, started, self.settings.reduce_motion);
                if opacity < 1.0 {
                    painter.image(thumbnail.texture.id(), rect, uv, self.original_page_tint());
                }
                opacity
            }
            _ => 1.0,
        };
        painter.image(
            page.texture_id,
            rect,
            uv,
            self.original_page_tint().gamma_multiply(opacity),
        );
    }

    fn draw_page_loading_placeholder(
        &self,
        _ctx: &Context,
        painter: &egui::Painter,
        rect: Rect,
        page_index: usize,
    ) {
        if self.sbs_mode.is_none()
            && let Some(thumbnail) = self.thumbnail_textures.get(&page_index)
        {
            painter.image(
                thumbnail.texture.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                self.original_page_tint(),
            );
            return;
        }
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Rendering page",
            FontId::proportional(18.0),
            MUTED_INK,
        );
    }

    fn prefetch_neighbor_pages(&mut self, ctx: &Context, path: &Path) {
        if self.zoom_render_is_debounced() || self.texture_bytes() >= TEXTURE_BUDGET_BYTES * 9 / 10
        {
            return;
        }

        let pages = self
            .document
            .as_ref()
            .map(|document| {
                document
                    .pages
                    .iter()
                    .map(|page| (page.width, page.height))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let page_count = pages.len();
        if page_count == 0 {
            return;
        }

        let start = self.page_index.saturating_sub(PAGE_PREFETCH_RADIUS);
        let end = (self.page_index + PAGE_PREFETCH_RADIUS).min(page_count - 1);
        let mut candidates = (start..=end).collect::<Vec<_>>();
        candidates.sort_by_key(|page_index| page_index.abs_diff(self.page_index));

        for page_index in candidates {
            let (page_width, page_height) = pages[page_index];
            let render_scale = self.page_render_scale(ctx, page_width, page_height);
            let is_current = self
                .page_textures
                .get(&page_index)
                .is_some_and(|texture| (texture.render_scale - render_scale).abs() < f32::EPSILON);
            if !is_current {
                self.request_page_render(ctx, path, page_index, render_scale);
            }
        }
    }

    fn texture_bytes(&self) -> usize {
        let mut seen = HashSet::new();
        let mut total = 0usize;
        let mut count = |texture: &TextureHandle| {
            if seen.insert(texture.id()) {
                total = total.saturating_add(texture.byte_size());
            }
        };
        for texture in self.page_textures.values() {
            count(&texture.texture);
        }
        for texture in self.sbs_page_textures.values() {
            count(&texture.texture);
        }
        for texture in self.thumbnail_textures.values() {
            count(&texture.texture);
        }
        for tab in &self.tabs {
            for texture in tab.page_textures.values() {
                count(&texture.texture);
            }
            for texture in tab.thumbnail_textures.values() {
                count(&texture.texture);
            }
        }
        total
    }

    fn prune_page_texture_cache(&mut self) {
        self.prune_texture_cache_to(TEXTURE_BUDGET_BYTES);
    }

    fn prune_texture_cache_to(&mut self, budget: usize) {
        // The live app owns the active tab's textures. A saved snapshot of
        // that same tab would otherwise keep evicted texture handles alive.
        if let Some(tab) = self.active_tab.and_then(|index| self.tabs.get_mut(index)) {
            tab.page_textures.clear();
            tab.thumbnail_textures.clear();
        }
        loop {
            let oldest_page = self
                .page_textures
                .iter()
                .filter(|(page, _)| **page != self.page_index)
                .min_by_key(|(_, texture)| texture.last_used)
                .map(|(page, texture)| (*page, texture.last_used));
            if self.page_textures.len() > PAGE_TEXTURE_CACHE_CAP {
                if let Some((page, _)) = oldest_page {
                    self.page_textures.remove(&page);
                    continue;
                }
            }
            if self.texture_bytes() <= budget {
                break;
            }

            let oldest_sbs = self
                .sbs_page_textures
                .iter()
                .filter(|((epoch, page), _)| {
                    !self.sbs_mode.is_some_and(|mode| mode.contains(*epoch))
                        || self
                            .sbs_pane_states
                            .get(epoch)
                            .is_none_or(|state| state.page_index != *page)
                })
                .min_by_key(|(_, texture)| texture.last_used)
                .map(|(key, texture)| (*key, texture.last_used));
            let oldest_tab = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(index, _)| Some(*index) != self.active_tab)
                .flat_map(|(index, tab)| {
                    tab.page_textures
                        .iter()
                        .map(move |(page, texture)| (index, *page, texture.last_used))
                })
                .min_by_key(|(_, _, last_used)| *last_used);
            let oldest = oldest_page
                .map(|(_, used)| used)
                .into_iter()
                .chain(oldest_sbs.map(|(_, used)| used))
                .chain(oldest_tab.map(|(_, _, used)| used))
                .min();
            if let Some(used) = oldest {
                if let Some((page, _)) = oldest_page.filter(|(_, candidate)| *candidate == used) {
                    self.page_textures.remove(&page);
                } else if let Some((key, _)) =
                    oldest_sbs.filter(|(_, candidate)| *candidate == used)
                {
                    self.sbs_page_textures.remove(&key);
                } else if let Some((index, page, _)) = oldest_tab {
                    self.tabs[index].page_textures.remove(&page);
                }
                continue;
            }
            if let Some(page) = self.thumbnail_textures.keys().next().copied() {
                self.thumbnail_textures.remove(&page);
                continue;
            }
            if let Some(tab) = self
                .tabs
                .iter_mut()
                .find(|tab| !tab.thumbnail_textures.is_empty())
            {
                if let Some(page) = tab.thumbnail_textures.keys().next().copied() {
                    tab.thumbnail_textures.remove(&page);
                    continue;
                }
            }
            break; // Keep the page currently being read even if it alone is oversized.
        }
    }

    /// Draw a highlight, animating the ink "laying down" if a live animation is
    /// registered for it. Falls back to a flat fill once settled (or when the
    /// user has opted into reduced motion), so the resting look is unchanged.
    fn draw_highlight_marker(
        &self,
        painter: &egui::Painter,
        page_index: usize,
        pdf_rect: PdfRect,
        rect: Rect,
        color_rgb: [f32; 3],
        target_alpha: u8,
    ) {
        let seed = marker_seed(pdf_rect);

        // A settled highlight is static and must not keep the window repainting.
        let Some(anim) = self
            .marker_animations
            .iter()
            .find(|anim| anim.page_index == page_index && anim.rect == pdf_rect)
        else {
            paint_marker_stroke(painter, rect, seed, color_rgb, target_alpha);
            return;
        };

        let elapsed = anim.born.elapsed();
        if elapsed < anim.delay {
            // Still waiting its turn in the cascade: no ink down yet. Keep the
            // clock running so it starts on time, but draw nothing.
            painter.ctx().request_repaint();
            return;
        }

        let wipe = MARKER_WIPE_DURATION.as_secs_f32();
        let settle = MARKER_SETTLE_DURATION.as_secs_f32();
        let l = (elapsed - anim.delay).as_secs_f32();
        if l >= wipe + settle {
            paint_marker_stroke(painter, rect, seed, color_rgb, target_alpha);
            return;
        }

        // Animation in flight: keep the frame clock running.
        painter.ctx().request_repaint();

        if l < wipe {
            // Lay the ink down left-to-right, easing out as the tip slows. The
            // textured stroke is revealed by clipping to the wiped width.
            let t = ease_out_cubic((l / wipe).clamp(0.0, 1.0));
            let reveal_w = rect.width() * t;
            if reveal_w <= 0.5 {
                return;
            }
            let clip =
                Rect::from_min_max(rect.min, Pos2::new(rect.left() + reveal_w, rect.bottom()));
            let revealed = painter.with_clip_rect(clip.intersect(painter.clip_rect()));
            paint_marker_stroke(&revealed, rect, seed, color_rgb, target_alpha);

            // Wet leading pool: a darker band of pigment at the marker tip.
            let pool_w = (rect.width() * 0.06).clamp(3.0, 14.0).min(reveal_w);
            let pool = Rect::from_min_max(
                Pos2::new(rect.left() + reveal_w - pool_w, rect.top()),
                Pos2::new(rect.left() + reveal_w, rect.bottom()),
            );
            let pool_alpha = ((target_alpha as f32) * 1.6).min(235.0) as u8;
            revealed.rect_filled(
                pool,
                MARKER_CORNER_RADIUS,
                color_from_rgb(color_rgb, pool_alpha),
            );
        } else {
            // Ink dries: the full stroke with a sheen that quickly relaxes away.
            paint_marker_stroke(painter, rect, seed, color_rgb, target_alpha);
            let s = ((l - wipe) / settle).clamp(0.0, 1.0);
            let sheen_alpha = ((target_alpha as f32) * 0.45 * (1.0 - ease_in_cubic(s))) as u8;
            if sheen_alpha > 0 {
                painter.rect_filled(
                    rect,
                    MARKER_CORNER_RADIUS,
                    color_from_rgb(color_rgb, sheen_alpha),
                );
            }
        }
    }

    /// Drop highlight animations once their stroke has finished settling.
    fn prune_marker_animations(&mut self) {
        if self.marker_animations.is_empty() {
            return;
        }
        let life = MARKER_WIPE_DURATION + MARKER_SETTLE_DURATION;
        self.marker_animations
            .retain(|anim| anim.born.elapsed() < anim.delay + life);
    }

    fn draw_annotations(
        &self,
        painter: &egui::Painter,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        for (annotation_index, annotation) in self
            .annotations
            .iter()
            .enumerate()
            .filter(|(_, annotation)| annotation.page_index == page_index)
        {
            let rect = placement.pdf_rect_to_screen(annotation.rect);
            match &annotation.kind {
                AnnotationKind::Marker {
                    color_rgb,
                    opacity,
                    style,
                } => {
                    let alpha = (opacity.clamp(0.0, 1.0) * 255.0) as u8;
                    let color = color_from_rgb(*color_rgb, alpha);
                    match style {
                        MarkerStyle::Highlight => {
                            self.draw_highlight_marker(
                                painter,
                                page_index,
                                annotation.rect,
                                rect,
                                *color_rgb,
                                alpha,
                            );
                        }
                        MarkerStyle::Underline => {
                            let y = rect.bottom() - 2.0;
                            painter.line_segment(
                                [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                                Stroke::new(2.0_f32, color),
                            );
                        }
                    }
                }
                AnnotationKind::TextBox { text, .. } => {
                    painter.rect_filled(
                        rect,
                        0.0,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 220),
                    );
                    painter.rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(1.0_f32, Color32::from_rgb(72, 106, 180)),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        rect.left_top() + Vec2::new(6.0, 6.0),
                        Align2::LEFT_TOP,
                        text,
                        FontId::proportional(14.0),
                        Color32::BLACK,
                    );
                }
                AnnotationKind::Comment {
                    color_rgb, anchor, ..
                } => {
                    // The marker sits on the referenced text (the anchor), not
                    // on the margin card stored in `annotation.rect`.
                    let anchor_point = placement.pdf_to_screen(*anchor);
                    let marker_rect = comment_marker_screen_rect(Rect::from_center_size(
                        anchor_point,
                        Vec2::ZERO,
                    ));
                    let selected = self.selected_comment == Some(annotation_index);
                    draw_comment_marker(
                        painter,
                        marker_rect,
                        *color_rgb,
                        self.comment_ordinal(annotation_index),
                        selected,
                    );
                }
                AnnotationKind::Signature {
                    strokes, signer, ..
                } => {
                    for stroke in strokes {
                        draw_pdf_stroke(
                            painter,
                            placement,
                            stroke,
                            Stroke::new(2.0_f32, Color32::BLACK),
                        );
                    }
                    if !signer.trim().is_empty() {
                        painter.text(
                            rect.left_bottom() + Vec2::new(0.0, 4.0),
                            Align2::LEFT_TOP,
                            signer,
                            FontId::proportional(12.0),
                            Color32::DARK_GRAY,
                        );
                    }
                }
            }
        }
    }

    fn draw_text_selection(
        &self,
        painter: &egui::Painter,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        for pdf_rect in self.selection_rects_for_page(page_index) {
            let rect = placement.pdf_rect_to_screen(pdf_rect);
            painter.rect_filled(rect, 1.0, Color32::from_rgba_unmultiplied(84, 132, 212, 92));
        }
    }

    fn draw_drag_preview(
        &self,
        painter: &egui::Painter,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        if self.active_drag_page != Some(page_index) {
            return;
        }

        if let Some(preview) = self.drag_preview {
            let rect = placement.pdf_rect_to_screen(preview);
            match self.active_tool {
                Tool::TextBox => {
                    painter.rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(1.0_f32, Color32::from_rgb(72, 106, 180)),
                        egui::StrokeKind::Inside,
                    );
                }
                _ => {}
            }
        }

        if !self.active_signature_stroke.is_empty() {
            draw_pdf_stroke(
                painter,
                placement,
                &self.active_signature_stroke,
                Stroke::new(2.0_f32, Color32::BLACK),
            );
        }
    }

    fn draw_text_box_controls(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &Context,
        placement: &PagePlacement,
        page_index: usize,
    ) -> bool {
        let text_box_indices = self
            .annotations
            .iter()
            .enumerate()
            .filter(|(_, annotation)| {
                annotation.page_index == page_index
                    && matches!(annotation.kind, AnnotationKind::TextBox { .. })
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();

        let mut interacted = false;
        for annotation_index in text_box_indices {
            let Some(annotation) = self.annotations.get(annotation_index) else {
                continue;
            };
            let annotation_rect = annotation.rect;
            let screen_rect = placement.pdf_rect_to_screen(annotation_rect);
            let selected = self.selected_text_box == Some(annotation_index);
            let editing = self.editing_text_box == Some(annotation_index);
            let response = ui
                .interact(
                    screen_rect,
                    ui.id().with(("text-box-annotation", annotation_index)),
                    Sense::click_and_drag(),
                )
                .on_hover_cursor(if response_is_dragging(ctx) {
                    CursorIcon::Grabbing
                } else {
                    CursorIcon::Grab
                });

            let pointer_down = ctx.input(|input| input.pointer.any_down());
            interacted |= response.clicked()
                || response.double_clicked()
                || response.drag_started()
                || response.dragged()
                || response.drag_stopped()
                || (response.hovered() && pointer_down);

            let mut edit_requested = false;
            let mut delete_requested = false;
            response.context_menu(|ui| {
                if ui.button("Edit").clicked() {
                    edit_requested = true;
                    ui.close();
                }
                if ui.button("Delete").clicked() {
                    delete_requested = true;
                    ui.close();
                }
            });

            if response.clicked() {
                self.select_text_box(annotation_index);
            }
            if response.double_clicked() {
                edit_requested = true;
            }
            if response.drag_started() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if let Some(start_pdf) = placement.screen_to_pdf(pos) {
                        self.select_text_box(annotation_index);
                        self.editing_text_box = None;
                        self.text_box_drag = Some(TextBoxDrag {
                            annotation_index,
                            start_pdf,
                            original_rect: annotation_rect,
                        });
                    }
                }
            }
            if response.dragged() {
                if let Some(drag) = self.text_box_drag {
                    if drag.annotation_index == annotation_index {
                        if let Some(pos) = response.interact_pointer_pos() {
                            if let Some(pdf) = placement.screen_to_pdf(pos) {
                                let dx = pdf.0 - drag.start_pdf.0;
                                let dy = pdf.1 - drag.start_pdf.1;
                                if let Some(annotation) = self.annotations.get_mut(annotation_index)
                                {
                                    annotation.rect = translate_pdf_rect_clamped(
                                        drag.original_rect,
                                        dx,
                                        dy,
                                        placement.page_width,
                                        placement.page_height,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            if response.drag_stopped()
                && self
                    .text_box_drag
                    .is_some_and(|drag| drag.annotation_index == annotation_index)
            {
                self.text_box_drag = None;
                self.mark_annotations_changed();
                self.status = "Text box moved.".to_owned();
            }

            if selected {
                let painter = ui.painter();
                painter.rect_stroke(
                    screen_rect.expand(3.0),
                    2,
                    Stroke::new(1.6_f32, Color32::from_rgb(146, 103, 52)),
                    egui::StrokeKind::Outside,
                );
            }

            if edit_requested {
                self.start_text_box_edit(annotation_index);
            }
            if editing {
                interacted |= self.draw_text_box_editor(ctx, annotation_index, screen_rect);
            }
            if delete_requested {
                self.delete_text_box(annotation_index);
                return true;
            }
        }

        interacted
    }

    fn draw_comment_controls(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &Context,
        placement: &PagePlacement,
        page_index: usize,
    ) -> bool {
        let comment_indices = self
            .annotations
            .iter()
            .enumerate()
            .filter(|(_, annotation)| {
                annotation.page_index == page_index
                    && matches!(annotation.kind, AnnotationKind::Comment { .. })
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();

        let mut interacted = false;
        for annotation_index in comment_indices {
            let Some(annotation) = self.annotations.get(annotation_index) else {
                continue;
            };
            let anchor = match &annotation.kind {
                AnnotationKind::Comment { anchor, .. } => *anchor,
                _ => continue,
            };
            let card_rect = annotation.rect;
            let anchor_screen = placement.pdf_to_screen(anchor);
            let marker_rect =
                comment_marker_screen_rect(Rect::from_center_size(anchor_screen, Vec2::ZERO));
            let selected = self.selected_comment == Some(annotation_index);
            let editing = self.editing_comment == Some(annotation_index);

            // The on-text marker is a click target only; the card it opens (in
            // the margin) is what the user drags.
            let response = ui
                .interact(
                    marker_rect.expand(5.0),
                    ui.id().with(("comment-annotation", annotation_index)),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand);

            interacted |= response.clicked() || response.secondary_clicked() || response.hovered();

            let mut edit_requested = false;
            let mut delete_requested = false;
            response.context_menu(|ui| {
                if ui.button("Edit").clicked() {
                    edit_requested = true;
                    ui.close();
                }
                if ui.button("Delete").clicked() {
                    delete_requested = true;
                    ui.close();
                }
            });

            if response.clicked() {
                edit_requested = true;
            }
            if edit_requested {
                self.start_comment_edit(annotation_index);
            }

            if selected || editing {
                interacted |= self.draw_comment_editor(
                    ctx,
                    ui,
                    placement,
                    annotation_index,
                    anchor_screen,
                    card_rect,
                );
            }
            if delete_requested {
                self.delete_comment(ctx, annotation_index);
                return true;
            }
        }

        interacted
    }

    fn draw_comment_editor(
        &mut self,
        ctx: &Context,
        ui: &mut egui::Ui,
        placement: &PagePlacement,
        annotation_index: usize,
        anchor_screen: Pos2,
        card_rect: PdfRect,
    ) -> bool {
        let mut text_changed = false;
        let mut done_clicked = false;
        let mut delete_clicked = false;
        let mut editor_active = false;
        let mut card_moved = false;
        let (comment_author, comment_owned) = match &self.annotations[annotation_index].kind {
            AnnotationKind::Comment {
                author, author_id, ..
            } => (
                self.comment_display_author(author, author_id),
                !author_id.is_empty() && *author_id == self.settings.comment_author_id,
            ),
            _ => ("Unknown author".to_owned(), false),
        };

        // The card lives in the page margin on its stored side; the editor
        // opens away from the page body so it doesn't cover the text.
        let side = comment_card_side(card_rect, placement.page_width);
        let card_edge = placement.pdf_to_screen((card_rect.left, card_rect.top));
        let position_x = match side {
            CommentSide::Left => card_edge.x - COMMENT_CARD_WIDTH - COMMENT_CARD_GAP,
            CommentSide::Right => card_edge.x + COMMENT_CARD_GAP,
        };
        let position = Pos2::new(position_x, (card_edge.y - 16.0).max(52.0));

        let area = egui::Area::new(egui::Id::new(("comment-editor", annotation_index)))
            .order(egui::Order::Foreground)
            .fixed_pos(position)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(self.app_palette().bar)
                    .stroke(Stroke::new(1.3_f32, Color32::from_rgb(184, 141, 68)))
                    .corner_radius(7)
                    .inner_margin(Margin::symmetric(10, 9))
                    .show(ui, |ui| {
                        ui.set_min_width(300.0);
                        ui.set_max_width(330.0);
                        ui.horizontal(|ui| {
                            // Drag handle: moves the card, not the anchor.
                            let grip = ui
                                .add(
                                    egui::Label::new(
                                        RichText::new("\u{2059}").strong().color(self.app_palette().muted),
                                    )
                                    .sense(Sense::drag()),
                                )
                                .on_hover_cursor(CursorIcon::Grab);
                            if grip.drag_started() {
                                if let Some(pos) = grip.interact_pointer_pos() {
                                    self.comment_drag = Some(CommentDrag {
                                        annotation_index,
                                        start_pdf: placement.screen_to_pdf_unclamped(pos),
                                        original_rect: card_rect,
                                    });
                                }
                            }
                            if grip.dragged() {
                                if let (Some(drag), Some(pos)) =
                                    (self.comment_drag, grip.interact_pointer_pos())
                                {
                                    if drag.annotation_index == annotation_index {
                                        let now = placement.screen_to_pdf_unclamped(pos);
                                        let dx = now.0 - drag.start_pdf.0;
                                        let dy = now.1 - drag.start_pdf.1;
                                        if let Some(annotation) =
                                            self.annotations.get_mut(annotation_index)
                                        {
                                            annotation.rect =
                                                translate_pdf_rect_free(drag.original_rect, dx, dy);
                                        }
                                    }
                                }
                            }
                            if grip.drag_stopped() {
                                self.comment_drag = None;
                                card_moved = true;
                            }
                            if comment_owned {
                                if ui
                                    .link(RichText::new(&comment_author).strong())
                                    .on_hover_text("Edit your name for all comments")
                                    .clicked()
                                {
                                    self.open_comment_profile();
                                }
                            } else {
                                ui.label(RichText::new(&comment_author).strong().color(self.app_palette().ink));
                            }
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                if ui.button("Delete").clicked() {
                                    delete_clicked = true;
                                }
                                if ui.button("Done").clicked() {
                                    done_clicked = true;
                                }
                            });
                        });
                        ui.add_space(5.0);

                        if let Some(EditorAnnotation {
                            kind: AnnotationKind::Comment { text, .. },
                            ..
                        }) = self.annotations.get_mut(annotation_index)
                        {
                            let response = ui.add_sized(
                                Vec2::new(300.0, 118.0),
                                egui::TextEdit::multiline(text)
                                    .font(egui::TextStyle::Body)
                                    .hint_text("Comment")
                                    .desired_rows(5)
                                    .lock_focus(true),
                            );
                            if self.comment_focus_request == Some(annotation_index) {
                                response.request_focus();
                            }
                            text_changed |= response.changed();
                            editor_active |= response.has_focus() || response.hovered();
                        }
                    });
            });

        let editor_rect = area.response.rect;
        self.comment_action_rect = Some(editor_rect);
        if self.comment_focus_request == Some(annotation_index) {
            self.comment_focus_request = None;
        }

        // Dotted leader from the on-text marker to the margin card.
        let leader_y = anchor_screen
            .y
            .clamp(editor_rect.top() + 6.0, editor_rect.bottom() - 6.0);
        let leader_end = match side {
            CommentSide::Left => Pos2::new(editor_rect.right(), leader_y),
            CommentSide::Right => Pos2::new(editor_rect.left(), leader_y),
        };
        let leader_stroke = Stroke::new(1.3_f32, Color32::from_rgb(150, 120, 70));
        ui.painter().extend(egui::Shape::dashed_line(
            &[anchor_screen, leader_end],
            leader_stroke,
            5.0,
            4.0,
        ));
        ui.painter()
            .circle_filled(anchor_screen, 2.5, leader_stroke.color);

        if card_moved {
            if let Some(EditorAnnotation {
                kind: AnnotationKind::Comment { updated_at, .. },
                ..
            }) = self.annotations.get_mut(annotation_index)
            {
                *updated_at = comment_timestamp();
            }
            self.schedule_annotation_autosave_now(ctx);
            self.status = "Comment moved.".to_owned();
        }
        if self.comment_drag.is_some() {
            ctx.request_repaint();
        }

        if text_changed {
            if let Some(EditorAnnotation {
                kind: AnnotationKind::Comment { updated_at, .. },
                ..
            }) = self.annotations.get_mut(annotation_index)
            {
                *updated_at = comment_timestamp();
            }
            self.schedule_annotation_autosave(ctx);
        }

        if done_clicked
            || (self.editing_comment == Some(annotation_index)
                && ctx.input(|input| input.key_pressed(egui::Key::Escape)))
        {
            self.finish_comment_edit();
            self.schedule_annotation_autosave_now(ctx);
        }
        if delete_clicked {
            self.delete_comment(ctx, annotation_index);
            return true;
        }

        editor_active || area.response.hovered()
    }

    fn draw_text_box_editor(
        &mut self,
        ctx: &Context,
        annotation_index: usize,
        screen_rect: Rect,
    ) -> bool {
        let mut editor_response = None;
        let area = egui::Area::new(egui::Id::new(("text-box-editor", annotation_index)))
            .order(egui::Order::Foreground)
            .fixed_pos(screen_rect.left_top())
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(self.app_palette().bar)
                    .stroke(Stroke::new(1.4_f32, Color32::from_rgb(72, 106, 180)))
                    .corner_radius(2)
                    .inner_margin(Margin::same(5))
                    .show(ui, |ui| {
                        let edit_size = Vec2::new(
                            (screen_rect.width() - 10.0).max(48.0),
                            (screen_rect.height() - 10.0).max(32.0),
                        );
                        if let Some(EditorAnnotation {
                            kind: AnnotationKind::TextBox { text, .. },
                            ..
                        }) = self.annotations.get_mut(annotation_index)
                        {
                            let response = ui.add_sized(
                                edit_size,
                                egui::TextEdit::multiline(text)
                                    .hint_text("Type here")
                                    .lock_focus(true),
                            );
                            if self.text_box_focus_request == Some(annotation_index) {
                                response.request_focus();
                            }
                            editor_response = Some(response);
                        }
                    });
            });

        if editor_response
            .as_ref()
            .is_some_and(|response| response.changed())
        {
            self.mark_annotations_changed();
        }
        if self.text_box_focus_request == Some(annotation_index) {
            self.text_box_focus_request = None;
        }
        if self.editing_text_box == Some(annotation_index)
            && ctx.input(|input| input.key_pressed(egui::Key::Escape))
        {
            self.finish_text_box_edit();
        }

        let editor_active = editor_response.as_ref().is_some_and(|response| {
            response.has_focus() || response.hovered() || response.changed()
        });
        editor_active || area.response.hovered()
    }

    fn draw_text_box_action_palette(
        &mut self,
        ctx: &Context,
        placement: &PagePlacement,
        page_index: usize,
    ) -> bool {
        let Some(annotation_index) = self.selected_text_box else {
            return false;
        };
        let Some(annotation) = self.annotations.get(annotation_index) else {
            return false;
        };
        if annotation.page_index != page_index
            || !matches!(annotation.kind, AnnotationKind::TextBox { .. })
        {
            return false;
        }

        let screen_rect = placement.pdf_rect_to_screen(annotation.rect);
        let mut position = screen_rect.left_top() + Vec2::new(0.0, -34.0);
        if position.y < 8.0 {
            position = screen_rect.left_bottom() + Vec2::new(0.0, 8.0);
        }

        let editing = self.editing_text_box == Some(annotation_index);
        let mut edit_clicked = false;
        let mut done_clicked = false;
        let mut delete_clicked = false;
        let area = egui::Area::new(egui::Id::new(("text-box-actions", annotation_index)))
            .order(egui::Order::Foreground)
            .fixed_pos(position)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(self.app_palette().bar)
                    .stroke(Stroke::new(1.0_f32, self.app_palette().rule))
                    .corner_radius(6)
                    .inner_margin(Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if editing {
                                if ui.button("Done").clicked() {
                                    done_clicked = true;
                                }
                            } else if ui.button("Edit").clicked() {
                                edit_clicked = true;
                            }
                            if ui.button("Delete").clicked() {
                                delete_clicked = true;
                            }
                        });
                    });
            });

        self.text_box_action_rect = Some(area.response.rect);
        if edit_clicked {
            self.start_text_box_edit(annotation_index);
        }
        if done_clicked {
            self.finish_text_box_edit();
        }
        if delete_clicked {
            self.delete_text_box(annotation_index);
            return true;
        }

        area.response.hovered() && ctx.input(|input| input.pointer.any_down())
    }

    fn draw_hovered_web_link(
        &self,
        painter: &egui::Painter,
        response: &egui::Response,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        let Some(link) = self.hovered_web_link(response, placement, page_index) else {
            return;
        };
        let rect = placement
            .pdf_rect_to_screen(link.rect)
            .expand(2.0)
            .intersect(placement.rect);
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }

        painter.rect_filled(rect, 2, Color32::from_rgba_unmultiplied(58, 112, 180, 24));
        painter.rect_stroke(
            rect,
            2,
            Stroke::new(1.0_f32, Color32::from_rgb(58, 112, 180)),
            egui::StrokeKind::Inside,
        );
    }

    fn clicked_page_link(
        &self,
        response: &egui::Response,
        placement: &PagePlacement,
        page_index: usize,
    ) -> Option<PageLink> {
        if !response.clicked() || self.active_tool != Tool::Select {
            return None;
        }

        let pos = response.interact_pointer_pos().or(response.hover_pos())?;
        self.web_link_at_screen(page_index, pos, placement).cloned()
    }

    fn hovered_web_link(
        &self,
        response: &egui::Response,
        placement: &PagePlacement,
        page_index: usize,
    ) -> Option<&PageLink> {
        if self.active_tool != Tool::Select {
            return None;
        }

        self.web_link_at_screen(page_index, response.hover_pos()?, placement)
    }

    fn web_link_at_screen(
        &self,
        page_index: usize,
        pos: Pos2,
        placement: &PagePlacement,
    ) -> Option<&PageLink> {
        let pdf = placement.screen_to_pdf(pos)?;
        self.web_link_at_pdf(page_index, pdf)
    }

    fn web_link_at_pdf(&self, page_index: usize, point: (f32, f32)) -> Option<&PageLink> {
        self.page_link_at_pdf_for_epoch(self.document_epoch, page_index, point)
            .map(|(_, link)| link)
    }

    fn page_link_at_pdf_for_epoch(
        &self,
        epoch: u64,
        page_index: usize,
        point: (f32, f32),
    ) -> Option<(usize, &PageLink)> {
        let document = if epoch == self.document_epoch {
            self.document.as_ref()?
        } else {
            &self
                .tabs
                .iter()
                .find(|tab| tab.document_epoch == epoch)?
                .document
        };
        document
            .links
            .get(page_index)?
            .iter()
            .enumerate()
            .filter(|(_, link)| point_in_pdf_rect(point, expand_pdf_rect(link.rect, 2.0)))
            .min_by(|(_, left), (_, right)| {
                let left_area = left.rect.width() * left.rect.height();
                let right_area = right.rect.width() * right.rect.height();
                left_area
                    .partial_cmp(&right_area)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    }

    fn activate_page_link(&mut self, ctx: &Context, link: PageLink) {
        self.clear_text_selection();
        if let Some(page) = link.destination_page {
            self.jump_to_pdf_destination(page, link.destination_fraction);
            self.status = format!("Page {}", page + 1);
            ctx.request_repaint();
        } else {
            ctx.open_url(egui::OpenUrl::new_tab(link.url.clone()));
            self.status = format!("Opened {}", link.url);
        }
    }

    fn handle_page_interaction(
        &mut self,
        ctx: &Context,
        response: &egui::Response,
        placement: &PagePlacement,
        page_index: usize,
        text_box_interacted: bool,
    ) {
        if text_box_interacted {
            return;
        }

        if self.active_tool == Tool::Select {
            if let Some(link) = self.clicked_page_link(response, placement, page_index) {
                self.activate_page_link(ctx, link);
                return;
            }
        }

        if response.clicked() && !self.click_hits_annotation_action(response) {
            self.clear_text_box_selection();
            self.clear_comment_selection();
        }

        if self.active_tool == Tool::Select || self.active_tool == Tool::Marker {
            self.handle_text_selection(response, placement, page_index);
            return;
        }

        if self.active_tool == Tool::TextBox && response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                if let Some(pdf) = placement.screen_to_pdf(pos) {
                    let rect = default_text_box_rect(*placement, pdf);
                    self.add_text_box_annotation(page_index, rect);
                }
            }
            return;
        }

        if response.drag_started() {
            if let Some(pos) = response.interact_pointer_pos() {
                if let Some(pdf) = placement.screen_to_pdf(pos) {
                    self.active_drag_page = Some(page_index);
                    match self.active_tool {
                        Tool::Signature => {
                            self.active_signature_stroke.clear();
                            self.active_signature_stroke.push(pdf);
                        }
                        Tool::TextBox => {
                            self.drag_start_pdf = Some(pdf);
                            self.drag_preview = Some(PdfRect::new(pdf.0, pdf.1, pdf.0, pdf.1));
                        }
                        Tool::Marker | Tool::Select => {}
                    }
                }
            }
        }

        if response.dragged() {
            if let Some(pos) = response.interact_pointer_pos() {
                if let Some(pdf) = placement.screen_to_pdf(pos) {
                    match self.active_tool {
                        Tool::Signature => {
                            let should_push = self
                                .active_signature_stroke
                                .last()
                                .map(|last| distance(*last, pdf) > 0.75)
                                .unwrap_or(true);
                            if should_push {
                                self.active_signature_stroke.push(pdf);
                            }
                        }
                        Tool::TextBox => {
                            if let Some(start) = self.drag_start_pdf {
                                self.drag_preview =
                                    Some(PdfRect::new(start.0, start.1, pdf.0, pdf.1));
                            }
                        }
                        Tool::Marker | Tool::Select => {}
                    }
                }
            }
        }

        if response.drag_stopped() {
            match self.active_tool {
                Tool::Marker => {}
                Tool::TextBox => {
                    if let Some(rect) = self.drag_preview.take() {
                        if rect.width() > 12.0 && rect.height() > 12.0 {
                            self.add_text_box_annotation(page_index, rect);
                        }
                    }
                    self.drag_start_pdf = None;
                }
                Tool::Signature => {
                    if self.active_signature_stroke.len() > 1 {
                        let stroke = std::mem::take(&mut self.active_signature_stroke);
                        let rect = rect_for_points(&stroke);
                        self.annotations.push(EditorAnnotation {
                            page_index,
                            rect,
                            kind: AnnotationKind::Signature {
                                signer: self.signer_name.trim().to_owned(),
                                signed_at: signature_timestamp(),
                                strokes: vec![stroke],
                            },
                        });
                        self.mark_annotations_changed();
                        self.status = "Signature added.".to_owned();
                    } else {
                        self.active_signature_stroke.clear();
                    }
                }
                Tool::Select => {}
            }

            self.active_drag_page = None;
        }
    }

    fn handle_text_selection(
        &mut self,
        response: &egui::Response,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        if response.triple_clicked() {
            if let Some(pos) = response.interact_pointer_pos()
                && let Some(pdf) = placement.screen_to_pdf(pos)
                && let Some(index) = self.text_char_index_at(page_index, pdf)
            {
                let mapped = self.mapped_paragraph_selection(page_index, index);
                let selection = mapped.or_else(|| {
                    self.ensure_text_chars(page_index)
                        .and_then(|chars| selection_state::paragraph_bounds(chars, index))
                        .map(|(start, end)| TextSelection::new(page_index, start, end))
                });
                if let Some(selection) = selection {
                    self.selection_state.pending_mark = None;
                    self.selection_state.anchor = None;
                    self.selection_state.extend_anchor =
                        Some((selection.start_page, selection.start));
                    self.selection_state.text = Some(selection);
                    self.status = if mapped.is_some() {
                        "Selected paragraph."
                    } else {
                        "Selected an estimated paragraph on this page."
                    }
                    .to_owned();
                    self.auto_copy_pdf_selection(&response.ctx);
                }
            }
            return;
        }
        if response.double_clicked()
            && let Some(pos) = response.interact_pointer_pos()
            && let Some(pdf) = placement.screen_to_pdf(pos)
            && let Some(index) = self.text_char_index_at(page_index, pdf)
            && let Some((start, end)) = self
                .ensure_text_chars(page_index)
                .and_then(|chars| selection_state::word_bounds(chars, index))
        {
            self.selection_state.pending_mark = None;
            self.selection_state.anchor = None;
            self.selection_state.extend_anchor = Some((page_index, start));
            self.selection_state.text = Some(TextSelection::new(page_index, start, end));
            self.auto_copy_pdf_selection(&response.ctx);
            return;
        }
        if response.clicked()
            && response.ctx.input(|input| input.modifiers.shift)
            && let Some(selection) = self.selection_state.text
            && let Some(pos) = response.interact_pointer_pos()
            && let Some(pdf) = placement.screen_to_pdf(pos)
            && let Some(index) = self.text_char_index_at(page_index, pdf)
        {
            self.selection_state.pending_mark = None;
            let (anchor_page, anchor_index) = self
                .selection_state
                .extend_anchor
                .unwrap_or((selection.start_page, selection.start));
            self.selection_state.extend_anchor = Some((anchor_page, anchor_index));
            let extended = TextSelection::range(anchor_page, anchor_index, page_index, index);
            self.selection_state.text = Some(extended);
            if let Some(path) = self.document.as_ref().map(|document| document.path.clone()) {
                for page in extended.page_range() {
                    self.request_text_chars(&response.ctx, &path, page);
                }
            }
            self.auto_copy_pdf_selection(&response.ctx);
            return;
        }
        if response.clicked()
            && !self.click_hits_selection_or_toolbar(response, placement, page_index)
        {
            self.clear_text_selection();
            return;
        }

        if response.drag_started() {
            self.selection_state.pending_copy = None;
            if let Some(pos) = response
                .ctx
                .input(|input| input.pointer.press_origin())
                .or_else(|| response.interact_pointer_pos())
            {
                if let Some(pdf) = placement.screen_to_pdf(pos) {
                    if let Some(char_index) = self.text_char_index_at(page_index, pdf) {
                        self.selection_state.pending_mark = None;
                        self.selection_state.anchor = Some((page_index, char_index));
                        self.selection_state.extend_anchor = Some((page_index, char_index));
                        self.selection_state.text =
                            Some(TextSelection::new(page_index, char_index, char_index));
                    } else {
                        self.selection_state.anchor = None;
                        self.selection_state.text = None;
                    }
                }
            }
        }
    }

    /// Egui retains the original page's drag response, even after the pointer
    /// crosses into another page. Resolve the pointer against all visible page
    /// placements instead, including when the original page has scrolled away.
    fn update_cross_page_selection(&mut self, ui: &egui::Ui, ctx: &Context, path: &Path) {
        let Some((anchor_page, anchor_index)) = self.selection_state.anchor else {
            return;
        };
        let (down, position) =
            ctx.input(|input| (input.pointer.primary_down(), input.pointer.interact_pos()));
        if let Some(position) = position {
            let candidate = self
                .pdf_page_placements
                .iter()
                .copied()
                .min_by(|(_, a), (_, b)| {
                    let distance = |rect: Rect| {
                        let dx = (rect.left() - position.x)
                            .max(0.0)
                            .max(position.x - rect.right());
                        let dy = (rect.top() - position.y)
                            .max(0.0)
                            .max(position.y - rect.bottom());
                        dx * dx + dy * dy
                    };
                    distance(a.rect).total_cmp(&distance(b.rect))
                });
            if let Some((page, placement)) = candidate {
                let point = Pos2::new(
                    position
                        .x
                        .clamp(placement.rect.left(), placement.rect.right()),
                    position
                        .y
                        .clamp(placement.rect.top(), placement.rect.bottom()),
                );
                if let Some(pdf) = placement.screen_to_pdf(point)
                    && let Some(index) = self.text_char_index_for_drag(page, pdf)
                {
                    let selection = TextSelection::range(anchor_page, anchor_index, page, index);
                    if self.selection_state.text != Some(selection) {
                        self.selection_state.text = Some(selection);
                        for selected_page in selection.page_range() {
                            self.request_text_chars(ctx, path, selected_page);
                        }
                        ctx.request_repaint();
                    }
                }
            }
            if down {
                let clip = ui.clip_rect();
                let edge = 36.0_f32.min(clip.height() * 0.2);
                let scroll = if position.y < clip.top() + edge {
                    14.0
                } else if position.y > clip.bottom() - edge {
                    -14.0
                } else {
                    0.0
                };
                if scroll != 0.0 {
                    ui.scroll_with_delta_animation(
                        Vec2::new(0.0, scroll),
                        egui::style::ScrollAnimation::none(),
                    );
                    ctx.request_repaint_after(Duration::from_millis(16));
                }
            }
        }
        if !down {
            self.selection_state.anchor = None;
            if self.active_tool == Tool::Marker {
                self.mark_selection_when_ready(self.marker_preset());
            } else if self.active_tool == Tool::Select {
                self.auto_copy_pdf_selection(ctx);
            }
        }
    }

    fn text_char_index_for_drag(&mut self, page: usize, point: (f32, f32)) -> Option<usize> {
        if let Some(index) = self.text_char_index_at(page, point) {
            return Some(index);
        }
        self.ensure_text_chars(page)?
            .iter()
            .enumerate()
            .filter(|(_, character)| !character.ch.is_control())
            .filter_map(|(index, character)| {
                character
                    .rect
                    .map(|rect| (index, distance_to_pdf_rect(point, rect)))
            })
            .min_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(index, _)| index)
    }

    fn draw_page_context_menu(
        &mut self,
        ctx: &Context,
        response: &egui::Response,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        let has_selection = self
            .selection_state
            .text
            .is_some_and(|selection| selection.contains(page_index));

        // Remember where the menu was opened: `interact_pointer_pos` is empty
        // once the pointer moves onto the menu itself, so capture it on the
        // right-click frame and reuse it when "Add comment" is finally clicked.
        if response.secondary_clicked() {
            self.context_menu_pdf = response
                .interact_pointer_pos()
                .or(response.hover_pos())
                .and_then(|pos| placement.screen_to_pdf(pos))
                .map(|pdf| (page_index, pdf));
        }
        let menu_pdf_pos = self
            .context_menu_pdf
            .filter(|(page, _)| *page == page_index)
            .map(|(_, pdf)| pdf);

        response.context_menu(|ui| {
            if ui
                .add_enabled(has_selection, egui::Button::new("Copy"))
                .clicked()
            {
                self.copy_selection(ctx);
                ui.close();
            }
            if ui
                .add_enabled(has_selection, egui::Button::new("Copy with citation…"))
                .clicked()
            {
                self.start_copy_with_citation();
                ui.close();
            }
            if ui
                .add_enabled(has_selection, egui::Button::new("Highlight selection"))
                .clicked()
            {
                self.mark_selection(self.marker_preset());
                ui.close();
            }
            if ui
                .add_enabled(menu_pdf_pos.is_some(), egui::Button::new("Add comment"))
                .clicked()
            {
                if let Some(pdf) = menu_pdf_pos {
                    self.add_comment_annotation(
                        ctx,
                        page_index,
                        pdf,
                        placement.page_width,
                        placement.page_height,
                    );
                }
                ui.close();
            }
        });
    }

    fn draw_selection_action_palette(
        &mut self,
        ctx: &Context,
        placement: &PagePlacement,
        page_index: usize,
    ) {
        let Some(selection) = self.selection_state.text else {
            self.selection_state.toolbar_rect = None;
            return;
        };
        if !selection.contains(page_index)
            || page_index != selection.action_page()
            || self.selected_text().is_none()
        {
            return;
        }
        if self.selection_state.anchor.is_some() {
            self.selection_state.toolbar_rect = None;
            return;
        }
        if self.active_tool == Tool::Marker {
            self.selection_state.toolbar_rect = None;
            return;
        }

        let Some(selection_rect) = self.selection_screen_rect(placement, page_index) else {
            return;
        };

        // Keep the palette clear of selected text, including during a
        // double/triple-click gesture, using its last measured height.
        let palette_height = self
            .selection_state
            .toolbar_rect
            .map_or(40.0, |rect| rect.height());
        let mut position = selection_rect.left_top() + Vec2::new(0.0, -palette_height - 8.0);
        if position.y < ctx.content_rect().top() + 8.0 {
            position = selection_rect.left_bottom() + Vec2::new(0.0, 8.0);
        }

        let inner = egui::Area::new(egui::Id::new(("selection-actions", page_index)))
            .order(egui::Order::Foreground)
            .fixed_pos(position)
            // Avoid egui's large default hit box on the first sizing pass.
            .default_size(Vec2::new(300.0, palette_height))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(self.app_palette().bar)
                    .stroke(Stroke::new(1.0_f32, self.app_palette().rule))
                    .corner_radius(6)
                    .inner_margin(Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("Copy").clicked() {
                                self.copy_selection(ctx);
                            }
                            if ui.button("Copy with citation…").clicked() {
                                self.start_copy_with_citation();
                            }
                            if ui.button("Highlight").clicked() {
                                self.mark_selection(self.marker_preset());
                            }
                        });
                    });
            });

        self.selection_state.toolbar_rect = Some(inner.response.rect);
    }

    fn copy_selection(&mut self, ctx: &Context) {
        let Some(text) = self.selected_text() else {
            self.status = "No selected text to copy.".to_owned();
            return;
        };

        self.copy_text_to_clipboard(ctx, text);
    }

    fn auto_copy_pdf_selection(&mut self, ctx: &Context) {
        if self.active_tool != Tool::Select || self.view_mode != DocumentViewMode::Pdf {
            return;
        }
        self.selection_state.pending_copy = self.selection_state.text;
        self.finish_pending_auto_copy(ctx);
    }

    fn finish_pending_auto_copy(&mut self, ctx: &Context) {
        let Some(selection) = self.selection_state.pending_copy else {
            return;
        };
        if self.active_tool != Tool::Select
            || self.view_mode != DocumentViewMode::Pdf
            || self.selection_state.text != Some(selection)
            || self.selection_state.anchor.is_some()
            || !ctx.input(|input| input.focused)
        {
            self.selection_state.pending_copy = None;
        } else if let Some(text) = self.selected_text() {
            self.selection_state.pending_copy = None;
            self.copy_text_to_clipboard(ctx, text);
        }
    }

    fn copy_review_shortcut(&mut self, ctx: &Context) {
        let has_selection = ctx
            .plugin::<egui::text_selection::LabelSelectionState>()
            .lock()
            .has_selection();
        if has_selection {
            // Egui copies the actual highlighted passage at the end of this pass.
            citation_copy::ensure_copy_event(ctx);
        } else if should_copy_liquid_selection_on_shortcut(
            self.selection_state.liquid_all,
            self.current_liquid_copy_text().is_some(),
            true,
        ) {
            consume_copy_shortcut(ctx);
            surrender_focused_non_text_edit(ctx);
            self.copy_liquid_selection(ctx);
        } else {
            consume_copy_shortcut(ctx);
            self.status = "No readable document text is ready to copy.".to_owned();
        }
    }

    fn copy_liquid_selection(&mut self, ctx: &Context) {
        let Some(text) = self.current_liquid_copy_text() else {
            self.selection_state.liquid_all = false;
            self.status = "No Liquid text to copy.".to_owned();
            return;
        };

        self.selection_state.liquid_all = true;
        self.copy_text_to_clipboard(ctx, text);
    }

    fn copy_text_to_clipboard(&mut self, ctx: &Context, text: String) {
        // A later explicit copy should not be replaced by a slow page load.
        self.selection_state.pending_copy = None;
        let chars = text.chars().count();
        ctx.copy_text(text);
        self.status = copy_status_message(chars);
    }

    fn select_all_current_view_text(&mut self, ctx: &Context) {
        match self.view_mode {
            DocumentViewMode::Pdf => self.select_all_text(ctx),
            DocumentViewMode::Liquid | DocumentViewMode::LiquidMode2 => {
                ctx.plugin::<egui::text_selection::LabelSelectionState>()
                    .lock()
                    .clear_selection();
                self.select_all_liquid_text();
                if self.active_tool == Tool::Select && self.selection_state.liquid_all {
                    self.copy_liquid_selection(ctx);
                }
            }
        }
    }

    fn select_all_liquid_text(&mut self) {
        let Some(text) = self.current_liquid_copy_text() else {
            self.clear_text_selection();
            self.status = match self.view_mode {
                DocumentViewMode::LiquidMode2 => "No Review Mode text ready to select.".to_owned(),
                DocumentViewMode::Liquid => "No Liquid text ready to select.".to_owned(),
                DocumentViewMode::Pdf => "No selectable PDF text found.".to_owned(),
            };
            return;
        };

        let chars = text.chars().count();
        self.clear_text_selection();
        self.clear_text_box_selection();
        self.selection_state.liquid_all = true;
        self.status = match self.view_mode {
            DocumentViewMode::LiquidMode2 => {
                format!("Selected all Review Mode text ({chars} character(s))")
            }
            DocumentViewMode::Liquid => format!("Selected all Liquid text ({chars} character(s))"),
            DocumentViewMode::Pdf => format!("Selected all text ({chars} character(s))"),
        };
    }

    fn current_liquid_copy_text(&self) -> Option<String> {
        let document = match self.view_mode {
            DocumentViewMode::Liquid => match &self.liquid_state {
                LiquidState::Ready(document) => document,
                _ => return None,
            },
            DocumentViewMode::LiquidMode2 => match &self.liquid_mode2_state {
                LiquidState::Ready(document) => document,
                _ => return None,
            },
            DocumentViewMode::Pdf => return None,
        };
        liquid_document_copy_text(document)
    }

    fn select_all_text(&mut self, ctx: &Context) {
        if self.document.is_none() {
            return;
        }

        self.clear_text_box_selection();
        self.selection_state.text = None;
        self.selection_state.liquid_all = false;
        self.selection_state.anchor = None;
        self.selection_state.extend_anchor = None;
        self.selection_state.toolbar_rect = None;
        self.selection_state.pending_mark = None;
        self.selection_state.pending_copy = None;
        self.selection_state.pending_select_all = true;
        self.finish_pending_select_all_text(ctx);
    }

    fn finish_pending_select_all_text(&mut self, ctx: &Context) {
        if !self.selection_state.pending_select_all {
            return;
        }

        let Some((path, page_count)) = self
            .document
            .as_ref()
            .map(|document| (document.path.clone(), document.page_count))
        else {
            self.selection_state.pending_select_all = false;
            return;
        };

        let missing_pages = self
            .document
            .as_ref()
            .map(|document| {
                (0..page_count)
                    .filter(|page_index| {
                        document
                            .text_chars
                            .get(*page_index)
                            .is_some_and(Option::is_none)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        for page_index in &missing_pages {
            self.enqueue_text_chars(&path, *page_index);
        }

        if !missing_pages.is_empty() {
            self.status = format!(
                "Preparing selectable text for {} page(s)...",
                missing_pages.len()
            );
            return;
        }

        let Some(document) = self.document.as_ref() else {
            self.selection_state.pending_select_all = false;
            return;
        };

        let mut first_page = None;
        let mut last_page = None;
        let mut character_count = 0usize;
        for (page_index, chars) in document
            .text_chars
            .iter()
            .enumerate()
            .filter_map(|(page_index, chars)| chars.as_ref().map(|chars| (page_index, chars)))
        {
            if chars.is_empty() {
                continue;
            }
            first_page.get_or_insert((page_index, chars.len()));
            last_page = Some((page_index, chars.len()));
            character_count += chars.len();
        }

        let (Some((start_page, _)), Some((end_page, end_len))) = (first_page, last_page) else {
            self.selection_state.pending_select_all = false;
            self.status = "No selectable PDF text found.".to_owned();
            return;
        };

        self.selection_state.text = Some(TextSelection::range(
            start_page,
            0,
            end_page,
            end_len.saturating_sub(1),
        ));
        self.selection_state.anchor = None;
        self.selection_state.toolbar_rect = None;
        self.selection_state.pending_select_all = false;
        self.status = format!("Selected all text ({character_count} character(s))");
        self.auto_copy_pdf_selection(ctx);
        ctx.request_repaint();
    }

    fn mark_selection(&mut self, preset: MarkerPreset) {
        let Some(selection) = self.selection_state.text else {
            return;
        };

        let animate = preset.style == MarkerStyle::Highlight && !self.settings.reduce_motion;
        let born = Instant::now();
        let mut count = 0u32;
        for page_index in selection.page_range() {
            for rect in self.selection_rects_for_page(page_index) {
                self.annotations.push(EditorAnnotation {
                    page_index,
                    rect,
                    kind: AnnotationKind::Marker {
                        color_rgb: preset.color_rgb,
                        opacity: self.marker_opacity_for(preset),
                        style: preset.style,
                    },
                });
                if animate {
                    // Each line segment lands a beat after the previous one, so a
                    // multi-line selection fills like a hand sweeping down the page.
                    self.marker_animations.push(MarkerAnim {
                        page_index,
                        rect,
                        born,
                        delay: MARKER_STAGGER * count,
                    });
                }
                count += 1;
            }
        }

        if count == 0 {
            self.status = "No highlightable text was found in the selection.".to_owned();
            return;
        }
        self.status = match preset.style {
            MarkerStyle::Highlight => {
                format!("Highlighted selected text ({count} line segment(s))")
            }
            MarkerStyle::Underline => format!("Underlined selected text ({count} line segment(s))"),
        };
        self.mark_annotations_changed();
        self.clear_text_selection();
    }

    fn clear_text_selection(&mut self) {
        self.selection_state = SelectionState::default();
    }

    fn selected_text(&self) -> Option<String> {
        let document = self.document.as_ref()?;
        let selection = self.selection_state.text?;
        selection_state::selected_text(&document.text_chars, selection)
    }

    fn selection_rects_for_page(&self, page_index: usize) -> Vec<PdfRect> {
        let Some(document) = self.document.as_ref() else {
            return Vec::new();
        };
        let Some(selection) = self.selection_state.text else {
            return Vec::new();
        };
        if !selection.contains(page_index) {
            return Vec::new();
        }
        let Some(chars) = document.text_chars.get(page_index).and_then(Option::as_ref) else {
            return Vec::new();
        };
        if chars.is_empty() {
            return Vec::new();
        }

        let Some((start, end)) = selection.bounds_for_page(page_index, chars.len()) else {
            return Vec::new();
        };
        merge_text_rects(
            chars[start..=end]
                .iter()
                .filter(|char| !char.ch.is_control())
                .filter_map(|char| char.rect),
        )
    }

    fn selection_screen_rect(&self, placement: &PagePlacement, page_index: usize) -> Option<Rect> {
        let mut rects = self
            .selection_rects_for_page(page_index)
            .into_iter()
            .map(|pdf_rect| placement.pdf_rect_to_screen(pdf_rect));
        let first = rects.next()?;
        Some(rects.fold(first, |acc, rect| acc.union(rect)))
    }

    fn click_hits_selection_or_toolbar(
        &self,
        response: &egui::Response,
        placement: &PagePlacement,
        page_index: usize,
    ) -> bool {
        let Some(pos) = response.interact_pointer_pos() else {
            return false;
        };

        if self
            .selection_state
            .toolbar_rect
            .is_some_and(|rect| rect.expand(4.0).contains(pos))
        {
            return true;
        }

        self.selection_rects_for_page(page_index)
            .into_iter()
            .map(|pdf_rect| placement.pdf_rect_to_screen(pdf_rect).expand(2.0))
            .any(|rect| rect.contains(pos))
    }

    fn click_hits_annotation_action(&self, response: &egui::Response) -> bool {
        let Some(pos) = response.interact_pointer_pos() else {
            return false;
        };

        self.text_box_action_rect
            .is_some_and(|rect| rect.expand(4.0).contains(pos))
            || self
                .comment_action_rect
                .is_some_and(|rect| rect.expand(4.0).contains(pos))
    }

    fn comment_ordinal(&self, annotation_index: usize) -> usize {
        self.annotations
            .iter()
            .take(annotation_index + 1)
            .filter(|annotation| matches!(annotation.kind, AnnotationKind::Comment { .. }))
            .count()
            .max(1)
    }

    fn text_char_index_at(&mut self, page_index: usize, point: (f32, f32)) -> Option<usize> {
        let Some(chars) = self.ensure_text_chars(page_index) else {
            self.status = "Preparing selectable text for this page.".to_owned();
            return None;
        };

        let mut best: Option<(usize, f32)> = None;
        for (index, text_char) in chars.iter().enumerate() {
            let Some(rect) = text_char.rect else {
                continue;
            };
            if text_char.ch.is_control() {
                continue;
            }

            let expanded = expand_pdf_rect(rect, 2.5);
            if point_in_pdf_rect(point, expanded) {
                return Some(index);
            }

            let distance = distance_to_pdf_rect(point, rect);
            if distance < 10.0 && best.is_none_or(|(_, best_distance)| distance < best_distance) {
                best = Some((index, distance));
            }
        }

        best.map(|(index, _)| index)
    }
}

impl eframe::App for PdfEditorApp {
    fn raw_input_hook(&mut self, ctx: &Context, raw_input: &mut egui::RawInput) {
        let line_scroll_speed = ctx.options(|options| options.input_options.line_scroll_speed);
        accelerate_notched_wheel(&mut raw_input.events, line_scroll_speed);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        crate::diagnostics::event("shutdown_begin");
        self.review_jobs.clear();
        self.journal = journal::JournalWriter::default();
        self.stop_liquid_tts();
        crate::diagnostics::event("shutdown_tts_stopped");
        crate::native_process::shutdown();
        crate::diagnostics::event("shutdown_pdf_worker_stopped");
        self.flush_settings_now();
        crate::diagnostics::cleanup_completed();
    }

    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.sync_review_appearance(ctx);
        let mut frame_timing = FrameStallTimer::new();
        if ctx.input(|input| input.viewport().close_requested()) && !self.allow_window_close {
            self.request_window_close(ctx);
        }
        #[cfg(target_os = "macos")]
        if self
            ._macos_open_files
            .as_ref()
            .is_some_and(|registration| registration.take_quit_requested())
        {
            self.request_window_close(ctx);
        }
        #[cfg(target_os = "windows")]
        let print_modal_open = self.print_ui.open;
        #[cfg(not(target_os = "windows"))]
        let print_modal_open = false;
        if !print_modal_open && consume_command_shortcut(ctx, egui::Key::W) {
            self.close_active_tab_or_window(ctx);
        }

        if self.save_as.is_some() {
            self.poll_render_results(ctx);
            if self.poll_save_as(ctx) {
                return;
            }
        }
        self.poll_incoming_paths(ctx);
        self.poll_queued_open_paths(ctx);
        self.poll_render_results(ctx);
        self.poll_annotation_digest(ctx);
        self.poll_review_selection_citation(ctx);
        self.poll_recovery(ctx);
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        self.poll_print(ctx);
        self.poll_comment_cache(ctx);
        self.poll_footnote_sources(ctx);
        #[cfg(target_os = "linux")]
        self.poll_platform_actions();
        self.poll_settings_credentials(ctx);
        self.poll_document_links(ctx);
        self.start_due_annotation_saves(ctx);
        self.finish_source_highlight();
        self.finish_pending_select_all_text(ctx);
        if !self.selection_state.pending_select_all
            && let Some(selection) = self.selection_state.text
            && let Some(path) = self.document.as_ref().map(|document| document.path.clone())
        {
            for page in selection.page_range() {
                self.enqueue_text_chars(&path, page);
            }
        }
        self.finish_pending_mark();
        self.finish_pending_auto_copy(ctx);
        self.poll_ocr(ctx);
        self.poll_chat_results(ctx);
        self.poll_liquid_results(ctx);
        self.poll_liquid_mode2_results(ctx);
        if !self.liquid_mode2_complete
            && (self.liquid_mode2_preview_spawned
                || matches!(
                    self.liquid_mode2_state,
                    LiquidState::PreparingText | LiquidState::Preparing | LiquidState::Ready(_)
                ))
        {
            self.ensure_liquid_mode2_started(ctx);
        }
        self.poll_review_feedback(ctx);
        self.poll_paid_tts(ctx);
        self.poll_update_events(ctx);
        self.handle_dropped_files(ctx);
        self.apply_pending_reading_resume(ctx);
        self.finish_pending_review_resume(ctx);
        self.flush_settings_if_due(ctx);
        frame_timing.phase("input");

        #[cfg(target_os = "windows")]
        if consume_command_shortcut(ctx, egui::Key::P) {
            self.request_print(ctx);
        }
        #[cfg(target_os = "windows")]
        let print_modal_open = self.print_ui.open;
        if !print_modal_open {
            let zoom_delta = ctx.input(|input| input.zoom_delta());
            let pdf_ctrl_wheel_zoom = self.view_mode == DocumentViewMode::Pdf
                && ctx.input(|input| input.modifiers.ctrl || self.sbs_mode.is_some())
                && ctx.input(|input| input.pointer.hover_pos().is_some());
            if (zoom_delta - 1.0).abs() > f32::EPSILON && !pdf_ctrl_wheel_zoom {
                self.set_zoom(self.target_zoom * zoom_delta);
                self.status = format!("{:.0}% zoom", self.target_zoom * 100.0);
                ctx.request_repaint_after(ZOOM_RENDER_DEBOUNCE);
            }

            if consume_command_shortcut(ctx, egui::Key::O) {
                self.open_dialog(ctx);
            }
            #[cfg(target_os = "macos")]
            {
                let native_print = self
                    ._macos_open_files
                    .as_ref()
                    .is_some_and(|registration| registration.take_print_requested());
                let shortcut_print = consume_command_shortcut(ctx, egui::Key::P);
                if native_print || shortcut_print {
                    self.request_print(ctx);
                }
                if let Some(registration) = &self._macos_open_files {
                    registration.set_print_enabled(self.document.is_some() && !self.print_ui.busy);
                }
            }
            #[cfg(target_os = "linux")]
            if consume_command_shortcut(ctx, egui::Key::P) {
                self.request_print(ctx);
            }
            #[cfg(target_os = "macos")]
            let (native_save, native_save_as, native_reveal) = self
                ._macos_open_files
                .as_ref()
                .map(|registration| {
                    registration.set_save_enabled(
                        self.document.is_some(),
                        !self.recovery_is_busy() && !self.page_rotation_in_flight,
                    );
                    (
                        registration.take_save_requested(),
                        registration.take_save_as_requested(),
                        registration.take_reveal_requested(),
                    )
                })
                .unwrap_or_default();
            #[cfg(not(target_os = "macos"))]
            let (native_save, native_save_as) = (false, false);
            #[cfg(target_os = "macos")]
            if native_reveal {
                self.reveal_current_pdf();
            }
            // Consume the modified shortcut first: egui also matches extra Shift
            // modifiers against the plain Command-S shortcut.
            let save_as_shortcut = consume_save_as_shortcut(ctx);
            let save_shortcut = consume_command_shortcut(ctx, egui::Key::S);
            if native_save_as || save_as_shortcut {
                self.save_as_dialog(ctx);
            } else if (native_save || save_shortcut)
                && let Err(error) = self.save_current_annotations()
            {
                self.push_error_notice(error);
            }
            self.handle_find_shortcuts(ctx);
            if consume_command_shortcut(ctx, egui::Key::Tab) && self.tabs.len() > 1 {
                let active = self.active_tab.unwrap_or(0);
                let next = if ctx.input(|input| input.modifiers.shift) {
                    active.checked_sub(1).unwrap_or(self.tabs.len() - 1)
                } else {
                    (active + 1) % self.tabs.len()
                };
                self.switch_to_tab(next, ctx);
            }
            if consume_command_shortcut(ctx, egui::Key::Plus)
                || consume_command_shortcut(ctx, egui::Key::Equals)
            {
                self.set_zoom(self.target_zoom * 1.15);
            }
            if consume_command_shortcut(ctx, egui::Key::Minus) {
                self.set_zoom(self.target_zoom / 1.15);
            }
            let focused_text_edit = focused_widget_is_text_edit(ctx);
            let document_shortcuts_allowed = document_shortcuts_allowed(focused_text_edit);
            if document_shortcuts_allowed
                && ctx.input(|input| {
                    input.key_pressed(egui::Key::Questionmark)
                        || (input.modifiers.shift && input.key_pressed(egui::Key::Slash))
                })
            {
                self.shortcuts_open = true;
            }
            if let Some(forward) = jump_history::consume_history_key(
                ctx,
                self.document.is_some() && document_shortcuts_allowed,
            ) {
                self.navigate_jump_history(ctx, forward);
            }
            if self.document.is_some()
                && document_shortcuts_allowed
                && self.view_mode == DocumentViewMode::Pdf
            {
                let viewport = self
                    .chrome
                    .document_rect
                    .map_or(Vec2::new(900.0, 700.0), |rect| rect.size());
                if consume_command_shortcut(ctx, egui::Key::Num0) {
                    self.fit_current_page(viewport, true);
                } else if consume_command_shortcut(ctx, egui::Key::Num1) {
                    if self.settings.reduce_motion {
                        self.set_pointer_zoom(1.0);
                    } else {
                        self.set_zoom(1.0);
                    }
                } else if consume_command_shortcut(ctx, egui::Key::Num2) {
                    self.fit_current_page(viewport, false);
                }
            }
            self.pending_reading_scroll = reading_navigation::consume(
                ctx,
                self.document.is_some() && document_shortcuts_allowed,
            );
            if self.document.is_some()
                && document_shortcuts_allowed
                && consume_command_shortcut(ctx, egui::Key::G)
            {
                ctx.data_mut(|data| data.insert_temp(egui::Id::new("focus-page-number"), true));
            }
            if document_shortcuts_allowed {
                let shift = ctx.input(|input| input.modifiers.shift);
                if consume_command_shortcut_or_key_event(ctx, egui::Key::Z) {
                    self.restore_annotation_history(shift, ctx);
                } else if consume_command_shortcut_or_key_event(ctx, egui::Key::Y) {
                    self.restore_annotation_history(true, ctx);
                }
            }
            if document_shortcuts_allowed
                && consume_command_shortcut_or_key_event(ctx, egui::Key::A)
            {
                surrender_focused_non_text_edit(ctx);
                self.select_all_current_view_text(ctx);
            }
            let citation_shortcut =
                document_shortcuts_allowed && citation_copy::consume_citation_shortcut(ctx);
            if citation_shortcut {
                // Some platforms also emit a generic Copy event for this chord.
                // Remove it before either opening a draft or capturing a selection.
                consume_copy_shortcut(ctx);
                surrender_focused_non_text_edit(ctx);
                match self.view_mode {
                    DocumentViewMode::Pdf => self.start_copy_with_citation(),
                    DocumentViewMode::Liquid | DocumentViewMode::LiquidMode2 => {
                        self.start_review_selection_citation(ctx)
                    }
                }
            }
            let markdown_shortcut = !citation_shortcut
                && document_shortcuts_allowed
                && consume_markdown_copy_shortcut(ctx);
            if markdown_shortcut {
                consume_copy_shortcut(ctx);
                surrender_focused_non_text_edit(ctx);
                self.request_markdown_copy(ctx);
            }
            let copy_requested = copy_shortcut_requested(ctx);
            if !citation_shortcut
                && !markdown_shortcut
                && document_shortcuts_allowed
                && copy_requested
            {
                match self.view_mode {
                    DocumentViewMode::Pdf => {
                        if should_copy_pdf_selection_on_shortcut(
                            self.selection_state.text.is_some(),
                            copy_requested,
                        ) {
                            consume_copy_shortcut(ctx);
                            surrender_focused_non_text_edit(ctx);
                            self.copy_selection(ctx);
                        } else {
                            consume_copy_shortcut(ctx);
                            self.status = "Select PDF text before copying.".to_owned();
                        }
                    }
                    DocumentViewMode::Liquid | DocumentViewMode::LiquidMode2 => {
                        self.copy_review_shortcut(ctx);
                    }
                }
            }
            if self.editing_text_box.is_some()
                && ctx.input(|input| input.key_pressed(egui::Key::Escape))
            {
                self.finish_text_box_edit();
            }
            if self.selected_text_box.is_some()
                && self.editing_text_box.is_none()
                && !ctx.wants_keyboard_input()
                && ctx.input(|input| {
                    input.key_pressed(egui::Key::Delete) || input.key_pressed(egui::Key::Backspace)
                })
            {
                self.delete_selected_text_box();
            }
            if let Some(comment_index) = self.selected_comment {
                if self.editing_comment.is_none()
                    && !ctx.wants_keyboard_input()
                    && ctx.input(|input| {
                        input.key_pressed(egui::Key::Delete)
                            || input.key_pressed(egui::Key::Backspace)
                    })
                {
                    self.delete_comment(ctx, comment_index);
                }
            }

            if !ctx.wants_keyboard_input() {
                if ctx.input(|input| input.key_pressed(egui::Key::V)) {
                    self.active_tool = Tool::Select;
                }
                if ctx.input(|input| input.key_pressed(egui::Key::M)) {
                    self.active_tool = Tool::Marker;
                }
                if ctx.input(|input| input.key_pressed(egui::Key::T)) {
                    self.active_tool = Tool::TextBox;
                }
                if ctx.input(|input| input.key_pressed(egui::Key::S) && !input.modifiers.ctrl) {
                    self.active_tool = Tool::Signature;
                }
            }
        }
        self.advance_zoom_animation(ctx);

        self.poll_find(ctx);
        frame_timing.phase("chrome");
        self.draw_masthead(ctx);
        if self.sidebar_visible() {
            self.draw_side_panel(ctx);
        }
        frame_timing.phase("document");
        self.draw_document(ctx);
        self.remember_reading_position(ctx);
        self.remember_window_placement(ctx);
        frame_timing.phase("overlays");
        self.draw_markup_bar(ctx);
        self.draw_review_feedback_ui(ctx);
        self.draw_settings_window(ctx);
        self.draw_citation_copy_window(ctx);
        self.draw_annotation_digest_window(ctx);
        reading_navigation::draw_shortcuts(ctx, &mut self.shortcuts_open);
        self.draw_comment_profile(ctx);
        #[cfg(target_os = "linux")]
        self.draw_print_dialog(ctx);
        self.draw_unsaved_close_prompt(ctx);
        self.draw_recovery(ctx);
        self.draw_default_reader_prompt(ctx);
        self.draw_update_notice(ctx);
        // Transient document toasts must not cover the print dialog's action bar.
        if !print_modal_open {
            self.draw_notices(ctx);
            self.draw_resume_notice(ctx);
        }
        #[cfg(target_os = "windows")]
        self.draw_print_dialog(ctx);
        self.draw_file_drop_overlay(ctx);
        self.update_tool_cursor(ctx, frame);

        // Workers wake the UI when they publish results. Queued opens and
        // in-flight animations are the only work that needs another frame here.
        if self.zoom_is_animating() || !self.queued_open_paths.is_empty() {
            ctx.request_repaint_after(RENDER_POLL_INTERVAL);
        }
    }
}

#[cfg(target_os = "windows")]
fn open_windows_default_pdf_settings() -> Result<(), String> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_command: i32,
        ) -> isize;
    }

    let uri = std::ffi::OsStr::new(WINDOWS_DEFAULT_APPS_URI)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            ptr::null(),
            uri.as_ptr(),
            ptr::null(),
            ptr::null(),
            1,
        )
    };

    if shell_execute_succeeded(result) {
        Ok(())
    } else {
        Err(format!(
            "Windows could not launch Default Apps (ShellExecuteW code {result})"
        ))
    }
}

#[cfg(all(target_os = "windows", not(feature = "microsoft-store")))]
const WINDOWS_DEFAULT_APPS_URI: &str = "ms-settings:defaultapps?registeredAppMachine=LawPDF";

#[cfg(all(target_os = "windows", feature = "microsoft-store"))]
const WINDOWS_DEFAULT_APPS_URI: &str = "ms-settings:defaultapps";

#[cfg(target_os = "windows")]
fn shell_execute_succeeded(result: isize) -> bool {
    result > 32
}

#[cfg(target_os = "macos")]
fn set_macos_default_pdf_reader() -> Result<(), String> {
    use std::{ffi::c_void, os::unix::ffi::OsStrExt, ptr};

    type CfStringRef = *const c_void;
    type CfUrlRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            allocator: *const c_void,
            bytes: *const u8,
            byte_count: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CfStringRef;
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: *const c_void,
            buffer: *const u8,
            buffer_length: isize,
            is_directory: u8,
        ) -> CfUrlRef;
        fn CFRelease(value: *const c_void);
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSRegisterURL(url: CfUrlRef, update: u8) -> i32;
        fn LSSetDefaultRoleHandlerForContentType(
            content_type: CfStringRef,
            role: u32,
            handler_bundle_id: CfStringRef,
        ) -> i32;
    }

    let app_bundle = macos_app_bundle_path().ok_or_else(|| {
        "LawPDF must be launched from LawPDF.app; move it to Applications and reopen it".to_owned()
    })?;
    let bundle_bytes = app_bundle.as_os_str().as_bytes();
    let bundle_url = unsafe {
        CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bundle_bytes.as_ptr(),
            bundle_bytes.len() as isize,
            1,
        )
    };
    if bundle_url.is_null() {
        return Err(format!(
            "Could not create a macOS URL for {}",
            app_bundle.display()
        ));
    }
    let registration_status = unsafe { LSRegisterURL(bundle_url, 1) };
    unsafe { CFRelease(bundle_url) };
    if registration_status != 0 {
        return Err(format!(
            "Launch Services could not register LawPDF (OSStatus {registration_status})"
        ));
    }

    const UTF8_ENCODING: u32 = 0x0800_0100;
    const VIEWER_ROLE: u32 = 0x0000_0002;

    unsafe fn make_cf_string(value: &str) -> Result<CfStringRef, String> {
        let string = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                value.as_ptr(),
                value.len() as isize,
                UTF8_ENCODING,
                0,
            )
        };
        if string.is_null() {
            Err(format!("Could not create macOS string for {value}"))
        } else {
            Ok(string)
        }
    }

    let content_type = unsafe { make_cf_string("com.adobe.pdf")? };
    let bundle_id = match unsafe { make_cf_string("design.yarbel.lawpdf") } {
        Ok(bundle_id) => bundle_id,
        Err(error) => {
            unsafe { CFRelease(content_type) };
            return Err(error);
        }
    };

    let status =
        unsafe { LSSetDefaultRoleHandlerForContentType(content_type, VIEWER_ROLE, bundle_id) };
    unsafe {
        CFRelease(content_type);
        CFRelease(bundle_id);
    }

    if status == 0 {
        Ok(())
    } else {
        Err(format!("Launch Services returned OSStatus {status}"))
    }
}

#[cfg(target_os = "macos")]
fn macos_app_bundle_path() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    executable
        .ancestors()
        .find(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        })
        .map(Path::to_path_buf)
}

#[cfg(target_os = "macos")]
fn macos_is_default_pdf_reader() -> Result<bool, String> {
    use std::{ffi::c_void, ptr};

    type CfStringRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            allocator: *const c_void,
            bytes: *const u8,
            byte_count: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CfStringRef;
        fn CFEqual(left: *const c_void, right: *const c_void) -> u8;
        fn CFRelease(value: *const c_void);
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSCopyDefaultRoleHandlerForContentType(
            content_type: CfStringRef,
            role: u32,
        ) -> CfStringRef;
    }

    const UTF8_ENCODING: u32 = 0x0800_0100;
    const VIEWER_ROLE: u32 = 0x0000_0002;

    unsafe fn make_cf_string(value: &str) -> Result<CfStringRef, String> {
        let string = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                value.as_ptr(),
                value.len() as isize,
                UTF8_ENCODING,
                0,
            )
        };
        if string.is_null() {
            Err(format!("Could not create macOS string for {value}"))
        } else {
            Ok(string)
        }
    }

    let content_type = unsafe { make_cf_string("com.adobe.pdf")? };
    let bundle_id = match unsafe { make_cf_string("design.yarbel.lawpdf") } {
        Ok(bundle_id) => bundle_id,
        Err(error) => {
            unsafe { CFRelease(content_type) };
            return Err(error);
        }
    };
    let handler = unsafe { LSCopyDefaultRoleHandlerForContentType(content_type, VIEWER_ROLE) };
    let is_default = !handler.is_null() && unsafe { CFEqual(handler, bundle_id) != 0 };
    unsafe {
        if !handler.is_null() {
            CFRelease(handler);
        }
        CFRelease(content_type);
        CFRelease(bundle_id);
    }
    Ok(is_default)
}

#[cfg(target_os = "macos")]
fn should_offer_macos_default_reader(settings: &AppSettings) -> bool {
    !settings.macos_default_reader_prompt_dismissed
        && macos_app_bundle_path().is_some()
        && matches!(macos_is_default_pdf_reader(), Ok(false))
}

fn format_download_progress(
    version: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
) -> String {
    if let Some(total_bytes) = total_bytes.filter(|total| *total > 0) {
        let percent = downloaded_bytes
            .saturating_mul(100)
            .checked_div(total_bytes)
            .unwrap_or_default()
            .min(100);
        format!("Downloading LawPDF {version}… {percent}%")
    } else {
        let downloaded_megabytes = downloaded_bytes as f64 / (1024.0 * 1024.0);
        format!("Downloading LawPDF {version}… {downloaded_megabytes:.1} MB")
    }
}

fn toolbar_tooltip(response: egui::Response, tooltip: &str) -> egui::Response {
    response
        .on_hover_text(tooltip)
        .on_disabled_hover_text(tooltip)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarIcon {
    Coffee,
    Open,
    Save,
    Export,
    Markdown,
    More,
    Swap,
    Select,
    Marker,
    TextBox,
    Signature,
    Rotate,
    ZoomOut,
    ZoomIn,
    Previous,
    Next,
    Sidebar,
    Reading,
    Overflow,
    Speaker,
    Stop,
    Undo,
    Redo,
}

impl ToolbarIcon {
    fn for_tool(tool: Tool) -> Self {
        match tool {
            Tool::Select => Self::Select,
            Tool::Marker => Self::Marker,
            Tool::TextBox => Self::TextBox,
            Tool::Signature => Self::Signature,
        }
    }
}

fn toolbar_icon_button(
    ui: &mut egui::Ui,
    icon: ToolbarIcon,
    selected: bool,
    enabled: bool,
    tooltip: &str,
) -> egui::Response {
    let response = ui.add_enabled(
        enabled,
        egui::Button::new("")
            .selected(selected)
            .min_size(Vec2::splat(TOOLBAR_ICON_SIZE)),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tooltip));
    paint_toolbar_icon(
        ui.painter(),
        response.rect,
        icon,
        toolbar_icon_color(ui, &response, enabled),
    );
    toolbar_tooltip(response, tooltip)
}

fn toolbar_icon_menu_button(
    ui: &mut egui::Ui,
    icon: ToolbarIcon,
    enabled: bool,
    tooltip: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let (response, _) = ui
        .add_enabled_ui(enabled, |ui| {
            egui::containers::menu::MenuButton::from_button(
                egui::Button::new("").min_size(Vec2::splat(TOOLBAR_ICON_SIZE)),
            )
            .ui(ui, add_contents)
        })
        .inner;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tooltip));
    paint_toolbar_icon(
        ui.painter(),
        response.rect,
        icon,
        toolbar_icon_color(ui, &response, enabled),
    );
    toolbar_tooltip(response, tooltip)
}

fn toolbar_icon_color(ui: &egui::Ui, response: &egui::Response, enabled: bool) -> Color32 {
    if enabled {
        ui.style().interact(response).fg_stroke.color
    } else {
        ui.visuals().weak_text_color()
    }
}

fn paint_toolbar_icon(
    painter: &egui::Painter,
    button_rect: Rect,
    icon: ToolbarIcon,
    color: Color32,
) {
    let center = button_rect.center();
    let point = |x: f32, y: f32| Pos2::new(center.x + x, center.y + y);
    let stroke = Stroke::new(1.65_f32, color);

    match icon {
        ToolbarIcon::Coffee => {
            painter.rect_stroke(
                Rect::from_min_max(point(3.0, -2.5), point(8.0, 3.0)),
                2.5,
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                Rect::from_min_max(point(-6.0, -3.0), point(4.0, 6.0)),
                egui::CornerRadius {
                    nw: 1,
                    ne: 1,
                    sw: 4,
                    se: 4,
                },
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment([point(-7.0, 8.0), point(7.0, 8.0)], stroke);
            for x in [-3.0, 1.0] {
                painter.line_segment([point(x, -6.0), point(x + 1.0, -9.0)], stroke);
            }
        }
        ToolbarIcon::Open => {
            let folder = Rect::from_min_max(point(-7.0, -3.0), point(7.0, 6.0));
            painter.rect_stroke(folder, 1.5, stroke, egui::StrokeKind::Inside);
            painter.line_segment([point(-6.0, -3.0), point(-3.0, -6.0)], stroke);
            painter.line_segment([point(-3.0, -6.0), point(1.0, -6.0)], stroke);
            painter.line_segment([point(1.0, -6.0), point(3.0, -3.0)], stroke);
        }
        ToolbarIcon::Save => {
            painter.rect_stroke(
                Rect::from_min_max(point(-7.0, -7.0), point(7.0, 7.0)),
                1.5,
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                Rect::from_min_max(point(-4.0, -6.0), point(3.5, -1.5)),
                0.5,
                Stroke::new(1.2_f32, color),
                egui::StrokeKind::Inside,
            );
            painter.circle_stroke(point(0.0, 3.5), 2.6, Stroke::new(1.2_f32, color));
        }
        ToolbarIcon::Export => {
            painter.rect_stroke(
                Rect::from_min_max(point(-7.0, -1.0), point(5.0, 7.0)),
                1.5,
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment([point(-1.0, 2.0), point(7.0, -6.0)], stroke);
            painter.line_segment([point(2.0, -6.0), point(7.0, -6.0)], stroke);
            painter.line_segment([point(7.0, -6.0), point(7.0, -1.0)], stroke);
        }
        ToolbarIcon::Markdown => {
            painter.text(
                center,
                Align2::CENTER_CENTER,
                "MD",
                FontId::proportional(10.5),
                color,
            );
        }
        ToolbarIcon::More => {
            painter.line_segment([point(-5.0, -2.0), point(0.0, 3.0)], stroke);
            painter.line_segment([point(0.0, 3.0), point(5.0, -2.0)], stroke);
        }
        ToolbarIcon::Swap => {
            painter.line_segment([point(-6.0, -3.0), point(5.0, -3.0)], stroke);
            painter.line_segment([point(2.0, -6.0), point(5.0, -3.0)], stroke);
            painter.line_segment([point(5.0, -3.0), point(2.0, 0.0)], stroke);
            painter.line_segment([point(6.0, 3.0), point(-5.0, 3.0)], stroke);
            painter.line_segment([point(-2.0, 0.0), point(-5.0, 3.0)], stroke);
            painter.line_segment([point(-5.0, 3.0), point(-2.0, 6.0)], stroke);
        }
        ToolbarIcon::Select => {
            let outline = vec![
                point(-6.0, -8.0),
                point(-6.0, 5.0),
                point(-1.5, 1.2),
                point(2.2, 7.5),
                point(5.0, 5.8),
                point(1.2, -0.2),
                point(7.0, -0.3),
                point(-6.0, -8.0),
            ];
            painter.add(egui::Shape::line(outline, stroke));
        }
        ToolbarIcon::Marker => {
            let body = vec![
                point(-5.7, 4.8),
                point(1.8, -6.8),
                point(6.2, -3.9),
                point(-1.3, 7.0),
            ];
            painter.add(egui::Shape::convex_polygon(
                body,
                color.linear_multiply(0.16),
                stroke,
            ));
            painter.line_segment([point(-5.5, 6.9), point(1.0, 6.9)], stroke);
        }
        ToolbarIcon::TextBox => {
            painter.line_segment([point(-7.0, -7.0), point(-3.5, -7.0)], stroke);
            painter.line_segment([point(-7.0, -7.0), point(-7.0, 7.0)], stroke);
            painter.line_segment([point(-7.0, 7.0), point(-3.5, 7.0)], stroke);
            painter.line_segment([point(7.0, -7.0), point(3.5, -7.0)], stroke);
            painter.line_segment([point(7.0, -7.0), point(7.0, 7.0)], stroke);
            painter.line_segment([point(7.0, 7.0), point(3.5, 7.0)], stroke);
            painter.text(
                center,
                Align2::CENTER_CENTER,
                "T",
                FontId::proportional(15.0),
                color,
            );
        }
        ToolbarIcon::Signature => {
            let signature = vec![
                point(-7.0, 3.3),
                point(-5.2, -1.8),
                point(-3.3, 3.0),
                point(-1.2, -4.3),
                point(0.3, 2.5),
                point(2.5, -0.6),
                point(4.0, 2.4),
                point(7.0, 0.2),
            ];
            painter.add(egui::Shape::line(signature, stroke));
            painter.line_segment(
                [point(-7.0, 6.2), point(7.0, 6.2)],
                Stroke::new(1.0_f32, color),
            );
        }
        ToolbarIcon::Rotate => {
            let arc = (0..=18)
                .map(|step| {
                    let angle = -2.45 + step as f32 * 4.6 / 18.0;
                    point(angle.cos() * 6.5, angle.sin() * 6.5)
                })
                .collect::<Vec<_>>();
            painter.add(egui::Shape::line(arc, stroke));
            painter.add(egui::Shape::convex_polygon(
                vec![point(-6.0, -7.2), point(-7.8, -2.0), point(-2.6, -3.4)],
                color,
                Stroke::NONE,
            ));
        }
        ToolbarIcon::ZoomOut | ToolbarIcon::ZoomIn => {
            painter.circle_stroke(point(-1.5, -1.5), 5.5, stroke);
            painter.line_segment([point(2.5, 2.5), point(7.0, 7.0)], stroke);
            painter.line_segment([point(-4.8, -1.5), point(1.8, -1.5)], stroke);
            if icon == ToolbarIcon::ZoomIn {
                painter.line_segment([point(-1.5, -4.8), point(-1.5, 1.8)], stroke);
            }
        }
        ToolbarIcon::Previous => {
            painter.line_segment([point(3.0, -6.0), point(-3.0, 0.0)], stroke);
            painter.line_segment([point(-3.0, 0.0), point(3.0, 6.0)], stroke);
        }
        ToolbarIcon::Next => {
            painter.line_segment([point(-3.0, -6.0), point(3.0, 0.0)], stroke);
            painter.line_segment([point(3.0, 0.0), point(-3.0, 6.0)], stroke);
        }
        ToolbarIcon::Sidebar => {
            let frame = Rect::from_min_max(point(-7.5, -6.0), point(7.5, 6.0));
            painter.rect_stroke(frame, 1.5, stroke, egui::StrokeKind::Inside);
            painter.line_segment([point(-2.5, -6.0), point(-2.5, 6.0)], stroke);
        }
        ToolbarIcon::Reading => {
            painter.text(
                point(-3.5, 0.5),
                Align2::CENTER_CENTER,
                "A",
                FontId::proportional(16.0),
                color,
            );
            painter.text(
                point(4.5, 2.0),
                Align2::CENTER_CENTER,
                "a",
                FontId::proportional(12.5),
                color,
            );
        }
        ToolbarIcon::Overflow => {
            for x in [-5.5, 0.0, 5.5] {
                painter.circle_filled(point(x, 0.0), 1.6, color);
            }
        }
        ToolbarIcon::Speaker => {
            let body = vec![
                point(-7.0, -2.5),
                point(-4.0, -2.5),
                point(0.0, -6.0),
                point(0.0, 6.0),
                point(-4.0, 2.5),
                point(-7.0, 2.5),
                point(-7.0, -2.5),
            ];
            painter.add(egui::Shape::line(body, stroke));
            let wave = |radius: f32| {
                (0..=10)
                    .map(|step| {
                        let angle = -0.8 + step as f32 * 1.6 / 10.0;
                        point(radius * angle.cos(), radius * angle.sin())
                    })
                    .collect::<Vec<_>>()
            };
            painter.add(egui::Shape::line(wave(3.8), stroke));
            painter.add(egui::Shape::line(wave(6.8), stroke));
        }
        ToolbarIcon::Stop => {
            let square = Rect::from_center_size(center, Vec2::splat(10.0));
            painter.rect_filled(square, 1.5, color);
        }
        ToolbarIcon::Undo | ToolbarIcon::Redo => {
            let flip = if icon == ToolbarIcon::Undo { 1.0 } else { -1.0 };
            let p = |x: f32, y: f32| point(flip * x, y);
            let mut path = vec![p(-6.0, -3.0), p(2.0, -3.0)];
            for step in 1..=12 {
                let angle =
                    -std::f32::consts::FRAC_PI_2 + step as f32 * std::f32::consts::PI / 12.0;
                path.push(p(2.0 + 4.0 * angle.cos(), 1.0 + 4.0 * angle.sin()));
            }
            path.push(p(-2.0, 5.0));
            painter.add(egui::Shape::line(path, stroke));
            painter.line_segment([p(-6.0, -3.0), p(-3.0, -6.0)], stroke);
            painter.line_segment([p(-6.0, -3.0), p(-3.0, 0.0)], stroke);
        }
    }
}

fn consume_command_shortcut(ctx: &Context, key: egui::Key) -> bool {
    ctx.input_mut(|input| {
        input_has_command_shortcut(input, key) || consume_command_key_event(input, key)
    })
}

fn consume_command_shortcut_or_key_event(ctx: &Context, key: egui::Key) -> bool {
    ctx.input_mut(|input| {
        input_has_command_shortcut(input, key) || consume_command_key_event(input, key)
    })
}

fn input_has_command_shortcut(input: &mut egui::InputState, key: egui::Key) -> bool {
    input.consume_shortcut(&command_shortcut(key))
}

fn input_has_command_shortcut_event(input: &egui::InputState, key: egui::Key) -> bool {
    let shortcut = command_shortcut(key);
    input.events.iter().any(|event| {
        matches!(
            event,
            egui::Event::Key {
                key: event_key,
                modifiers,
                pressed: true,
                ..
            } if *event_key == shortcut.logical_key
                && command_modifiers_match(*modifiers, shortcut.modifiers)
        )
    })
}

fn command_shortcut(key: egui::Key) -> egui::KeyboardShortcut {
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, key)
}

fn consume_save_as_shortcut(ctx: &Context) -> bool {
    let shortcut = egui::KeyboardShortcut::new(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::S,
    );
    ctx.input_mut(|input| {
        if input.consume_shortcut(&shortcut) {
            return true;
        }
        let mut consumed = false;
        input.events.retain(|event| {
            let matches = matches!(event, egui::Event::Key { key: egui::Key::S, modifiers, pressed: true, .. }
                if modifiers.shift && !modifiers.alt && (modifiers.command || modifiers.mac_cmd || modifiers.ctrl));
            consumed |= matches;
            !matches
        });
        consumed
    })
}

fn markdown_copy_shortcut() -> egui::KeyboardShortcut {
    let mut modifiers = egui::Modifiers::COMMAND;
    modifiers.shift = true;
    egui::KeyboardShortcut::new(modifiers, egui::Key::C)
}

fn consume_markdown_copy_shortcut(ctx: &Context) -> bool {
    ctx.input_mut(|input| {
        if input.consume_shortcut(&markdown_copy_shortcut()) {
            return true;
        }
        let mut consumed = false;
        input.events.retain(|event| {
            let is_shortcut = matches!(
                event,
                egui::Event::Key {
                    key: egui::Key::C,
                    modifiers,
                    pressed: true,
                    ..
                } if markdown_copy_modifiers_match(*modifiers)
            );
            consumed |= is_shortcut;
            !is_shortcut
        });
        consumed
    })
}

fn markdown_copy_modifiers_match(modifiers: egui::Modifiers) -> bool {
    modifiers.shift && !modifiers.alt && (modifiers.ctrl || modifiers.command || modifiers.mac_cmd)
}

fn copy_shortcut_requested(ctx: &Context) -> bool {
    ctx.input(|input| {
        input_has_copy_event(input) || input_has_command_shortcut_event(input, egui::Key::C)
    })
}

fn consume_copy_shortcut(ctx: &Context) -> bool {
    ctx.input_mut(|input| {
        let mut consumed = false;
        input.events.retain(|event| {
            let is_copy = matches!(event, egui::Event::Copy);
            consumed |= is_copy;
            !is_copy
        });
        input_has_command_shortcut(input, egui::Key::C)
            || consume_command_key_event(input, egui::Key::C)
            || consumed
    })
}

fn consume_command_key_event(input: &mut egui::InputState, key: egui::Key) -> bool {
    let shortcut = command_shortcut(key);
    let mut consumed = false;
    input.events.retain(|event| {
        let is_shortcut = matches!(
            event,
            egui::Event::Key {
                key: event_key,
                modifiers,
                pressed: true,
                ..
            } if *event_key == shortcut.logical_key
                && command_modifiers_match(*modifiers, shortcut.modifiers)
        );
        consumed |= is_shortcut;
        !is_shortcut
    });
    consumed
}

fn command_modifiers_match(
    modifiers: egui::Modifiers,
    shortcut_modifiers: egui::Modifiers,
) -> bool {
    modifiers.matches_logically(shortcut_modifiers)
        || (shortcut_modifiers == egui::Modifiers::COMMAND
            && (modifiers.ctrl || modifiers.command || modifiers.mac_cmd)
            && !modifiers.alt)
}

fn focused_widget_is_text_edit(ctx: &Context) -> bool {
    let focused = ctx.memory(|memory| memory.focused());
    focused.is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
}

fn surrender_focused_non_text_edit(ctx: &Context) {
    if focused_widget_is_text_edit(ctx) {
        return;
    }
    if let Some(id) = ctx.memory(|memory| memory.focused()) {
        ctx.memory_mut(|memory| memory.surrender_focus(id));
    }
}

fn document_shortcuts_allowed(focused_text_edit: bool) -> bool {
    !focused_text_edit
}

fn should_copy_pdf_selection_on_shortcut(has_pdf_selection: bool, copy_requested: bool) -> bool {
    has_pdf_selection && copy_requested
}

fn should_copy_liquid_selection_on_shortcut(
    has_liquid_selection: bool,
    has_liquid_copy_text: bool,
    copy_requested: bool,
) -> bool {
    (has_liquid_selection || has_liquid_copy_text) && copy_requested
}

fn input_has_copy_event(input: &egui::InputState) -> bool {
    input
        .events
        .iter()
        .any(|event| matches!(event, egui::Event::Copy))
}

fn copy_status_message(chars: usize) -> String {
    format!("Copied {chars} character(s)")
}

fn human_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "less than 1s".to_owned();
    }

    let rounded = seconds.round() as u64;
    let minutes = rounded / 60;
    let seconds = rounded % 60;
    if minutes >= 60 {
        let hours = minutes / 60;
        let minutes = minutes % 60;
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

fn text_preview(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }

    let mut preview = text.chars().take(max_chars).collect::<String>();
    preview.push_str("...");
    preview
}

fn comment_preview(text: &str) -> Option<String> {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        None
    } else if compact.chars().count() > 44 {
        Some(format!(
            "{}...",
            compact.chars().take(41).collect::<String>()
        ))
    } else {
        Some(compact)
    }
}

fn new_comment_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{LAWPDF_COMMENT_ID_PREFIX}{}-{nanos}", std::process::id())
}

fn comment_timestamp() -> String {
    signature_timestamp()
}

fn document_opened_status(
    title: &str,
    cached_ocr_pages: usize,
    comment_count: usize,
    liquid_feedback_count: usize,
    optimized: bool,
) -> String {
    let mut restored = Vec::new();
    if cached_ocr_pages > 0 {
        restored.push(format!("OCR for {cached_ocr_pages} page(s)"));
    }
    if comment_count > 0 {
        restored.push(format!("{comment_count} comment(s)"));
    }
    if liquid_feedback_count > 0 {
        restored.push(format!("{liquid_feedback_count} Liquid annotation(s)"));
    }
    if optimized {
        restored.push("large-PDF optimization".to_owned());
    }
    if restored.is_empty() {
        format!("Opened {title}")
    } else {
        format!("Opened {title}; restored {}.", restored.join(", "))
    }
}

fn effective_deep_liquid_config(_settings: &AppSettings) -> Option<DeepLiquidConfig> {
    let enabled = std::env::var("LAWPDF_DEEP_LIQUID")
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    if !enabled {
        return None;
    }

    let current_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let python_exe = std::env::var_os("LAWPDF_DEEP_LIQUID_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("python"));
    let script_path = std::env::var_os("LAWPDF_DEEP_LIQUID_SCRIPT")
        .map(PathBuf::from)
        .unwrap_or_else(|| current_dir.join("tools").join("liquid_deep_infer.py"));
    let model_dir = std::env::var_os("LAWPDF_DEEP_LIQUID_MODEL_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            let promoted = current_dir
                .join("profile-models")
                .join("deep-liquid-current");
            promoted.exists().then_some(promoted)
        });
    let model_id = std::env::var("LAWPDF_DEEP_LIQUID_MODEL_ID")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "lawreview-liquidnet-span-baseline-v0".to_owned());
    let timeout_secs = std::env::var("LAWPDF_DEEP_LIQUID_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(180);

    Some(DeepLiquidConfig {
        python_exe,
        script_path,
        model_dir,
        model_id,
        timeout_secs,
    })
}

fn liquid_feedback_id(source_signature: &str, block_index: usize, block: &LiquidBlock) -> String {
    let mut hasher = DefaultHasher::new();
    source_signature.hash(&mut hasher);
    block_index.hash(&mut hasher);
    block.role.prompt_name().hash(&mut hasher);
    block.text.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn liquid_block_source_lines(
    document: &LiquidDocument,
    block_index: usize,
) -> &[LiquidSourceLineRef] {
    document
        .block_source_lines
        .iter()
        .find(|sources| sources.block_index == block_index)
        .map(|sources| sources.lines.as_slice())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize)]
struct ReaderCorrectionRecord {
    path: String,
    page_index: usize,
    line_index: usize,
    text: String,
    gold_role: String,
    source_role: String,
    action: String,
    origin: String,
    ts: String,
}

#[derive(Debug, Clone, Serialize)]
struct ReaderEventRecord {
    path: String,
    event: String,
    detail: String,
    origin: String,
    ts: String,
}

fn reader_corrections_path() -> Option<PathBuf> {
    app_data_dir().map(|dir| dir.join("liquid-feedback").join("reader-corrections.jsonl"))
}

fn reader_events_path() -> Option<PathBuf> {
    app_data_dir().map(|dir| dir.join("liquid-feedback").join("reader-events.jsonl"))
}

/// #30: append per-source-line reader corrections (human-gold audit schema:
/// path/page_index/line_index/text/gold_role, plus source_role/action/origin/ts) to a local
/// append-only JSONL log so in-app corrections feed the label pipeline. Returns lines written.
fn append_reader_corrections(
    document: &LoadedDocument,
    source_lines: &[LiquidSourceLineRef],
    gold_role: &str,
    action: &str,
    ts: &str,
) -> Result<usize, String> {
    if source_lines.is_empty() {
        return Ok(0);
    }
    let path = reader_corrections_path()
        .ok_or_else(|| "Could not find reader corrections directory.".to_owned())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create corrections folder: {error}"))?;
    }
    let doc_path = document.path.to_string_lossy().into_owned();
    let mut buf = String::new();
    for line in source_lines {
        let record = ReaderCorrectionRecord {
            path: doc_path.clone(),
            page_index: line.page_index,
            line_index: line.line_index,
            text: line.text.clone(),
            gold_role: gold_role.to_owned(),
            source_role: line.role.prompt_name().to_owned(),
            action: action.to_owned(),
            origin: "reader_correction".to_owned(),
            ts: ts.to_owned(),
        };
        let encoded = serde_json::to_string(&record)
            .map_err(|error| format!("Could not encode correction: {error}"))?;
        buf.push_str(&encoded);
        buf.push('\n');
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("Could not open corrections log: {error}"))?;
    file.write_all(buf.as_bytes())
        .map_err(|error| format!("Could not write corrections log: {error}"))?;
    Ok(source_lines.len())
}

/// #30: append a doc-level reader event (e.g. reflow_rejected) to a local append-only JSONL log.
fn append_reader_event(
    document: &LoadedDocument,
    event: &str,
    detail: &str,
    ts: &str,
) -> Result<(), String> {
    let path =
        reader_events_path().ok_or_else(|| "Could not find reader events directory.".to_owned())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create events folder: {error}"))?;
    }
    let record = ReaderEventRecord {
        path: document.path.to_string_lossy().into_owned(),
        event: event.to_owned(),
        detail: detail.to_owned(),
        origin: "reader_event".to_owned(),
        ts: ts.to_owned(),
    };
    let encoded = serde_json::to_string(&record)
        .map_err(|error| format!("Could not encode event: {error}"))?;
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("Could not open events log: {error}"))?;
    writeln!(file, "{encoded}").map_err(|error| format!("Could not write events log: {error}"))
}

fn liquid_feedback_path(document_path: &Path) -> Option<PathBuf> {
    let mut hasher = DefaultHasher::new();
    document_path.to_string_lossy().hash(&mut hasher);
    app_data_dir().map(|dir| {
        dir.join("liquid-feedback")
            .join(format!("{:016x}.json", hasher.finish()))
    })
}

fn load_liquid_feedback(document_path: &Path) -> Result<Vec<LiquidFeedback>, String> {
    let Some(path) = liquid_feedback_path(document_path) else {
        return Ok(Vec::new());
    };
    if !path.exists() {
        return Ok(Vec::new());
    }
    let bytes =
        std::fs::read(&path).map_err(|error| format!("Could not read Liquid feedback: {error}"))?;
    let file: LiquidFeedbackFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Could not decode Liquid feedback: {error}"))?;
    Ok(file.entries)
}

fn save_liquid_feedback(
    document: &LoadedDocument,
    entries: &[LiquidFeedback],
) -> Result<(), String> {
    let path = liquid_feedback_path(&document.path)
        .ok_or_else(|| "Could not find Liquid feedback directory.".to_owned())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create Liquid feedback folder: {error}"))?;
    }
    let file = LiquidFeedbackFile {
        document_path: document.path.clone(),
        document_title: document.title.clone(),
        entries: entries.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&file)
        .map_err(|error| format!("Could not encode Liquid feedback: {error}"))?;
    std::fs::write(&path, bytes).map_err(|error| format!("Could not save Liquid feedback: {error}"))
}

fn save_liquid_retrain_queue(
    entries: &[LiquidFeedback],
    created_at: &str,
) -> Result<PathBuf, String> {
    let dir = app_data_dir()
        .ok_or_else(|| "Could not find Liquid feedback directory.".to_owned())?
        .join("liquid-feedback")
        .join("retrain-queue");
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("Could not create Liquid retrain queue: {error}"))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = dir.join(format!("liquid-feedback-{nanos}.json"));
    let queue = LiquidRetrainQueue {
        created_at: created_at.to_owned(),
        entries: entries.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&queue)
        .map_err(|error| format!("Could not encode Liquid retrain queue: {error}"))?;
    std::fs::write(&path, bytes)
        .map_err(|error| format!("Could not save Liquid retrain queue: {error}"))?;
    Ok(path)
}

fn review_feedback_url() -> Option<String> {
    std::env::var("LAWPDF_REVIEW_FEEDBACK_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            option_env!("LAWPDF_REVIEW_FEEDBACK_URL")
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| Some("https://lawpdf.battleoftheforms.com/api/review-feedback".to_owned()))
}

fn send_review_feedback(submission: &ReviewFeedbackSubmission) -> Result<(), String> {
    let url = review_feedback_url().ok_or_else(|| {
        "Review upload is not configured. Set LAWPDF_REVIEW_FEEDBACK_URL to the server's HTTPS feedback endpoint when building LawPDF."
            .to_owned()
    })?;
    if !url.starts_with("https://") && !url.starts_with("http://127.0.0.1") {
        return Err("Review feedback must use HTTPS (or localhost for testing).".to_owned());
    }

    let response = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| format!("Could not prepare review upload: {error}"))?
        .post(url)
        .header(
            reqwest::header::USER_AGENT,
            concat!("LawPDF/", env!("CARGO_PKG_VERSION")),
        )
        .json(submission)
        .send()
        .map_err(|error| format!("Could not send the review: {error}"))?;

    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let detail = response.text().unwrap_or_default();
    let detail = detail.trim();
    let detail = if detail.chars().count() > 240 {
        format!("{}...", detail.chars().take(240).collect::<String>())
    } else {
        detail.to_owned()
    };
    if detail.is_empty() {
        Err(format!("The review server returned HTTP {status}."))
    } else {
        Err(format!(
            "The review server returned HTTP {status}: {detail}"
        ))
    }
}

fn lerp_color(from: Color32, to: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp_channel = |from: u8, to: u8| {
        (from as f32 + (to as f32 - from as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };

    Color32::from_rgba_unmultiplied(
        lerp_channel(from.r(), to.r()),
        lerp_channel(from.g(), to.g()),
        lerp_channel(from.b(), to.b()),
        lerp_channel(from.a(), to.a()),
    )
}

/// Paint a highlight as a felt-tip marker stroke rather than a flat box: wavy
/// (non-straight) top and bottom edges plus uneven ink density — darker pools
/// where the tip lingered, lighter streaks where it skipped. Everything is
/// derived deterministically from `seed`, so the texture stays put frame to
/// frame while a newly applied mark animates (wipe / settle).
fn paint_marker_stroke(
    painter: &egui::Painter,
    rect: Rect,
    seed: u32,
    color_rgb: [f32; 3],
    base_alpha: u8,
) {
    if base_alpha == 0 {
        return;
    }
    let width = rect.width();
    let height = rect.height();
    if width <= 2.0 || height <= 1.0 {
        painter.rect_filled(
            rect,
            MARKER_CORNER_RADIUS,
            color_from_rgb(color_rgb, base_alpha),
        );
        return;
    }

    // A column strip with jittered top/bottom edges and per-column alpha.
    let cols = (width / 7.0).clamp(6.0, 72.0) as usize;
    let edge = (height * 0.16).clamp(0.6, 3.0);
    let mut mesh = egui::epaint::Mesh::default();
    for i in 0..=cols {
        let f = i as f32 / cols as f32;
        let x = rect.left() + width * f;
        let top_j = (hash01(seed, i as u32) - 0.5) * 2.0 * edge;
        let bot_j = (hash01(seed ^ 0x9E37_79B9, i as u32) - 0.5) * 2.0 * edge;
        let density = 0.78 + 0.34 * hash01(seed ^ 0x85EB_CA6B, i as u32);
        let col = color_from_rgb(
            color_rgb,
            ((base_alpha as f32) * density).clamp(0.0, 255.0) as u8,
        );
        let base_idx = mesh.vertices.len() as u32;
        mesh.colored_vertex(Pos2::new(x, rect.top() + top_j), col);
        mesh.colored_vertex(Pos2::new(x, rect.bottom() + bot_j), col);
        if i > 0 {
            mesh.add_triangle(base_idx - 2, base_idx - 1, base_idx);
            mesh.add_triangle(base_idx - 1, base_idx + 1, base_idx);
        }
    }
    painter.add(egui::Shape::mesh(mesh));

    // A couple of wet pools: soft darker blobs where pigment gathered.
    for k in 0..2u32 {
        let px = rect.left() + width * hash01(seed ^ (0x1234 + k), 101);
        let py = rect.center().y + (hash01(seed ^ (0x5678 + k), 101) - 0.5) * height * 0.5;
        let pr = height * (0.28 + 0.22 * hash01(seed ^ (0x9ABC + k), 101));
        let pa = ((base_alpha as f32) * 0.30).clamp(0.0, 110.0) as u8;
        painter.circle_filled(Pos2::new(px, py), pr, color_from_rgb(color_rgb, pa));
    }
}

/// Stable per-highlight seed from its PDF rectangle.
fn marker_seed(rect: PdfRect) -> u32 {
    rect.left.to_bits() ^ rect.top.to_bits().rotate_left(11) ^ rect.right.to_bits().rotate_left(21)
}

/// Cheap deterministic hash → f32 in [0, 1] (PCG-style bit mixing).
fn hash01(seed: u32, i: u32) -> f32 {
    let mut h = seed
        .wrapping_mul(747_796_405)
        .wrapping_add(i.wrapping_mul(2_891_336_453))
        .wrapping_add(1);
    h ^= h >> 16;
    h = h.wrapping_mul(2_246_822_519);
    h ^= h >> 13;
    h = h.wrapping_mul(3_266_489_917);
    h ^= h >> 16;
    (h as f32) / (u32::MAX as f32)
}

fn color_from_rgb(rgb: [f32; 3], alpha: u8) -> Color32 {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(channel(rgb[0]), channel(rgb[1]), channel(rgb[2]), alpha)
}

fn close_rgb(left: [f32; 3], right: [f32; 3]) -> bool {
    left.iter()
        .zip(right)
        .all(|(left, right)| (*left - right).abs() <= 0.01)
}

fn comment_marker_screen_rect(rect: Rect) -> Rect {
    let min_size = 24.0;
    if rect.width() >= min_size && rect.height() >= min_size {
        rect
    } else {
        Rect::from_center_size(rect.center(), Vec2::splat(min_size))
    }
}

fn draw_comment_marker(
    painter: &egui::Painter,
    rect: Rect,
    color_rgb: [f32; 3],
    ordinal: usize,
    selected: bool,
) {
    let fill = color_from_rgb(color_rgb, 238);
    let stroke_color = if selected {
        Color32::from_rgb(80, 52, 24)
    } else {
        Color32::from_rgb(132, 96, 45)
    };
    painter.rect_filled(rect, 5, fill);
    painter.rect_stroke(
        rect,
        5,
        Stroke::new(if selected { 2.0_f32 } else { 1.1_f32 }, stroke_color),
        egui::StrokeKind::Inside,
    );
    let fold = 7.0_f32.min(rect.width() * 0.34).min(rect.height() * 0.34);
    painter.line_segment(
        [
            Pos2::new(rect.right() - fold, rect.top()),
            Pos2::new(rect.right(), rect.top() + fold),
        ],
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(88, 60, 30, 130)),
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        ordinal.to_string(),
        FontId::proportional(13.0),
        Color32::from_rgb(42, 31, 18),
    );
}

fn tool_cursor(tool: Tool) -> CursorIcon {
    match tool {
        Tool::Select => CursorIcon::Default,
        Tool::Marker => CursorIcon::Default,
        Tool::TextBox => CursorIcon::Text,
        Tool::Signature => CursorIcon::Cell,
    }
}

fn merge_text_rects(rects: impl IntoIterator<Item = PdfRect>) -> Vec<PdfRect> {
    let mut merged: Vec<PdfRect> = Vec::new();

    for rect in rects {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            continue;
        }

        if let Some(last) = merged.last_mut() {
            let last_center = (last.top + last.bottom) * 0.5;
            let rect_center = (rect.top + rect.bottom) * 0.5;
            let same_line_threshold = last.height().max(rect.height()).max(8.0) * 0.7;

            if (last_center - rect_center).abs() <= same_line_threshold {
                *last = PdfRect::new(
                    last.left.min(rect.left),
                    last.bottom.min(rect.bottom),
                    last.right.max(rect.right),
                    last.top.max(rect.top),
                );
                continue;
            }
        }

        merged.push(rect);
    }

    merged
}

fn expand_pdf_rect(rect: PdfRect, amount: f32) -> PdfRect {
    PdfRect::new(
        rect.left - amount,
        rect.bottom - amount,
        rect.right + amount,
        rect.top + amount,
    )
}

fn point_in_pdf_rect(point: (f32, f32), rect: PdfRect) -> bool {
    point.0 >= rect.left && point.0 <= rect.right && point.1 >= rect.bottom && point.1 <= rect.top
}

fn distance_to_pdf_rect(point: (f32, f32), rect: PdfRect) -> f32 {
    let dx = if point.0 < rect.left {
        rect.left - point.0
    } else if point.0 > rect.right {
        point.0 - rect.right
    } else {
        0.0
    };
    let dy = if point.1 < rect.bottom {
        rect.bottom - point.1
    } else if point.1 > rect.top {
        point.1 - rect.top
    } else {
        0.0
    };

    (dx * dx + dy * dy).sqrt()
}

fn default_text_box_rect(placement: PagePlacement, top_left: (f32, f32)) -> PdfRect {
    let width = (180.0 * placement.page_width / placement.rect.width())
        .clamp(72.0, placement.page_width.max(72.0));
    let height = (64.0 * placement.page_height / placement.rect.height())
        .clamp(32.0, placement.page_height.max(32.0));
    let left = top_left.0.min((placement.page_width - width).max(0.0));
    let top = top_left.1.min(placement.page_height).max(height);
    PdfRect::new(left, top - height, left + width, top)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommentSide {
    Left,
    Right,
}

/// Where a comment's margin card is pinned. The stored rect is a zero-size
/// point at the page's left or right edge, vertically level with the anchor;
/// the editor itself renders at a fixed pixel size beside that point, so it
/// lives in the page margin / gutter rather than over the body text.
fn comment_card_rect(
    page_height: f32,
    page_width: f32,
    anchor: (f32, f32),
    side: CommentSide,
) -> PdfRect {
    let y = anchor.1.clamp(0.0, page_height);
    let x = match side {
        CommentSide::Left => 0.0,
        CommentSide::Right => page_width,
    };
    PdfRect::new(x, y, x, y)
}

/// Recover which margin a card sits in from its stored position.
fn comment_card_side(card: PdfRect, page_width: f32) -> CommentSide {
    if (card.left + card.right) * 0.5 <= page_width * 0.5 {
        CommentSide::Left
    } else {
        CommentSide::Right
    }
}

fn translate_pdf_rect_clamped(
    rect: PdfRect,
    dx: f32,
    dy: f32,
    page_width: f32,
    page_height: f32,
) -> PdfRect {
    let width = rect.width();
    let height = rect.height();
    let mut left = rect.left + dx;
    let mut bottom = rect.bottom + dy;
    left = left.clamp(0.0, (page_width - width).max(0.0));
    bottom = bottom.clamp(0.0, (page_height - height).max(0.0));
    PdfRect::new(left, bottom, left + width, bottom + height)
}

/// Translate a rect with no page clamping — used for margin cards, which are
/// allowed to live in the gutter outside the page body.
fn translate_pdf_rect_free(rect: PdfRect, dx: f32, dy: f32) -> PdfRect {
    PdfRect::new(
        rect.left + dx,
        rect.bottom + dy,
        rect.right + dx,
        rect.top + dy,
    )
}

fn response_is_dragging(ctx: &Context) -> bool {
    ctx.input(|input| input.pointer.primary_down())
}

impl PagePlacement {
    fn screen_to_pdf(self, pos: Pos2) -> Option<(f32, f32)> {
        if !self.rect.contains(pos) {
            return None;
        }

        let x = (pos.x - self.rect.left()) * self.page_width / self.rect.width();
        let y_from_top = (pos.y - self.rect.top()) * self.page_height / self.rect.height();
        let y = self.page_height - y_from_top;
        Some((
            x.clamp(0.0, self.page_width),
            y.clamp(0.0, self.page_height),
        ))
    }

    fn pdf_to_screen(self, point: (f32, f32)) -> Pos2 {
        let x = self.rect.left() + point.0 * self.rect.width() / self.page_width;
        let y =
            self.rect.top() + (self.page_height - point.1) * self.rect.height() / self.page_height;
        Pos2::new(x, y)
    }

    /// Inverse of `pdf_to_screen` without clamping to the page bounds, so a
    /// margin card dragged into the gutter still maps back to PDF coordinates.
    fn screen_to_pdf_unclamped(self, pos: Pos2) -> (f32, f32) {
        let x = (pos.x - self.rect.left()) * self.page_width / self.rect.width();
        let y_from_top = (pos.y - self.rect.top()) * self.page_height / self.rect.height();
        (x, self.page_height - y_from_top)
    }

    fn pdf_rect_to_screen(self, pdf_rect: PdfRect) -> Rect {
        Rect::from_min_max(
            self.pdf_to_screen((pdf_rect.left, pdf_rect.top)),
            self.pdf_to_screen((pdf_rect.right, pdf_rect.bottom)),
        )
    }
}

fn draw_pdf_stroke(
    painter: &egui::Painter,
    placement: &PagePlacement,
    stroke_points: &[(f32, f32)],
    stroke: Stroke,
) {
    for points in stroke_points.windows(2) {
        painter.line_segment(
            [
                placement.pdf_to_screen(points[0]),
                placement.pdf_to_screen(points[1]),
            ],
            stroke,
        );
    }
}

pub(crate) fn prepare_open_paths(paths: Vec<PathBuf>) -> (Vec<PathBuf>, usize, Vec<String>) {
    let mut seen = HashSet::new();
    let mut clean = Vec::new();
    let mut converted = 0usize;
    let mut conversion_errors = Vec::new();

    for path in paths {
        let is_pdf = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"));
        let normalized = if is_pdf {
            std::fs::canonicalize(&path).unwrap_or(path)
        } else if text_conversion::is_convertible_source(&path) {
            match text_conversion::convert_source_to_pdf(&path) {
                Ok(destination) => {
                    converted += 1;
                    std::fs::canonicalize(&destination).unwrap_or(destination)
                }
                Err(error) => {
                    conversion_errors
                        .push(format!("Could not convert {}: {error:#}", path.display()));
                    continue;
                }
            }
        } else {
            continue;
        };

        if seen.insert(normalized.clone()) {
            clean.push(normalized);
        }
    }

    (clean, converted, conversion_errors)
}

fn search_hit_rects_for_chars(text: &str, chars: &[PageTextChar], hit: &SearchHit) -> Vec<PdfRect> {
    if hit.source != SearchSource::NativeText {
        return Vec::new();
    }
    let start_byte = floor_char_boundary(text, hit.match_start.min(text.len()));
    let end_byte = floor_char_boundary(text, hit.match_end.min(text.len()));
    let start = text[..start_byte].chars().count().min(chars.len());
    let end = text[..end_byte].chars().count().min(chars.len());
    if start >= end {
        return Vec::new();
    }
    merge_text_rects(
        chars[start..end]
            .iter()
            .filter(|char| !char.ch.is_control())
            .filter_map(|char| char.rect),
    )
}

fn find_hits(text: &str, query: &str, page_index: usize, source: SearchSource) -> Vec<SearchHit> {
    crate::text_search::match_ranges(text, query)
        .into_iter()
        .map(|range| {
            let (snippet, snippet_match) =
                crate::text_search::snippet_with_match(text, range.clone(), 24);
            SearchHit {
                page_index,
                source,
                match_start: range.start,
                match_end: range.end,
                snippet,
                snippet_match,
                block_index: None,
            }
        })
        .collect()
}

fn floor_char_boundary(value: &str, index: usize) -> usize {
    let mut index = index.min(value.len());
    while index > 0 && !value.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn rect_for_points(points: &[(f32, f32)]) -> PdfRect {
    let mut left = f32::MAX;
    let mut right = f32::MIN;
    let mut bottom = f32::MAX;
    let mut top = f32::MIN;

    for (x, y) in points {
        left = left.min(*x);
        right = right.max(*x);
        bottom = bottom.min(*y);
        top = top.max(*y);
    }

    PdfRect::new(left - 4.0, bottom - 4.0, right + 4.0, top + 4.0)
}

fn distance(left: (f32, f32), right: (f32, f32)) -> f32 {
    let dx = left.0 - right.0;
    let dy = left.1 - right.1;
    (dx * dx + dy * dy).sqrt()
}

fn signature_timestamp() -> String {
    OffsetDateTime::now_local()
        .unwrap_or_else(|_| OffsetDateTime::now_utc())
        .format(&Rfc3339)
        .unwrap_or_else(|_| "unknown time".to_owned())
}

fn compact_liquid_metadata(text: &str) -> String {
    let mut compact = text.trim().to_owned();
    if let Some((_, rest)) = compact.split_once("Contracts Exam - ") {
        compact = rest.trim().to_owned();
    }
    for prefix in [
        "Date:",
        "Source:",
        "Published:",
        "Published",
        "Updated:",
        "Keywords:",
        "Key words:",
        "JEL Classification:",
        "JEL Classifications:",
        "Received:",
        "Accepted:",
        "Revised:",
    ] {
        if let Some(rest) = compact.strip_prefix(prefix) {
            compact = rest.trim().to_owned();
            break;
        }
    }
    compact = compact.replace(" | ", "  ");
    compact
}

fn compact_liquid_metadata_parts(metadata: &[LiquidBlock]) -> Vec<String> {
    let mut parts = Vec::new();
    for block in metadata {
        if block.role != LiquidBlockRole::Metadata {
            continue;
        }
        let compact = compact_liquid_metadata(&block.text);
        if compact.is_empty()
            || parts
                .iter()
                .any(|part: &String| part.eq_ignore_ascii_case(&compact))
        {
            continue;
        }
        parts.push(compact);
    }
    parts
}

fn liquid_document_copy_text(document: &LiquidDocument) -> Option<String> {
    let hidden_contents = review_hidden_display_mask(&document.blocks);
    let mut parts = Vec::new();
    push_liquid_copy_part(&mut parts, document.title.trim());

    for (index, block) in document.blocks.iter().enumerate() {
        if hidden_contents.get(index).copied().unwrap_or(false)
            || should_hide_contents_block_for_display(block)
        {
            continue;
        }
        let text = match block.role {
            LiquidBlockRole::Header
            | LiquidBlockRole::Footer
            | LiquidBlockRole::Contents
            | LiquidBlockRole::Noise
            | LiquidBlockRole::SectionBreak => continue,
            LiquidBlockRole::Metadata => compact_liquid_metadata(&block.text),
            _ => block.text.split_whitespace().collect::<Vec<_>>().join(" "),
        };
        push_liquid_copy_part(&mut parts, text.trim());
    }

    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn push_liquid_copy_part(parts: &mut Vec<String>, text: &str) {
    if text.is_empty() {
        return;
    }
    if parts
        .last()
        .is_some_and(|previous| previous.eq_ignore_ascii_case(text))
    {
        return;
    }
    parts.push(text.to_owned());
}

#[cfg(any(feature = "devtools", test))]
pub(crate) fn liquid_outline_items(blocks: &[LiquidBlock]) -> Vec<LiquidOutlineItem> {
    liquid_outline_with_mask(blocks, &review_hidden_display_mask(blocks))
}

fn liquid_outline_with_mask(
    blocks: &[LiquidBlock],
    hidden_contents: &[bool],
) -> Vec<LiquidOutlineItem> {
    let mut outline = Vec::new();
    let has_explicit_abstract = blocks
        .iter()
        .any(|block| block.role == LiquidBlockRole::Abstract);
    let inferred_abstract_index = (!has_explicit_abstract)
        .then(|| {
            blocks.iter().position(|block| {
                matches!(
                    block.role,
                    LiquidBlockRole::Heading | LiquidBlockRole::Subheading
                ) && liquid_outline_canonical_name(&block.text) == "introduction"
            })
        })
        .flatten()
        .and_then(|intro_index| {
            blocks[..intro_index]
                .iter()
                .enumerate()
                .rev()
                .find(|(_, block)| {
                    matches!(
                        block.role,
                        LiquidBlockRole::Paragraph | LiquidBlockRole::Lead
                    ) && block.text.split_whitespace().count() >= 80
                })
                .map(|(index, _)| index)
        });
    let visible_headings = blocks.iter().enumerate().filter(|(index, block)| {
        !hidden_contents.get(*index).copied().unwrap_or(false)
            && !should_hide_contents_block_for_display(block)
            && matches!(
                block.role,
                LiquidBlockRole::Heading | LiquidBlockRole::Subheading
            )
    });
    let marker_kinds = visible_headings
        .filter_map(|(_, block)| liquid_outline_marker_kind(&block.text))
        .collect::<HashSet<_>>();
    let upper_markers = blocks
        .iter()
        .enumerate()
        .filter(|(index, block)| {
            !hidden_contents.get(*index).copied().unwrap_or(false)
                && !should_hide_contents_block_for_display(block)
                && matches!(
                    block.role,
                    LiquidBlockRole::Heading | LiquidBlockRole::Subheading
                )
        })
        .filter_map(|(_, block)| liquid_outline_upper_alpha_value(&block.text))
        .collect::<HashSet<_>>();
    let contiguous_upper_prefix = (1..=26)
        .take_while(|value| upper_markers.contains(value))
        .count();
    let numeric_markers = blocks
        .iter()
        .enumerate()
        .filter(|(index, block)| {
            !hidden_contents.get(*index).copied().unwrap_or(false)
                && !should_hide_contents_block_for_display(block)
                && matches!(
                    block.role,
                    LiquidBlockRole::Heading | LiquidBlockRole::Subheading
                )
        })
        .filter_map(|(_, block)| liquid_outline_numeric_value(&block.text))
        .collect::<HashSet<_>>();
    let contiguous_numeric_prefix = (1..=99)
        .take_while(|value| numeric_markers.contains(value))
        .count();
    let structured_marker_count = blocks
        .iter()
        .enumerate()
        .filter(|(index, block)| {
            !hidden_contents.get(*index).copied().unwrap_or(false)
                && matches!(
                    block.role,
                    LiquidBlockRole::Heading | LiquidBlockRole::Subheading
                )
                && liquid_outline_marker_kind(&block.text).is_some()
        })
        .count();
    let marker_rich_document = structured_marker_count >= 3;
    for (index, block) in blocks.iter().enumerate() {
        if hidden_contents.get(index).copied().unwrap_or(false)
            || should_hide_contents_block_for_display(block)
        {
            continue;
        }
        if block.role == LiquidBlockRole::Abstract {
            if index > 0 && blocks[index - 1].role == LiquidBlockRole::Abstract {
                continue;
            }
            outline.push(LiquidOutlineItem {
                block_index: index,
                level: 1,
                text: "Abstract".to_owned(),
            });
            if outline.len() >= MAX_LIQUID_OUTLINE_ITEMS {
                break;
            }
            continue;
        }
        if inferred_abstract_index == Some(index) {
            outline.push(LiquidOutlineItem {
                block_index: index,
                level: 1,
                text: "Abstract".to_owned(),
            });
            continue;
        }
        if !matches!(
            block.role,
            LiquidBlockRole::Heading | LiquidBlockRole::Subheading
        ) {
            continue;
        }
        if marker_rich_document
            && liquid_outline_marker_kind(&block.text).is_none()
            && !liquid_outline_canonical_unnumbered_heading(&block.text)
        {
            continue;
        }
        if contiguous_upper_prefix >= 2
            && liquid_outline_upper_alpha_value(&block.text)
                .is_some_and(|value| value > contiguous_upper_prefix + 1)
        {
            continue;
        }
        if liquid_outline_marker_kind(&block.text) == Some(LiquidOutlineMarkerKind::Numeric)
            && contiguous_numeric_prefix < 2
        {
            continue;
        }
        let level = liquid_outline_level(block, &marker_kinds);
        let text = compact_liquid_outline_text(&block.text);
        if text.is_empty() {
            continue;
        }
        outline.push(LiquidOutlineItem {
            block_index: index,
            level,
            text,
        });
        if outline.len() >= MAX_LIQUID_OUTLINE_ITEMS {
            break;
        }
    }
    if let Some(from_contents) = liquid_outline_items_from_contents(blocks, hidden_contents) {
        outline = merge_liquid_outline_items(from_contents, outline);
    }
    outline
}

fn merge_liquid_outline_items(
    from_contents: Vec<LiquidOutlineItem>,
    from_headings: Vec<LiquidOutlineItem>,
) -> Vec<LiquidOutlineItem> {
    let mut by_index = std::collections::BTreeMap::new();
    for item in from_headings {
        by_index.insert(item.block_index, item);
    }
    for item in from_contents {
        by_index.insert(item.block_index, item);
    }
    by_index
        .into_values()
        .take(MAX_LIQUID_OUTLINE_ITEMS)
        .collect()
}

/// Prefer the printed TOC as the navigation specification when it can be
/// resolved back to real body blocks. Unresolved or weak TOCs fall back to
/// ordinary heading detection.
fn liquid_outline_items_from_contents(
    blocks: &[LiquidBlock],
    hidden_contents: &[bool],
) -> Option<Vec<LiquidOutlineItem>> {
    let entries = review_contents_navigation_entries(blocks);
    if entries.len() < 2 {
        return None;
    }
    let mut search_start = entries
        .iter()
        .map(|entry| entry.source_block_index + 1)
        .max()
        .unwrap_or(0);
    let marker_kinds = entries
        .iter()
        .filter_map(|entry| liquid_outline_marker_kind(&entry.title))
        .collect::<HashSet<_>>();
    let mut resolved = Vec::new();
    let mut seen_targets = HashSet::new();
    for entry in &entries {
        let Some(matched) =
            liquid_contents_target(blocks, hidden_contents, &entry.title, search_start)
        else {
            continue;
        };
        let target =
            liquid_next_visible_outline_target(blocks, hidden_contents, matched).unwrap_or(matched);
        if !seen_targets.insert(target) {
            continue;
        }
        let level_block = LiquidBlock {
            role: blocks[target].role,
            text: entry.title.clone(),
            label: None,
        };
        resolved.push(LiquidOutlineItem {
            block_index: target,
            level: liquid_outline_level(&level_block, &marker_kinds),
            text: compact_liquid_outline_text(&entry.title),
        });
        search_start = target.saturating_add(1);
        if resolved.len() >= MAX_LIQUID_OUTLINE_ITEMS {
            break;
        }
    }
    if resolved.len() < 2 || resolved.len() * 2 < entries.len() {
        return None;
    }

    if let Some((index, _)) = blocks.iter().enumerate().find(|(index, block)| {
        block.role == LiquidBlockRole::Abstract
            && !hidden_contents.get(*index).copied().unwrap_or(false)
    }) {
        resolved.insert(
            0,
            LiquidOutlineItem {
                block_index: index,
                level: 1,
                text: "Abstract".to_owned(),
            },
        );
    }
    Some(resolved)
}

fn liquid_contents_target(
    blocks: &[LiquidBlock],
    hidden_contents: &[bool],
    title: &str,
    search_start: usize,
) -> Option<usize> {
    blocks
        .iter()
        .enumerate()
        .skip(search_start)
        .filter_map(|(index, block)| {
            liquid_contents_match_score(title, &block.text).map(|score| {
                let role_bonus = match block.role {
                    LiquidBlockRole::Heading | LiquidBlockRole::Subheading => 30,
                    LiquidBlockRole::Paragraph | LiquidBlockRole::Lead => 10,
                    _ => 0,
                };
                let hidden_penalty =
                    usize::from(hidden_contents.get(index).copied().unwrap_or(false)) * 5;
                (index, score + role_bonus - hidden_penalty)
            })
        })
        .max_by_key(|(index, score)| (*score, std::cmp::Reverse(*index)))
        .map(|(index, _)| index)
}

fn liquid_contents_match_score(title: &str, candidate: &str) -> Option<usize> {
    let title_marker = liquid_outline_marker_token(title);
    let candidate_marker = liquid_outline_marker_token(candidate);
    if title_marker.is_some() && candidate_marker.is_some() && title_marker != candidate_marker {
        return None;
    }
    let title_words = liquid_outline_match_words(title, title_marker.is_some());
    let candidate_words = liquid_outline_match_words(candidate, candidate_marker.is_some());
    if title_words.is_empty() || candidate_words.is_empty() {
        return None;
    }
    let prefix = title_words
        .iter()
        .zip(&candidate_words)
        .take_while(|(left, right)| left == right)
        .count();
    if prefix == title_words.len() {
        return Some(1_000 + prefix);
    }
    if prefix == candidate_words.len() && prefix >= 3 {
        return Some(900 + prefix);
    }
    if prefix >= 3 && (title_marker == candidate_marker || title_marker.is_none()) {
        return Some(600 + prefix);
    }
    None
}

fn liquid_outline_marker_token(text: &str) -> Option<String> {
    liquid_outline_marker_kind(text)?;
    text.split_whitespace().next().map(|token| {
        token
            .trim_matches(|ch: char| !ch.is_alphanumeric())
            .to_ascii_lowercase()
    })
}

fn liquid_outline_match_words(text: &str, drop_marker: bool) -> Vec<String> {
    let normalized = text
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>();
    normalized
        .split_whitespace()
        .skip(usize::from(drop_marker))
        .map(str::to_owned)
        .collect()
}

fn liquid_next_visible_outline_target(
    blocks: &[LiquidBlock],
    hidden_contents: &[bool],
    matched: usize,
) -> Option<usize> {
    if !hidden_contents.get(matched).copied().unwrap_or(false) {
        return Some(matched);
    }
    blocks
        .iter()
        .enumerate()
        .skip(matched + 1)
        .take(4)
        .find(|(index, block)| {
            !hidden_contents.get(*index).copied().unwrap_or(false)
                && matches!(
                    block.role,
                    LiquidBlockRole::Heading
                        | LiquidBlockRole::Subheading
                        | LiquidBlockRole::Paragraph
                        | LiquidBlockRole::Lead
                        | LiquidBlockRole::Quote
                )
        })
        .map(|(index, _)| index)
}

fn liquid_outline_numeric_value(text: &str) -> Option<usize> {
    if liquid_outline_marker_kind(text) != Some(LiquidOutlineMarkerKind::Numeric) {
        return None;
    }
    let token = text.trim_start().split_whitespace().next()?;
    token
        .trim_start_matches('(')
        .trim_end_matches(['.', ')', ':'])
        .parse()
        .ok()
}

fn liquid_outline_upper_alpha_value(text: &str) -> Option<usize> {
    if liquid_outline_marker_kind(text) != Some(LiquidOutlineMarkerKind::UpperAlpha) {
        return None;
    }
    let token = text.trim_start().split_whitespace().next()?;
    let marker = token
        .trim_start_matches('(')
        .trim_end_matches(['.', ')', ':']);
    let letter = marker.chars().next()?;
    Some((letter as u8 - b'A' + 1) as usize)
}

fn liquid_outline_canonical_unnumbered_heading(text: &str) -> bool {
    matches!(
        liquid_outline_canonical_name(text).as_str(),
        "abstract"
            | "acknowledgments"
            | "appendix"
            | "background"
            | "bibliography"
            | "conclusion"
            | "discussion"
            | "executive summary"
            | "findings"
            | "introduction"
            | "limitations"
            | "literature review"
            | "methodology"
            | "methods"
            | "recommendations"
            | "references"
            | "related work"
            | "results"
    )
}

fn liquid_outline_canonical_name(text: &str) -> String {
    text.trim()
        .trim_matches(|ch: char| !ch.is_alphanumeric() && !ch.is_whitespace())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LiquidOutlineMarkerKind {
    Roman,
    UpperAlpha,
    Numeric,
    LowerAlpha,
    Section,
}

fn liquid_outline_marker_kind(text: &str) -> Option<LiquidOutlineMarkerKind> {
    let trimmed = text.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.starts_with('§') || lower.starts_with("part ") || lower.starts_with("chapter ") {
        return Some(LiquidOutlineMarkerKind::Section);
    }
    let token = trimmed.split_whitespace().next()?;
    let unwrapped = token.trim_start_matches('(');
    let marker = unwrapped.trim_end_matches(['.', ')', ':']);
    if marker.len() == unwrapped.len() || marker.is_empty() {
        return None;
    }
    if marker.chars().all(|ch| ch.is_ascii_digit()) {
        return Some(LiquidOutlineMarkerKind::Numeric);
    }
    if (marker.len() > 1 || matches!(marker, "I" | "V" | "X"))
        && marker
            .chars()
            .all(|ch| matches!(ch, 'I' | 'V' | 'X' | 'L' | 'C'))
    {
        return Some(LiquidOutlineMarkerKind::Roman);
    }
    if marker.len() == 1 && marker.chars().all(|ch| ch.is_ascii_uppercase()) {
        return Some(LiquidOutlineMarkerKind::UpperAlpha);
    }
    if marker.len() == 1 && marker.chars().all(|ch| ch.is_ascii_lowercase()) {
        return Some(LiquidOutlineMarkerKind::LowerAlpha);
    }
    None
}

fn liquid_outline_level(
    block: &LiquidBlock,
    marker_kinds: &HashSet<LiquidOutlineMarkerKind>,
) -> usize {
    let role_floor = if block.role == LiquidBlockRole::Subheading {
        2
    } else {
        1
    };
    let has_roman = marker_kinds.contains(&LiquidOutlineMarkerKind::Roman)
        || marker_kinds.contains(&LiquidOutlineMarkerKind::Section);
    let has_upper = marker_kinds.contains(&LiquidOutlineMarkerKind::UpperAlpha);
    let has_numeric = marker_kinds.contains(&LiquidOutlineMarkerKind::Numeric);
    let inferred = match liquid_outline_marker_kind(&block.text) {
        Some(LiquidOutlineMarkerKind::Roman | LiquidOutlineMarkerKind::Section) => 1,
        Some(LiquidOutlineMarkerKind::UpperAlpha) => 1 + usize::from(has_roman),
        Some(LiquidOutlineMarkerKind::Numeric) => {
            1 + usize::from(has_roman) + usize::from(has_upper)
        }
        Some(LiquidOutlineMarkerKind::LowerAlpha) => {
            1 + usize::from(has_roman) + usize::from(has_upper) + usize::from(has_numeric)
        }
        None => role_floor,
    };
    inferred.max(role_floor).clamp(1, 4)
}

fn compact_liquid_outline_text(text: &str) -> String {
    const MAX_OUTLINE_CHARS: usize = 96;
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= MAX_OUTLINE_CHARS {
        return normalized;
    }
    let mut compact = normalized
        .chars()
        .take(MAX_OUTLINE_CHARS.saturating_sub(3))
        .collect::<String>();
    compact.push_str("...");
    compact
}

fn profile_display_name(kind: DocumentProfileKind) -> &'static str {
    match kind {
        DocumentProfileKind::LawReviewArticle => "Law review",
        DocumentProfileKind::ScienceArticle => "Science article",
        DocumentProfileKind::Contract => "Contract",
        DocumentProfileKind::LegalFilingOrOpinion => "Legal filing",
        DocumentProfileKind::NewsArticle => "News article",
        DocumentProfileKind::FreeProse => "Free prose",
        DocumentProfileKind::CvOrAcademicPacket => "CV/academic packet",
        DocumentProfileKind::ReceiptInvoiceFinancial => "Receipt/financial",
        DocumentProfileKind::CourseOrExamMaterial => "Course/exam",
        DocumentProfileKind::BookOrChapter => "Book/chapter",
        DocumentProfileKind::PolicyReport => "Policy report",
        DocumentProfileKind::FormReceiptAdmin => "Form/receipt",
        DocumentProfileKind::GeneralDocument => "General document",
        DocumentProfileKind::ScannedImageOnly => "Scanned/image-only",
        DocumentProfileKind::Other => "Other",
    }
}

fn liquid_state_needs_ocr(state: &LiquidState) -> bool {
    match state {
        LiquidState::Ready(document) => liquid_document_needs_ocr(document),
        LiquidState::Failed(error) => error.contains("No selectable text found"),
        _ => false,
    }
}

fn markdown_preparation_outcome(state: &LiquidState, complete: bool) -> MarkdownPreparationOutcome {
    match state {
        LiquidState::Ready(_) if complete => MarkdownPreparationOutcome::Ready,
        LiquidState::Failed(_) => MarkdownPreparationOutcome::Failed,
        _ => MarkdownPreparationOutcome::Wait,
    }
}

fn liquid_document_needs_ocr(document: &LiquidDocument) -> bool {
    let explicitly_scanned = document
        .profile
        .as_ref()
        .is_some_and(|profile| profile.kind == DocumentProfileKind::ScannedImageOnly)
        || document
            .warnings
            .iter()
            .any(|warning| warning.contains("No selectable text found"));
    let substantive_words = document
        .blocks
        .iter()
        .filter(|block| {
            !matches!(
                block.role,
                LiquidBlockRole::Title
                    | LiquidBlockRole::AuthorInfo
                    | LiquidBlockRole::Marginalia
                    | LiquidBlockRole::Contents
                    | LiquidBlockRole::Header
                    | LiquidBlockRole::Footer
                    | LiquidBlockRole::Footnote
                    | LiquidBlockRole::Metadata
                    | LiquidBlockRole::SectionBreak
                    | LiquidBlockRole::Noise
            )
        })
        .map(|block| block.text.split_whitespace().count())
        .sum::<usize>();
    explicitly_scanned || substantive_words < 5
}

/// #23: is a block readable body content (as opposed to a note or page furniture)?
/// #23: is a block page furniture (headers/footers/noise/TOC/tables/breaks)?
fn liquid_role_is_furniture(role: LiquidBlockRole) -> bool {
    matches!(
        role,
        LiquidBlockRole::Header
            | LiquidBlockRole::Footer
            | LiquidBlockRole::Noise
            | LiquidBlockRole::Contents
            | LiquidBlockRole::Table
            | LiquidBlockRole::SectionBreak
    )
}

/// #23: agent2's R1-calibrated `reader_yield_collapse` gate (recall/precision 1.0 on the R1-200
/// set, flagging 13/200 near-empty docs). Returns a user-facing hint when the reflow yields too
/// little usable text to trust (so the reader warns + offers the fixed layout instead of showing
/// a broken reflow), else None. Computed from the assembled document:
/// `markdown_bytes` ~= visible non-furniture block-text bytes (reflow-output proxy);
/// `source_lines`/`input_bytes` from block_source_lines (classified input);
/// `yield_ratio` = output/input.
fn liquid_reflow_low_confidence(document: &LiquidDocument) -> Option<&'static str> {
    let blocks = document.blocks.len();
    let markdown_bytes: usize = document
        .blocks
        .iter()
        .filter(|block| !liquid_role_is_furniture(block.role))
        .map(|block| block.text.len())
        .sum();
    let source_lines: usize = document
        .block_source_lines
        .iter()
        .map(|sources| sources.lines.len())
        .sum();
    let input_bytes: usize = document
        .block_source_lines
        .iter()
        .flat_map(|sources| sources.lines.iter())
        .map(|line| line.text.len())
        .sum();
    let yield_ratio = if input_bytes == 0 {
        0.0
    } else {
        markdown_bytes as f32 / input_bytes as f32
    };
    let collapse = markdown_bytes < 1100
        || (yield_ratio < 0.001 && blocks < 20)
        || (blocks <= 3 && source_lines >= 30);
    if collapse {
        return Some(
            "This document produced very little reflowable text, so the fixed layout is more reliable.",
        );
    }
    None
}

/// #33: drop inline footnote-marker callouts (the private-use sentinel spans) from text so TTS
/// doesn't read superscript reference numbers aloud mid-sentence.
fn strip_liquid_callouts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_callout = false;
    for ch in text.chars() {
        match ch {
            crate::layout_roles::CALLOUT_START => in_callout = true,
            crate::layout_roles::CALLOUT_END => in_callout = false,
            _ if in_callout => {}
            _ => out.push(ch),
        }
    }
    out
}

/// #33: assemble the reading text for TTS in reading order — body blocks first (furniture and
/// hidden blocks skipped, marker callouts stripped), then footnotes as a separate pass.
fn liquid_tts_text(document: &LiquidDocument, include_notes: bool) -> String {
    liquid_tts_text_from(document, include_notes, 0)
}

fn liquid_tts_text_from(document: &LiquidDocument, include_notes: bool, start: usize) -> String {
    liquid_tts_segments_from(document, include_notes, start)
        .into_iter()
        .map(|segment| segment.text)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn liquid_tts_segments_from(
    document: &LiquidDocument,
    include_notes: bool,
    start: usize,
) -> Vec<crate::tts::SpeechSegment> {
    use crate::tts::SpeechSegment;
    let hidden = review_hidden_display_mask(&document.blocks);
    let mut body = Vec::new();
    let mut notes = Vec::new();
    let mut linked_notes: HashMap<usize, HashSet<u16>> = HashMap::new();
    if include_notes && start > 0 {
        for link in &document.footnote_links {
            if link.body_block_index >= start && link.body_block_index < document.blocks.len() {
                linked_notes
                    .entry(link.note_block_index)
                    .or_default()
                    .insert(link.marker);
            }
        }
    }
    for (index, block) in document.blocks.iter().enumerate() {
        if hidden.get(index).copied().unwrap_or(false)
            || should_hide_contents_block_for_display(block)
            || liquid_role_is_furniture(block.role)
        {
            continue;
        }
        let cleaned = strip_liquid_callouts(&block.text);
        let cleaned = cleaned.trim();
        if cleaned.is_empty() {
            continue;
        }
        if matches!(
            block.role,
            LiquidBlockRole::Marginalia | LiquidBlockRole::Footnote
        ) {
            if start == 0 {
                notes.push(SpeechSegment {
                    block_index: None,
                    text: cleaned.to_owned(),
                });
            } else if let Some(markers) = linked_notes.get(&index) {
                for (marker, note) in split_fused_review_notes(cleaned) {
                    if marker
                        .parse::<u16>()
                        .ok()
                        .is_some_and(|number| markers.contains(&number))
                    {
                        notes.push(SpeechSegment {
                            block_index: None,
                            text: format!("{marker}. {}", note.trim()),
                        });
                    }
                }
            }
        } else if index >= start {
            body.push(SpeechSegment {
                block_index: Some(index),
                text: cleaned.to_owned(),
            });
        }
    }
    if include_notes && !notes.is_empty() {
        body.push(SpeechSegment {
            block_index: None,
            text: "Footnotes.".to_owned(),
        });
        body.extend(notes);
    }
    body
}

fn has_usable_ocr_text(states: &[OcrPageState]) -> bool {
    states
        .iter()
        .filter_map(OcrPageState::text)
        .any(|text| !text.trim().is_empty())
}

fn collect_liquid_source_pages_for(
    document: &LoadedDocument,
    ocr_states: &[OcrPageState],
) -> Vec<String> {
    (0..document.page_count)
        .map(|page_index| {
            let native = document
                .native_text
                .get(page_index)
                .map(|text| text.trim())
                .unwrap_or_default();
            let ocr = ocr_states
                .get(page_index)
                .and_then(OcrPageState::text)
                .map(str::trim)
                .unwrap_or_default();
            if should_prefer_ocr_page_text(native, ocr) {
                ocr.to_owned()
            } else if !native.is_empty() {
                native.to_owned()
            } else {
                ocr.to_owned()
            }
        })
        .collect()
}

fn markdown_ocr_page_count_for(document: &LoadedDocument, ocr_states: &[OcrPageState]) -> usize {
    (0..document.page_count)
        .filter(|page_index| {
            let native = document
                .native_text
                .get(*page_index)
                .map(|text| text.trim())
                .unwrap_or_default();
            let ocr = ocr_states
                .get(*page_index)
                .and_then(OcrPageState::text)
                .map(str::trim)
                .unwrap_or_default();
            !ocr.is_empty() && (native.is_empty() || should_prefer_ocr_page_text(native, ocr))
        })
        .count()
}

fn join_plain_text_pages(pages: &[String]) -> String {
    pages
        .iter()
        .map(|page| page.trim())
        .collect::<Vec<_>>()
        .join("\n\n")
        .trim()
        .to_owned()
}

fn markdown_export_summary(
    word_count: usize,
    estimated_tokens: usize,
    footnote_count: usize,
    warnings: &[String],
    ocr_page_count: usize,
) -> String {
    let mut summary = format!(
        "{} {} (≈{} tokens), {} {}",
        format_count(word_count),
        if word_count == 1 { "word" } else { "words" },
        compact_token_count(estimated_tokens),
        format_count(footnote_count),
        if footnote_count == 1 {
            "footnote"
        } else {
            "footnotes"
        }
    );
    if ocr_page_count > 0 {
        summary.push_str(&format!(
            ", includes OCR text from {} scanned {}",
            format_count(ocr_page_count),
            if ocr_page_count == 1 { "page" } else { "pages" }
        ));
    }
    if !warnings.is_empty() {
        summary.push_str("; ");
        summary.push_str(
            &warnings
                .iter()
                .map(|warning| compact_reason(warning))
                .collect::<Vec<_>>()
                .join("; "),
        );
    }
    summary
}

fn format_count(value: usize) -> String {
    let digits = value.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            formatted.push(',');
        }
        formatted.push(ch);
    }
    formatted
}

fn compact_token_count(value: usize) -> String {
    if value < 1_000 {
        return format_count(value);
    }
    format!("{}k", (value + 500) / 1_000)
}

fn compact_reason(reason: &str) -> String {
    let compact = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let shortened = chars.by_ref().take(140).collect::<String>();
    if chars.next().is_some() {
        format!("{}…", shortened.trim_end())
    } else if shortened.is_empty() {
        "unknown error".to_owned()
    } else {
        shortened
    }
}

fn zoom_for_new_document(active_target_zoom: Option<f32>, settings: &AppSettings) -> f32 {
    active_target_zoom
        .map(normalized_pdf_zoom)
        .unwrap_or_else(|| normalized_pdf_zoom(settings.last_pdf_zoom))
}

fn zoom_for_document(path: &Path, active_target_zoom: Option<f32>, settings: &AppSettings) -> f32 {
    settings
        .zoom_for_document(path)
        .unwrap_or_else(|| zoom_for_new_document(active_target_zoom, settings))
}

fn page_index_from_input(input: &str, page_count: usize) -> Result<usize, String> {
    let page_number = input
        .trim()
        .parse::<usize>()
        .map_err(|_| "Enter a valid page number.".to_owned())?;
    if page_number == 0 || page_number > page_count {
        return Err(format!("Enter a page number from 1 to {page_count}."));
    }
    Ok(page_number - 1)
}

fn sbs_peer_epoch(tabs: &[DocumentTab], active_epoch: u64) -> Option<u64> {
    tabs.iter()
        .map(|tab| tab.document_epoch)
        .find(|document_epoch| *document_epoch != active_epoch)
}

fn repaired_sbs_mode(mode: SbsModeState, available_epochs: &[u64]) -> Option<SbsModeState> {
    if available_epochs.len() < 2 {
        return None;
    }
    let mut left_epoch = available_epochs
        .contains(&mode.left_epoch)
        .then_some(mode.left_epoch);
    let mut right_epoch = available_epochs
        .contains(&mode.right_epoch)
        .then_some(mode.right_epoch);

    if left_epoch == right_epoch {
        right_epoch = None;
    }
    if left_epoch.is_none() {
        left_epoch = available_epochs
            .iter()
            .copied()
            .find(|epoch| Some(*epoch) != right_epoch);
    }
    if right_epoch.is_none() {
        right_epoch = available_epochs
            .iter()
            .copied()
            .find(|epoch| Some(*epoch) != left_epoch);
    }
    Some(SbsModeState {
        left_epoch: left_epoch?,
        right_epoch: right_epoch?,
    })
}

fn compact_sbs_title(title: &str) -> String {
    const MAX_CHARS: usize = 34;
    if title.chars().count() <= MAX_CHARS {
        title.to_owned()
    } else {
        format!(
            "{}…",
            title
                .chars()
                .take(MAX_CHARS.saturating_sub(1))
                .collect::<String>()
        )
    }
}

fn sbs_fit_scale(viewport_width: f32, max_page_width: f32) -> f32 {
    ((viewport_width - SBS_PAGE_MARGIN * 2.0).max(1.0) / max_page_width.max(1.0)).min(1.0)
}

fn fit_page_zoom(viewport: Vec2, page_width: f32, page_height: f32, whole_page: bool) -> f32 {
    let width = (viewport.x - 2.0 * PAGE_MARKER_GUTTER - 12.0).max(1.0) / page_width.max(1.0);
    let height = (viewport.y - 2.0 * DOCUMENT_PAGE_GAP - 12.0).max(1.0) / page_height.max(1.0);
    normalized_pdf_zoom(if whole_page { width.min(height) } else { width })
}

fn page_render_scale_for_zoom(ctx: &Context, zoom: f32, page_width: f32, page_height: f32) -> f32 {
    // Quantize by output pixels, not a fraction of a PDF point. A 600-dpi
    // image can have a media box ten times wider than a letter-size page.
    let side = page_width.max(page_height).max(1.);
    let desired = (zoom * ctx.pixels_per_point().max(1.) * 1.25).min(3.25);
    let safe_side = ctx
        .input(|i| i.max_texture_side)
        .saturating_sub(16)
        .clamp(256, 8192) as f32;
    let max_pixels = (8_000_000. / (page_width * page_height).max(1.)).sqrt();
    let pixels = ((side * desired / 64.).ceil() * 64.).min(safe_side);
    (pixels / side).min(max_pixels).min(3.25)
}

fn document_canvas_width(viewport_width: f32, max_page_width: f32) -> f32 {
    viewport_width
        .max(max_page_width + PAGE_MARKER_GUTTER * 2.0)
        .max(1.0)
}

fn cursor_anchored_scroll_offset(
    zoomed_document_anchor: Pos2,
    pointer_in_viewport: Vec2,
    max_offset: Vec2,
) -> Vec2 {
    Vec2::new(
        (zoomed_document_anchor.x - pointer_in_viewport.x).clamp(0.0, max_offset.x),
        (zoomed_document_anchor.y - pointer_in_viewport.y).clamp(0.0, max_offset.y),
    )
}

fn page_marker_rect(page_rect: Rect, width: f32) -> Rect {
    Rect::from_min_size(
        Pos2::new(
            page_rect.left() - PAGE_MARKER_GAP - width,
            page_rect.top() + PAGE_MARKER_TOP_OFFSET,
        ),
        Vec2::new(width, PAGE_MARKER_HEIGHT),
    )
}

fn thumbnail_preview_scale(page_width: f32) -> f32 {
    (118.0 / page_width.max(1.0)).clamp(0.12, 0.28)
}

fn thumbnail_sharp_scale(page_width: f32, pixels_per_point: f32) -> f32 {
    ((118.0 * pixels_per_point.max(1.0) * 1.35) / page_width.max(1.0)).clamp(0.32, 1.25)
}

fn thumbnail_scale_from_key(render_scale_key: u32) -> f32 {
    render_scale_key as f32 / 1000.0
}

/// Run `add_contents` in the body column: indented past the left margin, at column width.
fn in_review_column<R>(
    ui: &mut egui::Ui,
    indent: f32,
    width: f32,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.vertical(|ui| {
            ui.set_width(width);
            add_contents(ui)
        })
        .inner
    })
    .inner
}

#[cfg(test)]
fn liquid_note_blocks(blocks: &[LiquidBlock]) -> Vec<&LiquidBlock> {
    blocks
        .iter()
        .filter(|block| is_review_note_display_block(block))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiquidListItemParts<'a> {
    marker: String,
    body: &'a str,
    indent_level: usize,
}

fn liquid_list_item_parts(text: &str) -> LiquidListItemParts<'_> {
    let trimmed = text.trim_start();
    for prefix in ["- ", "* ", "\u{2022} ", "â€¢ "] {
        if let Some(body) = trimmed.strip_prefix(prefix) {
            return LiquidListItemParts {
                marker: "\u{2022}".to_owned(),
                body: body.trim_start(),
                indent_level: 1,
            };
        }
    }

    if let Some((marker, body)) = split_parenthesized_list_marker(trimmed) {
        return LiquidListItemParts {
            marker: marker.to_owned(),
            body,
            indent_level: 2,
        };
    }

    if let Some((marker, body, indent_level)) = split_numbered_list_marker(trimmed) {
        return LiquidListItemParts {
            marker: marker.to_owned(),
            body,
            indent_level,
        };
    }

    LiquidListItemParts {
        marker: "\u{2022}".to_owned(),
        body: trimmed,
        indent_level: 0,
    }
}

fn split_parenthesized_list_marker(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('(')?;
    let close = rest.find(')')?;
    let marker_end = close + 2;
    let marker = &text[..marker_end];
    let body = text[marker_end..].trim_start();
    let inner = &rest[..close];
    (!body.is_empty() && inner.len() <= 3 && inner.chars().all(|ch| ch.is_ascii_alphanumeric()))
        .then_some((marker, body))
}

fn split_numbered_list_marker(text: &str) -> Option<(&str, &str, usize)> {
    let marker_end = text.find(char::is_whitespace)?;
    let marker = &text[..marker_end];
    let body = text[marker_end..].trim_start();
    if marker.is_empty() || body.is_empty() {
        return None;
    }

    let normalized_marker = marker.trim_end_matches(['.', ')']);
    if normalized_marker.is_empty() {
        return None;
    }

    if normalized_marker.split('.').all(|part| {
        !part.is_empty() && part.len() <= 3 && part.chars().all(|ch| ch.is_ascii_digit())
    }) {
        let components = normalized_marker.split('.').count();
        return Some((marker, body, components.saturating_sub(1).min(4)));
    }

    if normalized_marker.len() <= 2 && normalized_marker.chars().all(|ch| ch.is_ascii_alphabetic())
    {
        return Some((marker, body, 2));
    }

    None
}

/// #27: Build a footnote-number -> footnote-text index from a rendered document's
/// note blocks (Footnote or Marginalia roles). Body superscript markers resolve
/// against this map to drive the tap-to-view popover. First occurrence of a number
/// wins — footnote numbering can restart per section, but the rendered `LiquidBlock`
/// carries no page/order to disambiguate on (only upstream source lines do).
pub(crate) fn build_liquid_footnote_index(blocks: &[LiquidBlock]) -> HashMap<u16, String> {
    let mut index = HashMap::new();
    for block in blocks {
        if !is_review_note_display_block(block) {
            continue;
        }
        for (marker, body) in split_fused_review_notes(&block.text) {
            let Ok(number) = marker.parse::<u16>() else {
                continue;
            };
            if number == 0 {
                continue;
            }
            let body = body.trim();
            if body.is_empty() {
                continue;
            }
            index.entry(number).or_insert_with(|| body.to_owned());
        }
    }
    index
}

fn strip_liquid_footnote_callouts(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut in_callout = false;
    for ch in text.chars() {
        match ch {
            crate::layout_roles::CALLOUT_START => in_callout = true,
            crate::layout_roles::CALLOUT_END => in_callout = false,
            _ if !in_callout => output.push(ch),
            _ => {}
        }
    }
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Stable egui id for a body marker's footnote popover, unique per block+number.
fn liquid_footnote_popup_id(feedback_id: &str, number: u16) -> egui::Id {
    egui::Id::new(("liquid-fn-popover", feedback_id, number))
}

fn liquid_block_click_enabled(command_active: bool, hovered_marker: Option<u16>) -> bool {
    command_active || hovered_marker.is_some()
}

fn callout_body_text<'a>(label: &str, text: &'a str) -> &'a str {
    let trimmed = text.trim_start();
    let Some((prefix, rest)) = trimmed.split_once(':') else {
        return text;
    };
    if prefix.chars().count() > 48 || prefix.split_whitespace().count() > 6 {
        return text;
    }
    if normalize_callout_label(prefix) == normalize_callout_label(label) {
        rest.trim_start()
    } else {
        text
    }
}

fn normalize_callout_label(value: &str) -> String {
    let normalized = value
        .trim()
        .trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != ' ')
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    match normalized.as_str() {
        "q" => "question".to_owned(),
        "a" => "answer".to_owned(),
        _ => normalized,
    }
}

fn default_output_name(source: &Path, suffix: &str, extension: &str) -> String {
    let stem = source
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("document");
    format!("{stem}-{suffix}.{extension}")
}

fn merge_document_enrichment(
    target: &mut LoadedDocument,
    enriched: &LoadedDocument,
) -> Result<(), String> {
    if target.path != enriched.path {
        return Err("Detailed PDF layout belongs to a different document.".to_owned());
    }
    if target.page_count != enriched.page_count || target.pages.len() != enriched.pages.len() {
        return Err("PDF page count changed while preparing Review Mode.".to_owned());
    }

    target.pages.clone_from(&enriched.pages);
    target.links.clone_from(&enriched.links);
    target.links_loaded = enriched.links_loaded;
    target.optimized = false;
    Ok(())
}

fn tab_title(document: &LoadedDocument) -> String {
    if !document.title.trim().is_empty() {
        return document.title.clone();
    }

    document
        .path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("Untitled PDF")
        .to_owned()
}

#[cfg(test)]
mod app_tests {
    use super::*;
    use crate::model::PageInfo;

    #[test]
    fn review_reveal_remains_skippable_and_stops_repainting() {
        fn playing() -> review_reveal::ReviewReveal {
            review_reveal::ReviewReveal {
                page_index: 0,
                page_rect: Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 500.0)),
                texture: None,
                words: Vec::new(),
                phase: review_reveal::RevealPhase::Playing { started: 0.0 },
                labels: Vec::new(),
                notes: Vec::new(),
                last_layout: Vec::new(),
                galleys: Vec::new(),
            }
        }
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        let document = test_liquid_document_with_blocks(Vec::new());
        let frame = |app: &mut PdfEditorApp, time: f64, events: Vec<egui::Event>| {
            ctx.run(
                egui::RawInput {
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .show(ctx, |ui| app.draw_review_reveal(ui, ctx, &document));
                },
            )
        };
        app.settings.reduce_motion = false;
        app.review_reveal = Some(playing());
        frame(&mut app, 0.1, vec![]);
        assert!(app.review_reveal.is_some());
        frame(
            &mut app,
            0.2,
            vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(
            app.review_reveal.is_none(),
            "keyboard input should skip the reveal"
        );

        app.review_reveal = Some(playing());
        app.settings.reduce_motion = true;
        frame(&mut app, 0.3, vec![]);
        assert!(
            app.review_reveal.is_none(),
            "Reduce motion should end an active reveal"
        );

        app.settings.reduce_motion = false;
        app.review_reveal = Some(playing());
        frame(&mut app, 3.3, vec![]);
        assert!(app.review_reveal.is_none());
        for index in 0..8 {
            let output = frame(&mut app, 4.0 + index as f64 * 0.2, vec![]);
            if index >= 4 {
                assert_eq!(
                    output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                    Duration::MAX
                );
            }
        }
    }

    #[test]
    fn settled_highlight_does_not_schedule_repaints() {
        let (app, ctx, _worker) = annotation_saving::tests::fixture();
        for frame in 0..8 {
            let input = egui::RawInput {
                time: Some(frame as f64 * 0.2),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                let painter = ctx.layer_painter(egui::LayerId::background());
                app.draw_highlight_marker(
                    &painter,
                    0,
                    PdfRect {
                        left: 10.0,
                        bottom: 10.0,
                        right: 120.0,
                        top: 24.0,
                    },
                    Rect::from_min_size(Pos2::new(10.0, 10.0), Vec2::new(110.0, 14.0)),
                    [1.0, 0.9, 0.2],
                    110,
                );
            });
            if frame >= 4 {
                assert_eq!(
                    output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                    Duration::MAX
                );
            }
        }
    }

    #[test]
    fn highlighted_document_reaches_idle() {
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        app.document.as_mut().unwrap().text_chars[0] = Some(Vec::new().into());
        app.settings.sidebar_in_pdf = false;
        app.annotations.push(EditorAnnotation {
            page_index: 0,
            rect: PdfRect {
                left: 20.0,
                bottom: 700.0,
                right: 200.0,
                top: 720.0,
            },
            kind: AnnotationKind::Marker {
                color_rgb: [1.0, 0.9, 0.2],
                opacity: 0.4,
                style: MarkerStyle::Highlight,
            },
        });
        let texture = ctx.load_texture(
            "idle-test-page",
            egui::ColorImage::filled([4, 4], Color32::WHITE),
            TextureOptions::LINEAR,
        );
        let render_scale = app.page_render_scale(&ctx, 612.0, 792.0);
        app.page_textures.insert(
            0,
            PageTexture {
                _zoom: app.zoom,
                render_scale,
                last_used: 1,
                texture,
                fade_started: None,
            },
        );
        for frame in 0..10 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 900.0))),
                time: Some(frame as f64 * 0.2),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                app.draw_masthead(ctx);
                app.draw_document(ctx);
                app.draw_markup_bar(ctx);
                app.draw_notices(ctx);
                app.draw_update_notice(ctx);
            });
            if frame >= 6 {
                assert_eq!(
                    output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                    Duration::MAX
                );
            }
        }
    }

    #[test]
    fn dragging_from_one_page_into_the_next_selects_both() {
        fn chars(text: &str, bottom: f32) -> Vec<PageTextChar> {
            text.chars()
                .enumerate()
                .map(|(index, ch)| PageTextChar {
                    ch,
                    rect: Some(PdfRect {
                        left: 72.0 + index as f32 * 9.0,
                        right: 80.0 + index as f32 * 9.0,
                        bottom,
                        top: bottom + 16.0,
                    }),
                    font_size: Some(12.0),
                    bold: false,
                    italic: false,
                })
                .collect()
        }
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        let document = app.document.as_mut().unwrap();
        document.page_count = 2;
        document.pages = vec![PageInfo::new(612.0, 792.0), PageInfo::new(612.0, 792.0)];
        document.native_text = vec!["tail".to_owned(), "head".to_owned()];
        document.native_text_loaded = vec![true, true];
        document.text_chars = vec![
            Some(chars("tail", 30.0).into()),
            Some(chars("head", 742.0).into()),
        ];
        document.links = vec![Vec::new(), Vec::new()];
        app.zoom = 0.4;
        app.target_zoom = 0.4;
        app.settings.sidebar_in_pdf = false;
        app.scroll_target_page = None;
        let texture = ctx.load_texture(
            "selection-test-page",
            egui::ColorImage::filled([4, 4], Color32::WHITE),
            TextureOptions::LINEAR,
        );
        let render_scale = app.page_render_scale(&ctx, 612.0, 792.0);
        for page in 0..2 {
            app.page_textures.insert(
                page,
                PageTexture {
                    _zoom: app.zoom,
                    render_scale,
                    last_used: 1,
                    texture: texture.clone(),
                    fade_started: None,
                },
            );
        }
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 900.0));
        let mut draw = |time: f64, events: Vec<egui::Event>, app: &mut PdfEditorApp| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| app.draw_document(ctx),
            );
        };
        draw(0.0, vec![], &mut app);
        let first = app
            .pdf_page_placements
            .iter()
            .find(|(page, _)| *page == 0)
            .unwrap()
            .1
            .pdf_to_screen((76.0, 38.0));
        let second = app
            .pdf_page_placements
            .iter()
            .find(|(page, _)| *page == 1)
            .unwrap()
            .1
            .pdf_to_screen((103.0, 750.0));
        draw(
            0.1,
            vec![
                egui::Event::PointerMoved(first),
                egui::Event::PointerButton {
                    pos: first,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut app,
        );
        draw(0.2, vec![egui::Event::PointerMoved(second)], &mut app);
        draw(
            0.3,
            vec![egui::Event::PointerButton {
                pos: second,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut app,
        );
        assert_eq!(app.selected_text().as_deref(), Some("tail\nhead"));
    }

    #[test]
    fn background_worker_result_wakes_the_interface() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ctx = Context::default();
        let wakes = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&wakes);
        ctx.set_request_repaint_callback(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        });
        let (destination, received) = unbounded();
        let sender = worker_waking_sender(destination, ctx);
        sender.send(17).unwrap();
        assert_eq!(received.recv_timeout(Duration::from_secs(2)).unwrap(), 17);
        let deadline = Instant::now() + Duration::from_secs(2);
        while wakes.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(wakes.load(Ordering::SeqCst) > 0);
    }

    #[test]
    fn fit_page_respects_width_height_and_zoom_limits() {
        let viewport = Vec2::new(1000.0, 700.0);
        let width = fit_page_zoom(viewport, 600.0, 900.0, false);
        let page = fit_page_zoom(viewport, 600.0, 900.0, true);
        assert!(width > page);
        assert!((page - (700.0 - 2.0 * DOCUMENT_PAGE_GAP - 12.0) / 900.0).abs() < 0.001);
        assert!(
            fit_page_zoom(Vec2::splat(1.0), 600.0, 900.0, true) >= crate::settings::MIN_PDF_ZOOM
        );
    }

    #[test]
    fn review_text_progress_counts_attempted_pages_not_later_inference() {
        let (mut app, _ctx, _worker) = annotation_saving::tests::fixture();
        let document = app.document.as_mut().unwrap();
        document.page_count = 3;
        document.native_text_loaded = vec![true, true, false];
        document.text_chars = vec![Some(Vec::new().into()), None, Some(Vec::new().into())];
        assert_eq!(app.review_text_preparation_progress(), Some((1, 3)));
        app.document.as_mut().unwrap().page_count = 0;
        assert_eq!(app.review_text_preparation_progress(), None);
    }

    #[test]
    fn reduced_motion_applies_zoom_without_an_animation() {
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        app.settings.reduce_motion = true;
        app.zoom = 1.0;
        app.target_zoom = 2.0;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.advance_zoom_animation(ctx)
        });
        assert_eq!(app.zoom, 2.0);
        assert!(!app.zoom_is_animating());
    }

    #[test]
    fn page_field_navigation_targets_the_corresponding_review_block() {
        let (mut app, _ctx, _worker) = annotation_saving::tests::fixture();
        app.document.as_mut().unwrap().page_count = 4;
        let mut review = test_liquid_document_with_blocks(vec![test_liquid_block(
            LiquidBlockRole::Paragraph,
            "Passage",
        )]);
        review.block_source_lines = vec![crate::liquid::LiquidBlockSourceLines {
            block_index: 0,
            lines: vec![LiquidSourceLineRef {
                id: None,
                page_index: 3,
                line_index: 0,
                text: "Passage".to_owned(),
                role: LiquidBlockRole::Paragraph,
                note_markers: Vec::new(),
            }],
        }];
        app.view_mode = DocumentViewMode::LiquidMode2;
        app.liquid_mode2_state = LiquidState::Ready(Arc::new(review));
        app.go_to_page(3);
        assert_eq!(app.page_index, 3);
        assert_eq!(app.liquid_scroll_to_block, Some(0));
    }

    #[test]
    fn texture_budget_evicts_old_pages_but_keeps_the_current_page() {
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        for page in 0..3 {
            let texture = ctx.load_texture(
                format!("budget-{page}"),
                egui::ColorImage::filled([8, 8], Color32::WHITE),
                TextureOptions::LINEAR,
            );
            app.page_textures.insert(
                page,
                PageTexture {
                    _zoom: 1.0,
                    render_scale: 1.0,
                    last_used: page as u64,
                    texture,
                    fade_started: None,
                },
            );
        }
        let page_bytes = app.page_textures[&0].texture.byte_size();
        app.save_active_tab_state();
        assert_eq!(app.tabs[0].page_textures.len(), 1);
        app.prune_texture_cache_to(page_bytes * 2);
        assert!(app.texture_bytes() <= page_bytes * 2);
        assert!(app.page_textures.contains_key(&0));
        assert!(!app.page_textures.contains_key(&1));
        assert!(app.page_textures.contains_key(&2));
    }

    #[test]
    fn page_texture_installs_are_spread_across_frames() {
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        let document = app.document.as_mut().unwrap();
        document.page_count = 3;
        document.pages = vec![PageInfo::new(612.0, 792.0); 3];
        let path = document.path.clone();
        let (tx, rx) = unbounded();
        app.render_rx = rx;
        let scale = app.page_render_scale(&ctx, 612.0, 792.0);
        for page in 0..3 {
            let key = PageRenderKey::new(app.document_epoch, page, scale);
            app.pending_page_renders.insert(page, key);
            tx.send(RenderEvent::Page {
                key,
                path: path.clone(),
                _zoom: app.zoom,
                render_scale: scale,
                result: Ok(PreparedPage::try_from(RenderedPage {
                    page_index: page,
                    width: 2,
                    height: 2,
                    rgba: vec![255; 16].into(),
                })
                .unwrap()),
            })
            .unwrap();
        }
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.poll_render_results(ctx)
        });
        assert_eq!(app.page_textures.len(), 2);
        assert_eq!(app.deferred_render_events.len(), 1);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.poll_render_results(ctx)
        });
        assert_eq!(app.page_textures.len(), 3);
        assert!(app.deferred_render_events.is_empty());
    }

    #[test]
    fn thumbnail_installs_share_the_page_texture_frame_budget() {
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        let document = app.document.as_mut().unwrap();
        document.page_count = 3;
        document.pages = vec![PageInfo::new(612.0, 792.0); 3];
        let path = document.path.clone();
        let (tx, rx) = unbounded();
        app.render_rx = rx;
        let page_scale = app.page_render_scale(&ctx, 612.0, 792.0);
        let page_key = PageRenderKey::new(app.document_epoch, 0, page_scale);
        app.pending_page_renders.insert(0, page_key);
        let raster = |page_index| {
            PreparedPage::try_from(RenderedPage {
                page_index,
                width: 2,
                height: 2,
                rgba: vec![255; 16].into(),
            })
            .unwrap()
        };
        tx.send(RenderEvent::Page {
            key: page_key,
            path: path.clone(),
            _zoom: app.zoom,
            render_scale: page_scale,
            result: Ok(raster(0)),
        })
        .unwrap();
        for page in 1..3 {
            let key = ThumbnailRenderKey::new(app.document_epoch, page, 0.25);
            app.pending_thumbnail_renders.insert(page, key);
            tx.send(RenderEvent::Thumbnail {
                key,
                path: path.clone(),
                result: Ok(raster(page)),
            })
            .unwrap();
        }
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.poll_render_results(ctx)
        });
        assert_eq!(app.page_textures.len(), 1);
        assert_eq!(app.thumbnail_textures.len(), 1);
        assert_eq!(app.deferred_render_events.len(), 1);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.poll_render_results(ctx)
        });
        assert_eq!(app.thumbnail_textures.len(), 2);
        assert!(app.deferred_render_events.is_empty());
    }

    #[test]
    fn toolbar_version_label_matches_the_build_version() {
        assert_eq!(
            APP_VERSION_LABEL,
            format!("LawPDF v{}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn review_opening_pages_are_enough_to_start_without_the_rest_of_the_file() {
        let native = vec![true, true, true, true, false];
        let chars = vec![true, true, true, true, false];
        assert!(opening_pages_ready_for_review(&native, &chars, 5));
        assert!(!review_all_pages_ready(&native, &chars, 5));
        assert_eq!(
            review_prepare_next_action(5, true, false, false, false, false),
            ReviewPrepareAction::SpawnPreview { page_count: 4 }
        );
        assert!(!should_apply_review_event(true, false));
        assert_eq!(
            review_prepare_next_action(2, true, true, false, false, false),
            ReviewPrepareAction::SpawnFull { page_count: 2 }
        );
    }

    #[test]
    fn review_precompute_is_off_on_open_and_large_files_need_an_ask() {
        assert!(!should_precompute_review_on_open(0));
        assert!(!should_precompute_review_on_open(1));
        assert!(!should_precompute_review_on_open(119));
        assert!(!should_precompute_review_on_open(500));
        assert!(review_allows_automatic_full_prepare(12));
        assert!(!review_allows_automatic_full_prepare(80));
        assert_eq!(
            review_gate_automatic_full(
                ReviewPrepareAction::SpawnFull { page_count: 80 },
                80,
                false
            ),
            ReviewPrepareAction::Nothing
        );
        assert_eq!(review_footnote_superscript("1"), "¹");
    }

    fn loaded_document_for_enrichment(path: &Path, optimized: bool) -> LoadedDocument {
        LoadedDocument {
            path: path.to_path_buf(),
            title: "Test PDF".to_owned(),
            page_count: 1,
            pages: vec![PageInfo::with_footnote_divider_y_from_top(
                612.0, 792.0, None,
            )],
            native_text: vec!["already extracted".to_owned()],
            native_text_loaded: vec![true],
            text_chars: vec![Some(
                vec![PageTextChar {
                    ch: 'A',
                    rect: Some(PdfRect::new(10.0, 20.0, 15.0, 30.0)),
                    font_size: Some(10.0),
                    bold: false,
                    italic: false,
                }]
                .into(),
            )],
            links: vec![Vec::new()],
            links_loaded: false,
            optimized,
        }
    }

    #[test]
    fn document_enrichment_replaces_layout_without_discarding_lazy_text() {
        let path = PathBuf::from("test.pdf");
        let mut target = loaded_document_for_enrichment(&path, true);
        let original_text = target.native_text.clone();
        let original_loaded = target.native_text_loaded.clone();
        let original_char = target.text_chars[0].as_ref().unwrap()[0].clone();
        let mut enriched = loaded_document_for_enrichment(&path, false);
        enriched.pages[0] = PageInfo::with_footnote_divider_y_from_top(600.0, 780.0, Some(640.0));
        enriched.links = vec![vec![PageLink {
            rect: PdfRect::new(72.0, 700.0, 180.0, 720.0),
            url: "https://example.com".to_owned(),
            destination_page: None,
            destination_fraction: None,
        }]];
        enriched.links_loaded = true;

        merge_document_enrichment(&mut target, &enriched).unwrap();

        assert!(!target.optimized);
        assert_eq!(target.pages[0].width, 600.0);
        assert_eq!(target.pages[0].footnote_divider_y_from_top, Some(640.0));
        assert_eq!(target.links, enriched.links);
        assert!(target.links_loaded);
        assert_eq!(target.native_text, original_text);
        assert_eq!(target.native_text_loaded, original_loaded);
        let preserved_char = &target.text_chars[0].as_ref().unwrap()[0];
        assert_eq!(preserved_char.ch, original_char.ch);
        assert_eq!(preserved_char.rect, original_char.rect);
        assert_eq!(preserved_char.font_size, original_char.font_size);
    }

    #[test]
    fn document_enrichment_rejects_a_different_pdf() {
        let mut target = loaded_document_for_enrichment(Path::new("one.pdf"), true);
        let enriched = loaded_document_for_enrichment(Path::new("two.pdf"), false);

        assert!(merge_document_enrichment(&mut target, &enriched).is_err());
        assert!(target.optimized);
    }

    #[test]
    fn overflowing_document_starts_horizontally_centered() {
        assert_eq!(
            horizontal_offset_after_viewport_resize(None, 600.0, 1_000.0),
            200.0
        );
    }

    #[test]
    fn portrait_resize_centers_a_document_that_previously_fit() {
        let landscape = DocumentViewportState {
            viewport_width: 1_000.0,
            content_width: 1_000.0,
            offset_x: 0.0,
        };
        assert_eq!(
            horizontal_offset_after_viewport_resize(Some(landscape), 600.0, 1_000.0),
            200.0
        );
    }

    #[test]
    fn resize_preserves_the_visible_horizontal_center_and_resets_when_content_fits() {
        let right_of_center = DocumentViewportState {
            viewport_width: 400.0,
            content_width: 1_000.0,
            offset_x: 400.0,
        };
        assert_eq!(
            horizontal_offset_after_viewport_resize(Some(right_of_center), 600.0, 1_000.0),
            300.0
        );
        assert_eq!(
            horizontal_offset_after_viewport_resize(Some(right_of_center), 1_200.0, 1_000.0),
            0.0
        );
    }

    #[test]
    fn document_canvas_reserves_a_gutter_for_the_page_marker() {
        assert_eq!(document_canvas_width(800.0, 600.0), 800.0);
        assert_eq!(
            document_canvas_width(700.0, 600.0),
            600.0 + PAGE_MARKER_GUTTER * 2.0
        );
    }

    #[test]
    fn pointer_zoom_keeps_the_document_anchor_under_the_pointer() {
        let pointer = Vec2::new(120.0, 200.0);
        let anchor = Pos2::new(620.0, 700.0);
        let offset = cursor_anchored_scroll_offset(anchor, pointer, Vec2::new(2_000.0, 2_000.0));

        assert_eq!(offset, Vec2::new(500.0, 500.0));
        assert_eq!(offset + pointer, anchor.to_vec2());
    }

    #[test]
    fn pointer_zoom_clamps_only_at_document_edges() {
        assert_eq!(
            cursor_anchored_scroll_offset(
                Pos2::new(40.0, 50.0),
                Vec2::new(160.0, 220.0),
                Vec2::new(800.0, 900.0),
            ),
            Vec2::ZERO
        );
        assert_eq!(
            cursor_anchored_scroll_offset(
                Pos2::new(1_500.0, 1_700.0),
                Vec2::new(100.0, 100.0),
                Vec2::new(800.0, 900.0),
            ),
            Vec2::new(800.0, 900.0)
        );
    }

    #[test]
    fn page_marker_sits_in_the_grey_gutter_without_overlapping_the_page() {
        let page = Rect::from_min_size(Pos2::new(200.0, 40.0), Vec2::new(600.0, 800.0));
        let marker = page_marker_rect(page, PAGE_MARKER_EXPANDED_WIDTH);

        assert_eq!(marker.right(), page.left() - PAGE_MARKER_GAP);
        assert_eq!(marker.top(), page.top() + PAGE_MARKER_TOP_OFFSET);
        assert!(marker.right() < page.left());
        assert!(marker.left() >= page.left() - PAGE_MARKER_GUTTER);
    }

    #[test]
    fn typed_page_number_maps_to_zero_based_page_index() {
        assert_eq!(page_index_from_input("54", 900), Ok(53));
        assert_eq!(page_index_from_input(" 1 ", 900), Ok(0));
        assert_eq!(page_index_from_input("900", 900), Ok(899));
    }

    #[test]
    fn typed_page_number_rejects_invalid_or_out_of_range_values() {
        assert!(page_index_from_input("", 900).is_err());
        assert!(page_index_from_input("0", 900).is_err());
        assert!(page_index_from_input("901", 900).is_err());
        assert!(page_index_from_input("page 54", 900).is_err());
    }

    #[test]
    fn sbs_mode_keeps_valid_pair_and_replaces_a_closed_side() {
        let mode = SbsModeState {
            left_epoch: 11,
            right_epoch: 22,
        };
        assert_eq!(repaired_sbs_mode(mode, &[11, 22, 33]), Some(mode));
        assert_eq!(
            repaired_sbs_mode(mode, &[22, 33]),
            Some(SbsModeState {
                left_epoch: 33,
                right_epoch: 22,
            })
        );
        assert_eq!(repaired_sbs_mode(mode, &[22]), None);
    }

    #[test]
    fn sbs_fit_scale_shrinks_wide_pages_without_upscaling_narrow_ones() {
        assert!((sbs_fit_scale(500.0, 600.0) - (460.0 / 600.0)).abs() < 0.001);
        assert_eq!(sbs_fit_scale(900.0, 600.0), 1.0);
    }

    #[test]
    fn sbs_titles_stay_compact_for_two_pane_headers() {
        let title = compact_sbs_title(
            "Uniform Commercial Code Negotiable Instruments and Funds Practitioner Treatise",
        );
        assert!(title.chars().count() <= 34);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn notice_queue_keeps_only_the_newest_five_items() {
        let mut notices = VecDeque::new();
        for index in 0..7 {
            enqueue_notice(
                &mut notices,
                Notice::new(format!("notice-{index}"), NoticeSeverity::Info),
            );
        }
        assert_eq!(notices.len(), NOTICE_CAPACITY);
        assert_eq!(
            notices.front().map(|notice| notice.message.as_str()),
            Some("notice-2")
        );
        assert_eq!(
            notices.back().map(|notice| notice.message.as_str()),
            Some("notice-6")
        );
    }

    #[test]
    fn notice_expiry_removes_old_info_but_keeps_errors() {
        let now = Instant::now();
        let old = now - INFO_NOTICE_DURATION - Duration::from_millis(1);
        let mut notices = VecDeque::from([
            Notice {
                message: "old info".to_owned(),
                severity: NoticeSeverity::Info,
                created_at: old,
                hovered_at: None,
                paused: Duration::ZERO,
                action: None,
            },
            Notice {
                message: "old error".to_owned(),
                severity: NoticeSeverity::Error,
                created_at: old,
                hovered_at: None,
                paused: Duration::ZERO,
                action: None,
            },
            Notice {
                message: "new info".to_owned(),
                severity: NoticeSeverity::Info,
                created_at: now,
                hovered_at: None,
                paused: Duration::ZERO,
                action: None,
            },
        ]);
        prune_notices_at(&mut notices, now);
        assert_eq!(
            notices
                .iter()
                .map(|notice| notice.message.as_str())
                .collect::<Vec<_>>(),
            vec!["old error", "new info"]
        );
    }

    #[test]
    fn hovering_a_notice_pauses_its_remaining_lifetime() {
        let start = Instant::now();
        let mut notice = Notice::new("A message", NoticeSeverity::Info);
        notice.created_at = start;
        notice.set_hovered_at(true, start + Duration::from_secs(2));
        assert_eq!(
            notice.age_at(start + Duration::from_secs(20)),
            Duration::from_secs(2)
        );
        assert!(!notice.is_expired_at(start + Duration::from_secs(20)));
        notice.set_hovered_at(false, start + Duration::from_secs(20));
        assert!(!notice.is_expired_at(start + Duration::from_secs(23)));
        assert!(notice.is_expired_at(start + Duration::from_secs(24)));
        notice.set_hovered_at(true, start + Duration::from_secs(25));
        assert!(notice.is_expired_at(start + Duration::from_secs(100)));
    }

    #[test]
    fn notice_motion_and_wakeups_stop_when_settled_or_hovered() {
        let start = Instant::now();
        let mut notice = Notice::new("A message", NoticeSeverity::Info);
        notice.created_at = start;
        assert_eq!(notice.visibility_at(start, false), 0.0);
        assert_eq!(notice.visibility_at(start, true), 1.0);
        assert_eq!(
            notice.repaint_after(start, true),
            Some(INFO_NOTICE_DURATION)
        );
        let near_expiry = start + INFO_NOTICE_DURATION - Duration::from_millis(90);
        let faded = notice.visibility_at(near_expiry, false);
        assert!(faded > 0.0 && faded < 1.0);
        assert_eq!(notice.visibility_at(near_expiry, true), 1.0);
        assert!(notice.repaint_after(near_expiry, false).unwrap() <= Duration::from_millis(16));
        notice.set_hovered_at(true, near_expiry);
        assert_eq!(notice.visibility_at(near_expiry, false), 1.0);
        assert_eq!(notice.repaint_after(near_expiry, false), None);
        notice.severity = NoticeSeverity::Error;
        notice.set_hovered_at(false, near_expiry);
        assert_eq!(notice.repaint_after(near_expiry, false), None);
    }

    #[test]
    fn pointer_over_a_notice_pauses_and_leaving_resumes_it() {
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        app.settings.reduce_motion = true;
        let mut notice = Notice::new("Read this message", NoticeSeverity::Info);
        notice.created_at = Instant::now() - Duration::from_secs(4);
        app.notices = VecDeque::from([notice]);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 900.0));
        for _ in 0..3 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    app.draw_notices(ctx);
                },
            );
        }
        let rect = ctx
            .memory(|memory| memory.area_rect(egui::Id::new("general_notices")))
            .unwrap();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::PointerMoved(rect.center())],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.draw_notices(ctx));
        }
        assert!(app.notices[0].hovered_at.is_some());
        app.notices[0].created_at -= Duration::from_secs(10);
        app.notices[0].hovered_at = app.notices[0]
            .hovered_at
            .map(|time| time - Duration::from_secs(10));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::PointerGone],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.draw_notices(ctx));
        assert_eq!(app.notices.len(), 1);
        assert!(app.notices[0].hovered_at.is_none());
        assert!(!app.notices[0].is_expired_at(Instant::now()));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_default_apps_uri_targets_lawpdf_registration() {
        assert_eq!(
            WINDOWS_DEFAULT_APPS_URI,
            if updater::managed_by_store() {
                "ms-settings:defaultapps"
            } else {
                "ms-settings:defaultapps?registeredAppMachine=LawPDF"
            }
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn shell_execute_success_codes_are_above_32() {
        assert!(!shell_execute_succeeded(0));
        assert!(!shell_execute_succeeded(32));
        assert!(shell_execute_succeeded(33));
    }

    #[test]
    fn notched_wheel_acceleration_preserves_distance_and_moves_most_immediately() {
        let original = Vec2::new(0.0, -1.0);
        let line_speed = 40.0;
        let mut events = vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: original,
            modifiers: egui::Modifiers::NONE,
        }];

        accelerate_notched_wheel(&mut events, line_speed);

        let mut direct_points = Vec2::ZERO;
        let mut residual_lines = Vec2::ZERO;
        for event in &events {
            if let egui::Event::MouseWheel { unit, delta, .. } = event {
                match unit {
                    egui::MouseWheelUnit::Point => {
                        assert!(delta.length() < 8.0);
                        direct_points += *delta;
                    }
                    egui::MouseWheelUnit::Line => residual_lines += *delta,
                    egui::MouseWheelUnit::Page => {}
                }
            }
        }

        let total_points = direct_points + residual_lines * line_speed;
        assert!((total_points - original * line_speed).length() < 0.001);
        assert!((direct_points.length() / (original * line_speed).length() - 0.60).abs() < 0.001);

        let egui_first_frame_share = 1.0 - 0.1_f32.powf((1.0 / 60.0) / 0.1);
        let accelerated_first_frame_share = NOTCHED_WHEEL_IMMEDIATE_SHARE
            + (1.0 - NOTCHED_WHEEL_IMMEDIATE_SHARE) * egui_first_frame_share;
        assert!(egui_first_frame_share < 0.32);
        assert!(accelerated_first_frame_share > 0.72);
    }

    #[test]
    fn notched_wheel_acceleration_leaves_trackpads_and_ctrl_zoom_unchanged() {
        let point = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, -3.0),
            modifiers: egui::Modifiers::NONE,
        };
        let zoom = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0.0, -1.0),
            modifiers: egui::Modifiers {
                ctrl: true,
                ..Default::default()
            },
        };
        let mut events = vec![point.clone(), zoom.clone()];

        accelerate_notched_wheel(&mut events, 40.0);

        assert_eq!(events, vec![point, zoom]);
    }

    #[test]
    fn cached_scroll_layout_avoids_deep_page_geometry_clones() {
        let mut pages = Vec::with_capacity(300);
        for page_index in 0..300 {
            let mut page = crate::model::PageInfo::new(612.0, 792.0);
            for item_index in 0..80 {
                let rect = PdfRect {
                    left: item_index as f32,
                    bottom: page_index as f32,
                    right: item_index as f32 + 4.0,
                    top: page_index as f32 + 2.0,
                };
                page.path_object_rects.push(rect);
                page.image_object_rects.push(rect);
                page.thin_horizontal_object_rects.push(rect);
                page.thin_vertical_object_rects.push(rect);
                page.vector_horizontal_rule_rects.push(rect);
                page.vector_vertical_rule_rects.push(rect);
                page.vector_ruled_cell_rects.push(rect);
            }
            pages.push(page);
        }

        let iterations = 60;
        let baseline_started = Instant::now();
        for _ in 0..iterations {
            let cloned = std::hint::black_box(pages.clone());
            let mut top = 0.0;
            let mut sizes = Vec::with_capacity(cloned.len());
            for page in cloned {
                top += DOCUMENT_PAGE_GAP;
                sizes.push(std::hint::black_box(Vec2::new(
                    page.width * 1.25,
                    page.height * 1.25,
                )));
                top += page.height * 1.25;
            }
            std::hint::black_box((top, sizes));
        }
        let baseline = baseline_started.elapsed();

        let mut content_height = 0.0;
        let layouts = pages
            .iter()
            .map(|page| {
                content_height += DOCUMENT_PAGE_GAP;
                let layout = DocumentPageLayout {
                    top: content_height,
                    page_width: page.width,
                    page_height: page.height,
                    display_size: Vec2::new(page.width * 1.25, page.height * 1.25),
                };
                content_height += layout.display_size.y;
                layout
            })
            .collect::<Arc<[_]>>();
        let cached_started = Instant::now();
        for frame in 0..iterations {
            let cached = Arc::clone(&layouts);
            let viewport_top = (frame as f32 * 420.0) % content_height;
            let start = cached.partition_point(|page| page.bottom() < viewport_top - 900.0);
            let end = cached.partition_point(|page| page.top <= viewport_top + 1700.0);
            std::hint::black_box((cached, start, end));
        }
        let cached = cached_started.elapsed();

        let baseline_us = baseline.as_secs_f64() * 1_000_000.0 / iterations as f64;
        let cached_us = cached.as_secs_f64() * 1_000_000.0 / iterations as f64;
        eprintln!(
            "scroll-layout baseline={baseline_us:.2} us/frame cached={cached_us:.2} us/frame speedup={:.1}x",
            baseline_us / cached_us.max(0.001)
        );
        assert!(cached < baseline);
    }

    fn key_press_input(key: egui::Key, modifiers: egui::Modifiers) -> egui::InputState {
        let mut input = egui::InputState::default();
        input.events.push(egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        });
        input
    }

    fn test_liquid_document_with_blocks(blocks: Vec<LiquidBlock>) -> LiquidDocument {
        let mut doc = test_liquid_document(None, Vec::new());
        doc.blocks = blocks;
        doc
    }

    fn test_liquid_document(
        profile_kind: Option<DocumentProfileKind>,
        warnings: Vec<&str>,
    ) -> LiquidDocument {
        LiquidDocument {
            title: "Test Document".to_owned(),
            blocks: Vec::new(),
            article_spans: Vec::new(),
            block_source_lines: Vec::new(),
            footnote_links: Vec::new(),
            footnote_link_integrity: None,
            profile: profile_kind.map(|kind| crate::liquid::DocumentProfile {
                kind,
                confidence: 0.9,
                scores: vec![crate::liquid::DocumentProfileScore { kind, score: 1.0 }],
                evidence: Vec::new(),
            }),
            noise_lines_removed: 0,
            llm_used: false,
            llm_provider: None,
            deep_liquid_used: false,
            deep_liquid_model: None,
            warnings: warnings.into_iter().map(str::to_owned).collect(),
            source_signature: "test".to_owned(),
        }
    }

    fn test_liquid_block(role: LiquidBlockRole, text: &str) -> LiquidBlock {
        LiquidBlock {
            role,
            text: text.to_owned(),
            label: None,
        }
    }

    #[test]
    fn callout_body_text_strips_matching_leading_label() {
        assert_eq!(
            callout_body_text(
                "Why it matters",
                "Why it matters: The holding changes the stakes."
            ),
            "The holding changes the stakes."
        );
        assert_eq!(
            callout_body_text("Bottom line", "Bottom line: Preserve objections early."),
            "Preserve objections early."
        );
        assert_eq!(
            callout_body_text("Question", "Q: What changed in the rule?"),
            "What changed in the rule?"
        );
        assert_eq!(
            callout_body_text("Answer", "A: The rule changed quickly."),
            "The rule changed quickly."
        );
    }

    #[test]
    fn callout_body_text_preserves_nonmatching_prefixes() {
        let text = "Context differs: this is the real sentence.";
        assert_eq!(callout_body_text("Why it matters", text), text);
    }

    #[test]
    fn compact_liquid_metadata_strips_common_context_prefixes() {
        assert_eq!(
            compact_liquid_metadata("Contracts Exam - Part IV | Character Limit: 10,000"),
            "Part IV  Character Limit: 10,000"
        );
        assert_eq!(
            compact_liquid_metadata("Source: The Example Times"),
            "The Example Times"
        );
        assert_eq!(
            compact_liquid_metadata("Date: May 28, 2026"),
            "May 28, 2026"
        );
        assert_eq!(
            compact_liquid_metadata("Updated: May 28, 2026"),
            "May 28, 2026"
        );
        assert_eq!(
            compact_liquid_metadata("Keywords: administrative law; agencies"),
            "administrative law; agencies"
        );
        assert_eq!(
            compact_liquid_metadata("JEL Classification: K23, K41"),
            "K23, K41"
        );
    }

    #[test]
    fn compact_liquid_metadata_parts_deduplicates_metadata_runs() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Metadata,
                text: "Source: The Example Times".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Metadata,
                text: "The Example Times".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Metadata,
                text: "5 min read".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Paragraph,
                text: "Body text".to_owned(),
                label: None,
            },
        ];

        assert_eq!(
            compact_liquid_metadata_parts(&blocks),
            vec!["The Example Times".to_owned(), "5 min read".to_owned()]
        );
    }

    #[test]
    fn liquid_document_copy_text_uses_visible_reading_text() {
        let mut document = test_liquid_document(None, vec![]);
        document.title = "Example Article".to_owned();
        document.blocks = vec![
            test_liquid_block(LiquidBlockRole::Title, "Example Article"),
            test_liquid_block(LiquidBlockRole::Header, "EXAMPLE JOURNAL"),
            test_liquid_block(LiquidBlockRole::Metadata, "Source: SSRN"),
            test_liquid_block(LiquidBlockRole::Paragraph, "This is the body   paragraph."),
            test_liquid_block(LiquidBlockRole::Marginalia, "1. A margin note."),
            test_liquid_block(LiquidBlockRole::Footnote, "2. A footnote."),
            test_liquid_block(LiquidBlockRole::Noise, "Downloaded from repository"),
            test_liquid_block(LiquidBlockRole::Contents, "Contents ........ 1"),
        ];

        let copied = liquid_document_copy_text(&document).unwrap();
        assert!(copied.contains("Example Article"));
        assert!(copied.contains("SSRN"));
        assert!(copied.contains("This is the body paragraph."));
        assert!(copied.contains("1. A margin note."));
        assert!(copied.contains("2. A footnote."));
        assert!(!copied.contains("EXAMPLE JOURNAL"));
        assert!(!copied.contains("Downloaded from repository"));
        assert!(!copied.contains("Contents ........ 1"));
        assert_eq!(copied.matches("Example Article").count(), 1);
    }

    #[test]
    fn liquid_outline_uses_flattened_toc_as_navigation_and_targets_real_body() {
        let blocks = vec![
            test_liquid_block(LiquidBlockRole::Title, "A STUDY OF RELIABLE NAVIGATION"),
            test_liquid_block(
                LiquidBlockRole::Abstract,
                "A substantive abstract that remains a navigable front-matter section.",
            ),
            test_liquid_block(
                LiquidBlockRole::Noise,
                "2 Introduction ................................ 3 I. Theoretical Foundations ........................ 9 II. Experimental Evidence ........ 18 A. Ground Truth and Measurement ........ 18",
            ),
            test_liquid_block(
                LiquidBlockRole::Paragraph,
                "III. Practical Implications for Courts ........ 47 A. Use Within Litigation ........ 48 IV. Conclusion ........ 68",
            ),
            test_liquid_block(LiquidBlockRole::Heading, "INTRODUCTION"),
            test_liquid_block(LiquidBlockRole::Paragraph, "Opening body text."),
            test_liquid_block(LiquidBlockRole::Heading, "I. THEORETICAL FOUNDATIONS"),
            test_liquid_block(LiquidBlockRole::Paragraph, "First part body text."),
            test_liquid_block(
                LiquidBlockRole::Paragraph,
                "II. EXPERIMENTAL EVIDENCE Our goal is to test the hypothesis.",
            ),
            test_liquid_block(LiquidBlockRole::Heading, "A. Ground Truth and Measurement"),
            test_liquid_block(LiquidBlockRole::Heading, "III. PRACTICAL IMPLICATIONS FOR"),
            test_liquid_block(
                LiquidBlockRole::Paragraph,
                "COURTS This section turns to practical deployment.",
            ),
            test_liquid_block(
                LiquidBlockRole::Paragraph,
                "A. Use Within Litigation Imagine a televised proceeding.",
            ),
            test_liquid_block(LiquidBlockRole::Heading, "IV. CONCLUSION"),
        ];

        let hidden = review_hidden_display_mask(&blocks);
        assert!(hidden[2]);
        assert!(hidden[3]);
        let outline = liquid_outline_items(&blocks);

        assert_eq!(
            outline
                .iter()
                .map(|item| (item.block_index, item.level, item.text.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (1, 1, "Abstract"),
                (4, 1, "Introduction"),
                (6, 1, "I. Theoretical Foundations"),
                (8, 1, "II. Experimental Evidence"),
                (9, 2, "A. Ground Truth and Measurement"),
                (10, 1, "III. Practical Implications for Courts"),
                (12, 2, "A. Use Within Litigation"),
                (13, 1, "IV. Conclusion"),
            ]
        );
    }

    #[test]
    fn liquid_outline_hides_fused_law_review_toc_and_jumps_to_body() {
        let fused = "A. Two Entitlements................................................................................................. 13 B. A Typology of Nationalization............................................................................. 15 C. Control and claim as spectrums ........................................................................... 16 II. Should We Nationalize AI?....................................................................................... 18";
        let blocks = vec![
            test_liquid_block(LiquidBlockRole::Title, "AI NATIONALIZATION"),
            test_liquid_block(LiquidBlockRole::Paragraph, fused),
            test_liquid_block(LiquidBlockRole::Heading, "INTRODUCTION"),
            test_liquid_block(LiquidBlockRole::Heading, "I. What Is Nationalization?"),
            test_liquid_block(LiquidBlockRole::Heading, "A. Two Entitlements"),
            test_liquid_block(LiquidBlockRole::Heading, "B. A Typology of Nationalization"),
            test_liquid_block(
                LiquidBlockRole::Heading,
                "C. Control and claim as spectrums",
            ),
            test_liquid_block(LiquidBlockRole::Heading, "II. Should We Nationalize AI?"),
        ];
        let hidden = review_hidden_display_mask(&blocks);
        assert!(!hidden[0]);
        assert!(hidden[1]);
        assert!(!hidden[2]);
        let outline = liquid_outline_items(&blocks);
        assert_eq!(
            outline
                .iter()
                .map(|item| (item.block_index, item.text.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (2, "INTRODUCTION"),
                (3, "I. What Is Nationalization?"),
                (4, "A. Two Entitlements"),
                (5, "B. A Typology of Nationalization"),
                (6, "C. Control and claim as spectrums"),
                (7, "II. Should We Nationalize AI?"),
            ]
        );
    }

    #[test]
    fn liquid_outline_items_extracts_heading_hierarchy() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Title,
                text: "Document".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "I. Introduction".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Subheading,
                text: "A. Agency Reliance Interests".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Paragraph,
                text: "Body".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Subheading,
                text: "A. Agency Reliance Interests".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "II. Conclusion".to_owned(),
                label: None,
            },
        ];

        assert_eq!(
            liquid_outline_items(&blocks),
            vec![
                LiquidOutlineItem {
                    block_index: 1,
                    level: 1,
                    text: "I. Introduction".to_owned()
                },
                LiquidOutlineItem {
                    block_index: 2,
                    level: 2,
                    text: "A. Agency Reliance Interests".to_owned()
                },
                LiquidOutlineItem {
                    block_index: 4,
                    level: 2,
                    text: "A. Agency Reliance Interests".to_owned()
                },
                LiquidOutlineItem {
                    block_index: 5,
                    level: 1,
                    text: "II. Conclusion".to_owned()
                }
            ]
        );
    }

    #[test]
    fn liquid_outline_items_learns_available_marker_hierarchy() {
        let numeric_only = vec![
            test_liquid_block(LiquidBlockRole::Heading, "1. Background"),
            test_liquid_block(LiquidBlockRole::Heading, "2. Results"),
        ];
        assert_eq!(
            liquid_outline_items(&numeric_only)
                .iter()
                .map(|item| item.level)
                .collect::<Vec<_>>(),
            vec![1, 1]
        );

        let legal = vec![
            test_liquid_block(LiquidBlockRole::Heading, "I. Background"),
            test_liquid_block(LiquidBlockRole::Heading, "A. Doctrine"),
            test_liquid_block(LiquidBlockRole::Heading, "C. Remedies"),
            test_liquid_block(LiquidBlockRole::Heading, "1. Origins"),
            test_liquid_block(LiquidBlockRole::Heading, "2. Development"),
            test_liquid_block(LiquidBlockRole::Heading, "a. Early cases"),
        ];
        assert_eq!(
            liquid_outline_items(&legal)
                .iter()
                .map(|item| item.level)
                .collect::<Vec<_>>(),
            vec![1, 2, 2, 3, 3, 4]
        );
    }

    #[test]
    fn liquid_outline_items_filters_unstructured_clutter_in_marker_rich_document() {
        let blocks = vec![
            test_liquid_block(LiquidBlockRole::Heading, "Professor Jane Example"),
            test_liquid_block(LiquidBlockRole::Heading, "I. Background"),
            test_liquid_block(LiquidBlockRole::Heading, "A. Doctrine"),
            test_liquid_block(LiquidBlockRole::Heading, "H. An Isolated Citation Artifact"),
            test_liquid_block(LiquidBlockRole::Heading, "B. Application"),
            test_liquid_block(LiquidBlockRole::Paragraph, "C. Prose that is not a heading"),
            test_liquid_block(LiquidBlockRole::Paragraph, "D. Prose that is not a heading"),
            test_liquid_block(LiquidBlockRole::Paragraph, "E. Prose that is not a heading"),
            test_liquid_block(LiquidBlockRole::Paragraph, "F. Prose that is not a heading"),
            test_liquid_block(LiquidBlockRole::Paragraph, "G. Prose that is not a heading"),
            test_liquid_block(LiquidBlockRole::Heading, "CONCLUSION"),
            test_liquid_block(LiquidBlockRole::Heading, "Downloaded from Repository"),
        ];

        assert_eq!(
            liquid_outline_items(&blocks)
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "I. Background",
                "A. Doctrine",
                "B. Application",
                "CONCLUSION"
            ]
        );
    }

    #[test]
    fn liquid_outline_items_labels_abstract_body_as_section() {
        let blocks = vec![
            test_liquid_block(
                LiquidBlockRole::Abstract,
                "This study examines a long question that should not become the sidebar label.",
            ),
            test_liquid_block(LiquidBlockRole::Heading, "I. Introduction"),
        ];

        assert_eq!(
            liquid_outline_items(&blocks),
            vec![
                LiquidOutlineItem {
                    block_index: 0,
                    level: 1,
                    text: "Abstract".to_owned(),
                },
                LiquidOutlineItem {
                    block_index: 1,
                    level: 1,
                    text: "I. Introduction".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn liquid_outline_items_infers_unlabeled_front_matter_abstract() {
        let blocks = vec![
            test_liquid_block(LiquidBlockRole::Title, "A Study of Reliable Outlines"),
            test_liquid_block(
                LiquidBlockRole::Paragraph,
                &std::iter::repeat("substantive")
                    .take(90)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            test_liquid_block(LiquidBlockRole::Heading, "INTRODUCTION"),
            test_liquid_block(LiquidBlockRole::Heading, "I. Background"),
            test_liquid_block(LiquidBlockRole::Heading, "A. Doctrine"),
        ];

        let outline = liquid_outline_items(&blocks);
        assert_eq!(outline[0].text, "Abstract");
        assert_eq!(outline[0].block_index, 1);
        assert_eq!(outline[1].text, "INTRODUCTION");
    }

    #[test]
    fn liquid_outline_items_hides_orphan_numeric_heading() {
        let blocks = vec![
            test_liquid_block(LiquidBlockRole::Heading, "I. Background"),
            test_liquid_block(LiquidBlockRole::Heading, "A. Rule"),
            test_liquid_block(LiquidBlockRole::Heading, "B. Application"),
            test_liquid_block(LiquidBlockRole::Heading, "2. Citation artifact"),
        ];

        assert_eq!(
            liquid_outline_items(&blocks)
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec!["I. Background", "A. Rule", "B. Application"]
        );
    }

    #[test]
    fn liquid_outline_items_skip_table_of_contents_clutter() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Title,
                text: "Document".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Table of Contents".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "INTRODUCTION ........................................................................ 1"
                    .to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Subheading,
                text: "Consumer Sign-in-Wrap Contracts 2264".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "I. Introduction".to_owned(),
                label: None,
            },
        ];

        assert_eq!(
            liquid_outline_items(&blocks),
            vec![LiquidOutlineItem {
                block_index: 4,
                level: 1,
                text: "I. Introduction".to_owned()
            }]
        );
    }

    #[test]
    fn liquid_outline_items_skip_long_cached_table_of_contents_clutter() {
        let mut blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Title,
                text: "Document".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Table of Contents".to_owned(),
                label: None,
            },
        ];
        for index in 1..=32 {
            blocks.push(LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: format!("Chapter {index} ........................................ {index}"),
                label: None,
            });
        }
        blocks.push(LiquidBlock {
            role: LiquidBlockRole::Heading,
            text: "I. Introduction".to_owned(),
            label: None,
        });

        assert_eq!(
            liquid_outline_items(&blocks),
            vec![LiquidOutlineItem {
                block_index: 34,
                level: 1,
                text: "I. Introduction".to_owned()
            }]
        );
    }

    #[test]
    fn liquid_outline_items_skip_table_tagged_table_of_contents_clutter() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Title,
                text: "Document".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Table,
                text: "Table of Contents".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Table,
                text: "INTRODUCTION ........................................................................ 1"
                    .to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "I. Introduction".to_owned(),
                label: None,
            },
        ];

        assert_eq!(
            liquid_outline_items(&blocks),
            vec![LiquidOutlineItem {
                block_index: 3,
                level: 1,
                text: "I. Introduction".to_owned()
            }]
        );
    }

    #[test]
    fn liquid_outline_items_skip_page_less_cached_table_of_contents_clutter() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Title,
                text: "Document".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Table of Contents".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Introduction".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Theoretical Background".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Subheading,
                text: "Consumer Sign-in-Wrap Contracts".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Introduction".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Paragraph,
                text: "The article begins here with actual body prose after the hidden contents outline."
                    .to_owned(),
                label: None,
            },
        ];

        assert_eq!(
            liquid_outline_items(&blocks),
            vec![LiquidOutlineItem {
                block_index: 5,
                level: 1,
                text: "Introduction".to_owned()
            }]
        );
    }

    #[test]
    fn liquid_outline_items_skip_short_page_less_cached_table_of_contents_clutter() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Title,
                text: "Document".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Table of Contents".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Introduction".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Conclusion".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Heading,
                text: "Introduction".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Paragraph,
                text: "The article begins here with actual body prose after the hidden short contents outline."
                    .to_owned(),
                label: None,
            },
        ];

        assert_eq!(
            liquid_outline_items(&blocks),
            vec![LiquidOutlineItem {
                block_index: 4,
                level: 1,
                text: "Introduction".to_owned()
            }]
        );
    }

    #[test]
    fn compact_liquid_outline_text_truncates_long_sections() {
        let text = "A Very Long Section Heading That Keeps Going With More Detail Than A Compact Outline Should Show In Full";
        let compact = compact_liquid_outline_text(text);

        assert!(compact.chars().count() <= 96);
        assert!(compact.ends_with("..."));
    }

    #[test]
    fn profile_display_name_uses_short_user_facing_labels() {
        assert_eq!(
            profile_display_name(DocumentProfileKind::LawReviewArticle),
            "Law review"
        );
        assert_eq!(
            profile_display_name(DocumentProfileKind::Contract),
            "Contract"
        );
        assert_eq!(
            profile_display_name(DocumentProfileKind::ScannedImageOnly),
            "Scanned/image-only"
        );
        assert_eq!(
            profile_display_name(DocumentProfileKind::CvOrAcademicPacket),
            "CV/academic packet"
        );
    }

    #[test]
    fn liquid_document_needs_ocr_detects_scanned_outputs() {
        let by_profile = test_liquid_document(Some(DocumentProfileKind::ScannedImageOnly), vec![]);
        assert!(liquid_document_needs_ocr(&by_profile));

        let by_warning = test_liquid_document(
            Some(DocumentProfileKind::GeneralDocument),
            vec!["No selectable text found. Run OCR to create a searchable copy."],
        );
        assert!(liquid_document_needs_ocr(&by_warning));

        let mut ordinary = test_liquid_document(Some(DocumentProfileKind::GeneralDocument), vec![]);
        ordinary.blocks.push(test_liquid_block(
            LiquidBlockRole::Paragraph,
            "This ordinary document has enough readable body text.",
        ));
        assert!(!liquid_document_needs_ocr(&ordinary));

        let mut title_only =
            test_liquid_document(Some(DocumentProfileKind::GeneralDocument), vec![]);
        title_only.blocks.push(test_liquid_block(
            LiquidBlockRole::Title,
            "Image-only flyer",
        ));
        assert!(liquid_document_needs_ocr(&title_only));
    }

    #[test]
    fn has_usable_ocr_text_requires_nonblank_done_text() {
        assert!(!has_usable_ocr_text(&[
            OcrPageState::Idle,
            OcrPageState::Done("   ".into())
        ]));
        assert!(has_usable_ocr_text(&[
            OcrPageState::Failed("missing engine".to_owned()),
            OcrPageState::Done("Recognized text".into())
        ]));
    }

    #[test]
    fn zoom_for_new_document_uses_active_zoom_when_document_is_open() {
        let mut settings = AppSettings::default();
        settings.last_pdf_zoom = 1.0;

        assert_eq!(zoom_for_new_document(Some(1.75), &settings), 1.75);
    }

    #[test]
    fn zoom_for_new_document_uses_saved_zoom_without_active_document() {
        let mut settings = AppSettings::default();
        settings.last_pdf_zoom = 1.65;

        assert_eq!(zoom_for_new_document(None, &settings), 1.65);
    }

    #[test]
    fn remembered_document_zoom_overrides_the_active_documents_zoom() {
        let mut settings = AppSettings::default();
        let remembered = Path::new("C:/docs/remembered.pdf");
        let new_document = Path::new("C:/docs/new.pdf");
        settings.remember_document_zoom(remembered, 2.1);

        assert_eq!(zoom_for_document(remembered, Some(1.4), &settings), 2.1);
        assert_eq!(zoom_for_document(new_document, Some(1.4), &settings), 1.4);
    }

    #[test]
    fn mac_command_a_consumes_pdf_select_all_shortcut() {
        let mut input = key_press_input(
            egui::Key::A,
            egui::Modifiers::MAC_CMD | egui::Modifiers::COMMAND,
        );

        assert!(input_has_command_shortcut(&mut input, egui::Key::A));
        assert!(!input_has_command_shortcut(&mut input, egui::Key::A));
    }

    #[test]
    fn mac_command_c_consumes_pdf_copy_shortcut() {
        let mut input = key_press_input(
            egui::Key::C,
            egui::Modifiers::MAC_CMD | egui::Modifiers::COMMAND,
        );

        assert!(input_has_command_shortcut(&mut input, egui::Key::C));
        assert!(!input_has_command_shortcut(&mut input, egui::Key::C));
    }

    #[test]
    fn platform_copy_event_is_detected() {
        let mut input = egui::InputState::default();
        assert!(!input_has_copy_event(&input));

        input.events.push(egui::Event::Copy);
        assert!(input_has_copy_event(&input));
    }

    #[test]
    fn windows_copy_event_with_non_text_focus_outputs_selected_text() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.button("Focused button").request_focus();
            });
        });

        let mut raw_input = egui::RawInput::default();
        raw_input.events.push(egui::Event::Copy);
        let output = ctx.run(raw_input, |ctx| {
            assert!(ctx.wants_keyboard_input());
            assert!(!focused_widget_is_text_edit(ctx));
            assert!(document_shortcuts_allowed(focused_widget_is_text_edit(ctx)));
            assert!(copy_shortcut_requested(ctx));
            assert!(consume_copy_shortcut(ctx));
            ctx.copy_text("selected PDF text".to_owned());
        });

        assert!(output.platform_output.commands.iter().any(|command| {
            matches!(
                command,
                egui::OutputCommand::CopyText(text) if text == "selected PDF text"
            )
        }));
    }

    #[test]
    fn copy_event_is_left_for_a_focused_text_editor() {
        let ctx = egui::Context::default();
        let mut text = "editable text".to_owned();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add(egui::TextEdit::singleline(&mut text))
                    .request_focus();
            });
        });

        let mut raw_input = egui::RawInput::default();
        raw_input.events.push(egui::Event::Copy);
        let _ = ctx.run(raw_input, |ctx| {
            assert!(ctx.wants_keyboard_input());
            assert!(focused_widget_is_text_edit(ctx));
            assert!(!document_shortcuts_allowed(focused_widget_is_text_edit(
                ctx
            )));
            assert!(copy_shortcut_requested(ctx));
        });
    }

    #[test]
    fn copy_shortcut_peek_does_not_consume_command_c() {
        let mut input = key_press_input(
            egui::Key::C,
            egui::Modifiers::MAC_CMD | egui::Modifiers::COMMAND,
        );

        assert!(input_has_command_shortcut_event(&input, egui::Key::C));
        assert!(input_has_command_shortcut(&mut input, egui::Key::C));
    }

    #[test]
    fn copy_shortcut_peek_detects_native_mac_command_c() {
        let input = key_press_input(egui::Key::C, egui::Modifiers::MAC_CMD);

        assert!(input_has_command_shortcut_event(&input, egui::Key::C));
    }

    #[test]
    fn copy_shortcut_consumer_removes_copy_event() {
        let ctx = egui::Context::default();
        ctx.input_mut(|input| input.events.push(egui::Event::Copy));

        assert!(copy_shortcut_requested(&ctx));
        assert!(consume_copy_shortcut(&ctx));
        assert!(!copy_shortcut_requested(&ctx));
    }

    #[test]
    fn copy_shortcut_consumer_removes_native_mac_command_c() {
        let ctx = egui::Context::default();
        ctx.input_mut(|input| {
            *input = key_press_input(egui::Key::C, egui::Modifiers::MAC_CMD);
        });

        assert!(copy_shortcut_requested(&ctx));
        assert!(consume_copy_shortcut(&ctx));
        assert!(!copy_shortcut_requested(&ctx));
    }

    #[test]
    fn command_shortcut_event_fallback_consumes_key_event() {
        let ctx = egui::Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::MAC_CMD | egui::Modifiers::COMMAND,
            });
        });

        assert!(consume_command_shortcut_or_key_event(&ctx, egui::Key::A));
        assert!(!consume_command_shortcut_or_key_event(&ctx, egui::Key::A));
    }

    #[test]
    fn command_shortcut_consumes_native_mac_command_a() {
        let ctx = egui::Context::default();
        ctx.input_mut(|input| {
            *input = key_press_input(egui::Key::A, egui::Modifiers::MAC_CMD);
        });

        assert!(consume_command_shortcut(&ctx, egui::Key::A));
        assert!(!consume_command_shortcut(&ctx, egui::Key::A));
    }

    #[test]
    fn every_command_shortcut_uses_the_platform_command_modifier() {
        for key in [
            egui::Key::W,
            egui::Key::O,
            egui::Key::P,
            egui::Key::S,
            egui::Key::F,
            egui::Key::Tab,
            egui::Key::Plus,
            egui::Key::Equals,
            egui::Key::Minus,
            egui::Key::A,
        ] {
            let ctx = egui::Context::default();
            ctx.input_mut(|input| {
                *input = key_press_input(key, egui::Modifiers::COMMAND);
            });
            assert!(consume_command_shortcut_or_key_event(&ctx, key), "{key:?}");
            assert!(!consume_command_shortcut_or_key_event(&ctx, key), "{key:?}");
        }
    }

    #[test]
    fn document_selection_shortcuts_allow_non_text_focus_only() {
        assert!(document_shortcuts_allowed(false));
        assert!(!document_shortcuts_allowed(true));
    }

    #[test]
    fn plain_tool_keys_are_not_command_shortcuts() {
        for key in [egui::Key::V, egui::Key::M, egui::Key::T, egui::Key::S] {
            let input = key_press_input(key, egui::Modifiers::NONE);
            assert!(!input_has_command_shortcut_event(&input, key), "{key:?}");
        }
    }

    #[test]
    fn pdf_copy_shortcut_depends_on_selection_and_copy_event_only() {
        assert!(should_copy_pdf_selection_on_shortcut(true, true));
        assert!(!should_copy_pdf_selection_on_shortcut(false, true));
        assert!(!should_copy_pdf_selection_on_shortcut(true, false));
    }

    #[test]
    fn liquid_copy_shortcut_depends_on_selection_and_copy_event_only() {
        assert!(should_copy_liquid_selection_on_shortcut(true, false, true));
        assert!(should_copy_liquid_selection_on_shortcut(false, true, true));
        assert!(!should_copy_liquid_selection_on_shortcut(
            false, false, true
        ));
        assert!(!should_copy_liquid_selection_on_shortcut(true, true, false));
    }

    #[test]
    fn copy_status_message_records_success() {
        assert_eq!(copy_status_message(12), "Copied 12 character(s)");
    }

    #[test]
    fn markdown_copy_shortcut_requires_command_shift_c() {
        let mut ctrl_shift = egui::Modifiers::default();
        ctrl_shift.ctrl = true;
        ctrl_shift.shift = true;
        assert!(markdown_copy_modifiers_match(ctrl_shift));

        let mut command_shift = egui::Modifiers::default();
        command_shift.command = true;
        command_shift.shift = true;
        assert!(markdown_copy_modifiers_match(command_shift));

        assert!(!markdown_copy_modifiers_match(egui::Modifiers::COMMAND));
        let mut alt_command_shift = command_shift;
        alt_command_shift.alt = true;
        assert!(!markdown_copy_modifiers_match(alt_command_shift));
    }

    #[test]
    fn markdown_preparation_waits_for_complete_output_and_falls_back_on_failure() {
        let document = test_liquid_document(Some(DocumentProfileKind::LawReviewArticle), vec![]);
        assert_eq!(
            markdown_preparation_outcome(&LiquidState::Idle, false),
            MarkdownPreparationOutcome::Wait
        );
        assert_eq!(
            markdown_preparation_outcome(&LiquidState::Ready(Arc::new(document.clone())), false),
            MarkdownPreparationOutcome::Wait
        );
        assert_eq!(
            markdown_preparation_outcome(&LiquidState::Ready(Arc::new(document)), true),
            MarkdownPreparationOutcome::Ready
        );
        assert_eq!(
            markdown_preparation_outcome(&LiquidState::Failed("worker stopped".to_owned()), false),
            MarkdownPreparationOutcome::Failed
        );
    }

    #[test]
    fn markdown_export_summary_reports_counts_and_caveats() {
        let warnings = vec![
            "footnotes appended as endnotes (low link confidence)".to_owned(),
            "table reconstruction is fenced text".to_owned(),
        ];
        assert_eq!(
            markdown_export_summary(24_300, 33_100, 214, &warnings, 7),
            "24,300 words (≈33k tokens), 214 footnotes, includes OCR text from 7 scanned pages; footnotes appended as endnotes (low link confidence); table reconstruction is fenced text"
        );
        assert_eq!(
            markdown_export_summary(1, 4, 1, &[], 0),
            "1 word (≈4 tokens), 1 footnote"
        );
    }

    #[test]
    fn plain_text_fallback_preserves_page_order() {
        let pages = vec![
            " Page one. ".to_owned(),
            String::new(),
            "Page three.\n".to_owned(),
        ];
        assert_eq!(
            join_plain_text_pages(&pages),
            "Page one.\n\n\n\nPage three."
        );
    }

    #[test]
    fn fallback_reason_is_single_line_and_bounded() {
        let reason = format!("worker\nfailed {}", "x".repeat(200));
        let compact = compact_reason(&reason);
        assert!(!compact.contains('\n'));
        assert!(compact.chars().count() <= 141);
        assert!(compact.ends_with('…'));
    }

    #[test]
    fn comment_card_pins_to_alternating_margins() {
        let anchor = (300.0, 500.0);
        let right = comment_card_rect(792.0, 612.0, anchor, CommentSide::Right);
        let left = comment_card_rect(792.0, 612.0, anchor, CommentSide::Left);

        assert_eq!(right.left, 612.0);
        assert_eq!(left.left, 0.0);
        assert_eq!(comment_card_side(right, 612.0), CommentSide::Right);
        assert_eq!(comment_card_side(left, 612.0), CommentSide::Left);
    }

    #[test]
    fn comment_preview_compacts_and_truncates_text() {
        assert_eq!(comment_preview("   \n\t  "), None);
        let preview = comment_preview(
            "This   comment\ncontains enough words to require a short sidebar preview.",
        )
        .unwrap();

        assert!(preview.ends_with("..."));
        assert!(preview.chars().count() <= 44);
        assert!(!preview.contains('\n'));
    }

    #[test]
    fn liquid_list_item_parts_use_existing_markers_and_hierarchy() {
        assert_eq!(
            liquid_list_item_parts("1. Performance. Artist agrees to perform."),
            LiquidListItemParts {
                marker: "1.".to_owned(),
                body: "Performance. Artist agrees to perform.",
                indent_level: 0
            }
        );
        assert_eq!(
            liquid_list_item_parts("2.1 Agency is authorized to collect the Artist Fee."),
            LiquidListItemParts {
                marker: "2.1".to_owned(),
                body: "Agency is authorized to collect the Artist Fee.",
                indent_level: 1
            }
        );
        assert_eq!(
            liquid_list_item_parts("- Instagram feed post from Artist"),
            LiquidListItemParts {
                marker: "\u{2022}".to_owned(),
                body: "Instagram feed post from Artist",
                indent_level: 1
            }
        );
        assert_eq!(
            liquid_list_item_parts("(a) First nested condition"),
            LiquidListItemParts {
                marker: "(a)".to_owned(),
                body: "First nested condition",
                indent_level: 2
            }
        );
    }

    #[test]
    fn liquid_note_blocks_collects_footnotes_and_marginalia() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Paragraph,
                text: "Main text".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Footnote,
                text: "1. See Example v. State, 1 U.S. 1 (2026).".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Footer,
                text: "Page 2".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Marginalia,
                text: "Sidebar note that should not reserve body width.".to_owned(),
                label: Some("Footnote".to_owned()),
            },
            LiquidBlock {
                role: LiquidBlockRole::Footnote,
                text: "2 Additional note.".to_owned(),
                label: None,
            },
        ];

        let notes = liquid_note_blocks(&blocks);

        assert_eq!(notes.len(), 3);
        assert!(notes[0].text.starts_with("1."));
        assert_eq!(notes[1].role, LiquidBlockRole::Marginalia);
        assert!(notes[2].text.starts_with("2 "));
    }

    #[test]
    fn ordinary_review_text_click_is_not_an_action_target() {
        assert!(!liquid_block_click_enabled(false, None));
        assert!(liquid_block_click_enabled(true, None));
        assert!(liquid_block_click_enabled(false, Some(12)));
    }

    #[test]
    fn build_liquid_footnote_index_maps_numbered_notes() {
        let blocks = vec![
            LiquidBlock {
                role: LiquidBlockRole::Paragraph,
                text: "Body text.".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Footnote,
                text: "1. First note.".to_owned(),
                label: None,
            },
            LiquidBlock {
                role: LiquidBlockRole::Marginalia,
                text: "2 Second note.".to_owned(),
                label: None,
            },
            // Duplicate number: first occurrence wins.
            LiquidBlock {
                role: LiquidBlockRole::Footnote,
                text: "1. Restarted-section note.".to_owned(),
                label: None,
            },
            // No leading number: skipped.
            LiquidBlock {
                role: LiquidBlockRole::Footnote,
                text: "See supra note 4.".to_owned(),
                label: None,
            },
        ];

        let index = build_liquid_footnote_index(&blocks);

        assert_eq!(index.get(&1).map(String::as_str), Some("First note."));
        assert_eq!(index.get(&2).map(String::as_str), Some("Second note."));
        assert_eq!(index.len(), 2);
    }

    #[test]
    fn build_liquid_footnote_index_splits_fused_harvard_notes() {
        let blocks = vec![test_liquid_block(
            LiquidBlockRole::Marginalia,
            "24 See RIPSTEIN, supra note 17, at 200. 25 See GOLDBERG & ZIPURSKY, supra note 6, at 154–55. 26 This Article shares the assumption.",
        )];
        let index = build_liquid_footnote_index(&blocks);
        assert_eq!(
            index.get(&24).map(String::as_str),
            Some("See RIPSTEIN, supra note 17, at 200.")
        );
        assert!(
            index
                .get(&25)
                .is_some_and(|body| body.starts_with("See GOLDBERG"))
        );
        assert!(index.get(&26).is_some());
        assert_eq!(index.get(&17), None);
    }

    #[test]
    fn reader_correction_record_matches_gold_audit_schema() {
        let record = ReaderCorrectionRecord {
            path: "/docs/example.pdf".to_owned(),
            page_index: 3,
            line_index: 7,
            text: "A source line.".to_owned(),
            gold_role: "footnote".to_owned(),
            source_role: "paragraph".to_owned(),
            action: "marginalia".to_owned(),
            origin: "reader_correction".to_owned(),
            ts: "2026-07-05T00:00:00Z".to_owned(),
        };
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
        // The five canonical human-gold audit columns must all be present.
        for key in ["path", "page_index", "line_index", "text", "gold_role"] {
            assert!(value.get(key).is_some(), "missing audit column {key}");
        }
        assert_eq!(value["gold_role"], "footnote");
        assert_eq!(value["page_index"], 3);
        assert_eq!(value["line_index"], 7);
    }

    #[test]
    fn liquid_reflow_low_confidence_flags_low_yield_docs() {
        let mk = |role: LiquidBlockRole, text: &str| LiquidBlock {
            role,
            text: text.to_owned(),
            label: None,
        };
        // Healthy article: plenty of body text (>1100 bytes) across many blocks -> confident.
        let para =
            "This is a substantial paragraph of body text that a reader can follow. ".repeat(2);
        let healthy_blocks: Vec<_> = (0..20)
            .map(|_| mk(LiquidBlockRole::Paragraph, &para))
            .collect();
        let healthy = test_liquid_document_with_blocks(healthy_blocks);
        assert!(liquid_reflow_low_confidence(&healthy).is_none());

        // Near-empty reflow output (markdown_bytes < 1100) -> flagged.
        let sparse = test_liquid_document_with_blocks(vec![
            mk(LiquidBlockRole::Paragraph, "short"),
            mk(LiquidBlockRole::Header, "running header"),
        ]);
        assert!(liquid_reflow_low_confidence(&sparse).is_some());

        // Empty document -> flagged.
        assert!(liquid_reflow_low_confidence(&test_liquid_document_with_blocks(vec![])).is_some());
    }

    #[test]
    fn liquid_tts_text_orders_body_then_notes_and_skips_furniture() {
        let mk = |role: LiquidBlockRole, text: &str| LiquidBlock {
            role,
            text: text.to_owned(),
            label: None,
        };
        let callout = format!(
            "As held{}12{}, the rule applies.",
            crate::layout_roles::CALLOUT_START,
            crate::layout_roles::CALLOUT_END
        );
        let blocks = vec![
            mk(LiquidBlockRole::Header, "Running header 42"),
            mk(LiquidBlockRole::Paragraph, &callout),
            mk(LiquidBlockRole::Marginalia, "12. See Example v. State."),
            mk(LiquidBlockRole::Noise, "junk"),
        ];
        let doc = test_liquid_document_with_blocks(blocks);

        let with_notes = liquid_tts_text(&doc, true);
        // Furniture skipped, marker callout stripped (no "12" read mid-sentence).
        assert!(with_notes.contains("As held, the rule applies."));
        assert!(!with_notes.contains("Running header"));
        assert!(!with_notes.contains("junk"));
        // Body precedes the separate footnotes pass.
        let body_pos = with_notes.find("As held").unwrap();
        let notes_pos = with_notes.find("Footnotes.").unwrap();
        assert!(body_pos < notes_pos);
        assert!(with_notes.contains("See Example v. State."));

        // Without notes, footnotes are omitted.
        let body_only = liquid_tts_text(&doc, false);
        assert!(!body_only.contains("Footnotes."));
        assert!(!body_only.contains("See Example v. State."));
    }

    #[test]
    fn read_from_here_uses_later_body_and_only_linked_notes() {
        use crate::liquid::LiquidFootnoteLink;
        let mut doc = test_liquid_document_with_blocks(vec![
            test_liquid_block(LiquidBlockRole::Paragraph, "Earlier body."),
            test_liquid_block(LiquidBlockRole::Footnote, "1. Earlier note."),
            test_liquid_block(LiquidBlockRole::Paragraph, "Current body."),
            test_liquid_block(LiquidBlockRole::Footnote, "2. Linked later note."),
            test_liquid_block(LiquidBlockRole::Footnote, "3. Unlinked note."),
            test_liquid_block(LiquidBlockRole::Paragraph, "Later body."),
        ]);
        doc.footnote_links = vec![
            LiquidFootnoteLink {
                body_block_index: 0,
                body_marker_ordinal: 0,
                marker: 1,
                note_block_index: 1,
                body_page_index: None,
                note_page_index: None,
            },
            LiquidFootnoteLink {
                body_block_index: 2,
                body_marker_ordinal: 0,
                marker: 2,
                note_block_index: 3,
                body_page_index: None,
                note_page_index: None,
            },
        ];
        let text = liquid_tts_text_from(&doc, true, 2);
        assert!(text.starts_with("Current body."));
        assert!(text.contains("Later body."));
        assert!(text.contains("Linked later note."));
        assert!(!text.contains("Earlier body."));
        assert!(!text.contains("Earlier note."));
        assert!(!text.contains("Unlinked note."));
        assert!(!liquid_tts_text_from(&doc, false, 2).contains("Footnotes."));
        assert!(liquid_tts_text_from(&doc, true, 99).is_empty());
        let segments = liquid_tts_segments_from(&doc, true, 2);
        assert_eq!(
            segments
                .iter()
                .map(|segment| segment.block_index)
                .collect::<Vec<_>>(),
            vec![Some(2), Some(5), None, None]
        );
    }

    #[test]
    fn spoken_review_block_is_highlighted_and_follow_target_is_consumed() {
        let (mut app, ctx, _worker) = annotation_saving::tests::fixture();
        let document = Arc::new(test_liquid_document_with_blocks(vec![test_liquid_block(
            LiquidBlockRole::Paragraph,
            "Currently spoken passage.",
        )]));
        app.view_mode = DocumentViewMode::LiquidMode2;
        app.liquid_mode2_state = LiquidState::Ready(Arc::clone(&document));
        app.refresh_review_derived(&document);
        app.tts_controller.follow_epoch = Some(7);
        app.tts_controller.follow_view = Some(DocumentViewMode::LiquidMode2);
        app.tts_controller.follow_document = Some(Arc::downgrade(&document));
        app.tts_controller.speaking_block = Some(0);
        app.tts_controller.follow_target = Some(0);
        app.liquid_scroll_to_block = Some(0);
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0))),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    app.draw_liquid_feedback_block(ui, &document, 0, &document.blocks[0]);
                });
            },
        );
        assert!(
            output.shapes.iter().any(
                |shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill.a() == 28)
            )
        );
        assert!(app.liquid_scroll_to_block.is_none());
        assert!(app.tts_controller.follow_target.is_none());
    }

    #[test]
    fn ctrl_f_matches_the_platform_find_shortcut_on_windows_input() {
        assert!(command_modifiers_match(
            egui::Modifiers::CTRL,
            egui::Modifiers::COMMAND,
        ));
    }

    #[test]
    fn search_hit_offsets_survive_expanding_unicode_lowercase() {
        let text = "İSTANBUL and Straße";
        let hits = find_hits(text, "straße", 4, SearchSource::NativeText);

        assert_eq!(hits.len(), 1);
        assert_eq!(&text[hits[0].match_start..hits[0].match_end], "Straße");
    }

    #[test]
    fn search_highlight_uses_only_the_matched_character_boxes() {
        let text = "Alpha beta";
        let chars = text
            .chars()
            .enumerate()
            .map(|(index, ch)| PageTextChar {
                ch,
                rect: Some(PdfRect::new(index as f32, 20.0, index as f32 + 1.0, 30.0)),
                font_size: Some(10.0),
                bold: false,
                italic: false,
            })
            .collect::<Vec<_>>();
        let hit = find_hits(text, "beta", 0, SearchSource::NativeText)
            .pop()
            .unwrap();

        assert_eq!(
            search_hit_rects_for_chars(text, &chars, &hit),
            vec![PdfRect::new(6.0, 20.0, 10.0, 30.0)]
        );
    }
}
