use crate::{
    CachedText, Demo, Layout, Paint, TextEngine, TextFrame,
    document::{Document, Position, RichText, Selection, Style, next_grapheme, previous_grapheme},
    storage,
};
use slint::{
    ComponentHandle, ModelRc, VecModel,
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            self,
            event::{Ime, WindowEvent},
            keyboard::{Key, ModifiersState, NamedKey},
        },
    },
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

struct App {
    document: Document,
    path: PathBuf,
    width: f32,
    closed: HashSet<String>,
    actions: Vec<String>,
    frames: Vec<TextFrame>,
    order: Vec<String>,
    typing_style: Option<Style>,
    cache: HashMap<String, CachedText>,
    engine: TextEngine,
    modifiers: ModifiersState,
    composition: Option<String>,
    dragging: bool,
    pending_path: Option<String>,
    clipboard: Option<arboard::Clipboard>,
}

fn render(ui: &Demo, state: &mut App) {
    let outer = state.width.clamp(400., 1000.);
    let width = outer - 128.;
    let left = ((state.width - outer) / 2.).max(0.) + 64.;
    let preview = state.composition.as_ref().map(|text| {
        let mut edits = state.document.edits.clone();
        if let Some((changes, _)) = replacement(state, text) {
            for (key, value) in changes {
                edits.insert(key, value);
            }
        }
        edits
    });
    let mut layout = Layout {
        ui,
        paints: Vec::new(),
        closed: &state.closed,
        actions: Vec::new(),
        max_x: state.width,
        section: 0,
        next_key: None,
        originals: &mut state.document.originals,
        edits: preview.as_ref().unwrap_or(&state.document.edits),
        engine: &state.engine,
        cache: &mut state.cache,
        frames: Vec::new(),
        scale: ui.window().scale_factor(),
        error: None,
        visible_top: -ui.get_scroll_y() - 256.,
        visible_bottom: -ui.get_scroll_y() + ui.get_editor_height().max(600.) + 256.,
        used_keys: HashSet::new(),
    };
    let mut bottom = 56.;
    let mut previous_margin = 0_f32;
    for (index, section) in state.document.sections.iter().enumerate() {
        let elements: Vec<_> = section
            .html
            .root_element()
            .children()
            .filter_map(scraper::ElementRef::wrap)
            .collect();
        let margins = |element: scraper::ElementRef<'_>| -> (f32, f32) {
            match element.value().name() {
                "h1" => (36.48, 9.12),
                "h2" => (26.4, 7.2),
                "h3" => (20., 6.),
                "h4" | "h5" | "h6" => (16.8, 5.04),
                "p" | "details" | "a" => (6.4, 6.4),
                "ul" | "ol" => (4.8, 4.8),
                "pre" | "table" | "div" | "blockquote" => (9.6, 9.6),
                _ => (0., 0.),
            }
        };
        if let Some(first) = elements.first() {
            bottom -= previous_margin.min(margins(*first).0);
        }
        layout.section = index;
        bottom = layout.children(
            section.html.root_element(),
            left,
            bottom,
            width,
            &Style::default(),
        );
        if let Some(last) = elements.last() {
            previous_margin = margins(*last).1;
        }
    }
    let used = std::mem::take(&mut layout.used_keys);
    layout.cache.retain(|key, _| used.contains(key));
    state.actions = layout.actions;
    state.frames = layout.frames;
    if state.composition.is_none() {
        state.order = state.frames.iter().map(|f| f.key.clone()).collect();
    }
    let error = layout.error;
    ui.set_document_height(bottom + 240.);
    ui.set_document_width(layout.max_x);
    ui.set_paints(ModelRc::new(VecModel::from(layout.paints)));
    let title = state.path.file_stem().unwrap_or_default().to_string_lossy();
    ui.set_window_title(
        format!(
            "{}{} · MDNote · 原生重写开发版",
            if state.document.dirty() { "● " } else { "" },
            title
        )
        .into(),
    );
    ui.set_status(
        error
            .map(|e| format!("文本绘制失败：{e}"))
            .unwrap_or_else(|| {
                format!(
                    "{} · {} · Ctrl+S 保存 · 原生编辑内核开发中",
                    state.path.display(),
                    if state.document.dirty() {
                        "未保存"
                    } else {
                        "已保存"
                    }
                )
            })
            .into(),
    );
    selection(ui, state);
}

fn ordered_selection(state: &App) -> Option<(usize, usize, usize, usize)> {
    let selected = &state.document.selection;
    let anchor = state
        .order
        .iter()
        .position(|key| key == &selected.anchor.key)?;
    let focus = state
        .order
        .iter()
        .position(|key| key == &selected.focus.key)?;
    if (anchor, selected.anchor.offset) <= (focus, selected.focus.offset) {
        Some((anchor, focus, selected.anchor.offset, selected.focus.offset))
    } else {
        Some((focus, anchor, selected.focus.offset, selected.anchor.offset))
    }
}

fn replacement(state: &App, text: &str) -> Option<(Vec<(String, RichText)>, Selection)> {
    let (start, end, from, to) = ordered_selection(state)?;
    let key = state.order[start].clone();
    let first = state.document.rich(&key)?;
    let last = state.document.rich(&state.order[end])?;
    let mut result = first.slice(0..from);
    let mut style = state
        .typing_style
        .clone()
        .unwrap_or_else(|| first.style_at(from));
    style.atom = None;
    result.push(text.into(), style);
    for (text, style) in last.slice(to..last.len()).0 {
        result.push(text, style);
    }
    if result.0.is_empty() {
        result.0.push((String::new(), first.style_at(from)));
    }
    let mut changes = vec![(key.clone(), result)];
    for key in &state.order[start + 1..end + 1] {
        changes.push((key.clone(), RichText(Vec::new(), true)));
    }
    Some((changes, Selection::caret(key, from + text.len())))
}

fn selection(ui: &Demo, state: &App) {
    let selected = &state.document.selection;
    let focus = state
        .composition
        .as_ref()
        .and_then(|text| replacement(state, text).map(|(_, s)| s.focus))
        .unwrap_or_else(|| selected.focus.clone());
    let range = ordered_selection(state);
    let mut paints = Vec::new();
    let mut caret = None;
    for frame in &state.frames {
        if frame.key == focus.key {
            let r = frame.layout.caret(focus.offset.min(frame.rich.len()));
            caret = Some((frame.x + r.x, frame.y + r.y, r.height));
        }
        if state.composition.is_none() {
            if let (Some((start, end, from, to)), Some(index)) =
                (range, state.order.iter().position(|key| key == &frame.key))
            {
                if index >= start && index <= end {
                    for r in frame.layout.selection(
                        if index == start { from } else { 0 },
                        if index == end { to } else { frame.rich.len() },
                    ) {
                        paints.push(Paint {
                            x: frame.x + r.x,
                            y: frame.y + r.y,
                            w: r.width,
                            h: r.height,
                            action: -1,
                            ..Default::default()
                        });
                    }
                }
            }
        }
    }
    ui.set_selection_paints(ModelRc::new(VecModel::from(paints)));
    ui.set_has_caret(caret.is_some() && (selected.collapsed() || state.composition.is_some()));
    if let Some((x, y, height)) = caret {
        ui.set_caret_x(x);
        ui.set_caret_y(y);
        ui.set_caret_height(height);
        ui.set_blink(true);
        ui.window().with_winit_window(|window| {
            window.set_ime_allowed(ui.get_editor_focused());
            window.set_ime_cursor_area(
                winit::dpi::LogicalPosition::new(
                    x + ui.get_scroll_x(),
                    y + ui.get_scroll_y() + 59.,
                ),
                winit::dpi::LogicalSize::new(2., height),
            );
        });
    }
}

fn insert(state: &mut App, text: &str, merge: bool) {
    if let Some((changes, after)) = replacement(state, text) {
        state.document.change_many(changes, after, merge);
    }
}

fn move_cursor(state: &mut App, key: NamedKey, shift: bool) {
    state.typing_style = None;
    if !shift
        && !state.document.selection.collapsed()
        && matches!(key, NamedKey::ArrowLeft | NamedKey::ArrowRight)
    {
        if let Some((start, end, from, to)) = ordered_selection(state) {
            state.document.selection = if key == NamedKey::ArrowLeft {
                Selection::caret(state.order[start].clone(), from)
            } else {
                Selection::caret(state.order[end].clone(), to)
            };
            return;
        }
    }
    let current = state.document.selection.focus.clone();
    let Some(index) = state
        .frames
        .iter()
        .position(|frame| frame.key == current.key)
    else {
        return;
    };
    let frame = &state.frames[index];
    let text = frame.rich.text();
    let mut next = current.clone();
    match key {
        NamedKey::ArrowLeft => {
            if current.offset > 0 {
                next.offset = previous_grapheme(&text, current.offset);
            } else if index > 0 {
                next = Position {
                    key: state.frames[index - 1].key.clone(),
                    offset: state.frames[index - 1].rich.len(),
                };
            }
        }
        NamedKey::ArrowRight => {
            if current.offset < text.len() {
                next.offset = next_grapheme(&text, current.offset);
            } else if index + 1 < state.frames.len() {
                next = Position {
                    key: state.frames[index + 1].key.clone(),
                    offset: 0,
                };
            }
        }
        NamedKey::ArrowUp | NamedKey::ArrowDown => {
            let caret = frame.layout.caret(current.offset);
            let target_y = frame.y
                + caret.y
                + if key == NamedKey::ArrowUp {
                    -caret.height * 0.5
                } else {
                    caret.height * 1.5
                };
            if let Some(target) = state.frames.iter().min_by(|a, b| {
                let distance = |f: &&TextFrame| {
                    let dy = if target_y < f.y {
                        f.y - target_y
                    } else if target_y > f.y + f.layout.height {
                        target_y - f.y - f.layout.height
                    } else {
                        0.
                    };
                    dy + (f.x - frame.x).abs() * 0.01
                };
                distance(&a).total_cmp(&distance(&b))
            }) {
                next = Position {
                    key: target.key.clone(),
                    offset: target
                        .layout
                        .hit(frame.x + caret.x - target.x, target_y - target.y),
                };
            }
        }
        NamedKey::Home => {
            let caret = frame.layout.caret(current.offset);
            next.offset = frame.layout.hit(0., caret.y + caret.height / 2.);
        }
        NamedKey::End => {
            let caret = frame.layout.caret(current.offset);
            next.offset = frame
                .layout
                .hit(frame.layout.width, caret.y + caret.height / 2.);
        }
        _ => {}
    }
    if !shift {
        state.document.selection.anchor = next.clone();
    }
    state.document.selection.focus = next;
}

fn command(ui: &Demo, state: &mut App, command: &str) {
    state.composition = None;
    match command {
        "undo" => state.document.undo(),
        "redo" => state.document.redo(),
        "save" => {
            let result = state.document.serialize().and_then(|content| {
                storage::save(&state.path, &content, &state.document.saved)
                    .map(|path| (content, path))
                    .map_err(|e| e.to_string())
            });
            match result {
                Ok((content, path)) => {
                    state.document.mark_saved(content);
                    state.path = path;
                    ui.set_file_path(state.path.to_string_lossy().as_ref().into());
                }
                Err(error) => {
                    ui.set_status(format!("保存失败，修改仍保留：{error}").into());
                    return;
                }
            }
        }
        "select-all" => {
            if let (Some(first), Some(last)) = (state.order.first(), state.order.last()) {
                state.document.selection = Selection {
                    anchor: Position {
                        key: first.clone(),
                        offset: 0,
                    },
                    focus: Position {
                        key: last.clone(),
                        offset: state.document.rich(last).map_or(0, RichText::len),
                    },
                };
            }
        }
        "copy" | "cut" => {
            if let Some((start, end, from, to)) = ordered_selection(state) {
                let mut parts = Vec::new();
                for (index, key) in state.order.iter().enumerate().take(end + 1).skip(start) {
                    if let Some(rich) = state.document.rich(key) {
                        parts.push(
                            rich.slice(
                                if index == start { from } else { 0 }..if index == end {
                                    to
                                } else {
                                    rich.len()
                                },
                            )
                            .text()
                            .replace('\u{2029}', "\n\n"),
                        );
                    }
                }
                let copied = state
                    .clipboard
                    .as_mut()
                    .is_some_and(|c| c.set_text(parts.join("\n\n")).is_ok());
                if copied && command == "cut" {
                    insert(state, "", false);
                }
            }
        }
        "paste" => {
            if let Some(text) = state.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
                let normalized = text.replace("\r\n", "\n");
                let code = state
                    .document
                    .rich(&state.document.selection.focus.key)
                    .is_some_and(|r| r.style_at(state.document.selection.focus.offset).mono);
                insert(
                    state,
                    &if code {
                        normalized
                    } else {
                        normalized.replace('\n', "\u{2029}")
                    },
                    false,
                );
            }
        }
        "bold" | "italic" | "underline" | "strike" | "wavy" | "dots" | "clear" => {
            let selected = state.document.selection.clone();
            if selected.collapsed() {
                if let Some(rich) = state.document.rich(&selected.focus.key) {
                    let style = state
                        .typing_style
                        .clone()
                        .unwrap_or_else(|| rich.style_at(selected.focus.offset));
                    state.typing_style = Some(
                        RichText(vec![("x".into(), style)], false)
                            .format(0..1, command)
                            .style_at(0),
                    );
                }
            } else if let Some((start, end, from, to)) = ordered_selection(state) {
                let mut combined = RichText::default();
                let mut ranges = Vec::new();
                for (index, key) in state.order.iter().enumerate().take(end + 1).skip(start) {
                    if let Some(rich) = state.document.rich(key) {
                        let range = if index == start { from } else { 0 }..if index == end {
                            to
                        } else {
                            rich.len()
                        };
                        let offset = combined.len();
                        for (text, style) in rich.slice(range.clone()).0 {
                            combined.push(text, style);
                        }
                        ranges.push((key.clone(), rich.clone(), range, offset..combined.len()));
                    }
                }
                let formatted = combined.format(0..combined.len(), command);
                let updates = ranges
                    .into_iter()
                    .map(|(key, rich, range, offsets)| {
                        let mut result = rich.slice(0..range.start);
                        for (text, style) in formatted.slice(offsets).0 {
                            result.push(text, style);
                        }
                        for (text, style) in rich.slice(range.end..rich.len()).0 {
                            result.push(text, style);
                        }
                        (key, result)
                    })
                    .collect();
                state.document.change_many(updates, selected, false);
                state.typing_style = None;
            }
        }
        _ => {}
    }
    render(ui, state);
    ui.invoke_ensure_caret();
}

fn load(ui: &Demo, state: &mut App, path: &str) {
    if state.document.dirty() {
        state.pending_path = Some(path.into());
        ui.set_confirm_message("当前笔记有未保存修改。是否保存后打开其他文件？".into());
        ui.set_confirm_visible(true);
        return;
    }
    open(ui, state, path);
}

fn open(ui: &Demo, state: &mut App, path: &str) {
    match storage::read(Path::new(path)) {
        Ok(content) => {
            state.document = Document::parse(content);
            state.path = path.into();
            state.cache.clear();
            state.closed.clear();
            state.composition = None;
            render(ui, state);
        }
        Err(error) => ui.set_status(format!("读取失败，当前笔记仍保留：{error}").into()),
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .select()?;
    let ui = Demo::new()?;
    let path = if let Some(path) = std::env::args().nth(1) {
        PathBuf::from(path)
    } else {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../build/slint-workspace");
        std::fs::create_dir_all(&directory)?;
        let path = directory.join("format.md");
        if !path.exists() {
            std::fs::copy("D:/MDNote/format.md", &path)?;
        }
        path
    };
    let state = Rc::new(RefCell::new(App {
        document: Document::parse(String::new()),
        path: path.clone(),
        width: 1000.,
        closed: HashSet::new(),
        actions: Vec::new(),
        frames: Vec::new(),
        order: Vec::new(),
        typing_style: None,
        cache: HashMap::new(),
        engine: TextEngine::new()?,
        modifiers: ModifiersState::default(),
        composition: None,
        dragging: false,
        pending_path: None,
        clipboard: arboard::Clipboard::new().ok(),
    }));
    ui.set_file_path(path.to_string_lossy().as_ref().into());
    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_load_file(move |path| {
        if let Some(ui) = weak.upgrade() {
            load(&ui, &mut data.borrow_mut(), &path);
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_layout_document(move |width| {
        if width < 400. {
            return;
        }
        let Ok(mut state) = data.try_borrow_mut() else {
            return;
        };
        if (state.width - width).abs() < 1. {
            return;
        }
        state.width = width;
        if let Some(ui) = weak.upgrade() {
            render(&ui, &mut state);
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_viewport_changed(move || {
        let weak = weak.clone();
        let data = data.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let (Some(ui), Ok(mut state)) = (weak.upgrade(), data.try_borrow_mut()) {
                render(&ui, &mut state);
            }
        });
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_activate(move |index| {
        let mut state = data.borrow_mut();
        if let Some(key) = state.actions.get(index as usize).cloned() {
            if !state.closed.remove(&key) {
                state.closed.insert(key);
            }
            if let Some(ui) = weak.upgrade() {
                render(&ui, &mut state);
            }
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_command(move |name| {
        if let Some(ui) = weak.upgrade() {
            command(&ui, &mut data.borrow_mut(), &name);
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_confirm_action(move |action| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut state = data.borrow_mut();
        if action == 0 {
            ui.set_confirm_visible(false);
            state.pending_path = None;
            return;
        }
        if action == 1 {
            command(&ui, &mut state, "save");
            if state.document.dirty() {
                ui.set_confirm_message(ui.get_status());
                return;
            }
        }
        ui.set_confirm_visible(false);
        if let Some(path) = state.pending_path.take() {
            open(&ui, &mut state, &path);
        } else {
            let _ = ui.hide();
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_pointer(move |x, y, kind, shift| {
        let mut state = data.borrow_mut();
        if kind == 2 {
            state.dragging = false;
            return;
        }
        if kind == 1 && !state.dragging {
            return;
        }
        if kind == 0 {
            state.dragging = true;
            state.typing_style = None;
            if state.composition.take().is_some() {
                if let Some(ui) = weak.upgrade() {
                    render(&ui, &mut state);
                }
            }
        }
        let target = state
            .frames
            .iter()
            .min_by(|a, b| {
                let distance = |f: &&TextFrame| {
                    let dx = if x < f.x {
                        f.x - x
                    } else if x > f.x + f.layout.width {
                        x - f.x - f.layout.width
                    } else {
                        0.
                    };
                    let dy = if y < f.y {
                        f.y - y
                    } else if y > f.y + f.layout.height {
                        y - f.y - f.layout.height
                    } else {
                        0.
                    };
                    dy * dy + dx * dx
                };
                distance(&a).total_cmp(&distance(&b))
            })
            .map(|f| Position {
                key: f.key.clone(),
                offset: f.layout.hit(x - f.x, y - f.y),
            });
        if let Some(position) = target {
            if kind == 0 && (!shift || !state.order.contains(&state.document.selection.anchor.key))
            {
                state.document.selection.anchor = position.clone();
            }
            state.document.selection.focus = position;
            if let Some(ui) = weak.upgrade() {
                selection(&ui, &state);
            }
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.window().on_winit_window_event(move |_, event| {
        let Some(ui) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        let Ok(mut state) = data.try_borrow_mut() else {
            return EventResult::Propagate;
        };
        if ui.get_confirm_visible()
            && matches!(
                event,
                WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_)
            )
        {
            return EventResult::Propagate;
        }
        match event {
            WindowEvent::ModifiersChanged(modifiers) => state.modifiers = modifiers.state(),
            WindowEvent::CloseRequested if state.document.dirty() => {
                state.pending_path = None;
                ui.set_confirm_message("笔记有未保存修改。是否保存后关闭？".into());
                ui.set_confirm_visible(true);
                return EventResult::PreventDefault;
            }
            WindowEvent::Focused(false) => {
                state.dragging = false;
                if state.composition.take().is_some() {
                    render(&ui, &mut state);
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                state.cache.clear();
                let weak = weak.clone();
                let data = data.clone();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    if let (Some(ui), Ok(mut state)) = (weak.upgrade(), data.try_borrow_mut()) {
                        render(&ui, &mut state);
                    }
                });
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) if ui.get_editor_focused() => {
                state.composition = if text.is_empty() {
                    None
                } else {
                    Some(text.clone())
                };
                render(&ui, &mut state);
                return EventResult::PreventDefault;
            }
            WindowEvent::Ime(Ime::Commit(text)) if ui.get_editor_focused() => {
                state.composition = None;
                insert(&mut state, text, false);
                render(&ui, &mut state);
                ui.invoke_ensure_caret();
                return EventResult::PreventDefault;
            }
            WindowEvent::KeyboardInput { event, .. }
                if ui.get_editor_focused() && event.state.is_pressed() =>
            {
                let ctrl = state.modifiers.control_key();
                let shift = state.modifiers.shift_key();
                if ctrl {
                    if let Key::Character(letter) = &event.logical_key {
                        let name = match letter.to_lowercase().as_str() {
                            "s" => "save",
                            "z" => {
                                if shift {
                                    "redo"
                                } else {
                                    "undo"
                                }
                            }
                            "y" => "redo",
                            "b" => "bold",
                            "i" => "italic",
                            "u" => "underline",
                            "a" => "select-all",
                            "c" => "copy",
                            "x" => "cut",
                            "v" => "paste",
                            _ => "",
                        };
                        if !name.is_empty() {
                            command(&ui, &mut state, name);
                            return EventResult::PreventDefault;
                        }
                    }
                } else if state.composition.is_none() {
                    match &event.logical_key {
                        Key::Named(NamedKey::Backspace) | Key::Named(NamedKey::Delete) => {
                            let selected = state.document.selection.clone();
                            if selected.collapsed() {
                                if let Some(rich) = state.document.rich(&selected.focus.key) {
                                    let text = rich.text();
                                    let back = event.logical_key == Key::Named(NamedKey::Backspace);
                                    let index = state
                                        .order
                                        .iter()
                                        .position(|key| key == &selected.focus.key);
                                    if back
                                        && selected.focus.offset == 0
                                        && index.is_some_and(|i| i > 0)
                                    {
                                        let previous = state.order[index.unwrap() - 1].clone();
                                        let offset =
                                            state.document.rich(&previous).map_or(0, RichText::len);
                                        state.document.selection.anchor = Position {
                                            key: previous,
                                            offset,
                                        };
                                    } else if !back
                                        && selected.focus.offset == text.len()
                                        && index.is_some_and(|i| i + 1 < state.order.len())
                                    {
                                        state.document.selection.focus = Position {
                                            key: state.order[index.unwrap() + 1].clone(),
                                            offset: 0,
                                        };
                                    } else {
                                        state.document.selection.anchor.offset = if back {
                                            previous_grapheme(&text, selected.focus.offset)
                                        } else {
                                            next_grapheme(&text, selected.focus.offset)
                                        };
                                    }
                                }
                            }
                            insert(&mut state, "", false);
                        }
                        Key::Named(NamedKey::Enter) => {
                            let code = state
                                .document
                                .rich(&state.document.selection.focus.key)
                                .is_some_and(|r| {
                                    r.style_at(state.document.selection.focus.offset).mono
                                });
                            insert(
                                &mut state,
                                if code || shift { "\n" } else { "\u{2029}" },
                                false,
                            );
                        }
                        Key::Named(
                            NamedKey::ArrowLeft
                            | NamedKey::ArrowRight
                            | NamedKey::ArrowUp
                            | NamedKey::ArrowDown
                            | NamedKey::Home
                            | NamedKey::End,
                        ) => {
                            if let Key::Named(key) = event.logical_key {
                                move_cursor(&mut state, key, shift);
                            }
                        }
                        Key::Named(NamedKey::Escape) => {
                            state.composition = None;
                        }
                        _ => {
                            if let Some(text) = &event.text {
                                if !state.modifiers.alt_key() && !text.chars().any(char::is_control)
                                {
                                    insert(&mut state, text, true);
                                }
                            }
                        }
                    }
                    render(&ui, &mut state);
                    ui.invoke_ensure_caret();
                    return EventResult::PreventDefault;
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
    load(
        &ui,
        &mut state.borrow_mut(),
        path.to_string_lossy().as_ref(),
    );
    ui.run()?;
    Ok(())
}
