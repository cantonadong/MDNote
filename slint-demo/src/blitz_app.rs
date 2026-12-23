//! `--blitz` entry: the native editor. Input goes to the block model (blocks.rs); Blitz shows the
//! result. What the model cannot hold is read-only. The rest of the window is in shell.rs.

mod overlay;
mod pictures;
mod shell;
mod spelling;
mod tabling;
mod window;

use crate::{
    BlitzWindow,
    blitz_view::{BarHit, BlitzView, Caret, Control, Hit, Place, ScrollbarPart},
    blocks::{self, BlockId, Document, Kind, Mark, Marks, Picture, Pos, ReadOnly, Revision, Selection, Underline},
    clipboard::{self, Paste, Slice},
    joining::Switch,
    markdown_out,
    typing::Typed,
};
use overlay::{Overlay, Unit};
pub use shell::averaged;
use shell::{Shell, with_app};
use pictures::{Resize, Source};
use spelling::Spelling;
use tabling::Tabling;
pub use window::prepare_update;
use blitz_dom::NodeId;
use mdnote_core::table::Rect;
use slint::{
    ComponentHandle,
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
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

const READ_ONLY: &str = "选区包含暂不支持编辑的内容（只读），未作修改";

/// What a notch of the wheel scrolls by, at the three lines Windows comes with.
const NOTCH: f32 = 100.;

/// One end of a mouse selection.
#[derive(Clone, Copy, PartialEq)]
enum End {
    Text(Pos),
    /// Inside a read-only block: can be selected and copied, not edited.
    ReadOnly(NodeId, usize),
}

/// An input method's pending text. It exists in the view only, never in the model or history.
struct Composition {
    caret: Place,
}

struct State {
    document: Document,
    view: BlitzView,
    shell: Shell,
    over: Overlay,
    /// Set while the selection has an end in read-only content; the model's selection is then
    /// not what is shown.
    foreign: Option<(End, End)>,
    /// The caret belongs to the end of a soft-wrapped line.
    upstream: bool,
    /// Column that up/down aim for, view x.
    goal_x: Option<f32>,
    /// Formatting switched on or off for the next typed text.
    typing: Option<Marks>,
    /// What was typed, right after a shortcut made something else of it, for Backspace.
    literal: Option<Revision>,
    /// The last pair of marks that one was made into: when, where the caret was left, and which.
    paired: Option<(Instant, ((u64, u64), Selection), &'static str)>,
    composition: Option<Composition>,
    dragging: bool,
    modifiers: ModifiersState,
    clipboard: Option<arboard::Clipboard>,
    /// The clipboard's sequence number after the last copy from here, and what was copied.
    copied: Option<(u32, Slice)>,
    notice: Option<String>,
    /// What the next redraw has to do.
    repaint: bool,
    reveal: bool,
    moved: bool,
    ime_allowed: bool,
    timing: Option<Timing>,
    verify: bool,
    dumped: Option<(f32, f32)>,
    /// The scrollbar part being pressed (editor pane or in-document).
    bar_press: Option<BarPress>,
    pointer: (f32, f32),
    /// Chromium's press-and-hold auto-repeat for arrows and track (250 ms, then every 50 ms).
    repeat: slint::Timer,
}

/// Debug figures (MDNOTE_DEBUG_TIMING): milliseconds of the last edit, layout and paint, and
/// every key-to-frame time for the log.
#[derive(Default)]
struct Timing {
    input: Option<Instant>,
    edit: f64,
    layout: f64,
    paint: f64,
    log: Vec<String>,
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
    ui.set_page_cursor(i32::from(hit.is_some()));
    state.view.set_bar_state(hit, None)
}

/// Asks for one repaint. The work happens when the window is redrawn, after all input that is
/// already waiting, so any number of requests in between cost a single frame.
fn refresh(ui: &BlitzWindow, state: &mut State) {
    state.repaint = true;
    ui.window().request_redraw();
}

/// A press beside an open menu closes that and does what it does without one, as in the old app.
fn dismiss(ui: &BlitzWindow) {
    let open = if ui.get_popup_outside() { ui.get_popup() } else { Default::default() };
    if !open.is_empty() {
        ui.set_popup(Default::default());
    }
    ui.set_dismissed(open);
}

/// Only the caret moved; the page stays as painted.
fn refresh_caret(ui: &BlitzWindow, state: &mut State) {
    state.moved = true;
    ui.window().request_redraw();
}

impl State {
    fn place(&self) -> Option<Place> {
        if let Some(composition) = &self.composition {
            return Some(composition.caret);
        }
        let focus = self.document.selection.focus;
        let block = self.document.find(focus.block)?;
        (self.foreign.is_none() && block.editable() && !block.kind.container()).then(|| Place {
            block: focus.block,
            offset: focus.offset.min(block.text.len()),
            upstream: self.upstream,
        })
    }

    /// The rule or picture that is selected.
    fn atom(&self) -> Option<BlockId> {
        let selection = self.document.selection;
        let block = self.document.find(selection.focus.block)?;
        let whole = block.kind.atom() || block.kind.container();
        (selection.collapsed() && self.foreign.is_none() && whole).then_some(block.id)
    }

    /// Paints the current selection. Node ids change with edits, so this follows every one.
    fn show_selection(&mut self) {
        let range = if self.composition.is_some() || self.chosen_rows().is_some() {
            // Chosen rows are marked as such.
            None
        } else if let Some((anchor, focus)) = self.foreign {
            let point = |state: &mut Self, end: End| match end {
                End::ReadOnly(node, offset) => Some((node, offset)),
                End::Text(pos) => {
                    state.view.text_point(pos.block, pos.offset, false)
                }
            };
            point(self, anchor).zip(point(self, focus))
        } else if self.document.selection.collapsed() {
            None
        } else {
            // Blocks without text at the ends have no position; go inwards.
            let span = self.document.span(self.document.selection);
            let start = span.iter().find_map(|(b, from, _)| self.view.text_point(b.id, *from, false));
            let end = span.iter().rev().find_map(|(b, _, to)| self.view.text_point(b.id, *to, true));
            start.zip(end)
        };
        self.view.mark(self.atom().filter(|_| self.composition.is_none()));
        self.view.select(range);
    }

    fn cancel_composition(&mut self) -> bool {
        if self.composition.take().is_none() {
            return false;
        }
        let notes = self.notes();
        self.view.show(&self.document.blocks, notes);
        self.show_selection();
        true
    }

    /// Carries out an edit in the model and the view.
    fn edit(&mut self, revision: Result<Revision, ReadOnly>, merge: bool) -> bool {
        let started = Instant::now();
        let revision = match revision {
            Ok(revision) if self.foreign.is_none() => revision,
            _ => {
                self.notice = Some(READ_ONLY.into());
                return false;
            }
        };
        self.document.commit(revision, merge);
        if std::mem::take(&mut self.over.cleared) {
            self.document.fuse();
        }
        self.changed();
        self.follow();
        if let Some(timing) = &mut self.timing {
            timing.edit = started.elapsed().as_secs_f64() * 1000.;
        }
        true
    }

    fn follow(&mut self) {
        let notes = self.notes();
        self.view.show(&self.document.blocks, notes);
        self.notice = None;
        self.typing = None;
        self.literal = None;
        self.goal_x = None;
        self.upstream = false;
        self.reveal = true;
        self.repaint = true;
        self.show_selection();
        if self.verify {
            self.verify_layout();
        }
    }

    /// Debug aid (MDNOTE_VERIFY_LAYOUT): the page after an edit against one built from scratch.
    fn verify_layout(&mut self) {
        if let Some(message) = self.view.compare(&self.document.blocks) {
            eprintln!("layout mismatch: {message}");
            self.notice = Some(format!("增量排版不一致：{message}"));
        }
    }

    fn marks(&self) -> Marks {
        self.typing.clone().unwrap_or_else(|| self.document.marks_for(self.document.selection))
    }

    /// Text from the keyboard or an input method, with what typing it sets off.
    fn enter_text(&mut self, text: &str, merge: bool) {
        // Some input methods confirm a mark that they have already put in; it is one pair.
        let open = crate::typing::opener(text);
        let now = (self.ticket(), self.document.selection);
        if let Some((when, known, paired)) = self.paired.take().filter(|p| p.1 == now && p.0.elapsed().as_secs() < 5) {
            if open == Some(paired) && self.cells().is_none() {
                return;
            }
            self.paired = Some((when, known, paired));
        }
        self.replace_cells();
        match self.document.typed(self.document.selection, text, &self.marks()) {
            Some(typed) => {
                self.typed(typed);
                self.paired = open.map(|open| (Instant::now(), (self.ticket(), self.document.selection), open));
            }
            None if text == " " && self.autocorrect() => {}
            None => self.insert(text, merge),
        }
    }

    fn typed(&mut self, typed: Typed) {
        if self.edit(Ok(typed.revision), false) {
            self.typing = typed.marks;
            self.literal = typed.literal;
        }
    }

    fn backspace(&mut self) {
        if let Some((first, last)) = self.chosen_rows() {
            return self.delete_rows(first, last);
        }
        // Right after a shortcut, it brings back what was typed.
        if let Some(literal) = self.literal.take() {
            self.document.undo();
            self.edit(Ok(literal), false);
            return;
        }
        let revision = self.document.delete_backward(self.document.selection);
        self.edit(revision, true);
    }

    /// Ctrl+Backspace and Ctrl+Delete: the word beside the caret. Returns whether there is one.
    fn delete_word(&mut self, back: bool) -> bool {
        let selection = self.document.selection;
        let Some(block) = self.document.find(selection.focus.block) else { return false };
        let at = selection.focus.offset;
        let edge = if back { 0 } else { block.text.len() };
        if !selection.collapsed() || self.foreign.is_some() || !block.kind.is_text() || at == edge {
            return false;
        }
        let text = block.text.text();
        let to = if back { crate::words::before(&text, at) } else { crate::words::after(&text, at, false) };
        let word = Selection { anchor: selection.focus, focus: Pos { offset: to, ..selection.focus } };
        self.literal = None;
        let revision = self.document.delete_backward(word);
        self.edit(revision, true);
        true
    }

    fn insert(&mut self, text: &str, merge: bool) {
        let revision = self.document.replace(self.document.selection, text, &self.marks());
        self.edit(revision, merge);
    }

    /// Cuts or, without `copy`, only deletes what is selected.
    fn cut(&mut self) {
        if !self.copy() {
            return;
        }
        if self.cells().is_some() {
            return self.clear_cells();
        }
        match self.chosen_rows() {
            Some((first, last)) => self.delete_rows(first, last),
            None => {
                let revision = self.document.delete_backward(self.document.selection);
                self.edit(revision, false);
            }
        }
    }

    fn copy_and_say(&mut self) {
        if self.copy() {
            let message = self.shell.lang.text("block.copied");
            self.shell.say(message);
        }
    }

    /// Shift+Enter and Ctrl+Enter.
    fn break_line(&mut self) {
        self.replace_cells();
        let typing = self.typing.take();
        let revision = self.document.break_line(self.document.selection);
        if self.edit(revision, false) {
            self.typing = typing;
        }
    }

    fn switch(&mut self, to: Switch) {
        let revision = self.document.switch_block(self.document.selection, to);
        self.edit(revision, false);
    }

    /// Formatting without a mark of its own in the model's list.
    fn toggle_other(&mut self, has: fn(&Marks) -> bool, set: fn(&mut Marks, bool)) {
        let selection = self.document.selection;
        if selection.collapsed() && self.foreign.is_none() && self.cells().is_none() {
            let mut marks = self.marks();
            let on = !has(&marks);
            set(&mut marks, on);
            self.typing = Some(marks);
            return;
        }
        let spans = match self.cell_spans() {
            Some(spans) => spans,
            None => self.document.selected(selection).unwrap_or_default(),
        };
        let all = !spans.is_empty()
            && spans.iter().all(|(id, from, to)| {
                self.document.find(*id).is_some_and(|b| b.text.slice(*from, *to).0.iter().all(|(_, m)| has(m) || m.chip.is_some()))
            });
        let revision = self.document.format_parts(selection, &spans, &|marks| set(marks, !all));
        self.edit(revision, false);
    }

    fn enter(&mut self) {
        self.replace_cells();
        if let Some(typed) = self.document.entered(self.document.selection) {
            return self.typed(typed);
        }
        // Formatting carries on in the new paragraph, links do not.
        let marks = Marks { link: None, ..self.marks() };
        let revision = self.document.split(self.document.selection);
        if self.edit(revision, false) {
            let focus = self.document.selection.focus;
            let empty = self.document.find(focus.block).is_some_and(|b| b.kind == Kind::Paragraph && b.text.is_empty());
            self.typing = (empty && marks != Marks::default()).then_some(marks);
        }
    }

    fn toggle(&mut self, mark: Mark) {
        let selection = self.document.selection;
        if let Some(spans) = self.cell_spans() {
            let revision = self.document.toggle_parts(selection, &spans, mark);
            self.edit(revision, false);
            return;
        }
        if selection.collapsed() && self.foreign.is_none() {
            let mut marks = self.marks();
            if !marks.code {
                marks.set(mark, !marks.has(mark));
                self.typing = Some(marks);
            }
            return;
        }
        let revision = self.document.toggle_mark(selection, mark);
        self.edit(revision, false);
    }

    /// Shows the input method's pending text in place of the selection. The note itself does not
    /// change before the text is final.
    fn compose(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        if text.is_empty() {
            if self.cancel_composition() {
                self.repaint = true;
            }
            return;
        }
        let trial = self.without_cells().filter(|_| self.foreign.is_none());
        let revision = match &trial {
            _ if self.foreign.is_some() => Err(ReadOnly),
            Some(note) => note.replace(note.selection, text, &note.marks_for(note.selection)),
            None => self.document.replace(self.document.selection, text, &self.marks()),
        };
        let Ok(revision) = revision else {
            self.notice = Some(READ_ONLY.into());
            return;
        };
        let caret = revision.after.focus;
        let start = caret.offset.saturating_sub(text.len());
        // The search is behind while composing; only the pending text is marked in its block.
        let mut notes = self.notes();
        notes.insert(caret.block, vec![blocks::Note { from: start, to: caret.offset, class: "mdnote-composing" }]);
        self.view.show(&trial.as_ref().unwrap_or(&self.document).preview(&revision), notes);
        let at = cursor.map_or(text.len(), |c| c.1).min(text.len());
        self.composition = Some(Composition { caret: Place { block: caret.block, offset: start + at, upstream: false } });
        self.show_selection();
        self.reveal = true;
        self.repaint = true;
    }

    /// Moves the caret, or the selection's end with `extend`.
    fn go(&mut self, place: Place, extend: bool) {
        self.leave_cells();
        let pos = Pos { block: place.block, offset: place.offset };
        let atom = self.atom().is_some();
        let selection = &mut self.document.selection;
        let had = !selection.collapsed() || self.foreign.is_some();
        if !extend {
            selection.anchor = pos;
        }
        selection.focus = pos;
        if extend {
            self.document.selection = self.document.settled(self.document.selection);
        }
        self.foreign = None;
        self.upstream = place.upstream;
        self.typing = None;
        self.literal = None;
        self.reveal = true;
        self.moved = true;
        if had || extend || atom || self.atom().is_some() {
            self.repaint = true;
            self.show_selection();
        }
    }

    fn move_caret(&mut self, key: NamedKey, ctrl: bool, extend: bool) {
        let goal = self.goal_x.take();
        let selection = self.document.selection;
        let start = |b: &blocks::Block| Place { block: b.id, offset: 0, upstream: false };
        let end = |b: &blocks::Block| Place { block: b.id, offset: b.text.len(), upstream: false };
        if !extend && !selection.collapsed() && matches!(key, NamedKey::ArrowLeft | NamedKey::ArrowRight) {
            let left = key == NamedKey::ArrowLeft;
            let span = self.document.span(selection);
            let edge = if left { span.first() } else { span.last() };
            if let Some((b, from, to)) = edge.filter(|(b, ..)| b.editable()) {
                let offset = if left { *from } else { *to };
                return self.go(Place { block: b.id, offset, upstream: false }, false);
            }
        }
        let order = blocks::visible(&self.document.blocks);
        if ctrl && matches!(key, NamedKey::Home | NamedKey::End) {
            let target = if key == NamedKey::Home { order.first().map(|b| start(b)) } else { order.last().map(|b| end(b)) };
            return target.into_iter().for_each(|p| self.go(p, extend));
        }
        let Some(index) = order.iter().position(|b| b.id == selection.focus.block) else {
            // From a block that is selected as a whole, to what is before or after it.
            let Some(block) = self.document.find(selection.focus.block) else { return };
            let inside = blocks::leaves_of(block);
            let back = matches!(key, NamedKey::ArrowLeft | NamedKey::ArrowUp | NamedKey::Home | NamedKey::PageUp);
            let edge = if back { inside.first() } else { inside.last() }.and_then(|l| order.iter().position(|b| b.id == l.id));
            let Some(edge) = edge else { return };
            let next = if back { edge.checked_sub(1) } else { Some(edge + 1).filter(|i| *i < order.len()) };
            let place = match next {
                Some(i) if back => end(order[i]),
                Some(i) => start(order[i]),
                None if back => start(order[edge]),
                None => end(order[edge]),
            };
            return self.go(place, false);
        };
        let block = order[index];
        let place = Place {
            block: block.id,
            offset: selection.focus.offset.min(block.text.len()),
            upstream: self.upstream,
        };
        let target = match key {
            NamedKey::ArrowLeft if place.offset > 0 => {
                let step = if ctrl { crate::words::before } else { blocks::previous_grapheme };
                Some(Place { offset: step(&block.text.text(), place.offset), upstream: false, ..place })
            }
            NamedKey::ArrowLeft => index.checked_sub(1).map(|i| end(order[i])),
            NamedKey::ArrowRight if place.offset < block.text.len() => {
                let text = block.text.text();
                let offset = if ctrl {
                    crate::words::after(&text, place.offset, true)
                } else {
                    blocks::next_grapheme(&text, place.offset)
                };
                Some(Place { offset, upstream: false, ..place })
            }
            NamedKey::ArrowRight => order.get(index + 1).map(|b| start(b)),
            NamedKey::Home => self.view.line_edge(place, false),
            NamedKey::End => self.view.line_edge(place, true),
            NamedKey::ArrowUp | NamedKey::ArrowDown => {
                let Some(column) = self.view.column(place) else { return };
                let x = goal.unwrap_or(column);
                self.goal_x = Some(x);
                let up = key == NamedKey::ArrowUp;
                let mut next = self.view.line_move(place, up, x);
                // With Ctrl, on to the next paragraph.
                while ctrl && let Some(at) = next.filter(|n| n.block == place.block && n.offset != place.offset) {
                    let (from, to) = (at.offset.min(place.offset), at.offset.max(place.offset));
                    if block.text.slice(from, to).text().contains('\n') {
                        break;
                    }
                    match self.view.line_move(at, up, x) {
                        Some(further) if further != at => next = Some(further),
                        _ => break,
                    }
                }
                next
            }
            NamedKey::PageUp | NamedKey::PageDown => {
                let Some(caret) = self.view.caret(place) else { return };
                let x = goal.unwrap_or(caret.x);
                self.goal_x = Some(x);
                let page = self.view.page_height() * if key == NamedKey::PageUp { -1. } else { 1. };
                self.view.scroll_by(page);
                self.repaint = true;
                let y = caret.y.clamp(0., self.view.height());
                match self.view.hit(x, y) {
                    Some(Hit::Text(place)) => Some(place),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(place) = target {
            self.go(place, extend);
        }
    }

    fn select_all(&mut self) {
        self.leave_cells();
        self.document.select_all();
        self.over.all = Some(self.document.selection);
        self.foreign = None;
        // A read-only block has no text in the model; alone, it would look like a caret.
        if let [only] = self.document.blocks.as_slice() {
            if !only.editable() {
                let ends = self.view.text_point(only.id, 0, false).zip(self.view.text_point(only.id, 0, true));
                self.foreign = ends.map(|(a, b)| (End::ReadOnly(a.0, a.1), End::ReadOnly(b.0, b.1)));
            }
        }
        self.typing = None;
        self.repaint = true;
        self.moved = true;
        self.show_selection();
    }

    fn copy(&mut self) -> bool {
        if let Some((table, rect)) = self.cells() {
            let clip = self.document.copy_cells(table, rect);
            return clip.is_some() && self.put(clip);
        }
        let clip = match self.chosen_rows() {
            Some((first, last)) => self.document.copy_rows(first, last),
            None if self.foreign.is_none() => self.document.copy(self.document.selection),
            None => None,
        };
        self.put(clip)
    }

    /// Writes to the clipboard: `clip`, or else the text that is shown as selected.
    fn put(&mut self, clip: Option<clipboard::Clip>) -> bool {
        let crlf = |text: &str| text.replace("\r\n", "\n").replace('\n', "\r\n");
        let done = match (&clip, &mut self.clipboard) {
            (Some(clip), Some(board)) => {
                let done = board.set().html(&clip.html, Some(&crlf(&clip.text))).is_ok();
                if done && !clip.table.is_empty() {
                    clipboard::add_old_table(&clip.table);
                }
                done
            }
            (None, Some(board)) => {
                let text = self.view.selected_text();
                if text.is_empty() {
                    return false;
                }
                board.set_text(crlf(&text)).is_ok()
            }
            _ => false,
        };
        self.copied = clip.filter(|_| done).map(|clip| (clipboard_number(), clip.slice));
        self.notice = (!done).then(|| "写入剪贴板失败".into());
        done
    }

    fn paste(&mut self, plain: bool) {
        let marks = self.marks();
        let caret = self.document.find(self.document.selection.focus.block);
        let code = caret.is_some_and(|b| matches!(b.kind, Kind::Code(_)));
        let mut sources = Vec::new();
        let Some(board) = &mut self.clipboard else { return };
        if code {
            // Into code goes the text as it is. (Pictures have none, and go beside it.)
            let text = board.get_text().unwrap_or_default();
            if !text.is_empty() {
                return self.insert(&text.replace("\r\n", "\n").replace('\r', "\n"), false);
            }
        }
        let old = || clipboard::old_table().filter(|_| !plain).map(|html| Paste::Slice(clipboard::parse_html(&html)));
        let paste = match &self.copied {
            Some((number, slice)) if !plain && *number == clipboard_number() => Paste::Slice(slice.clone()),
            _ if let Some(table) = old() => table,
            _ => {
                let text = board.get_text().unwrap_or_default();
                let html = board.get().html().unwrap_or_default();
                let files = board.get().file_list().unwrap_or_default();
                let paths = files.iter().map(|f| f.to_string_lossy().into_owned());
                sources = paths.filter(|f| clipboard::is_picture_path(f)).map(Source::Path).collect();
                if files.is_empty() && clipboard_has_pixels() {
                    sources.extend(board.get_image().ok().map(Source::Pixels));
                }
                clipboard::choose(&text, &html, !sources.is_empty(), plain, &marks)
            }
        };
        let slice = match paste {
            Paste::Slice(slice) => slice,
            Paste::Picture(src) => return self.insert_pictures(vec![Source::Path(src)]),
            Paste::Pictures => return self.insert_pictures(sources),
        };
        if slice.blocks.is_empty() || self.paste_into_cells(&slice) {
            return;
        }
        if self.over.all == Some(self.document.selection) {
            self.replace_cells();
        }
        let target = slice.grid_size().zip(self.document.cell_rect(self.document.selection.focus.block));
        let revision = self.document.paste(self.document.selection, &slice);
        if self.edit(revision, false)
            && let Some(((height, width), (table, at))) = target
        {
            // The cells that were filled are chosen.
            self.choose_rect(table, Rect { top: at.top, left: at.left, bottom: at.top + height, right: at.left + width });
        }
    }

    fn undo(&mut self, redo: bool) {
        self.cancel_composition();
        if if redo { self.document.redo() } else { self.document.undo() } {
            self.foreign = None;
            self.changed();
            self.follow();
        }
    }

    /// How much larger the page is shown than its own coordinates.
    fn zoom(&self) -> f32 {
        self.shell.zoom as f32 / 100.
    }

    /// Tab and Shift+Tab.
    fn indent(&mut self, out: bool) {
        // In a table it goes to the next cell, also from a list.
        let caret = self.document.selection.focus.block;
        if let Some(revision) = self.document.next_cell(caret, out).filter(|_| self.foreign.is_none()) {
            self.edit(Ok(revision), false);
            return;
        }
        match self.document.indent(self.document.selection, out) {
            Ok(None) => {}
            Ok(Some(revision)) => {
                self.edit(Ok(revision), false);
            }
            Err(error) => {
                self.edit(Err(error), false);
            }
        }
    }

    /// A click on something inside a block that is not text.
    fn press(&mut self, control: Control, id: BlockId) {
        let kind = match (control, self.document.find(id).map(|b| &b.kind)) {
            (Control::CheckBox, Some(Kind::Task(checked))) => Kind::Task(!checked),
            (Control::ToggleIcon, Some(Kind::Toggle(open))) => Kind::Toggle(!open),
            _ => return,
        };
        let selection = self.document.selection;
        let foreign = self.foreign.take();
        let revision = self.document.set_kind(id, kind);
        self.edit(revision, false);
        self.document.selection = selection;
        self.foreign = foreign;
        self.reveal = false;
    }
}

/// Changes whenever any program writes to the clipboard.
fn clipboard_number() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// Whether a picture as such is on the clipboard.
fn clipboard_has_pixels() -> bool {
    // CF_DIB and CF_DIBV5.
    [8, 17].iter().any(|format| unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(*format) }.is_ok())
}

/// Handles a pressed key; returns whether the editor used it.
fn key(state: &mut State, logical: &Key, text: Option<&str>) -> bool {
    // While composing, keys belong to the input method.
    if state.composition.is_some() {
        return false;
    }
    let (ctrl, shift, alt) =
        (state.modifiers.control_key(), state.modifiers.shift_key(), state.modifiers.alt_key());
    // The older keys for the clipboard.
    match logical {
        Key::Named(NamedKey::Delete) if shift && !ctrl && !alt => {
            state.cut();
            return true;
        }
        Key::Named(NamedKey::Insert) if ctrl != shift && !alt => {
            if ctrl { state.copy_and_say() } else { state.paste(false) }
            return true;
        }
        _ => {}
    }
    if state.overlay_key(logical) || (shift && !ctrl && !alt && state.cells_from_caret(logical)) {
        return true;
    }
    // Where AltGr types something else with these, that is meant.
    if ctrl && alt && !shift
        && let Key::Character(letter) = logical
    {
        let to = match letter.to_lowercase().as_str() {
            "0" => Some(Switch::Paragraph),
            "c" => Some(Switch::Code),
            digit => digit.parse().ok().filter(|n| (1..=6).contains(n)).map(Switch::Heading),
        };
        if let Some(to) = to {
            state.switch(to);
            return true;
        }
    }
    if ctrl && !alt {
        if let Key::Character(letter) = logical {
            match (letter.to_lowercase().as_str(), shift) {
                ("z", redo) => state.undo(redo),
                ("y", _) => state.undo(true),
                ("b", true) => state.switch(Switch::Quote),
                ("7", true) => state.switch(Switch::Ordered),
                ("8", true) => state.switch(Switch::Bullet),
                ("9", true) => state.switch(Switch::Tasks),
                ("e", false) => state.toggle_other(|m| m.code, |m, on| if on { *m = Marks { code: true, ..Marks::default() } } else { m.code = false }),
                ("b", _) => state.toggle(Mark::Bold),
                ("i", _) => state.toggle(Mark::Italic),
                ("u", _) => state.toggle(Mark::Underline(Underline::Solid)),
                ("a", _) => state.select_all(),
                ("c", _) => state.copy_and_say(),
                ("x", _) => state.cut(),
                ("v", plain) => state.paste(plain),
                _ => return false,
            }
            return true;
        }
    }
    match logical {
        Key::Named(NamedKey::Backspace) if ctrl && !alt && state.delete_word(true) => {}
        Key::Named(NamedKey::Delete) if ctrl && !alt && state.delete_word(false) => {}
        Key::Named(NamedKey::Backspace) => {
            state.backspace();
        }
        Key::Named(NamedKey::Delete) => match state.chosen_rows() {
            Some((first, last)) => state.delete_rows(first, last),
            None => {
                let revision = state.document.delete_forward(state.document.selection);
                state.edit(revision, true);
            }
        },
        Key::Named(NamedKey::Enter) if shift || ctrl => state.break_line(),
        Key::Named(NamedKey::Enter) => state.enter(),
        Key::Named(NamedKey::Tab) if !ctrl && !alt => state.indent(shift),
        Key::Named(
            named @ (NamedKey::ArrowLeft
            | NamedKey::ArrowRight
            | NamedKey::ArrowUp
            | NamedKey::ArrowDown
            | NamedKey::Home
            | NamedKey::End
            | NamedKey::PageUp
            | NamedKey::PageDown),
        ) => state.move_caret(*named, ctrl, shift),
        _ => match text {
            Some(text)
                if ctrl == alt && !state.modifiers.super_key() && !text.is_empty() && !text.chars().any(char::is_control) =>
            {
                state.enter_text(text, true);
            }
            _ => return false,
        },
    }
    true
}

/// Applies pending changes to the window; runs once per redraw.
fn flush(ui: &BlitzWindow, state: &mut State) {
    let (repaint, moved) = (std::mem::take(&mut state.repaint), std::mem::take(&mut state.moved));
    if !repaint && !moved {
        return;
    }
    let started = Instant::now();

    state.view.layout();
    let place = state.place();
    let scrolled = std::mem::take(&mut state.reveal) && place.is_some_and(|p| state.view.reveal(p));
    let laid_out = started.elapsed();
    if repaint || scrolled {
        let frame = state.view.render();
        ui.set_frame(frame);
        ui.set_content_height(state.view.content_height());
        ui.set_scroll_y(state.view.scroll_y());
        debug_output(ui, state);
        if state.view.moving() {
            slint::Timer::single_shot(std::time::Duration::from_millis(15), || with_app(|ui, state| refresh(ui, state)));
        }
    }
    if let Some(timing) = &mut state.timing {
        timing.layout = laid_out.as_secs_f64() * 1000.;
        timing.paint = (started.elapsed() - laid_out).as_secs_f64() * 1000.;
        if let Some(input) = timing.input.take() {
            timing.log.push(format!(
                "{:.3}\t{:.3}\t{:.3}\t{:.3}",
                input.elapsed().as_secs_f64() * 1000.,
                timing.edit,
                timing.layout,
                timing.paint
            ));
        }
    }
    show_caret(ui, state, place);
    state.place_overlays(ui);
    if state.shell_behind() {
        state.show_shell(ui);
    }
    let dirty = state.document.dirty();
    let mut status = state.notice.clone().unwrap_or_else(|| {
        let path = state.shell.path().unwrap_or(Path::new("")).display();
        format!("{path} · {}", if dirty { "未保存" } else { "已保存" })
    });
    if let Some(t) = &state.timing {
        status.push_str(&format!(" · 编辑 {:.1} 排版 {:.1} 绘制 {:.1} ms", t.edit, t.layout, t.paint));
    }
    ui.set_status(status.into());
}

fn show_caret(ui: &BlitzWindow, state: &mut State, place: Option<Place>) {
    let visible = state.composition.is_some() || (state.document.selection.collapsed() && state.cells().is_none());
    let zoom = state.zoom();
    let scale = ui.window().scale_factor();
    let caret = place.and_then(|p| {
        let line = state.view.caret(p)?;
        // Chromium's is as high as the font's letters reach, not as the line.
        let (size, _) = state.view.font(p.block)?;
        let code = state.document.find(p.block).is_some_and(|b| matches!(b.kind, Kind::Code(_)));
        let (up, down) = if code { (0.928, 0.234) } else { (1.0791, 0.251) };
        let device = size * zoom * scale;
        let height = ((device * up).round() + (device * down).round()) / scale;
        let y = line.y * zoom + (line.height * zoom - height) / 2.;
        Some(Caret { x: line.x * zoom, y: (y * scale).round() / scale, height })
    });
    ui.set_has_caret(caret.is_some() && visible);
    if let Some(caret) = &caret {
        ui.set_caret_x(caret.x);
        ui.set_caret_y(caret.y);
        ui.set_caret_height(caret.height);
        ui.invoke_show_caret();
    }
    let allowed = place.is_some() && ui.get_editor_focused();
    ui.window().with_winit_window(|window| {
        if std::mem::replace(&mut state.ime_allowed, allowed) != allowed {
            window.set_ime_allowed(allowed);
        }
        if let Some(caret) = &caret {
            window.set_ime_cursor_area(
                winit::dpi::LogicalPosition::new(caret.x + ui.get_area_x(), caret.y + ui.get_area_y()),
                winit::dpi::LogicalSize::new(2., caret.height),
            );
        }
    });
}

fn debug_output(ui: &BlitzWindow, state: &mut State) {
    if let Ok(path) = std::env::var("MDNOTE_BLITZ_FULL") {
        // Once per scale/content height, not on every frame.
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
}

/// Runs scripted input step `i` after `delay_ms`, through the same code as real input.
/// Steps (logical px): `move|down|drag|up X Y`, `leave`, `wheel X Y DX DY`, `wait MS`,
/// `dump PATH` (last frame as raw RGBA), `quit`; `type TEXT` (one key per character),
/// `key [ctrl+][shift+]NAME`, `preedit TEXT` / `commit TEXT` (input method), `text PATH` (the
/// status line), `times PATH` (key-to-frame log), `do NAME` (a button), `open PATH`, `tree PATH`,
/// `find TEXT`, `click|right|double|press|over|release X Y` (anywhere in the window), `keys TEXT` (to what has the
/// focus), `drop PATH` (a file, where the pointer is), `zoom PERCENT`, `shot PATH` (the window as raw RGBA), `again` (from the first step). Steps are 100 ms apart unless `wait`ed.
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
        let (command, rest) = step.split_once(' ').unwrap_or((step, ""));
        let words: Vec<&str> = step.split_whitespace().collect();
        let num = |k: usize| words.get(k).and_then(|w| w.parse::<f32>().ok()).unwrap_or(0.);
        let mut next = 100;
        match command {
            "move" => ui.invoke_pointer(num(1), num(2), 3, false),
            "down" => ui.invoke_pointer(num(1), num(2), 0, false),
            "drag" => ui.invoke_pointer(num(1), num(2), 1, false),
            "up" => ui.invoke_pointer(num(1), num(2), 2, false),
            "leave" => ui.invoke_pointer(-1., -1., 4, false),
            "wheel" => ui.invoke_scrolled(num(1), num(2), num(3), num(4), false),
            "do" => ui.invoke_command(rest.into()),
            "tab" => {
                let id = ui.get_active_tab();
                ui.invoke_tab_command(rest.into(), id);
            }
            // As a file that another start of the program hands over.
            "open" => shell::with_app(|_, app| {
                app.open(Path::new(rest), false, false, true);
            }),
            "tree" => ui.invoke_tree_clicked(rest.into(), Path::new(rest).is_dir()),
            "find" => {
                ui.set_find_query(rest.into());
                ui.invoke_find_changed(rest.into());
            }
            "click" | "right" | "double" => {
                use slint::platform::{PointerEventButton::*, WindowEvent as Event};
                let position = slint::LogicalPosition::new(num(1), num(2));
                let button = if command == "right" { Right } else { Left };
                let window = ui.window();
                let _ = window.dispatch_event_with_result(Event::PointerMoved { position });
                dismiss(&ui);
                for _ in 0..if command == "double" { 2 } else { 1 } {
                    let _ = window.dispatch_event_with_result(Event::PointerPressed { position, button });
                    let _ = window.dispatch_event_with_result(Event::PointerReleased { position, button });
                }
            }
            "drop" => pictures::dropped(&ui, rest.into()),
            "press" | "release" => {
                use slint::platform::{PointerEventButton::Left as button, WindowEvent as Event};
                let position = slint::LogicalPosition::new(num(1), num(2));
                if command == "press" {
                    dismiss(&ui);
                }
                let event = if command == "press" { Event::PointerPressed { position, button } } else { Event::PointerReleased { position, button } };
                let _ = ui.window().dispatch_event_with_result(event);
            }
            "over" => {
                let position = slint::LogicalPosition::new(num(1), num(2));
                let _ = ui.window().dispatch_event_with_result(slint::platform::WindowEvent::PointerMoved { position });
            }
            "keys" => {
                for text in rest.split_inclusive(|_: char| true) {
                    let text: slint::SharedString = match text {
                        "⏎" => slint::platform::Key::Return.into(),
                        "⎋" => slint::platform::Key::Escape.into(),
                        text => text.into(),
                    };
                    let _ = ui.window().dispatch_event_with_result(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
                    let _ = ui.window().dispatch_event_with_result(slint::platform::WindowEvent::KeyReleased { text });
                }
            }
            "shot" => {
                if let Ok(shot) = ui.window().take_snapshot() {
                    let _ = std::fs::write(format!("{rest}.{}x{}.rgba", shot.width(), shot.height()), shot.as_bytes());
                }
            }
            "wait" => next = num(1) as u64,
            "again" => return run_script(weak, state, steps, 0, 0),
            "quit" => {
                let _ = slint::quit_event_loop();
                return;
            }
            _ => {
                let mut state = state.borrow_mut();
                let state = &mut *state;
                next = scripted(&ui, state, command, rest);
            }
        }
        run_script(weak, state, steps, i + 1, next);
    });
}

fn scripted(ui: &BlitzWindow, state: &mut State, command: &str, rest: &str) -> u64 {
    match command {
        "type" => {
            // One character per frame, so every key's time is measured.
            for ch in rest.chars() {
                let text = ch.to_string();
                let started = Instant::now();
                key(state, &Key::Character(text.as_str().into()), Some(&text));
                if let Some(timing) = &mut state.timing {
                    timing.input = Some(started);
                }
                flush(ui, state);
            }
        }
        "key" => {
            let mut name = rest;
            let mut modifiers = ModifiersState::empty();
            while let Some((modifier, tail)) = name.split_once('+') {
                modifiers |= match modifier {
                    "ctrl" => ModifiersState::CONTROL,
                    "alt" => ModifiersState::ALT,
                    _ => ModifiersState::SHIFT,
                };
                name = tail;
            }
            let logical = match name {
                "Enter" => Key::Named(NamedKey::Enter),
                "Tab" => Key::Named(NamedKey::Tab),
                "Backspace" => Key::Named(NamedKey::Backspace),
                "Delete" => Key::Named(NamedKey::Delete),
                "Insert" => Key::Named(NamedKey::Insert),
                "Escape" => Key::Named(NamedKey::Escape),
                "Left" => Key::Named(NamedKey::ArrowLeft),
                "Right" => Key::Named(NamedKey::ArrowRight),
                "Up" => Key::Named(NamedKey::ArrowUp),
                "Down" => Key::Named(NamedKey::ArrowDown),
                "Home" => Key::Named(NamedKey::Home),
                "End" => Key::Named(NamedKey::End),
                "PageUp" => Key::Named(NamedKey::PageUp),
                "PageDown" => Key::Named(NamedKey::PageDown),
                name => Key::Character(name.into()),
            };
            let started = Instant::now();
            let old = std::mem::replace(&mut state.modifiers, modifiers);
            key(state, &logical, None);
            state.modifiers = old;
            if let Some(timing) = &mut state.timing {
                timing.input = Some(started);
            }
            state.moved = true;
            flush(ui, state);
        }
        "zoom" => state.set_zoom(ui, rest.parse().unwrap_or(100)),
        "preedit" => {
            state.compose(rest, None);
            flush(ui, state);
        }
        "commit" => {
            state.cancel_composition();
            state.enter_text(rest, false);
            flush(ui, state);
        }
        "dump" => {
            state.view.dump_frame(rest);
            return 0;
        }
        "text" => {
            let caret = (ui.get_caret_x(), ui.get_caret_y(), ui.get_has_caret());
            let _ = std::fs::write(rest, format!("{}\n{caret:?}\n{:?}", ui.get_status(), state.document.selection));
            return 0;
        }
        "times" => {
            if let Some(timing) = &mut state.timing {
                let _ = std::fs::write(rest, timing.log.join("\n"));
                timing.log.clear();
            }
            return 0;
        }
        // A step that does nothing would make a check pass that checked nothing.
        _ => std::process::exit(2),
    }
    100
}

/// Only copies in the development workspace (or a temporary folder) may be written, never the
/// real notes.
fn is_test_copy(path: &Path) -> bool {
    let full = |p: &Path| std::fs::canonicalize(p).ok();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../build/slint-workspace");
    // What does not exist yet is judged by its folder.
    let Some(path) = full(path).or_else(|| full(path.parent()?)) else { return false };
    [full(&workspace), full(&std::env::temp_dir())].into_iter().flatten().any(|dir| path.starts_with(dir))
}

/// Takes over the window's size and the zoom.
fn resize(ui: &BlitzWindow, state: &mut State) {
    let (width, height) = (ui.get_area_width(), ui.get_area_height());
    // Hidden behind the settings.
    if width < 1. || height < 1. || ui.get_settings_active() {
        return;
    }
    state.view.set_zoomed_viewport(width, height, ui.window().scale_factor(), state.zoom());
    // `vh` base: the old WebView covered the window (MDNOTE_BLITZ_VH, logical px, overrides).
    let vh = std::env::var("MDNOTE_BLITZ_VH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| ui.window().size().to_logical(ui.window().scale_factor()).height);
    state.view.set_css_viewport_height(vh);
    refresh(ui, state);
}

pub fn run(path: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    // The page is already rasterized on the CPU, so a GPU renderer only adds driver memory.
    let renderer = std::env::var("MDNOTE_RENDERER").unwrap_or_else(|_| "software".into());
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(renderer)
        .select()?;
    let data = shell::data_dir()?;
    let Some(_instance) = window::only_instance(&data, path.as_deref())? else { return Ok(()) };
    let ui = BlitzWindow::new()?;
    ui.global::<crate::Shrink>().on_fit(|picture, width, height| shell::shrunk(&picture, width, height).unwrap_or(picture));
    let shell = Shell::new(data);
    let maximized = shell.settings.window_maximized;
    let document = Document::parse(String::new());
    let state = Rc::new(RefCell::new(State {
        view: BlitzView::new(&document.blocks, None),
        document,
        shell,
        over: Overlay::default(),
        foreign: None,
        upstream: false,
        goal_x: None,
        typing: None,
        literal: None,
        composition: None,
        dragging: false,
        modifiers: ModifiersState::default(),
        clipboard: arboard::Clipboard::new().ok(),
        copied: None,
        paired: None,
        notice: None,
        repaint: true,
        reveal: false,
        moved: false,
        ime_allowed: false,
        timing: std::env::var_os("MDNOTE_DEBUG_TIMING").map(|_| Timing::default()),
        verify: std::env::var_os("MDNOTE_VERIFY_LAYOUT").is_some(),
        dumped: None,
        bar_press: None,
        pointer: (0., 0.),
        repeat: slint::Timer::default(),
    }));
    shell::connect(&ui, &state);
    with_app(|_, state| {
        state.restore(path.clone());
        state.plan_spelling();
        state.look_for_update();
    });
    let _dictionary = window::serve_dictionary();
    if let Ok(path) = std::env::var("MDNOTE_BLITZ_DOM") {
        let body: String = state.borrow().document.blocks.iter().map(|b| b.html().0).collect();
        let _ = std::fs::write(path, &body);
    }

    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_resized(move || {
        if let (Some(ui), Ok(mut state)) = (weak.upgrade(), data.try_borrow_mut()) {
            resize(&ui, &mut state);
        }
    });

    let weak = ui.as_weak();
    let data = state.clone();
    ui.on_scrolled(move |x, y, dx, dy, ctrl| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = data.borrow_mut();
        if ctrl {
            // Shift has made it a turn sideways.
            let step = if (if dy == 0. { dx } else { dy }) < 0. { 10 } else { -10 };
            let zoom = state.shell.zoom + step;
            state.set_zoom(&ui, zoom);
            return;
        }
        let zoom = state.zoom();
        let (x, y) = (x / zoom, y / zoom);
        state.view.layout();
        if dx == 0. && dy.abs() >= NOTCH / 3. && mdnote_core::platform::animations() {
            state.slide_by(dy / zoom);
            return;
        }
        state.stop_scrolling();
        if state.view.wheel(x, y, dx / zoom, dy / zoom) {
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
        let state = &mut *state;
        let (x, y) = if kind == 4 { (x, y) } else { (x / state.zoom(), y / state.zoom()) };
        state.pointer = (x, y);
        state.shell.pointed = (kind != 4).then_some((x, y));
        if kind == 6 {
            // The press was taken away.
            state.bar_press = None;
            state.repeat.stop();
            state.give_up();
            ui.window().request_redraw();
            return;
        }
        if kind == 5 {
            if state.view.bar_at(x, y).is_some() {
            } else if state.open_picture_menu(&ui, x, y) {
                refresh(&ui, state);
            } else if !state.edit_link(&ui, x, y) && !state.open_word_menu(&ui, x, y) {
                state.open_text_menu(&ui, x, y);
            }
            return;
        }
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
                        refresh(&ui, state);
                    }
                }
                2 => {
                    state.bar_press = None;
                    state.repeat.stop();
                    // Released over a part: it shows the hover colour again.
                    let hit = state.view.bar_at(x, y);
                    hover_bar(&ui, state, hit);
                    refresh(&ui, state);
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
                    bar_step(state, hit);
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
                refresh(&ui, state);
                return;
            }
        }
        if kind == 3 || kind == 4 {
            let hit = if kind == 4 { None } else { hit };
            let on_page = (kind == 3 && hit.is_none()).then_some((x, y));
            let changed = hover_bar(&ui, state, hit) | state.view.hover(on_page);
            match on_page {
                Some((x, y)) => state.point(&ui, x, y),
                None => ui.set_tip(Default::default()),
            }
            if ui.get_popup().is_empty() {
                state.hover_row(on_page);
                state.place_handle(&ui);
                if let Some(cursor) = state.hover_picture(on_page).or(state.hover_table(on_page)) {
                    ui.set_page_cursor(cursor);
                }
                if let Some((x, y)) = on_page {
                    state.hover_cells(x, y);
                }
                state.place_table(&ui);
            }
            if changed {
                refresh(&ui, state);
            }
            return;
        }
        if (kind == 1 || kind == 2) && state.drag_table(&ui, x, y, kind == 2) {
            ui.window().request_redraw();
            return;
        }
        if (kind == 1 || kind == 2) && (state.drag_picture(x, kind == 2) || state.picture_held(&ui, x, y, kind == 2)) {
            state.dragging = false;
            ui.window().request_redraw();
            return;
        }
        if hit.is_some() && !state.dragging {
            return;
        }
        if kind == 0 && state.composition.is_none() && (state.press_picture(&ui, x, y) || state.press_table(&ui, x, y)) {
            ui.window().request_redraw();
            return;
        }
        if kind == 2 && state.release_cell() {
            state.dragging = false;
            refresh_caret(&ui, state);
            return;
        }
        if kind == 1 && state.drag_cell(x, y) {
            ui.window().request_redraw();
            return;
        }
        if kind == 1 && state.margin_drag(x, y, false) {
            refresh_caret(&ui, state);
            return;
        }
        if kind == 2 && state.margin_drag(x, y, true) {
            state.dragging = false;
            refresh(&ui, state);
            return;
        }
        match kind {
            2 => {
                if std::mem::take(&mut state.dragging) {
                    let settled = state.document.settled(state.document.selection);
                    if state.foreign.is_none() && settled != state.document.selection {
                        state.document.selection = settled;
                        state.show_selection();
                        refresh(&ui, state);
                    }
                    if state.document.selection.collapsed() && state.is_click(x, y) {
                        state.follow_link(x, y);
                    }
                    // The toolbar was waiting for this.
                    refresh_caret(&ui, state);
                }
                return;
            }
            // While composing, the view's blocks are not the model's.
            1 if !state.dragging || state.composition.is_some() => return,
            0 => {
                state.dragging = true;
                if state.cancel_composition() {
                    // Make the input method drop its pending text as well.
                    ui.window().with_winit_window(|w| w.set_ime_allowed(false));
                    state.ime_allowed = false;
                    refresh(&ui, state);
                }
            }
            _ => {}
        }
        if let Some((control, id)) = (kind == 0).then(|| state.view.control_at(x, y)).flatten() {
            state.dragging = false;
            if control == Control::Language {
                state.open_languages(&ui, id);
                return;
            }
            state.press(control, id);
            refresh(&ui, state);
            return;
        }
        if kind == 0 {
            state.over.all = None;
            state.count_click(x, y);
            state.margin_press(x, y);
            if !shift && state.press_cell(x, y) {
                refresh(&ui, state);
                return;
            }
        }
        if kind == 1 {
            // Selecting past the edge scrolls.
            let beyond = if y < 0. { y } else { (y - state.view.height()).max(0.) };
            if beyond != 0. {
                state.view.scroll_by(beyond);
                refresh(&ui, state);
                // And goes on while the pointer stays there.
                let weak = ui.as_weak();
                let data = data_for_repeat.clone();
                state.repeat.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(50), move || {
                    let held = data.try_borrow().ok().filter(|s| s.dragging && s.composition.is_none()).map(|s| (s.pointer, s.zoom()));
                    if let (Some(ui), Some(((x, y), zoom))) = (weak.upgrade(), held) {
                        ui.invoke_pointer(x * zoom, y * zoom, 1, false);
                    }
                });
            } else {
                state.repeat.stop();
            }
        }
        let end = match state.view.hit(x, y) {
            Some(Hit::Text(place)) => {
                if kind == 0 || state.foreign.is_none() {
                    state.upstream = place.upstream;
                }
                let word = state.over.unit == Unit::Word && !shift;
                let offset = if word { state.under(place, x) } else { place.offset };
                End::Text(Pos { block: place.block, offset })
            }
            Some(Hit::ReadOnly(node, offset)) => End::ReadOnly(node, offset),
            Some(Hit::Trailing) if kind == 0 && !shift => {
                let revision = state.document.append_paragraph();
                state.foreign = None;
                state.edit(revision, false);
                refresh(&ui, state);
                return;
            }
            _ => return,
        };
        state.leave_cells();
        let selection = state.document.selection;
        let anchor = match state.foreign {
            _ if kind == 0 && !shift => end,
            Some((anchor, _)) => anchor,
            None => End::Text(selection.anchor),
        };
        let before = (selection, state.foreign);
        let atom = state.atom();
        match (anchor, end) {
            (End::Text(anchor), End::Text(focus)) => {
                state.document.selection = if state.over.unit == Unit::Character || shift {
                    Selection { anchor, focus }
                } else if kind == 0 {
                    let unit = state.unit_at(focus);
                    state.over.origin = Some(unit);
                    state.with_spaces(unit)
                } else {
                    state.grown(focus)
                };
                state.foreign = None;
            }
            ends => state.foreign = Some(ends),
        }
        state.goal_x = None;
        state.typing = None;
        state.literal = None;
        state.notice = None;
        if before != (state.document.selection, state.foreign) {
            // A caret that was and stays one needs no new page.
            let plain = |(s, f): (Selection, Option<_>)| s.collapsed() && f.is_none();
            if !plain(before) || !plain((state.document.selection, state.foreign)) || atom != state.atom() {
                state.show_selection();
                refresh(&ui, state);
            }
        }
        refresh_caret(&ui, state);
    });


    let weak = ui.as_weak();
    let data = state.clone();
    let mut maximize = maximized;
    let mut mouse = slint::LogicalPosition::default();
    ui.window().on_winit_window_event(move |window, event| {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let position = position.to_logical(window.scale_factor() as f64);
                mouse = slint::LogicalPosition::new(position.x, position.y);
            }
            WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. } => {
                if let Some(ui) = weak.upgrade() {
                    dismiss(&ui);
                }
            }
            // Slint scrolls less than two thirds as far as Chromium does.
            WindowEvent::MouseWheel { delta: winit::event::MouseScrollDelta::LineDelta(x, y), .. } => {
                let lines = mdnote_core::platform::wheel_lines();
                let notch = if lines == u32::MAX { window.size().height as f32 / window.scale_factor() * 0.875 } else { lines as f32 * NOTCH / 3. };
                let event = slint::platform::WindowEvent::PointerScrolled { position: mouse, delta_x: x * NOTCH, delta_y: y * notch };
                let _ = window.dispatch_event_with_result(event);
                return EventResult::PreventDefault;
            }
            // Keys that were held already when the window got the focus are not typed into it.
            WindowEvent::KeyboardInput { is_synthetic: true, .. } => return EventResult::Propagate,
            _ => {}
        }
        // Not before the first frame, with which the window gets its ordinary size.
        if matches!(event, WindowEvent::RedrawRequested) && std::mem::take(&mut maximize) {
            slint::Timer::single_shot(std::time::Duration::ZERO, || shell::with_window(|ui| ui.window().set_maximized(true)));
        }
        let (Some(ui), Ok(mut state)) = (weak.upgrade(), data.try_borrow_mut()) else {
            return EventResult::Propagate;
        };
        let state = &mut *state;
        let free = !ui.get_confirm_visible() && !ui.get_link_open() && !ui.get_preview_open();
        let active = ui.get_editor_focused() && free && !ui.get_settings_active();
        match event {
            WindowEvent::DroppedFile(path) => pictures::dropped(&ui, path.clone()),
            WindowEvent::RedrawRequested => {
                // There is no window to do this with before the first frame.
                if let Some(hwnd) = shell::window_handle(&ui) {
                    let _ = mdnote_core::platform::install_foreground(hwnd);
                }
                // Slint draws only what changed, and the caret goes on blinking while minimized.
                if mdnote_core::platform::take_exposed() {
                    ui.set_exposed(!ui.get_exposed());
                }
                flush(&ui, state)
            }
            WindowEvent::ModifiersChanged(modifiers) => state.modifiers = modifiers.state(),
            WindowEvent::CloseRequested => {
                state.cancel_composition();
                if !state.quit() {
                    state.show_shell(&ui);
                    refresh(&ui, state);
                    return EventResult::PreventDefault;
                }
                state.before_exit(&ui);
            }
            WindowEvent::Focused(focused) => {
                state.dragging = false;
                if !focused {
                    state.close_slash();
                    state.bar_press = None;
                    state.repeat.stop();
                }
                blitz_paint::SELECTION_ACTIVE.store(*focused && ui.get_editor_focused(), std::sync::atomic::Ordering::Relaxed);
                state.repaint = true;
                ui.window().request_redraw();
                if !focused {
                    state.modifiers = ModifiersState::default();
                    if state.cancel_composition() {
                        state.repaint = true;
                    }
                }
                // The caret and the input method follow the focus Slint is about to update.
                let weak = weak.clone();
                let data = data.clone();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    if let (Some(ui), Ok(mut state)) = (weak.upgrade(), data.try_borrow_mut()) {
                        refresh_caret(&ui, &mut state);
                    }
                });
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                // The logical size may stay the same, so `resized` alone would miss it.
                let weak = weak.clone();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_resized();
                    }
                });
            }
            WindowEvent::Ime(ime) if active => {
                match ime {
                    Ime::Preedit(text, cursor) => state.compose(text, *cursor),
                    Ime::Commit(text) => {
                        state.cancel_composition();
                        state.enter_text(text, false);
                    }
                    _ => return EventResult::Propagate,
                }
                refresh_caret(&ui, state);
                return EventResult::PreventDefault;
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed() && ui.get_foreground() && !ui.get_preview_open() && event.logical_key == Key::Named(NamedKey::Escape) =>
            {
                state.toggle_foreground(&ui);
                return EventResult::PreventDefault;
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed()
                    && event.logical_key == Key::Named(NamedKey::Escape)
                    && ["colors", "word", "text"].contains(&ui.get_popup().as_str()) =>
            {
                ui.set_popup(Default::default());
                refresh_caret(&ui, state);
                return EventResult::PreventDefault;
            }
            // The list of languages has the keys while it is open.
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() && ui.get_popup() == "language" => {
                let step = match event.logical_key {
                    Key::Named(NamedKey::ArrowDown) => 1,
                    Key::Named(NamedKey::ArrowUp) => -1,
                    Key::Named(NamedKey::Enter) => 0,
                    Key::Named(NamedKey::Escape | NamedKey::Tab) => {
                        ui.set_popup(Default::default());
                        refresh_caret(&ui, state);
                        return EventResult::PreventDefault;
                    }
                    _ => return EventResult::PreventDefault,
                };
                if step == 0 {
                    let language = ["plaintext", "sql", "java"][ui.get_code_highlight().clamp(0, 2) as usize];
                    state.pick_language(language);
                    ui.set_popup(Default::default());
                    refresh(&ui, state);
                } else {
                    ui.set_code_highlight((ui.get_code_highlight() + step).clamp(0, 2));
                }
                return EventResult::PreventDefault;
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed() && free && state.shortcut(&ui, &event.logical_key, event.physical_key) =>
            {
                state.show_shell(&ui);
                refresh_caret(&ui, state);
                return EventResult::PreventDefault;
            }
            WindowEvent::KeyboardInput { event, .. } if active && event.state.is_pressed() => {
                let started = Instant::now();
                // Shift makes other characters of the digits.
                let digit = match event.physical_key {
                    winit::keyboard::PhysicalKey::Code(code) if state.modifiers.control_key() && !state.modifiers.alt_key() => {
                        format!("{code:?}").strip_prefix("Digit").map(|d| Key::Character(d.into()))
                    }
                    _ => None,
                };
                if key(state, digit.as_ref().unwrap_or(&event.logical_key), event.text.as_deref()) {
                    if let Some(timing) = &mut state.timing {
                        timing.input.get_or_insert(started);
                    }
                    refresh_caret(&ui, state);
                    return EventResult::PreventDefault;
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });

    // Debug aid: match the old app's editor pane size ("771x661") for side-by-side checks.
    if let Some((w, h)) = std::env::var("MDNOTE_BLITZ_AREA")
        .ok()
        .and_then(|v| v.split_once('x').map(|(w, h)| (w.parse::<f32>(), h.parse::<f32>())))
        .and_then(|(w, h)| Some((w.ok()?, h.ok()?)))
    {
        // Tabs, toolbar and status bar; the side panels as they start.
        ui.window().set_size(slint::LogicalSize::new(w, h));
    }

    // Loaded images (from the loader thread) repaint the page.
    let weak = ui.as_weak();
    let data = state.clone();
    crate::image_net::RedrawShell::set_handler(move || {
        if let (Some(ui), Ok(mut state)) = (weak.upgrade(), data.try_borrow_mut()) {
            state.view.invalidate();
            refresh(&ui, &mut state);
        }
    });

    let weak = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_resized();
            ui.invoke_focus_editor();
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
                .map(|s| s.trim_start().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        );
        run_script(ui.as_weak(), state.clone(), steps, 0, 500);
    }
    ui.run()?;

    Ok(())
}
