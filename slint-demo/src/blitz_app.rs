//! `--blitz` entry: validates Blitz rendering, hit testing, selection and caret placement inside
//! Slint before the editing core is moved onto it. Read-only: nothing here writes the note.

use crate::{BlitzWindow, blitz_view::BlitzView, document::Document, storage};
use blitz_dom::NodeId;
use slint::ComponentHandle;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Instant};

struct State {
    view: BlitzView,
    anchor: Option<(NodeId, usize)>,
    focus: Option<(NodeId, usize)>,
    dragging: bool,
    label: String,
    dumped: Option<(f32, f32)>,
}

fn refresh(ui: &BlitzWindow, state: &mut State) {
    let started = Instant::now();
    let frame = state.view.render();
    let elapsed = started.elapsed();
    if let Ok(path) = std::env::var("MDNOTE_BLITZ_FULL") {
        // Once per scale/content height: the dump's own viewport change requests a redraw,
        // which would otherwise loop here forever and starve the event loop.
        let key = (ui.window().scale_factor(), state.view.content_height());
        if state.dumped != Some(key) {
            state.dumped = Some(key);
            state.view.dump_full(&path);
        }
    }
    if let Ok(path) = std::env::var("MDNOTE_BLITZ_LAYOUT") {
        let selector = std::env::var("MDNOTE_BLITZ_SELECTOR")
            .unwrap_or_else(|_| ".tiptap > *, .tiptap table, .tiptap td, .tiptap th".into());
        let _ = std::fs::write(path, state.view.layout_report(&selector));
    }
    ui.set_frame(frame);
    ui.set_content_height(state.view.content_height());
    ui.set_scroll_y(state.view.scroll_y());
    caret(ui, state);
    ui.set_status(
        format!(
            "{} · Blitz CPU 渲染 {:.1} ms · 只读验证，不写入文件",
            state.label,
            elapsed.as_secs_f64() * 1000.
        )
        .into(),
    );
}

fn caret(ui: &BlitzWindow, state: &State) {
    let caret = state.focus.and_then(|(node, offset)| state.view.caret(node, offset));
    ui.set_has_caret(caret.is_some());
    if let Some(caret) = caret {
        ui.set_caret_x(caret.x);
        ui.set_caret_y(caret.y);
        ui.set_caret_height(caret.height);
        ui.set_blink(true);
    }
}

pub fn run(path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    // The page is already rasterized on the CPU, so a GPU renderer only adds driver memory.
    let renderer = std::env::var("MDNOTE_RENDERER").unwrap_or_else(|_| "software".into());
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(renderer)
        .select()?;
    let ui = BlitzWindow::new()?;
    let document = Document::parse(storage::read(&path)?);
    let markup: String = document.sections.iter().map(|s| s.markup()).collect();
    let body = crate::tiptap_dom::render(&markup);
    if let Ok(path) = std::env::var("MDNOTE_BLITZ_DOM") {
        let _ = std::fs::write(path, &body);
    }
    // Settings are not migrated yet; the managed Images folder can be given for checking.
    let images_dir = std::env::var_os("MDNOTE_IMAGES_DIR").map(PathBuf::from);
    let state = Rc::new(RefCell::new(State {
        view: BlitzView::new(&body, images_dir),
        anchor: None,
        focus: None,
        dragging: false,
        label: path.display().to_string(),
        dumped: None,
    }));

    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_resized(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(mut state) = data.try_borrow_mut() else {
            return;
        };
        let (width, height) = (ui.get_area_width(), ui.get_area_height());
        if width < 1. || height < 1. {
            return;
        }
        state
            .view
            .set_viewport(width, height, ui.window().scale_factor());
        // `vh` base: the old WebView height. This harness has no title bar or panels, so the
        // window height stands in unless overridden (MDNOTE_BLITZ_VH, logical px).
        let vh = std::env::var("MDNOTE_BLITZ_VH")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| ui.window().size().to_logical(ui.window().scale_factor()).height);
        state.view.set_css_viewport_height(vh);
        refresh(&ui, &mut state);
    });

    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_scrolled(move |delta| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = data.borrow_mut();
        let before = state.view.scroll_y();
        state.view.scroll_by(delta);
        if state.view.scroll_y() != before {
            refresh(&ui, &mut state);
        }
    });

    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_pointer(move |x, y, kind, shift| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = data.borrow_mut();
        match kind {
            2 => {
                state.dragging = false;
                return;
            }
            1 if !state.dragging => return,
            0 => state.dragging = true,
            _ => {}
        }
        let Some(position) = state.view.text_position(x, y) else {
            return;
        };
        if kind == 0 && !(shift && state.anchor.is_some()) {
            state.anchor = Some(position);
        }
        state.focus = Some(position);
        let anchor = state.anchor.unwrap_or(position);
        state.view.select(anchor, position);
        refresh(&ui, &mut state);
    });

    // Debug aid: match the old app's editor pane size ("771x661") for side-by-side checks.
    if let Some((w, h)) = std::env::var("MDNOTE_BLITZ_AREA")
        .ok()
        .and_then(|v| v.split_once('x').map(|(w, h)| (w.parse::<f32>(), h.parse::<f32>())))
        .and_then(|(w, h)| Some((w.ok()?, h.ok()?)))
    {
        ui.window()
            .set_size(slint::LogicalSize::new(w, h + 33.));
    }

    // Loaded images (from the loader thread) repaint the page.
    let weak = ui.as_weak();
    let data = state.clone();
    crate::image_net::RedrawShell::set_handler(move || {
        if let (Some(ui), Ok(mut state)) = (weak.upgrade(), data.try_borrow_mut()) {
            refresh(&ui, &mut state);
        }
    });

    let weak = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_resized();
        }
    });
    // A DPI change keeps the logical size, so `resized` does not fire; re-layout on scale change.
    let weak = ui.as_weak();
    let last_scale = std::cell::Cell::new(0.0f32);
    let scale_timer = slint::Timer::default();
    scale_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(250),
        move || {
            if let Some(ui) = weak.upgrade() {
                let scale = ui.window().scale_factor();
                if scale != last_scale.replace(scale) {
                    ui.invoke_resized();
                }
            }
        },
    );
    ui.run()?;
    Ok(())
}
