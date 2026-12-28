use super::*;
use crate::model::{OcrPage, OcrWord, PageInfo};
use crate::pdf_backend::PdfEngine;

fn pair(count: usize) -> (PdfEditorApp, Context, Receiver<RenderRequest>) {
    let (mut app, ctx, rx) = annotation_saving::tests::fixture();
    // The mock request channel has no worker. A disconnected receiver
    // would trigger automatic recovery and replace that channel.
    app.render_rx = crossbeam_channel::never();
    let left = app.document.as_mut().unwrap();
    left.page_count = count;
    left.pages = (0..count)
        .map(|i| {
            let scale = [1., 3., 8., 1.][i % 4];
            PageInfo::new(612. * scale, 792. * scale)
        })
        .collect();
    left.native_text = vec![String::new(); count];
    left.native_text_loaded = vec![true; count];
    left.text_chars = vec![None; count];
    left.links = vec![vec![]; count];
    let mut right = left.clone();
    right.path = "right-scan.pdf".into();
    right.title = "פסק דין".into();
    app.ocr_states = vec![OcrPageState::Idle; count];
    let mut peer = app.active_tab_snapshot(right);
    peer.document_epoch = 8;
    peer.target_zoom = 1.75;
    peer.zoom = 1.75;
    app.tabs.push(peer);
    app.pdf_outlines.insert(8, Arc::new(vec![]));
    app.settings.reduce_motion = true;
    app.zoom = 2.2;
    app.target_zoom = 2.2;
    app.toggle_review_or_pdf_split(&ctx);
    (app, ctx, rx)
}

fn draw(
    app: &mut PdfEditorApp,
    ctx: &Context,
    time: f64,
    width: f32,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 620.))),
            time: Some(time),
            events,
            ..Default::default()
        },
        |ctx| {
            app.texture_installs_this_frame = 0;
            app.poll_render_results(ctx);
            app.poll_ocr(ctx);
            app.poll_find(ctx);
            egui::CentralPanel::default().show(ctx, |ui| app.draw_sbs_document(ui, ctx));
        },
    )
}

#[test]
fn jump_in_a_long_mixed_dpi_scan_only_requests_the_destination_and_neighbors() {
    let (mut app, ctx, requests) = pair(10_000);
    app.go_to_page(9002);
    draw(&mut app, &ctx, 0., 1200., vec![]);
    assert_eq!(app.zoom, 1.);
    let layout = app.sbs_layouts[&7].clone();
    let viewport = app.sbs_pane_states[&7].viewport.unwrap();
    assert!(viewport.width <= viewport.size.x);
    assert!(viewport.width > viewport.size.x * 0.85);
    assert_eq!(
        layout.page(0, viewport.width).display_size,
        layout.page(2, viewport.width).display_size
    );
    let window = layout.visible(
        Rect::from_min_size(viewport.offset.to_pos2(), viewport.size),
        viewport.width,
    );
    assert!(window.contains(&9002), "{window:?}");
    let mut keys = vec![];
    for request in requests.try_iter() {
        if let RenderRequest::Page { key, .. } = request {
            keys.push(key);
        }
    }
    assert!(
        keys.iter()
            .any(|key| key.document_epoch == 7 && key.page_index == 9002)
    );
    assert!(
        keys.iter()
            .any(|key| key.document_epoch == 8 && key.page_index == 0)
    );
    assert!(
        keys.len() <= 8
            && keys.iter().all(|k| !k.editor_annotations
                && if k.document_epoch == 7 {
                    k.page_index.abs_diff(9002) <= 2
                } else {
                    k.page_index <= 2
                }),
        "{keys:?}"
    );
    for i in 1..5 {
        draw(&mut app, &ctx, i as f64 * 0.1, 1200., vec![]);
    }
    assert!(Arc::ptr_eq(&layout, &app.sbs_layouts[&7]));
    assert!(
        !requests
            .try_iter()
            .any(|r| matches!(r, RenderRequest::Page { .. }))
    );
    assert!(sbs_fit_scale(360., 8000.) * 8000. <= 321.);
}

#[test]
fn each_pane_keeps_its_scroll_across_focus_swap_zoom_resize_and_solo() {
    let (mut app, ctx, _rx) = pair(30);
    app.go_to_page(12);
    app.set_pdf_destination_fraction(12, Some(0.36));
    draw(&mut app, &ctx, 0., 1200., vec![]);
    let left = app.sbs_pane_states[&7].viewport.unwrap();
    app.focus_sbs_document(8, &ctx);
    app.go_to_page(6);
    app.set_pdf_destination_fraction(6, Some(0.21));
    draw(&mut app, &ctx, 0.3, 1200., vec![]);
    let right = app.sbs_pane_states[&8].viewport.unwrap();
    assert_ne!(left.offset, right.offset);
    app.focus_sbs_document(7, &ctx);
    assert_eq!(app.scroll_target_page, None);
    app.sbs_mode = Some(SbsModeState {
        left_epoch: 8,
        right_epoch: 7,
    });
    draw(&mut app, &ctx, 0.6, 1200., vec![]);
    for (epoch, expected) in [(7, left), (8, right)] {
        let pos = app.sbs_pane_states[&epoch].viewport.unwrap();
        assert!(
            (pos.offset - expected.offset).length() <= 1.,
            "{pos:?}, {expected:?}"
        );
    }
    let center = |app: &PdfEditorApp| {
        let view = app.sbs_pane_states[&7].viewport.unwrap();
        let p = app.sbs_layouts[&7].page(12, view.width);
        (view.offset.y + view.size.y * 0.5 - p.top) / p.display_size.y
    };
    let before = center(&app);
    app.set_pointer_zoom(1.5);
    draw(&mut app, &ctx, 0.9, 1200., vec![]);
    assert!((before - center(&app)).abs() < 0.005);
    assert_eq!(
        app.sbs_pane_states[&8].viewport.unwrap().offset,
        right.offset
    );
    draw(&mut app, &ctx, 1.2, 955., vec![]);
    assert!((before - center(&app)).abs() < 0.005);
    app.exit_sbs_mode(&ctx);
    assert_eq!(app.zoom, 2.2);
    assert!(app.sbs_pane_states.is_empty() && app.sbs_pending_page_renders.is_empty());
    app.go_to_page(17);
    app.switch_to_tab(1, &ctx);
    assert_eq!(app.zoom, 1.75);
    assert_eq!(app.page_index, 6);
    app.switch_to_tab(0, &ctx);
    assert_eq!(app.page_index, 17);
}

#[test]
fn ctrl_wheel_over_the_second_pane_zooms_only_that_document() {
    let (mut app, ctx, _rx) = pair(12);
    draw(&mut app, &ctx, 0., 1200., vec![]);
    let point = egui::Event::PointerMoved(Pos2::new(890., 250.));
    draw(&mut app, &ctx, 0.1, 1200., vec![point.clone()]);
    draw(
        &mut app,
        &ctx,
        0.2,
        1200.,
        vec![point, egui::Event::Zoom(1.4)],
    );
    assert_eq!(app.document_epoch, 8);
    assert_eq!(app.sbs_pane_states[&7].zoom, 1.);
    assert!((app.sbs_pane_states[&8].zoom - 1.4).abs() < 0.01);
    assert!((app.zoom - 1.4).abs() < 0.01);
}

#[test]
fn actual_image_pdfs_receive_correct_pixels_in_both_panes() {
    let (mut app, ctx, _rx) = pair(1);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr");
    let pdf = PdfEngine::new().unwrap();
    let paths = [
        root.join("scanned-law-review-sample.pdf"),
        root.join("hebrew-scan.pdf"),
    ];
    for (i, path) in paths.iter().enumerate() {
        assert!(pdf.load_page_text(path, 0).unwrap().trim().is_empty());
        let doc = pdf.load_document_adaptive(path, true).unwrap();
        app.tabs[i].ocr_states = vec![OcrPageState::Idle; doc.page_count];
        app.tabs[i].document = doc.clone();
        if i == 0 {
            app.document = Some(doc);
        }
    }
    (app.render_tx, app.render_rx) = spawn_render_worker(Some(ctx.clone()));
    app.render_tx.set_live_documents([7, 8]);
    let start = Instant::now();
    let mut uploads = HashMap::new();
    while start.elapsed() < Duration::from_secs(30) {
        let output = draw(&mut app, &ctx, start.elapsed().as_secs_f64(), 1220., vec![]);
        for (id, delta) in output.textures_delta.set {
            if id == TextureId::default() {
                continue;
            }
            let egui::ImageData::Color(image) = delta.image;
            uploads.insert(id, image);
        }
        if app.sbs_page_textures.len() >= 3 && app.sbs_pending_page_renders.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        app.sbs_render_errors.is_empty(),
        "{:?}",
        app.sbs_render_errors
    );
    for (i, path) in paths.iter().enumerate() {
        let tex = &app.sbs_page_textures[&(7 + i as u64, 0)];
        let actual = &uploads[&tex.texture.id()];
        let expected =
            PreparedPage::try_from(pdf.render_page(path, 0, tex.render_scale).unwrap()).unwrap();
        assert_eq!(actual.size, expected.image.size);
        assert!(
            actual.pixels == expected.image.pixels,
            "Wrong image appeared for {}",
            path.display()
        );
        assert!(actual.pixels.iter().filter(|c| c.r() < 100).count() > 500);
    }
    assert!(app.sbs_pending_page_renders.is_empty());
    app.focus_sbs_document(8, &ctx);
    draw(
        &mut app,
        &ctx,
        start.elapsed().as_secs_f64() + 0.1,
        1220.,
        vec![],
    );
    assert!(
        app.sbs_pending_page_renders.is_empty(),
        "focus alone must not invalidate either page image"
    );
}

#[test]
fn both_scans_finish_local_ocr_and_find_tracks_the_focused_pane() {
    if !crate::ocr::can_test_bilingual_ocr() {
        return;
    }
    let (mut app, ctx, _rx) = pair(1);
    app.annotation_sessions.clear();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ocr");
    let pdf = PdfEngine::new().unwrap();
    for (i, file) in ["scanned-law-review-sample.pdf", "hebrew-scan.pdf"]
        .iter()
        .enumerate()
    {
        let doc = pdf.load_document_adaptive(&root.join(file), true).unwrap();
        app.tabs[i].ocr_states = vec![OcrPageState::Idle; doc.page_count];
        app.tabs[i].document = doc.clone();
        if i == 0 {
            app.ocr_states = app.tabs[i].ocr_states.clone();
            app.document = Some(doc);
        }
    }
    (app.render_tx, app.render_rx) = spawn_render_worker(Some(ctx.clone()));
    app.render_tx.set_live_documents([7, 8]);
    app.focus_search(&ctx);
    app.search_state.query = "בית המשפט".into();
    for epoch in [7, 8, 7] {
        app.start_local_for(epoch, app.local_bilingual(), None);
    }
    assert_eq!(app.local_ocr_jobs.len(), 2);
    app.focus_sbs_document(8, &ctx);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(90) {
        draw(&mut app, &ctx, start.elapsed().as_secs_f64(), 1220., vec![]);
        if app.local_ocr_jobs.is_empty() && !app.search_state.hits.is_empty() {
            break;
        }
        if app.local_ocr_jobs.is_empty() && app.ocr_states[0].text().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    assert!(app.local_ocr_jobs.is_empty(), "{}", app.status);
    assert!(!app.ocr_is_active());
    let hebrew = app.ocr_states[0]
        .page()
        .expect("right pane kept Hebrew text");
    assert!(hebrew.bilingual && hebrew.valid_words() && !hebrew.words.is_empty());
    assert!(!app.search_state.hits.is_empty(), "{:?}", hebrew.text);
    for hit in &app.search_state.hits {
        assert_eq!(hit.source, SearchSource::OcrText);
        assert!(
            !app.search_hit_rects(app.document.as_ref().unwrap(), hit)
                .is_empty()
        );
    }
    app.focus_sbs_document(7, &ctx);
    assert!(!app.ocr_is_active());
    assert!(app.search_state.hits.is_empty());
    assert!(app.ocr_states.iter().all(|s| {
        s.page()
            .is_some_and(|p| p.valid_words() && !p.words.is_empty())
    }));
    assert!(
        app.ocr_states[0]
            .text()
            .unwrap()
            .to_lowercase()
            .contains("peppercorn")
    );
    assert!(app.sbs_render_errors.is_empty());
    assert!(app.sbs_page_textures.contains_key(&(7, 0)));
    assert!(app.sbs_page_textures.contains_key(&(8, 0)));
}

#[test]
fn ocr_results_and_highlights_follow_the_pane_that_owns_them() {
    let (mut app, ctx, _rx) = pair(3);
    let query = "בית המשפט";
    let path = app.tabs[1].document.path.clone();
    let page = OcrPage {
        text: query.into(),
        bilingual: true,
        words: vec![
            OcrWord::from_pixels(0..6, [70., 10., 20., 10.], (100., 100.)).unwrap(),
            OcrWord::from_pixels(7..17, [30., 10., 35., 10.], (100., 100.)).unwrap(),
        ]
        .into(),
    };
    assert!(page.valid_words());
    app.receive_ocr(
        &ctx,
        OcrEvent {
            document_epoch: 8,
            path,
            page_index: 0,
            state: OcrPageState::Done(page),
            status: None,
            finished: false,
        },
    );
    assert!(app.ocr_states[0].text().is_none());
    app.focus_search(&ctx);
    app.search_state.query = query.into();
    app.focus_sbs_document(8, &ctx);
    assert!(app.local_bilingual());
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        draw(&mut app, &ctx, start.elapsed().as_secs_f64(), 1200., vec![]);
        if !app.search_state.hits.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.search_state.hits.len(), 1);
    let hit = &app.search_state.hits[0];
    assert_eq!(hit.source, SearchSource::OcrText);
    let rects = app.search_hit_rects(app.document.as_ref().unwrap(), hit);
    assert_eq!(rects.len(), 1);
    assert!((rects[0].left - 183.6).abs() < 0.01 && (rects[0].right - 550.8).abs() < 0.01);
    app.search_state.show_highlights = true;
    app.select_search_hit(&ctx, 0);
    assert!(app.search_state.landing);
    let output = draw(&mut app, &ctx, start.elapsed().as_secs_f64(), 1200., vec![]);
    assert!(
        !app.search_state.landing,
        "the visible search hit must scroll into view"
    );
    let painted: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|s| {
            let egui::Shape::Rect(r) = &s.shape else {
                return None;
            };
            (r.fill == Color32::from_rgba_unmultiplied(225, 169, 63, 110)).then_some(r.rect)
        })
        .collect();
    assert_eq!(painted.len(), 1, "one visible highlighted phrase");
    assert!(
        painted[0].left() > 600.,
        "the highlight belongs on the right scan"
    );
    app.focus_sbs_document(7, &ctx);
    assert!(app.search_state.hits.is_empty());
    assert_eq!(app.search_state.query, query);
}

#[test]
fn linked_scroll_preserves_the_aligned_page_offset_and_unlinks_cleanly() {
    let (mut app, ctx, _rx) = pair(30);
    app.go_to_page(4);
    app.sbs_pane_states.get_mut(&8).unwrap().scroll_target_page = Some(7);
    draw(&mut app, &ctx, 0., 1200., vec![]);
    app.set_comparison_link(true);
    app.go_to_page(12);
    app.set_pdf_destination_fraction(12, Some(0.22));
    for step in 1..6 {
        draw(&mut app, &ctx, step as f64 * 0.1, 1200., vec![]);
    }
    let position = |app: &PdfEditorApp, epoch| {
        app.sbs_layouts[&epoch].position(app.sbs_pane_states[&epoch].viewport.unwrap())
    };
    assert_eq!(app.sbs_pane_states[&8].page_index, 15);
    assert!((position(&app, 8) - position(&app, 7) - 3.).abs() < 0.005);
    app.focus_sbs_document(8, &ctx);
    app.go_to_page(23);
    for step in 6..12 {
        draw(&mut app, &ctx, step as f64 * 0.1, 1200., vec![]);
    }
    assert_eq!(app.sbs_pane_states[&7].page_index, 20);
    assert!((position(&app, 8) - position(&app, 7) - 3.).abs() < 0.005);
    app.set_comparison_link(false);
    app.go_to_page(11);
    for step in 12..15 {
        draw(&mut app, &ctx, step as f64 * 0.1, 1200., vec![]);
    }
    assert_eq!(app.sbs_pane_states[&7].page_index, 20);
    assert_eq!(app.sbs_pane_states[&8].page_index, 11);
}

#[test]
fn a_new_jump_takes_priority_over_a_pending_link_from_the_other_pane() {
    let (mut app, ctx, _rx) = pair(48);
    draw(&mut app, &ctx, 0., 1200., vec![]);
    app.set_comparison_link(true);
    app.go_to_page(23);
    draw(&mut app, &ctx, 0.02, 1200., vec![]);
    assert!(app.sbs_pane_states[&8].linked_position.is_some());
    // A second navigation can arrive before the follower gets its next frame.
    app.focus_sbs_document(8, &ctx);
    app.go_to_page(30);
    draw(&mut app, &ctx, 0.04, 1200., vec![]);
    draw(&mut app, &ctx, 0.06, 1200., vec![]);
    assert_eq!(app.sbs_pane_states[&7].page_index, 30);
    assert_eq!(app.sbs_pane_states[&8].page_index, 30);
    // Resizing or changing zoom with a jump must not suppress it either.
    app.set_pointer_zoom(1.4);
    app.go_to_page(15);
    draw(&mut app, &ctx, 0.08, 950., vec![]);
    draw(&mut app, &ctx, 0.10, 950., vec![]);
    assert_eq!(app.sbs_pane_states[&7].page_index, 15);
    assert_eq!(app.sbs_pane_states[&8].page_index, 15);
}

#[test]
fn failed_comparison_pages_wait_for_retry_and_late_replies_are_discarded() {
    let (mut app, ctx, rx) = pair(3);
    let (tx, events) = unbounded();
    app.render_rx = events;
    draw(&mut app, &ctx, 0., 1200., vec![]);
    let (key, path, render_scale) = rx
        .try_iter()
        .find_map(|req| {
            if let RenderRequest::Page {
                key,
                path,
                render_scale,
                ..
            } = req
                && key.document_epoch == 8
                && key.page_index == 0
            {
                Some((key, path, render_scale))
            } else {
                None
            }
        })
        .unwrap();
    tx.send(RenderEvent::Page {
        key,
        path: path.clone(),
        _zoom: 1.,
        render_scale,
        result: Err("bad image".into()),
    })
    .unwrap();
    for i in 1..7 {
        draw(&mut app, &ctx, i as f64, 1200., vec![]);
    }
    assert!(app.sbs_render_errors.contains_key(&(8, 0)));
    assert!(
        !rx.try_iter()
            .any(|req| matches!(req,RenderRequest::Page{key: k,..} if k==key))
    );
    app.exit_sbs_mode(&ctx);
    tx.send(RenderEvent::Page {
        key,
        path,
        _zoom: 1.,
        render_scale,
        result: Ok(PreparedPage {
            page_index: 0,
            width: 1,
            height: 1,
            image: egui::ColorImage::filled([1, 1], Color32::RED),
        }),
    })
    .unwrap();
    app.poll_render_results(&ctx);
    assert!(app.page_textures.is_empty() && app.sbs_page_textures.is_empty());
}
