//! egui lays text out left to right. Wrap in reading order and reorder each
//! row separately. A mapped galley keeps source characters in logical order
//! so Find offsets, copying a paragraph and accessibility stay in sync.
use super::*;
use crate::hebrew::{contains, line_order, rtl_first};
use egui::text::{CCursor, CCursorRange};
use unicode_bidi::{BidiInfo, Level};

pub(super) fn layout(ui: &egui::Ui, job: LayoutJob) -> Arc<egui::Galley> {
    let original = ui.fonts_mut(|f| f.layout_job(job));
    if !contains(original.text()) {
        return original;
    }
    let mut result = (*original).clone();
    let job = &original.job;
    let rtl = rtl_first(&job.text);
    let mut byte = 0;
    let mut bounds = Rect::NOTHING;
    for placed in &mut result.rows {
        let mut items = Vec::with_capacity(placed.glyphs.len());
        let mut line = String::new();
        for glyph in &placed.glyphs {
            let section = job.sections.partition_point(|s| s.byte_range.end <= byte);
            let format = job
                .sections
                .get(section)
                .unwrap_or_else(|| job.sections.last().unwrap());
            items.push((glyph.chr, &format.format));
            line.push(glyph.chr);
            byte += glyph.chr.len_utf8();
        }
        byte += usize::from(placed.ends_with_newline);
        if contains(&line) {
            let order = line_order(&line, Some(if rtl { Level::rtl() } else { Level::ltr() }));
            let mut visual = LayoutJob::default();
            let mut run = String::new();
            let mut style = items[order[0]].1;
            for &i in &order {
                let (ch, format) = items[i];
                if format != style {
                    visual.append(&run, 0., style.clone());
                    run.clear();
                    style = format;
                }
                run.push(ch);
            }
            visual.append(&run, 0., style.clone());
            let rendered = ui.fonts_mut(|f| f.layout_job(visual));
            if let [row] = &rendered.rows[..]
                && row.glyphs.len() == order.len()
            {
                let logical = Arc::make_mut(&mut placed.row);
                logical.visuals = row.visuals.clone();
                logical.size.x = row.size.x;
                for (&index, glyph) in order.iter().zip(&row.glyphs) {
                    // Retain the logical indices used by the Review mark painter.
                    logical.glyphs[index].pos.x = glyph.pos.x;
                    logical.glyphs[index].advance_width = glyph.advance_width;
                }
            }
        }
        if rtl {
            placed.pos.x = (original.size().x - placed.size.x).max(0.);
        }
        bounds = bounds.union(placed.visuals.mesh_bounds.translate(placed.pos.to_vec2()));
    }
    result.mesh_bounds = bounds;
    Arc::new(result)
}

/// Keep TextEdit's logical editing, IME, copy, undo and paste behavior. Paint
/// selection and caret at their visual positions and map clicks back to the
/// original buffer. No extra layout or paint in a Latin-only Find session.
pub(super) fn find_field(
    ui: &mut egui::Ui,
    text: &mut String,
    id: egui::Id,
    width: f32,
    enabled: bool,
) -> egui::text_edit::TextEditOutput {
    let hebrew = contains(text);
    let field = |text: &mut String, ui: &mut egui::Ui, hidden: bool| {
        let mut edit = egui::TextEdit::singleline(text)
            .id(id)
            .hint_text("Find…")
            .desired_width(width)
            .interactive(enabled)
            .margin(Margin::symmetric(8, 5));
        if hidden {
            edit = edit.text_color(Color32::TRANSPARENT);
        }
        edit.show(ui)
    };
    if !hebrew {
        return field(text, ui, false);
    }
    if rtl_first(text) && ui.memory(|m| m.has_focus(id)) {
        ui.input_mut(|input| {
            for event in &mut input.events {
                if let egui::Event::Key { key, modifiers, .. } = event
                    && !modifiers.command
                    && !modifiers.alt
                {
                    *key = match *key {
                        egui::Key::ArrowLeft => egui::Key::ArrowRight,
                        egui::Key::ArrowRight => egui::Key::ArrowLeft,
                        other => other,
                    };
                }
            }
        });
    }
    let mut out = ui
        .scope(|ui| {
            ui.visuals_mut().selection.bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().selection.stroke = Stroke::NONE;
            ui.visuals_mut().text_cursor.stroke = Stroke::NONE;
            ui.visuals_mut().text_cursor.preview = false;
            field(text, ui, true)
        })
        .inner;
    if text.is_empty() {
        return out;
    }
    let order = line_order(text, None);
    let chars: Vec<_> = text.chars().collect();
    let bidi = BidiInfo::new(text, None);
    let directions: Vec<_> = text
        .char_indices()
        .map(|(i, _)| bidi.levels[i].is_rtl())
        .collect();
    let display: String = order.iter().map(|&i| chars[i]).collect();
    let color = ui.visuals().widgets.inactive.text_color();
    let font = egui::TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(display, font, color);
    let Some(row) = galley
        .rows
        .first()
        .filter(|r| r.glyphs.len() == order.len())
    else {
        return out;
    };
    let rect = out.text_clip_rect;
    let edges = |i: usize| {
        let g = &row.glyphs[i];
        let (a, b) = (g.pos.x, g.max_x());
        if directions[order[i]] { (b, a) } else { (a, b) }
    };
    let caret = |index: usize| {
        let prev = index.saturating_sub(1);
        let visual = order.iter().position(|&x| x == prev).unwrap_or(0);
        if index == 0 {
            edges(visual).0
        } else {
            edges(visual).1
        }
    };
    let cursor = out
        .cursor_range
        .map_or(chars.len(), |r| r.primary.index.min(chars.len()));
    let left = if rtl_first(text) {
        rect.right() - galley.size().x
    } else {
        rect.left()
    };
    let x = left.clamp(rect.left() - caret(cursor), rect.right() - caret(cursor));
    let pos = Pos2::new(x, rect.center().y - galley.size().y * 0.5);
    let painter = ui.painter_at(rect.expand(1.));
    if let Some(pointer) = out.response.interact_pointer_pos()
        && (out.response.clicked() || out.response.dragged() || out.response.drag_started())
        && !out.response.double_clicked()
    {
        let x = pointer.x - pos.x;
        let (index, _) = order
            .iter()
            .enumerate()
            .flat_map(|(i, &logical)| {
                let (before, after) = edges(i);
                [
                    (logical, (x - before).abs()),
                    (logical + 1, (x - after).abs()),
                ]
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        let at = CCursor::new(index);
        let drag_id = id.with("hebrew-anchor");
        let range = if out.response.dragged() && !out.response.drag_started() {
            let anchor = ui.data(|d| d.get_temp::<usize>(drag_id)).unwrap_or(index);
            CCursorRange::two(CCursor::new(anchor), at)
        } else {
            ui.data_mut(|d| d.insert_temp(drag_id, index));
            CCursorRange::one(at)
        };
        out.state.cursor.set_char_range(Some(range));
        out.state.clone().store(ui.ctx(), id);
        out.cursor_range = Some(range);
    }
    if let Some(range) = out.cursor_range.filter(|_| out.response.has_focus()) {
        if range.is_empty() {
            let x = pos.x + caret(range.primary.index);
            painter.vline(x, rect.y_range(), ui.visuals().text_cursor.stroke);
        } else {
            let selected = range.as_sorted_char_range();
            for (i, &logical) in order.iter().enumerate() {
                if selected.contains(&logical) {
                    let glyph = row.glyphs[i].logical_rect().translate(pos.to_vec2());
                    painter.rect_filled(glyph, 0., ui.visuals().selection.bg_fill);
                }
            }
        }
    }
    painter.galley(pos, galley, color);
    out
}
