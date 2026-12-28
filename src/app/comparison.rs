//! Geometry for two independent PDFs. A scan can change DPI from one page
//! to the next. Fit each page by its own aspect ratio and keep an unscaled
//! prefix sum so resizing or zooming never walks the entire document.
use super::*;

#[derive(Debug)]
struct Page {
    width: f32,
    height: f32,
    prefix: f64,
}

#[derive(Debug)]
pub(super) struct Layout {
    pages: Vec<Page>,
    max_width: f32,
    total: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Viewport {
    pub width: f32,
    pub size: Vec2,
    pub offset: Vec2,
}

impl Layout {
    fn new(pages: &[crate::model::PageInfo]) -> Self {
        let mut total = 0.;
        let mut max_width = 1.0f32;
        let pages = pages
            .iter()
            .map(|page| {
                let width = page.width.max(1.);
                let height = page.height.max(1.);
                let prefix = total;
                total += f64::from(height) / f64::from(width);
                max_width = max_width.max(width);
                Page {
                    width,
                    height,
                    prefix,
                }
            })
            .collect();
        Self {
            pages,
            max_width,
            total,
        }
    }

    pub fn len(&self) -> usize {
        self.pages.len()
    }

    pub fn display_width(&self, viewport: f32, zoom: f32) -> f32 {
        self.max_width * sbs_fit_scale(viewport, self.max_width) * zoom
    }

    pub fn size(&self, width: f32, viewport: Vec2) -> Vec2 {
        let height = (self.total * f64::from(width)) as f32
            + 2. * SBS_PAGE_MARGIN
            + self.len().saturating_sub(1) as f32 * DOCUMENT_PAGE_GAP;
        viewport.max(Vec2::new(width + 2. * SBS_PAGE_MARGIN, height))
    }

    pub fn page(&self, index: usize, width: f32) -> DocumentPageLayout {
        let p = &self.pages[index];
        DocumentPageLayout {
            top: SBS_PAGE_MARGIN
                + (p.prefix * f64::from(width)) as f32
                + index as f32 * DOCUMENT_PAGE_GAP,
            page_width: p.width,
            page_height: p.height,
            display_size: Vec2::new(width, width * p.height / p.width),
        }
    }

    pub fn visible(&self, area: Rect, width: f32) -> std::ops::Range<usize> {
        let edge = |bottom: bool| {
            let mut lo = 0;
            let mut hi = self.len();
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let page = self.page(mid, width);
                let before = if bottom {
                    page.top <= area.bottom()
                } else {
                    page.top + page.display_size.y < area.top()
                };
                if before {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            lo
        };
        edge(false)..edge(true)
    }

    /// Preserve the point under the pointer during zoom, or the center
    /// of the pane during a resize. Gaps stay constant in screen points.
    pub fn reanchor(&self, old: Viewport, size: Vec2, width: f32, pointer: Option<Vec2>) -> Vec2 {
        if self.pages.is_empty() {
            return Vec2::ZERO;
        }
        let point = old.offset + pointer.unwrap_or(old.size * 0.5);
        let index = self
            .visible(Rect::from_min_size(point.to_pos2(), Vec2::ZERO), old.width)
            .start
            .min(self.len() - 1);
        let prev = self.page(index, old.width);
        let next = self.page(index, width);
        let content = self.size(width, size);
        let old_left = (self.size(old.width, old.size).x - old.width) * 0.5;
        let new_left = (content.x - width) * 0.5;
        let x = new_left + ((point.x - old_left) / old.width).clamp(0., 1.) * width;
        let y = next.top + (point.y - prev.top) / prev.display_size.y * next.display_size.y;
        let anchor = Vec2::new(x, y) - pointer.unwrap_or(size * 0.5);
        anchor.clamp(Vec2::ZERO, content - size)
    }
}

impl PdfEditorApp {
    pub(super) fn comparison_document(&mut self, epoch: u64) -> Option<SbsPaneDocument> {
        let tab = self.tabs.iter().find(|t| t.document_epoch == epoch)?;
        let doc = if epoch == self.document_epoch {
            self.document.as_ref()?
        } else {
            &tab.document
        };
        if doc.pages.is_empty() {
            return None;
        }
        let layout = self
            .sbs_layouts
            .entry(epoch)
            .or_insert_with(|| Arc::new(Layout::new(&doc.pages)));
        if layout.len() != doc.pages.len() {
            *layout = Arc::new(Layout::new(&doc.pages));
        }
        Some(SbsPaneDocument {
            document_epoch: epoch,
            title: tab.title(),
            path: doc.path.clone(),
            layout: Arc::clone(layout),
        })
    }

    pub(super) fn activate_comparison_pane(&mut self) {
        if !self
            .sbs_mode
            .is_some_and(|m| m.contains(self.document_epoch))
        {
            return;
        }
        self.seed_sbs_pane_state(self.document_epoch);
        if let Some(state) = self.sbs_pane_states.get(&self.document_epoch) {
            self.view_mode = DocumentViewMode::Pdf;
            self.review_pdf_split = false;
            self.zoom = state.zoom;
            self.target_zoom = state.zoom;
            self.last_zoom_change = None;
            self.page_index = state.page_index;
            self.scroll_target_page = state.scroll_target_page;
            self.pending_document_scroll_offset = None;
        }
    }

    pub(super) fn forget_comparison(&mut self) {
        self.sbs_mode = None;
        self.sbs_link = None;
        if let Some(state) = self.sbs_pane_states.get(&self.document_epoch) {
            self.zoom = state.solo_zoom;
            self.target_zoom = state.solo_zoom;
            self.last_zoom_change = None;
        }
        for tab in &mut self.tabs {
            if let Some(state) = self.sbs_pane_states.get(&tab.document_epoch) {
                tab.zoom = state.solo_zoom;
                tab.target_zoom = state.solo_zoom;
                tab.page_index = state.page_index;
                tab.scroll_target_page = Some(state.page_index);
                tab.pending_document_scroll_offset = None;
            }
        }
        self.sbs_pane_states.clear();
        self.sbs_layouts.clear();
        self.sbs_pending_page_renders.clear();
        self.sbs_render_errors.clear();
        self.sbs_page_textures.clear();
    }

    pub(super) fn comparison_render_error(&mut self, key: (u64, usize), detail: String) {
        let message = format!("Could not display page {}. {detail}", key.1 + 1);
        if self
            .sbs_render_errors
            .insert(key, message.clone())
            .is_none()
        {
            self.push_error_notice(message);
        }
    }
}

#[cfg(test)]
mod tests;

/// A link remembers the two pages the reader aligned, which may differ by
/// cover sheets. Distance is measured in pages plus the fraction of a page.
#[derive(Clone, Copy, Debug)]
pub(super) struct ScrollLink {
    anchors: [(u64, f64); 2],
}

impl Layout {
    fn position(&self, view: Viewport) -> f64 {
        let point = view.offset.y + SBS_PAGE_MARGIN;
        let mut lo = 0;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.page(mid, view.width).top <= point {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let i = lo.saturating_sub(1);
        let p = self.page(i, view.width);
        i as f64 + f64::from((point - p.top) / (p.display_size.y + DOCUMENT_PAGE_GAP))
    }

    pub fn offset_for_position(&self, pos: f64, width: f32) -> f32 {
        let pos = pos.clamp(0., self.len() as f64);
        let i = (pos as usize).min(self.len() - 1);
        let p = self.page(i, width);
        p.top - SBS_PAGE_MARGIN + (pos - i as f64) as f32 * (p.display_size.y + DOCUMENT_PAGE_GAP)
    }
}

impl PdfEditorApp {
    pub(super) fn set_comparison_link(&mut self, enabled: bool) {
        let Some(mode) = self.sbs_mode else {
            return;
        };
        self.sbs_link = enabled.then(|| ScrollLink {
            anchors: [mode.left_epoch, mode.right_epoch].map(|epoch| {
                let pos = self.sbs_pane_states.get(&epoch).map_or(0., |s| {
                    s.viewport
                        .zip(self.sbs_layouts.get(&epoch))
                        .map_or(s.page_index as f64, |(v, l)| l.position(v))
                });
                (epoch, pos)
            }),
        });
        for state in self.sbs_pane_states.values_mut() {
            state.linked_position = None;
        }
    }

    pub(super) fn follow_comparison_scroll(
        &mut self,
        ctx: &Context,
        mode: SbsModeState,
        before: [SbsPaneState; 2],
        after: [&mut SbsPaneState; 2],
    ) {
        let Some(link) = self.sbs_link else { return };
        let epochs = [mode.left_epoch, mode.right_epoch];
        if !link.anchors.iter().all(|(epoch, _)| mode.contains(*epoch)) {
            self.set_comparison_link(false);
            return;
        }
        let anchor = |i: usize| {
            link.anchors
                .iter()
                .find(|(e, _)| *e == epochs[i])
                .unwrap()
                .1
        };
        // If the user jumps in the other pane before it applies our last
        // linked scroll, their new destination wins, including during resize.
        let jump = epochs
            .iter()
            .position(|&epoch| epoch == self.document_epoch)
            .filter(|&i| before[i].scroll_target_page.is_some());
        for source in [0, 1] {
            let dest = 1 - source;
            let (Some(old), Some(now), Some(other)) = (
                before[source].viewport,
                after[source].viewport,
                after[dest].viewport,
            ) else {
                continue;
            };
            // Ignore movements we sent ourselves. Resizing or zooming
            // changes both viewport origins without a user scroll.
            let manual_scroll = before[source].linked_position.is_none()
                && (old.width - now.width).abs() <= 0.1
                && (old.size - now.size).length_sq() <= 0.1
                && (old.offset.y - now.offset.y).abs() >= 0.1;
            if !jump.map_or(manual_scroll, |i| i == source) {
                continue;
            }
            let doc = &self.sbs_layouts[&epochs[source]];
            let next = anchor(dest) + doc.position(now) - anchor(source);
            let target = &self.sbs_layouts[&epochs[dest]];
            let y = target
                .offset_for_position(next, other.width)
                .clamp(0., target.size(other.width, other.size).y - other.size.y);
            if (y - other.offset.y).abs() >= 0.5 {
                after[dest].linked_position = Some(next);
                ctx.request_repaint();
            }
            break;
        }
    }
}
