//! `--blitz` entry: validates Blitz rendering, hit testing, selection and caret placement inside
//! Slint before the editing core is moved onto it. Read-only: nothing here writes the note.

use crate::{
    BlitzWindow,
    blitz_view::{BarHit, BlitzView, ScrollbarPart},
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
    /// The scrollbar part being pressed (editor pane or in-document).
    bar_press: Option<BarPress>,
    pointer: (f32, f32),
    /// Chromium's press-and-hold auto-repeat for arrows and track (250 ms, then every 50 ms).
    repeat: slint::Timer,
}

#[derive(Clone, Copy)]
struct BarPress {
    hit: BarHit,
    /// Pointer position along the bar's axis and the scroll offset at press time, and the
    /// content px per pointer px (thumb drags are relative to them).
    start_along: f32,
    start_offset: f32,
    ratio: f32,
}

fn along(hit: BarHit, (x, y): (f32, f32)) -> f32 {
    if hit.target.vertical() { y } else { x }
}

/// One arrow/track step for a press on `hit`; it only continues while the pointer is still
/// over the same part (track paging stops once the thumb reaches the pointer, as in Chromium).
fn bar_step(state: &mut State, hit: BarHit) -> bool {
    let (x, y) = state.pointer;
    if state.view.bar_at(x, y) != Some(hit) {
        return false;
    }
    let delta = match hit.part {
        ScrollbarPart::BackButton => -BlitzView::LINE_STEP,
        ScrollbarPart::ForwardButton => BlitzView::LINE_STEP,
        ScrollbarPart::BackTrack => -state.view.page_step(hit.target),
        ScrollbarPart::ForwardTrack => state.view.page_step(hit.target),
        ScrollbarPart::Thumb => return false,
    };
    state.view.scroll_bar_by(hit.target, delta)
}

/// Pointer over a bar: arrow cursor and hover state.
fn hover_bar(ui: &BlitzWindow, state: &mut State, hit: Option<BarHit>) -> bool {
    ui.set_over_bar(hit.is_some());
    state.view.set_bar_state(hit, None)
}

/// Runs scripted input step `i` after `delay_ms`, through the same callbacks as real input.
/// Steps (logical px): `move|down|drag|up X Y`, `leave`, `wheel X Y DX DY`, `wait MS`,
/// `dump PATH` (last frame as raw RGBA), `quit`. Steps are 100 ms apart unless `wait`ed.
fn run_script(
    weak: slint::Weak<BlitzWindow>,
    state: Rc<RefCell<State>>,
    steps: Rc<Vec<String>>,
    i: usize,
    delay_ms: u64,
) {
    slint::Timer::single_shot(std::time::Duration::from_millis(delay_ms), move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(step) = steps.get(i) else { return };
        let words: Vec<&str> = step.split_whitespace().collect();
        let num = |k: usize| words.get(k).and_then(|w| w.parse::<f32>().ok()).unwrap_or(0.);
        let mut next = 100;
        match words.first().copied() {
            Some("move") => ui.invoke_pointer(num(1), num(2), 3, false),
            Some("down") => ui.invoke_pointer(num(1), num(2), 0, false),
            Some("drag") => ui.invoke_pointer(num(1), num(2), 1, false),
            Some("up") => ui.invoke_pointer(num(1), num(2), 2, false),
            Some("leave") => ui.invoke_pointer(-1., -1., 4, false),
            Some("wheel") => ui.invoke_scrolled(num(1), num(2), num(3), num(4)),
            Some("wait") => next = num(1) as u64,
            Some("dump") => {
                if let (Some(path), Ok(state)) = (words.get(1), state.try_borrow()) {
                    state.view.dump_frame(path);
                }
                next = 0;
            }
            Some("quit") => {
                let _ = slint::quit_event_loop();
                return;
            }
            _ => {}
        }
        run_script(weak, state, steps, i + 1, next);
    });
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
    ui.on_scrolled(move |x, y, dx, dy| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = data.borrow_mut();
        if state.view.wheel(x, y, dx, dy) {
            // Content moved under the pointer: re-hit the bars.
            if state.bar_press.is_none() {
                let hit = state.view.bar_at(x, y);
                hover_bar(&ui, &mut state, hit);
            }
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
                let _ = writeln!(f, "{kind} {x} {y} {:?}", state.view.bar_at(x, y));
            }
        }

        // Scrollbars (editor pane and in-document): press, drag, release and hover.
        if let Some(press) = state.bar_press {
            match kind {
                1 if press.hit.part == ScrollbarPart::Thumb => {
                    let target = press.start_offset
                        + (along(press.hit, (x, y)) - press.start_along) * press.ratio;
                    let current = state.view.bar_offset(press.hit.target);
                    if state.view.scroll_bar_by(press.hit.target, target - current) {
                        refresh(&ui, &mut state);
                    }
                }
                2 => {
                    state.bar_press = None;
                    state.repeat.stop();
                    // Released over a part: it shows the hover colour again.
                    let hit = state.view.bar_at(x, y);
                    hover_bar(&ui, &mut state, hit);
                    refresh(&ui, &mut state);
                }
                _ => {}
            }
            return;
        }
        let hit = state.view.bar_at(x, y);
        if kind == 0 {
            if let Some(hit) = hit {
                state.bar_press = Some(BarPress {
                    hit,
                    start_along: along(hit, (x, y)),
                    start_offset: state.view.bar_offset(hit.target),
                    ratio: state.view.drag_ratio(hit.target),
                });
                // The pressed part alone is active (hover colour; arrows also shrink).
                state.view.set_bar_state(Some(hit), Some(hit));
                if hit.part != ScrollbarPart::Thumb {
                    bar_step(&mut state, hit);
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
                                    if let Some(press) = s.bar_press {
                                        if bar_step(&mut s, press.hit) {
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
            let hit = if kind == 4 { None } else { hit };
            if hover_bar(&ui, &mut state, hit) {
                refresh(&ui, &mut state);
            }
            return;
        }
        if hit.is_some() && !state.dragging {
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

    // Debug aids for checks that must not depend on (or disturb) the real mouse: put the
    // window somewhere (MDNOTE_BLITZ_POS="x,y", physical px, e.g. off-screen) and drive it
    // with scripted input (MDNOTE_BLITZ_SCRIPT, see `run_script`).
    if let Some((x, y)) = std::env::var("MDNOTE_BLITZ_POS").ok().and_then(|v| {
        let (x, y) = v.split_once(',')?;
        Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
    }) {
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    if let Ok(script) = std::env::var("MDNOTE_BLITZ_SCRIPT") {
        let steps: Rc<Vec<String>> = Rc::new(
            script
                .split(';')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        );
        run_script(ui.as_weak(), state.clone(), steps, 0, 500);
    }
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
