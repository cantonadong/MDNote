//! `--blitz` entry: validates Blitz rendering, hit testing, selection and caret placement inside
//! Slint before the editing core is moved onto it. Read-only: nothing here writes the note.

use crate::{
    BlitzWindow,
    blitz_view::{BlitzView, ScrollbarPart},
    document::Document,
    storage,
};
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
    /// The editor pane scrollbar part being pressed, with the pointer y and scroll offset at
    /// press time (thumb drags are relative to them).
    bar_press: Option<(ScrollbarPart, f32, f32)>,
    pointer: (f32, f32),
    /// Chromium's press-and-hold auto-repeat for arrows and track (250 ms, then every 50 ms).
    repeat: slint::Timer,
}

/// One arrow/track step for a press on `part`; track paging only continues while the pointer
/// is still over the same side of the thumb (Chromium stops once the thumb reaches it).
fn bar_step(state: &mut State, part: ScrollbarPart) -> bool {
    let (x, y) = state.pointer;
    if state.view.scrollbar_part(x, y) != Some(part) {
        return false;
    }
    let delta = match part {
        ScrollbarPart::BackButton => -BlitzView::LINE_STEP,
        ScrollbarPart::ForwardButton => BlitzView::LINE_STEP,
        ScrollbarPart::BackTrack => -state.view.page_step(),
        ScrollbarPart::ForwardTrack => state.view.page_step(),
        ScrollbarPart::Thumb => return false,
    };
    let before = state.view.scroll_y();
    state.view.scroll_by(delta);
    state.view.scroll_y() != before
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
        bar_press: None,
        pointer: (0., 0.),
        repeat: slint::Timer::default(),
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
    let data_for_repeat = state.clone();
    ui.on_pointer(move |x, y, kind, shift| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = data.borrow_mut();
        state.pointer = (x, y);
        if let Ok(path) = std::env::var("MDNOTE_DEBUG_POINTER") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{kind} {x} {y} {:?}", state.view.scrollbar_part(x, y));
            }
        }

        // Editor pane scrollbar: press, drag, release and hover.
        if let Some((part, start_y, start_scroll)) = state.bar_press {
            match kind {
                1 if part == ScrollbarPart::Thumb => {
                    state.view.drag_thumb(start_scroll, y - start_y);
                    refresh(&ui, &mut state);
                }
                2 => {
                    state.bar_press = None;
                    state.repeat.stop();
                    // Released over a part: it shows the hover colour again.
                    let hover = state.view.scrollbar_part(x, y);
                    state.view.set_scrollbar_hover(hover);
                    refresh(&ui, &mut state);
                }
                _ => {}
            }
            return;
        }
        let part = state.view.scrollbar_part(x, y);
        if kind == 0 {
            if let Some(part) = part {
                state.bar_press = Some((part, y, state.view.scroll_y()));
                // Pressed parts show the normal colour (measured in WebView2).
                state.view.set_scrollbar_hover(None);
                if part != ScrollbarPart::Thumb {
                    bar_step(&mut state, part);
                    let weak = ui.as_weak();
                    let data = data_for_repeat.clone();
                    let first = std::time::Duration::from_millis(250);
                    state.repeat.start(slint::TimerMode::SingleShot, first, move || {
                        let weak = weak.clone();
                        let data2 = data.clone();
                        // Re-arm as a repeating 50 ms timer for the rest of the hold.
                        if let Ok(s) = data.try_borrow_mut() {
                            s.repeat.start(
                                slint::TimerMode::Repeated,
                                std::time::Duration::from_millis(50),
                                move || {
                                    let (Some(ui), Ok(mut s)) =
                                        (weak.upgrade(), data2.try_borrow_mut())
                                    else {
                                        return;
                                    };
                                    if let Some((part, _, _)) = s.bar_press {
                                        if bar_step(&mut s, part) {
                                            refresh(&ui, &mut s);
                                        }
                                    }
                                },
                            );
                        }
                    });
                }
                refresh(&ui, &mut state);
                return;
            }
        }
        if kind == 3 || kind == 4 {
            let part = if kind == 4 { None } else { part };
            ui.set_over_bar(part.is_some());
            if state.view.set_scrollbar_hover(part) {
                refresh(&ui, &mut state);
            }
            return;
        }
        if part.is_some() && !state.dragging {
            return;
        }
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
