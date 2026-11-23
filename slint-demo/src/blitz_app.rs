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
}

fn refresh(ui: &BlitzWindow, state: &mut State) {
    let started = Instant::now();
    let frame = state.view.render();
    let elapsed = started.elapsed();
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
    let body: String = document.sections.iter().map(|s| s.markup()).collect();
    let state = Rc::new(RefCell::new(State {
        view: BlitzView::new(&body),
        anchor: None,
        focus: None,
        dragging: false,
        label: path.display().to_string(),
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

    let weak = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_resized();
        }
    });
    ui.run()?;
    Ok(())
}
