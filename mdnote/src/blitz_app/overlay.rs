//! What floats over the note: the slash menu, the handle beside a row with its menus and
//! dragging, choosing blocks from the margin, the selection toolbar, links (Editor.svelte,
//! links.ts).

use super::*;
use crate::{
    BlockMenuItem,
    blitz_view::{Area, Target},
    blocks::{Chip, Note, leaves, leaves_of},
    convert::BlockType,
};
use mdnote_core::{i18n::Lang, links, workspace};
use slint::{ModelRc, SharedString, VecModel};
use std::collections::HashSet;

/// Stands for the empty line below the note, which becomes a block once something is done to it.
const BELOW: BlockId = BlockId::MAX;
/// How far the pointer has to go before a press becomes a drag.
const DRAG: f32 = 4.;
/// From the column's outer edge to the text.
const MARGIN: f32 = 64.;

/// The entries of the block menus: key, icon, what else finds them.
const TYPES: [(&str, &str, &[&str]); 23] = [
    ("paragraph", "text", &["text", "paragraph"]),
    ("h1", "h1", &["h1", "heading1", "title1"]),
    ("h2", "h2", &["h2", "heading2", "title2"]),
    ("h3", "h3", &["h3", "heading3", "title3"]),
    ("h4", "h4", &["h4", "heading4", "title4"]),
    ("h5", "h5", &["h5", "heading5", "title5"]),
    ("h6", "h6", &["h6", "heading6", "title6"]),
    ("bulletList", "list-bullet", &["bullet", "list", "ul"]),
    ("orderedList", "list-ordered", &["number", "ordered", "ol"]),
    ("taskList", "check-square", &["todo", "task", "checkbox"]),
    ("toggleList", "toggle", &["toggle", "collapse", "details"]),
    ("callout", "megaphone", &["callout", "note", "highlight"]),
    ("blockquote", "quote", &["quote", "blockquote"]),
    ("codeBlock", "code", &["code", "codeblock"]),
    ("table", "table", &["table"]),
    ("columns2", "columns", &["column", "columns", "分列", "分栏"]),
    ("columns3", "columns", &["column", "columns", "分列", "分栏"]),
    ("columns4", "columns", &["column", "columns", "分列", "分栏"]),
    ("columns5", "columns", &["column", "columns", "分列", "分栏"]),
    ("horizontalRule", "minus", &["hr", "divider", "line"]),
    ("webLink", "globe", &["weblink", "link", "url", "http", "网址"]),
    ("newPage", "page", &["page", "newpage"]),
    ("fileLink", "link", &["filelink", "file"]),
];

/// What a chosen block type does.
#[derive(Clone, Copy, Debug)]
pub enum Placing {
    /// Takes the place of the row, or of what was typed in it to find this.
    Replace(BlockId, Selection),
    /// The handle's "+".
    Add(BlockId),
    Convert(BlockId),
    ConvertSelection(Selection),
}

struct Slash {
    from: Pos,
    query: String,
    items: Vec<usize>,
    chosen: usize,
}

/// The top-level blocks chosen from the margin, and the selection that stands for them.
#[derive(Clone, Copy, PartialEq)]
struct Chosen {
    first: BlockId,
    last: BlockId,
    selection: Selection,
}

enum Press {
    /// The margin beside the text: where, and the block there.
    Margin { at: (f32, f32), block: BlockId, started: bool },
    /// The handle, or a picture: the rows it drags. Without that, the handle opens its menu.
    Handle { row: BlockId, at: (f32, f32), rows: (BlockId, BlockId), started: bool, menu: bool },
}

/// How far a selection made with the mouse goes at a time.
#[derive(Clone, Copy, PartialEq)]
pub enum Unit {
    Character,
    Word,
    Block,
}

pub struct Overlay {
    slash: Option<Slash>,
    /// Which menu was opened last, and for what.
    opened: (String, String),
    /// The row under the pointer, and the pointer's height.
    hover: Option<(BlockId, f32)>,
    /// The row an open menu of the handle is for.
    menu: Option<BlockId>,
    chosen: Option<Chosen>,
    press: Option<Press>,
    /// Where dragged rows would go: the row, and whether after it.
    drop: Option<(BlockId, bool)>,
    /// What the colours being picked are for.
    colors: Option<(String, Selection)>,
    /// Links that led nowhere when clicked: ids, paths and addresses.
    pub invalid: HashSet<String>,
    /// The last press in the text, and how many there were in the same place.
    clicked: Option<(Instant, (f32, f32), u8)>,
    pub unit: Unit,
    /// What the first word or block of such a selection is.
    pub origin: Option<Selection>,
    /// The selection and text the slash menu has seen.
    seen: Option<(Selection, u64)>,
    pub table: Tabling,
    /// The picture under the pointer, the one that changes its size, and the one with a menu.
    pub picture: Option<BlockId>,
    pub resize: Option<Resize>,
    pub menu_picture: Option<BlockId>,
    /// What Ctrl+A selected.
    pub all: Option<Selection>,
    /// What was selected has just been cleared for what comes next; both are one step to undo.
    pub cleared: bool,
}

impl Default for Overlay {
    fn default() -> Self {
        Self {
            slash: None,
            opened: Default::default(),
            hover: None,
            menu: None,
            chosen: None,
            press: None,
            drop: None,
            colors: None,
            invalid: HashSet::new(),
            clicked: None,
            unit: Unit::Character,
            origin: None,
            seen: None,
            table: Tabling::default(),
            picture: None,
            resize: None,
            menu_picture: None,
            all: None,
            cleared: false,
        }
    }
}

fn entry(lang: Lang, i: usize) -> BlockMenuItem {
    let (key, icon, _) = TYPES[i];
    BlockMenuItem { key: key.into(), label: lang.text(&format!("block.{key}")).into(), icon: icon.into() }
}

fn entries(lang: Lang, items: impl Iterator<Item = usize>) -> ModelRc<BlockMenuItem> {
    ModelRc::new(VecModel::from(items.map(|i| entry(lang, i)).collect::<Vec<_>>()))
}

/// The block types that need nothing further.
fn plain_type(key: &str, column: f32) -> Option<BlockType> {
    Some(match key {
        "paragraph" => BlockType::Paragraph,
        "bulletList" => BlockType::Bullet,
        "orderedList" => BlockType::Ordered,
        "taskList" => BlockType::Tasks,
        "toggleList" => BlockType::Toggle,
        "callout" => BlockType::Callout,
        "blockquote" => BlockType::Quote,
        "codeBlock" => BlockType::Code,
        "horizontalRule" => BlockType::Rule,
        "table" => {
            let total = column.max(240.) as u32;
            BlockType::Table((0..3).map(|i| total / 3 + u32::from(i < total % 3)).collect())
        }
        _ => {
            if let Some(level) = key.strip_prefix('h') {
                return level.parse().ok().map(BlockType::Heading);
            }
            return key.strip_prefix("columns")?.parse().ok().map(BlockType::Columns);
        }
    })
}

/// "#rrggbb" or "#rgb".
fn color_of(text: &str) -> Option<slint::Color> {
    let digits = text.trim().strip_prefix('#')?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    let [_, r, g, b] = value.to_be_bytes();
    match digits.len() {
        6 => Some(slint::Color::from_rgb_u8(r, g, b)),
        3 => {
            let part = |shift: u32| ((value >> shift & 15) * 17) as u8;
            Some(slint::Color::from_rgb_u8(part(8), part(4), part(0)))
        }
        _ => None,
    }
}

/// As typed into the link dialog (appState.resolveWebLink).
fn address(url: &str) -> String {
    let local = url.starts_with(['/', '\\']) || ["./", ".\\", "../", "..\\"].iter().any(|p| url.starts_with(p));
    if local || has_scheme(url) { url.into() } else { format!("https://{url}") }
}

fn has_scheme(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    })
}

/// "C:\..." or "C:/...", which only looks like it has a scheme.
fn is_drive_path(url: &str) -> bool {
    let bytes = url.as_bytes();
    bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\')
}


impl Overlay {
    /// For another note; what is known of links stays.
    pub fn reset(&mut self) {
        let invalid = std::mem::take(&mut self.invalid);
        *self = Self { invalid, ..Self::default() };
    }

    /// Whether the press that opens this menu has just closed it.
    fn reopens(&mut self, ui: &BlitzWindow, name: &str, of: String) -> bool {
        let now = (name.to_string(), of);
        let again = ui.get_dismissed() == name && self.opened == now;
        self.opened = now;
        again
    }
}

impl State {
    fn column(&mut self) -> Area {
        self.view.column_area()
    }

    // The slash menu.

    /// Opens, narrows or closes the slash menu after the text or the caret changed.
    pub fn track(&mut self) {
        if self.composition.is_some() {
            return;
        }
        let now = (self.document.selection, self.document.state());
        if self.over.seen == Some(now) {
            return;
        }
        self.over.seen = Some(now);
        if self.over.chosen.is_some_and(|c| c.selection != now.0) {
            self.over.chosen = None;
        }
        if self.foreign.is_some() {
            self.over.slash = None;
            return;
        }
        if self.over.slash.is_none()
            && let Some(from) = self.document.slash_opened()
        {
            self.over.slash = Some(Slash { from, query: String::new(), items: (0..TYPES.len()).collect(), chosen: 0 });
        }
        let Some(slash) = &mut self.over.slash else { return };
        let Some(query) = self.document.slash_query(slash.from) else {
            self.over.slash = None;
            return;
        };
        if query != slash.query {
            let wanted = query.trim().to_lowercase();
            let lang = self.shell.lang;
            slash.items = (0..TYPES.len())
                .filter(|i| {
                    let label = lang.text(&format!("block.{}", TYPES[*i].0)).to_lowercase();
                    label.contains(&wanted) || TYPES[*i].2.iter().any(|k| k.contains(&wanted))
                })
                .collect();
            // What is chosen stays the same line, also where there is none now, as in the old menu.
            slash.query = query;
        }
    }

    /// The keys an open slash menu takes, and Escape; returns whether it was one.
    pub fn overlay_key(&mut self, logical: &Key) -> bool {
        self.track();
        if self.cell_key(logical) {
            return true;
        }
        if let Some(slash) = &mut self.over.slash {
            let count = slash.items.len().max(1);
            match logical {
                Key::Named(NamedKey::ArrowDown) => slash.chosen = (slash.chosen + 1) % count,
                Key::Named(NamedKey::ArrowUp) => slash.chosen = (slash.chosen + count - 1) % count,
                Key::Named(NamedKey::Escape) => self.over.slash = None,
                Key::Named(NamedKey::Enter) => {
                    if let Some(i) = slash.items.get(slash.chosen).copied() {
                        self.slash_pick(TYPES[i].0);
                    }
                }
                _ => return false,
            }
            self.moved = true;
            return true;
        }
        if *logical == Key::Named(NamedKey::Escape) && self.over.chosen.take().is_some() {
            self.repaint = true;
            return true;
        }
        false
    }

    pub fn slash_pick(&mut self, key: &str) {
        let Some(Slash { from, .. }) = self.over.slash.take() else { return };
        let caret = self.document.selection.focus;
        let Some(block) = self.document.find(caret.block) else { return };
        // With the slash itself.
        let start = blocks::previous_grapheme(&block.text.text(), from.offset);
        let typed = Selection { anchor: Pos { offset: start, ..from }, focus: caret };
        if let Some(row) = self.document.row(caret.block) {
            self.choose(key, Placing::Replace(row, typed));
        }
    }

    pub fn slash_point(&mut self, i: usize) {
        if let Some(slash) = &mut self.over.slash {
            slash.chosen = i;
            self.moved = true;
        }
    }

    pub fn close_slash(&mut self) {
        self.over.slash = None;
    }

    /// Carries out the choice of a block type; some have to ask for something first.
    fn choose(&mut self, key: &str, how: Placing) {
        match key {
            "fileLink" => self.pick_file(move |state, chip| state.set_type(BlockType::Chip(chip), how)),
            "newPage" => {
                if let Some(chip) = self.create_page() {
                    self.set_type(BlockType::Chip(chip), how);
                }
            }
            "webLink" => {
                self.shell.link = Some((shell::LinkUse::Insert(how), self.ticket()));
                shell::with_window(|ui| {
                    ui.set_link_url(SharedString::new());
                    ui.set_link_text(SharedString::new());
                    ui.set_link_editing(false);
                    ui.set_link_open(true);
                });
            }
            _ => {
                if let Some(to) = plain_type(key, self.column().width) {
                    self.set_type(to, how);
                }
            }
        }
    }

    fn set_type(&mut self, to: BlockType, how: Placing) {
        let revision = match how {
            Placing::Replace(row, typed) => self.document.replace_row(row, typed, to),
            Placing::Add(row) => self.document.add_block(row, to),
            Placing::Convert(row) => self.document.convert_row(row, to),
            Placing::ConvertSelection(selection) => self.document.convert_selection(selection, to),
        };
        self.over.chosen = None;
        self.foreign = None;
        self.edit(revision, false);
    }

    // The handle and its menus.

    /// Notes what row the pointer is over; `None`: it left the page.
    pub fn hover_row(&mut self, at: Option<(f32, f32)>) {
        if self.over.press.is_some() || self.over.menu.is_some() || self.table_held() {
            return;
        }
        let column = self.column();
        self.over.hover = at.and_then(|(x, y)| {
            let x = x.clamp(column.x + 1., column.x + column.width - 1.);
            let leaf = self.view.leaf_at(x, y)?;
            Some((leaf.map_or(Some(BELOW), |leaf| self.document.row(leaf))?, y))
        });
    }

    /// The row the handle stands beside, and the pointer's height if that chose it.
    fn handle_row(&mut self, focused: bool) -> Option<(BlockId, Option<f32>)> {
        if let Some(row) = self.over.menu {
            return Some((row, self.over.hover.filter(|h| h.0 == row).map(|h| h.1)));
        }
        if let Some((row, y)) = self.over.hover {
            if row == BELOW || self.document.find(row).is_some() {
                return Some((row, Some(y)));
            }
            self.over.hover = None;
        }
        let row = self.document.row(self.document.selection.focus.block).filter(|_| focused && self.foreign.is_none())?;
        let table = self.document.find(row).is_some_and(|b| matches!(b.kind, Kind::Table { .. }));
        (!table).then_some((row, None))
    }

    /// The row itself; the line below the note becomes one.
    fn real_row(&mut self, row: BlockId) -> Option<BlockId> {
        if row != BELOW {
            return self.document.find(row).map(|b| b.id);
        }
        let revision = self.document.append_paragraph();
        self.edit(revision, false);
        self.document.row(self.document.selection.focus.block)
    }

    /// Presses, moves and releases on the handle, in view coordinates. Steps: 0 "+" clicked,
    /// 1 grip pressed, 2 moved, 3 released, 4 given up.
    pub fn handle_event(&mut self, ui: &BlitzWindow, step: i32, x: f32, y: f32) {
        match step {
            0 => {
                let Some((row, _)) = self.handle_row(true) else { return };
                self.open_block_menu(ui, "block-add", row);
            }
            1 => {
                let Some((row, _)) = self.handle_row(true) else { return };
                let rows = match self.over.chosen.filter(|c| self.within(row, c)) {
                    Some(chosen) => (chosen.first, chosen.last),
                    None => {
                        self.over.chosen = None;
                        (row, row)
                    }
                };
                self.over.press = Some(Press::Handle { row, at: (x, y), rows, started: false, menu: true });
            }
            2 => {
                let Some(Press::Handle { at, rows, started, .. }) = &mut self.over.press else { return };
                if !*started {
                    if (x - at.0).hypot(y - at.1) < DRAG || rows.0 == BELOW {
                        return;
                    }
                    *started = true;
                }
                let rows = *rows;
                let zoom = self.zoom();
                ui.set_block_ghost_x(ui.get_area_x() + x * zoom);
                ui.set_block_ghost_y(ui.get_area_y() + y * zoom);
                self.over.drop = self.drop_target(rows, x, y);
                self.moved = true;
            }
            _ => {
                let Some(Press::Handle { row, rows, started, menu, .. }) = self.over.press.take() else { return };
                let drop = self.over.drop.take();
                self.repaint = true;
                if started {
                    self.over.hover = None;
                    if let Some((target, after)) = drop.filter(|_| step == 3) {
                        self.over.chosen = None;
                        self.drop_rows(rows, target, after);
                    }
                } else if step == 3 && menu {
                    self.open_block_menu(ui, "block-actions", row);
                } else if step == 3 && self.over.chosen.take().is_some() {
                    // Only a click, on a picture in the chosen blocks.
                    self.go(Place { block: row, offset: 0, upstream: false }, false);
                }
            }
        }
    }

    /// A press on a picture, which may begin to drag it, or the chosen blocks if it is in them.
    /// Returns whether it is.
    pub fn hold_picture(&mut self, id: BlockId, x: f32, y: f32) -> bool {
        let chosen = self.over.chosen.filter(|c| c.selection == self.document.selection && self.within(id, c));
        self.over.chosen = chosen;
        let rows = chosen.map_or((id, id), |c| (c.first, c.last));
        self.over.press = Some(Press::Handle { row: id, at: (x, y), rows, started: false, menu: false });
        chosen.is_some()
    }

    /// Whatever the pointer held is let go of without effect.
    pub fn give_up(&mut self) {
        self.over.press = None;
        self.over.drop = None;
        self.leave_bar();
        self.leave_strip();
        self.dragging = false;
        self.moved = true;
        self.repaint = true;
    }

    /// A picture is held; the pointer moved or let go. Returns whether that is so.
    pub fn picture_held(&mut self, ui: &BlitzWindow, x: f32, y: f32, done: bool) -> bool {
        let held = matches!(self.over.press, Some(Press::Handle { menu: false, .. }));
        if held {
            self.handle_event(ui, if done { 3 } else { 2 }, x, y);
        }
        held
    }

    fn within(&self, row: BlockId, chosen: &Chosen) -> bool {
        let top = |id| blocks::find(&self.document.blocks, id).map(|p| p[0]);
        top(row).zip(top(chosen.first).zip(top(chosen.last))).is_some_and(|(row, (a, b))| (a..=b).contains(&row))
    }

    fn drop_target(&mut self, rows: (BlockId, BlockId), x: f32, y: f32) -> Option<(BlockId, bool)> {
        let column = self.column();
        let x = x.clamp(column.x + 1., column.x + column.width - 1.);
        let last = self.document.blocks.last()?.id;
        let Some(leaf) = self.view.leaf_at(x, y.clamp(1., self.view.height() - 1.))? else {
            return (rows.1 != last).then_some((last, true));
        };
        let mut target = self.document.row(leaf)?;
        if self.over.chosen.is_some() {
            target = self.document.blocks[blocks::find(&self.document.blocks, target)?[0]].id;
        }
        let path = |id| blocks::find(&self.document.blocks, id);
        let (from, to, at) = (path(rows.0)?, path(rows.1)?, path(target)?);
        let depth = from.len() - 1;
        if at.len() > depth && at[..depth] == from[..depth] && (from[depth]..=to[depth]).contains(&at[depth]) {
            return None;
        }
        let area = self.view.area(target)?;
        Some((target, y >= area.y + area.height / 2.))
    }

    fn drop_rows(&mut self, rows: (BlockId, BlockId), target: BlockId, after: bool) {
        match self.document.move_rows(rows.0, rows.1, target, after) {
            Ok(Some(revision)) => {
                self.foreign = None;
                self.edit(Ok(revision), false);
            }
            Ok(None) => {}
            Err(ReadOnly) => {
                let message = self.shell.lang.text("editor.cannotDropHere");
                self.shell.say(message);
            }
        }
    }

    fn open_block_menu(&mut self, ui: &BlitzWindow, name: &str, row: BlockId) {
        self.over.slash = None;
        let kind = self.document.find(row).map(|b| b.kind.clone());
        let index = match kind {
            Some(Kind::Table { index, .. }) => Some(index),
            _ => None,
        };
        let line = self.handle_place(row, self.over.hover.filter(|h| h.0 == row).map(|h| h.1));
        let Some((area, button)) = line else { return };
        // What opened it closes it as well.
        if self.over.reopens(ui, name, row.to_string()) {
            return;
        }
        self.over.menu = Some(row);
        let zoom = self.zoom();
        let left = (self.column().x - MARGIN + 4.) * zoom;
        let top = area.y + area.height.min(button) + (area.height - button).max(0.) / 2. + 2.;
        ui.set_block_items(entries(self.shell.lang, 0..TYPES.len()));
        ui.set_block_is_table(index.is_some());
        ui.set_block_has_index(index == Some(true));
        ui.set_popup_x(ui.get_area_x() + left);
        ui.set_popup_y(ui.get_area_y() + top);
        ui.set_popup(name.into());
        self.moved = true;
    }

    /// A menu was closed.
    pub fn menus_closed(&mut self) {
        // A press beside the menu may be on the handle, which stays with its row until the pointer
        // moves. (An entry of the menu has taken `menu` before.)
        let row = self.over.menu.take();
        self.over.hover = self.over.hover.filter(|h| Some(h.0) == row);
        self.over.colors = None;
        self.over.menu_picture = None;
        self.table_menu_closed();
        self.moved = true;
    }

    /// An entry of the handle's menus.
    pub fn block_command(&mut self, ui: &BlitzWindow, command: &str, key: &str) {
        let row = self.over.menu.take();
        let mode = ui.get_popup();
        ui.set_popup(SharedString::new());
        ui.invoke_focus_editor();
        let Some(row) = row.and_then(|row| self.real_row(row)) else { return };
        let selection = self.document.selection;
        let selected = !selection.collapsed() && self.foreign.is_none();
        self.moved = true;
        match command {
            "type" if mode == "block-add" => self.choose(key, Placing::Add(row)),
            "type" if selected => self.choose(key, Placing::ConvertSelection(selection)),
            "type" => self.choose(key, Placing::Convert(row)),
            "copy" => {
                let many = selected || self.foreign.is_some() || self.cells().is_some();
                let done = if many { self.copy() } else { self.copy_row(row) };
                let message = self.shell.lang.text(if done { "block.copied" } else { "block.copyFailed" });
                self.shell.say(message);
            }
            "clear" => {
                let revision = self.document.clear_row(row);
                self.foreign = None;
                self.edit(revision, false);
            }
            "delete" => match self.over.chosen.take() {
                Some(chosen) => self.delete_rows(chosen.first, chosen.last),
                None => self.delete_rows(row, row),
            },
            "index" | "fit" | "distribute" => self.table_block_command(row, command),
            _ => {}
        }
    }

    pub fn copy_row(&mut self, row: BlockId) -> bool {
        let clip = self.document.copy_rows(row, row);
        clip.is_some() && self.put(clip)
    }

    /// The rows chosen from the margin.
    pub fn chosen_rows(&self) -> Option<(BlockId, BlockId)> {
        self.over.chosen.filter(|c| c.selection == self.document.selection).map(|c| (c.first, c.last))
    }

    pub fn delete_rows(&mut self, first: BlockId, last: BlockId) {
        let revision = self.document.delete_rows(first, last);
        self.over.chosen = None;
        self.foreign = None;
        self.edit(revision, false);
    }

    // Choosing blocks from the margin.

    /// A press at `x`, `y`; returns whether it began choosing blocks.
    pub fn margin_press(&mut self, x: f32, y: f32) -> bool {
        let column = self.column();
        if x >= column.x {
            return false;
        }
        let Some(leaf) = self.view.leaf_at(column.x + 1., y) else { return false };
        let Some(block) = leaf.or(self.document.blocks.last().map(|b| b.id)).and_then(|leaf| self.top_of(leaf)) else {
            return false;
        };
        self.over.press = Some(Press::Margin { at: (x, y), block, started: false });
        true
    }

    fn top_of(&self, id: BlockId) -> Option<BlockId> {
        blocks::find(&self.document.blocks, id).map(|path| self.document.blocks[path[0]].id)
    }

    /// The pointer moved with the button down (`false`) or was released (`true`) after that.
    /// Returns whether choosing blocks takes it.
    pub fn margin_drag(&mut self, x: f32, y: f32, done: bool) -> bool {
        let Some(Press::Margin { at, block, started }) = &mut self.over.press else { return false };
        let (at, anchor) = (*at, *block);
        if !*started && (x - at.0).hypot(y - at.1) >= DRAG {
            *started = true;
        }
        let started = *started;
        if done {
            self.over.press = None;
            self.repaint = true;
            // Without having moved, it is a click.
            return started;
        }
        if !started {
            return true;
        }
        let column = self.column();
        let x = x.clamp(column.x + 1., column.x + column.width - 1.);
        let leaf = self.view.leaf_at(x, y.clamp(1., self.view.height() - 1.)).flatten();
        let Some(block) = leaf.or(self.document.blocks.last().map(|b| b.id)).and_then(|leaf| self.top_of(leaf)) else {
            return true;
        };
        let index = |id| self.document.blocks.iter().position(|b| b.id == id);
        let Some((a, b)) = index(anchor).zip(index(block)) else { return true };
        let (first, last) = (&self.document.blocks[a.min(b)], &self.document.blocks[a.max(b)]);
        let ends = leaves_of(first).first().zip(leaves_of(last).last()).map(|(a, b)| Selection {
            anchor: Pos { block: a.id, offset: 0 },
            focus: Pos { block: b.id, offset: b.text.len() },
        });
        let Some(selection) = ends else { return true };
        let chosen = Chosen { first: first.id, last: last.id, selection };
        if self.over.chosen != Some(chosen) {
            self.over.chosen = Some(chosen);
            self.document.selection = selection;
            self.foreign = None;
            self.typing = None;
            self.show_selection();
            self.repaint = true;
        }
        self.moved = true;
        true
    }

    // Words and paragraphs.

    /// Counts a press in the text and says what it selects.
    pub fn count_click(&mut self, x: f32, y: f32) {
        let now = Instant::now();
        let limit = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
        let count = match self.over.clicked {
            Some((when, at, count))
                if (now - when).as_millis() <= limit as u128 && (x - at.0).hypot(y - at.1) <= DRAG =>
            {
                count % 3 + 1
            }
            _ => 1,
        };
        self.over.clicked = Some((now, (x, y), count));
        self.over.unit = [Unit::Character, Unit::Word, Unit::Block][count as usize - 1];
        self.over.origin = None;
    }

    /// The start of the character that covers `x`; `hit` gives the boundary nearest to it.
    pub fn under(&mut self, place: Place, x: f32) -> usize {
        let after = self.view.caret(place).is_some_and(|c| c.x > x);
        let text = self.document.find(place.block).filter(|_| after).map(|b| b.text.text());
        let last = text.as_ref().and_then(|t| t.get(..place.offset)?.chars().next_back());
        place.offset - last.map_or(0, char::len_utf8)
    }

    /// The word or paragraph around a position.
    pub fn unit_at(&self, pos: Pos) -> Selection {
        let Some(block) = self.document.find(pos.block) else { return Selection::caret(pos.block, pos.offset) };
        let (from, to) = match self.over.unit {
            Unit::Character => (pos.offset, pos.offset),
            Unit::Word => crate::words::around(&block.text.text(), pos.offset),
            Unit::Block => (0, block.text.len()),
        };
        Selection { anchor: Pos { offset: from, ..pos }, focus: Pos { offset: to, ..pos } }
    }

    /// On Windows, a double click takes the spaces after the word along.
    pub fn with_spaces(&self, unit: Selection) -> Selection {
        if self.over.unit != Unit::Word {
            return unit;
        }
        let text = self.document.find(unit.focus.block).map(|b| b.text.text()).unwrap_or_default();
        let rest = text.get(unit.focus.offset..).unwrap_or("");
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t', '\u{a0}']).len();
        Selection { focus: Pos { offset: unit.focus.offset + spaces, ..unit.focus }, ..unit }
    }

    /// The menu of the text, which the old program had from the browser.
    pub fn open_text_menu(&mut self, ui: &BlitzWindow, x: f32, y: f32) {
        let hit = self.view.hit(x, y);
        // The caret goes to the pointer, unless that is in what is selected.
        if let Some(Hit::Text(place)) = hit
            && self.foreign.is_none()
            && self.chosen_rows().is_none()
            && !self.cells().is_some_and(|_| self.in_cells(x, y))
        {
            let within = self.document.span(self.document.selection).iter().any(|(b, from, to)| {
                b.id == place.block && from < to && (*from..=*to).contains(&place.offset)
            });
            if !within {
                self.over.all = None;
                self.go(place, false);
                self.reveal = false;
            }
        }
        let some = !self.document.selection.collapsed() || self.foreign.is_some() || self.atom().is_some() || self.cells().is_some();
        ui.set_text_menu_selected(some);
        ui.set_text_menu_editable(self.foreign.is_none());
        ui.set_can_undo(self.document.can_undo());
        ui.set_can_redo(self.document.can_redo());
        let zoom = self.zoom();
        ui.set_popup_x(ui.get_area_x() + x * zoom);
        ui.set_popup_y(ui.get_area_y() + y * zoom);
        ui.set_popup("text".into());
        self.moved = true;
        ui.window().request_redraw();
    }

    pub fn text_command(&mut self, ui: &BlitzWindow, command: &str) {
        ui.set_popup(Default::default());
        ui.invoke_focus_editor();
        match command {
            "undo" => self.undo(false),
            "redo" => self.undo(true),
            "cut" => self.cut(),
            "copy" => self.copy_and_say(),
            "paste" => self.paste(false),
            "paste-plain" => self.paste(true),
            _ => self.select_all(),
        }
        self.moved = true;
    }

    /// The selection from the first word or paragraph to the one at `pos`.
    pub fn grown(&self, pos: Pos) -> Selection {
        let here = self.unit_at(pos);
        let Some(origin) = self.over.origin else { return here };
        let before = self.document.ordered(Selection { anchor: origin.anchor, focus: here.anchor });
        if before.is_ok_and(|(first, _)| first == origin.anchor) {
            Selection { anchor: origin.anchor, focus: here.focus }
        } else {
            Selection { anchor: origin.focus, focus: here.anchor }
        }
    }

    /// Whether the last press was released where it was made.
    pub fn is_click(&self, x: f32, y: f32) -> bool {
        self.over.clicked.is_some_and(|(_, at, count)| count == 1 && (x - at.0).hypot(y - at.1) < DRAG)
    }

    // The selection toolbar.

    pub fn format_command(&mut self, command: &str) {
        let mark = match command {
            "bold" => Mark::Bold,
            "italic" => Mark::Italic,
            "strike" => Mark::Strike,
            "underline" => Mark::Underline(Underline::Solid),
            "wavyUnderline" => Mark::Underline(Underline::Wavy),
            "dotUnderline" => Mark::Underline(Underline::Dots),
            _ => {
                let revision = self.document.clear_marks(self.document.selection);
                self.edit(revision, false);
                return;
            }
        };
        self.toggle(mark);
    }

    pub fn open_colors(&mut self, ui: &BlitzWindow, kind: &str, x: f32, y: f32) {
        if self.over.reopens(ui, "colors", kind.into()) {
            return;
        }
        let marks = self.document.marks_for(self.document.selection);
        let current = match kind {
            "highlight" => marks.highlight,
            "text" => marks.color,
            _ => marks.underline_color,
        };
        self.over.colors = Some((kind.into(), self.document.selection));
        let lang = self.shell.lang;
        let highlight = kind == "highlight";
        let color = current.as_deref().and_then(color_of);
        ui.set_color_current(color.unwrap_or_default());
        ui.set_color_set(current.is_some());
        ui.set_color_none(lang.text(if highlight { "editor.highlightNone" } else { "editor.colorNone" }).into());
        ui.set_color_custom(lang.text(if highlight { "editor.highlightCustom" } else { "editor.colorCustom" }).into());
        ui.set_popup_x(x);
        ui.set_popup_y(y);
        ui.set_popup("colors".into());
        self.moved = true;
    }

    pub fn pick_color(&mut self, color: Option<String>) {
        let Some((kind, selection)) = self.over.colors.take() else { return };
        self.apply_color(&kind, selection, color);
    }

    /// The system's colour dialog.
    pub fn custom_color(&mut self) {
        let Some((kind, selection)) = self.over.colors.take() else { return };
        let marks = self.document.marks_for(selection);
        let now = match kind.as_str() {
            "highlight" => marks.highlight,
            "text" => marks.color,
            _ => marks.underline_color,
        };
        let ticket = self.ticket();
        shell::pick_system_color(&now.unwrap_or_default(), move |state, color| {
            if state.unchanged_since(ticket) {
                state.apply_color(&kind, selection, Some(color));
            }
        });
    }

    fn apply_color(&mut self, kind: &str, selection: Selection, color: Option<String>) {
        let ruled = self.document.selected(selection).is_ok_and(|parts| {
            parts.iter().any(|(id, from, to)| {
                let text = self.document.find(*id).map(|b| b.text.slice(*from, *to)).unwrap_or_default();
                text.0.iter().any(|(_, marks)| marks.underline.is_some())
            })
        });
        let revision = self.document.format(selection, &|marks| match kind {
            "highlight" => marks.highlight = color.clone(),
            "text" => marks.color = color.clone(),
            _ => {
                marks.underline_color = color.clone();
                if color.is_some() && !ruled {
                    marks.underline = Some(Underline::Wavy);
                }
            }
        });
        self.edit(revision, false);
    }

    // Links.

    /// Opens the link at a point, if there is one.
    pub fn follow_link(&mut self, x: f32, y: f32) -> bool {
        let Some(target) = self.view.link_at(x, y).and_then(|(node, _)| self.view.target(node)) else { return false };
        match target {
            Target::Chip { page, path, id } => {
                let root = self.shell.root();
                let known = id.as_ref().zip(root).and_then(|(id, root)| links::resolve_link_id(&root, id).ok());
                let mut place = path.clone();
                if let Some(known) = known.map(|p| p.to_string_lossy().into_owned()).filter(|p| !p.is_empty()) {
                    if known != path {
                        let heal = |chip: &Chip| (chip.id == id && chip.path == path).then(|| Chip { path: known.clone(), ..chip.clone() });
                        if let Some(revision) = self.document.change_chips(heal) {
                            self.edit(Ok(revision), false);
                        }
                    }
                    place = known;
                }
                self.open_local(id.unwrap_or_else(|| place.clone()), place, page);
            }
            Target::Web(href) if href.starts_with('#') => {}
            Target::Web(href) if has_scheme(&href) && !is_drive_path(&href) => open_url(href),
            Target::Web(href) if href.starts_with("//") => open_url(format!("https:{href}")),
            Target::Web(href) => {
                let place = href.split(['?', '#']).next().unwrap_or_default();
                let place = percent_encoding::percent_decode_str(place).decode_utf8().map_or(place.into(), |p| p.into_owned());
                let lower = place.to_lowercase();
                let page = lower.ends_with(".md") || lower.ends_with(".txt");
                self.open_local(href, place, page);
            }
        }
        true
    }

    /// `key` is what the link is known by if it leads nowhere.
    fn open_local(&mut self, key: String, place: String, page: bool) {
        let note = self.shell.path().unwrap_or(Path::new("")).to_owned();
        let tab = self.shell.active;
        shell::aside(
            move || {
                let path = workspace::resolve_file_link(&note, Path::new(&place)).ok().filter(|p| workspace::file_exists(p))?;
                (page || workspace::open_with_default_app(&path).is_ok()).then_some(path)
            },
            move |_, state, path| {
                let opened = match path {
                    Some(path) if page => state.open(&path, true, false, true),
                    path => path.is_some(),
                };
                if opened {
                    state.over.invalid.remove(&key);
                } else {
                    state.over.invalid.insert(key);
                    let message = state.shell.lang.text("toast.openFailed");
                    state.shell.say(message);
                }
                if state.shell.active == tab {
                    state.show_notes();
                }
            },
        );
    }

    /// Marks for links that led nowhere.
    pub fn invalid_links(&self, notes: &mut crate::blitz_view::Notes) {
        if self.over.invalid.is_empty() {
            return;
        }
        let bad = |key: &str| self.over.invalid.contains(key);
        for leaf in leaves(&self.document.blocks) {
            let mut from = 0;
            for (text, marks) in &leaf.text.0 {
                let to = from + text.len();
                let class = match (&marks.chip, &marks.link) {
                    (Some(chip), _) if bad(chip.id.as_ref().unwrap_or(&chip.path)) => Some("link-chip-invalid"),
                    (None, Some(link)) if link.iter().any(|(k, v)| k == "href" && bad(v)) => Some("link-path-invalid"),
                    _ => None,
                };
                if let Some(class) = class {
                    notes.entry(leaf.id).or_default().push(Note { from, to, class });
                }
                from = to;
            }
        }
    }

    /// A right click on a web link opens the dialog for it.
    pub fn edit_link(&mut self, ui: &BlitzWindow, x: f32, y: f32) -> bool {
        let Some(Target::Web(href)) = self.view.link_at(x, y).and_then(|(node, _)| self.view.target(node)) else { return false };
        let Some(Hit::Text(place)) = self.view.hit(x, y) else { return false };
        let Some(block) = self.document.find(place.block) else { return false };
        // The runs with this link around the point.
        let (mut at, mut range) = (0, None::<(usize, usize)>);
        for (text, marks) in &block.text.0 {
            let end = at + text.len();
            let same = marks.link.as_ref().is_some_and(|l| l.iter().any(|(k, v)| k == "href" && *v == href));
            range = match range {
                Some((from, to)) if same && to == at => Some((from, end)),
                Some((from, to)) if (from..=to).contains(&place.offset) => Some((from, to)),
                _ if same => Some((at, end)),
                other => other,
            };
            at = end;
        }
        let Some((from, to)) = range else { return false };
        ui.set_link_url(href.as_str().into());
        ui.set_link_text(block.text.slice(from, to).plain().into());
        ui.set_link_editing(true);
        ui.set_link_open(true);
        self.shell.link = Some((shell::LinkUse::Edit(place.block, from, to), self.ticket()));
        true
    }

    /// The answer of the link dialog: 0 cancel, 1 use it, 2 remove the link.
    pub fn link_answer(&mut self, ui: &BlitzWindow, choice: i32) {
        ui.set_link_open(false);
        ui.invoke_focus_editor();
        let Some((what, ticket)) = self.shell.link.take() else { return };
        let url = ui.get_link_url().trim().to_owned();
        if choice == 0 || (choice == 1 && url.is_empty()) {
            return;
        }
        if !self.unchanged_since(ticket) {
            return;
        }
        let href = address(&url);
        let text = ui.get_link_text().trim().to_owned();
        let title = if text.is_empty() { href.clone() } else { text };
        match what {
            shell::LinkUse::Insert(how) => self.set_type(BlockType::Link(href, title), how),
            shell::LinkUse::Edit(block, from, to) => {
                let range = Selection { anchor: Pos { block, offset: from }, focus: Pos { block, offset: to } };
                let revision = if choice == 2 {
                    self.document.format(range, &|marks| marks.link = None)
                } else {
                    let old = self.document.find(block).map(|b| b.text.marks_after(from)).unwrap_or_default();
                    let marks = Marks { link: Some(vec![("href".into(), href)]), ..old };
                    self.document.replace(range, &title, &marks)
                };
                self.foreign = None;
                self.edit(revision, false);
            }
        }
    }

    // Code blocks.

    pub fn open_languages(&mut self, ui: &BlitzWindow, block: BlockId) {
        let Some(area) = self.view.language_area(block) else { return };
        let zoom = self.zoom();
        let language = match self.document.find(block).map(|b| &b.kind) {
            Some(Kind::Code(language)) => language.clone().unwrap_or("plaintext".into()),
            _ => return,
        };
        if self.over.reopens(ui, "language", block.to_string()) {
            return;
        }
        self.over.menu = Some(block);
        ui.set_code_highlight(match language.as_str() {
            "sql" => 1,
            "java" => 2,
            _ => 0,
        });
        ui.set_code_language(language.into());
        ui.set_code_width(area.width * zoom);
        ui.set_popup_x(ui.get_area_x() + area.x * zoom);
        ui.set_popup_y(ui.get_area_y() + (area.y + area.height) * zoom + 1.);
        ui.set_popup("language".into());
    }

    pub fn pick_language(&mut self, language: &str) {
        if let Some(block) = self.over.menu.take() {
            let selection = self.document.selection;
            let revision = self.document.set_kind(block, Kind::Code(Some(language.into())));
            self.edit(revision, false);
            self.document.selection = selection;
            self.reveal = false;
        }
    }

    // Showing it all.

    /// Where the handle goes: its line (x is the handle's left edge), and the size of a button, both
    /// as large as on the screen: what the old app adds there did not grow with the page.
    fn handle_place(&mut self, row: BlockId, y: Option<f32>) -> Option<(Area, f32)> {
        let column = self.column();
        let zoom = self.zoom();
        if self.document.find(row).is_some_and(|b| matches!(b.kind, Kind::Table { .. })) {
            let table = self.view.table_area(row)?;
            let (top, bottom) = (table.y.max(0.) * zoom, (table.y + table.height).min(self.view.height()) * zoom);
            let size = if 28. * zoom >= 30. { 30. } else { 28. };
            if bottom <= top {
                return None;
            }
            let height = size * zoom;
            let area = Area { x: table.x * zoom - 2. * size - 12., y: (top + bottom - height) / 2., width: 0., height };
            return Some((area, height));
        }
        let (top, height) = if row == BELOW {
            let last = self.document.blocks.last()?.id;
            let area = self.view.area(last)?;
            // One line of text, with its margin.
            (area.y + area.height + 6.4, 25.6)
        } else {
            self.view.handle_line(row, y)?
        };
        // From where the letters begin, not the line, and at least 24px down.
        let block = self.document.find(row);
        let text = block.is_none_or(|b| !b.kind.atom() && !matches!(b.kind, Kind::Code(_)));
        let size = if !text { None } else { block.map_or(Some(16.), |b| self.view.font(leaves_of(b).first()?.id).map(|f| f.0)) };
        let letters = size.map_or(height, |s| (s * 1.33).min(height));
        let y = (top + (height - letters) / 2.) * zoom;
        let area = Area { x: (column.x - MARGIN) * zoom + 2., y, width: 0., height: (letters * zoom).max(24.) };
        Some((area, if area.height >= 30. { 30. } else { 28. } * zoom))
    }

    /// Only the handle, as the pointer moves.
    pub fn place_handle(&mut self, ui: &BlitzWindow) {
        let row = self.handle_row(ui.get_editor_focused());
        let place = row.and_then(|(row, y)| self.handle_place(row, y));
        ui.set_handle_visible(place.is_some());
        if let Some((area, _)) = place {
            ui.set_handle_x(area.x);
            ui.set_handle_y(area.y);
            ui.set_handle_height(area.height);
        }
    }

    pub fn place_overlays(&mut self, ui: &BlitzWindow) {
        self.track();
        let focused = ui.get_editor_focused();
        let zoom = self.zoom();
        let rect = |a: Area| crate::Spot { x: a.x * zoom, y: a.y * zoom, width: a.width * zoom, height: a.height * zoom };
        let column = self.column();
        self.place_handle(ui);

        let hinting = self.hinting();
        if hinting {
            let block = self.document.selection.anchor.block;
            let caret = self.view.caret(Place { block, offset: 0, upstream: false });
            if let Some((caret, (size, weight))) = caret.zip(self.view.font(block)) {
                ui.set_hint_x(caret.x * zoom);
                ui.set_hint_y(caret.y * zoom);
                ui.set_hint_height(caret.height * zoom);
                ui.set_hint_size(size * zoom);
                ui.set_hint_weight(weight as i32);
            }
        }
        ui.set_hint_visible(hinting);

        // The slash menu.
        let slash = self.over.slash.as_ref().filter(|_| focused).map(|s| (s.items.clone(), s.chosen));
        if let Some((items, chosen)) = &slash {
            let focus = self.document.selection.focus;
            if let Some(caret) = self.view.caret(Place { block: focus.block, offset: focus.offset, upstream: false }) {
                ui.set_slash_x(caret.x * zoom);
                ui.set_slash_y((caret.y + caret.height + 4.) * zoom);
            }
            let keys: Vec<SharedString> = items.iter().map(|i| TYPES[*i].0.into()).collect();
            use slint::Model;
            if !ui.get_slash_open() || !ui.get_slash_items().iter().map(|i| i.key).eq(keys) {
                ui.set_slash_items(entries(self.shell.lang, items.iter().copied()));
            }
            ui.set_slash_chosen(*chosen as i32);
        }
        ui.set_slash_open(slash.is_some());

        // The toolbar.
        let selection = self.document.selection;
        self.place_table(ui);
        let busy = self.dragging || self.table_held() || self.over.resize.is_some() || self.composition.is_some() || self.over.press.is_some() || self.over.menu.is_some();
        let mut toolbar = None;
        if focused && !busy && self.over.all != Some(selection) && !selection.collapsed() && self.foreign.is_none() && ui.get_popup().is_empty() {
            let span: Vec<_> = self.document.span(selection).iter().map(|(b, from, to)| (b.id, *from, *to)).collect();
            if let Some((left, right)) = self.view.text_extent(&span) {
                // Above where the selection starts, even if that is the end of a line.
                let first = span.first().filter(|(id, ..)| self.document.find(*id).is_some_and(|b| b.kind.is_text()));
                let start = first.or(span.iter().find(|(_, from, to)| from < to)).map(|(id, from, _)| (*id, *from));
                let top = start.and_then(|(block, offset)| self.view.caret(Place { block, offset, upstream: false }));
                toolbar = top.map(|top| ((left + right) / 2., top.y));
            }
        }
        ui.set_toolbar_visible(toolbar.is_some());
        if let Some((x, y)) = toolbar {
            ui.set_toolbar_x(x * zoom);
            ui.set_toolbar_y(y * zoom);
        }

        // Chosen, dragged and aimed-at blocks.
        let wide = |a: Area, by: f32| Area { x: column.x - 8., y: a.y - by, width: column.width + 16., height: a.height + 2. * by };
        let mut marked: Vec<Area> = Vec::new();
        if let Some((first, last)) = self.chosen_rows() {
            let ids: Vec<BlockId> = self.document.blocks.iter().map(|b| b.id).collect();
            let index = |id| ids.iter().position(|b| *b == id);
            if let Some((a, b)) = index(first).zip(index(last)) {
                // Only what can be seen, or soon be scrolled to.
                let height = self.view.height();
                let areas = ids[a..=b].iter().filter_map(|id| self.view.area(*id));
                marked.extend(areas.filter(|a| a.y < 2. * height && a.y + a.height > -height).map(|a| wide(a, 4. / zoom)));
            }
        }
        let mut faded = None;
        let mut label = None;
        if let Some(Press::Handle { rows, started: true, .. }) = &self.over.press {
            let rows = *rows;
            if self.over.chosen.is_some() {
                let index = |id| self.document.blocks.iter().position(|b| b.id == id).unwrap_or(0);
                let count = index(rows.1) + 1 - index(rows.0);
                label = Some(self.shell.lang.format("editor.blockCount", &[("n", &count.to_string())]));
            } else {
                faded = self.view.area(rows.0);
                label = self.drag_label(rows.0);
            }
        } else if let Some(row) = self.over.menu.filter(|_| ui.get_popup() == "block-actions") {
            let by = 1. / zoom;
            marked.extend(self.view.area(row).map(|a| Area { x: column.x - 8. * by, width: column.width + 16. * by, ..wide(a, 4. * by) }));
        }
        let mut line = None;
        if let Some((target, after)) = self.over.drop {
            if let Some(area) = self.view.area(target) {
                marked.push(wide(area, 0.));
                let y = if after { area.y + area.height } else { area.y };
                line = Some(Area { x: column.x - MARGIN, y: y - 2., width: column.width + 2. * MARGIN, height: 4. });
            }
        }
        let marquee = match &self.over.press {
            Some(Press::Margin { at, started: true, .. }) => {
                let (x, y) = self.pointer;
                Some(Area { x: x.min(at.0), y: y.min(at.1), width: (x - at.0).abs(), height: (y - at.1).abs() })
            }
            _ => None,
        };
        let faint = label.is_some() && self.over.chosen.is_some();
        if self.view.set_marks(marked, if faint { 0.072 } else { 0.13 }) {
            self.repaint = true;
            ui.window().request_redraw();
        }
        ui.set_faded_box(faded.map(rect).unwrap_or_default());
        ui.set_drop_box(line.map(rect).unwrap_or_default());
        ui.set_marquee_box(marquee.map(rect).unwrap_or_default());
        if let Some((text, (x, y))) = self.table_ghost() {
            label = Some(text);
            ui.set_block_ghost_x(ui.get_area_x() + x * zoom);
            ui.set_block_ghost_y(ui.get_area_y() + y * zoom);
        }
        ui.set_block_ghost(label.unwrap_or_default().into());
    }

    fn drag_label(&self, row: BlockId) -> Option<String> {
        let block = self.document.find(row)?;
        let text: String = leaves_of(block).iter().map(|l| l.text.plain()).collect();
        let text = text.trim();
        if !text.is_empty() {
            let short: String = text.chars().take(40).collect();
            return Some(if short.len() < text.len() { format!("{short}…") } else { short });
        }
        let key = match self.document.block_type(row) {
            Some(BlockType::Heading(level)) => format!("h{level}"),
            Some(BlockType::Bullet) => "bulletList".into(),
            Some(BlockType::Ordered) => "orderedList".into(),
            Some(BlockType::Tasks) => "taskList".into(),
            Some(BlockType::Toggle) => "toggleList".into(),
            Some(BlockType::Callout) => "callout".into(),
            Some(BlockType::Quote) => "blockquote".into(),
            Some(BlockType::Code) => "codeBlock".into(),
            Some(BlockType::Columns(count)) => format!("columns{count}"),
            Some(BlockType::Rule) => "horizontalRule".into(),
            Some(BlockType::Table(_)) => "table".into(),
            _ => return Some(self.shell.lang.text("editor.contentBlock").into()),
        };
        Some(self.shell.lang.text(&format!("block.{key}")).into())
    }

    /// Whether the placeholder shows: with the selection starting in a top-level block that is empty.
    fn hinting(&self) -> bool {
        if self.composition.is_some() || self.foreign.is_some() {
            return false;
        }
        // Also while selecting from there.
        let caret = blocks::find(&self.document.blocks, self.document.selection.anchor.block);
        let Some(block) = caret.map(|path| &self.document.blocks[path[0]]) else { return false };
        let empty = leaves_of(block).iter().all(|l| l.kind.is_text() && !matches!(l.kind, Kind::Code(_)) && l.text.is_empty());
        empty && !matches!(block.kind, Kind::Table { .. })
    }

    /// Where the link under the pointer begins: an inline element has no area of its own.
    fn link_start(&mut self, x: f32, y: f32) -> Option<crate::blitz_view::Caret> {
        let Some(Hit::Text(place)) = self.view.hit(x, y) else { return None };
        let block = self.document.find(place.block)?;
        let (mut at, mut start, mut before) = (0, 0, None);
        for (text, marks) in &block.text.0 {
            if marks.link != before {
                (start, before) = (at, marks.link.clone());
            }
            at += text.len();
            if before.is_some() && place.offset >= start && place.offset <= at {
                let offset = start;
                return self.view.caret(Place { block: place.block, offset, upstream: false });
            }
        }
        None
    }

    /// What the pointer looks like over the page, and the address of the link there.
    pub fn point(&mut self, ui: &BlitzWindow, x: f32, y: f32) {
        let link = self.view.link_at(x, y);
        let control = self.view.control_at(x, y).is_some();
        let column = self.column();
        let inside = x >= column.x && x <= column.x + column.width;
        ui.set_page_cursor(if link.is_some() || control { 2 } else { i32::from(!inside) });
        let text = match link.and_then(|(node, _)| self.view.target(node)) {
            Some(Target::Web(href)) => {
                if let Some(start) = self.link_start(x, y) {
                    let zoom = self.zoom();
                    ui.set_tip_x(start.x * zoom);
                    // 4px below the letters, whose line is 1.6 times as high as their size.
                    ui.set_tip_y((start.y + start.height * (0.5 + 1.33 / 1.6 / 2.) + 4.) * zoom);
                }
                href
            }
            _ => String::new(),
        };
        ui.set_tip(text.into());
    }
}

fn open_url(url: String) {
    std::thread::spawn(move || {
        let _ = workspace::open_url(&url);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (typed, kept) in [
            ("a.b/c", "https://a.b/c"),
            ("http://a.b", "http://a.b"),
            ("mailto:x@y.z", "mailto:x@y.z"),
            ("./页.md", "./页.md"),
            ("..\\x", "..\\x"),
            ("/x", "/x"),
        ] {
            assert_eq!(address(typed), kept);
        }
        assert!(is_drive_path("C:\\a.md") && !is_drive_path("c:a"));
    }

    #[test]
    fn colors_and_types() {
        assert_eq!(color_of("#d92635"), Some(slint::Color::from_rgb_u8(0xd9, 0x26, 0x35)));
        assert_eq!(color_of("#fa0"), Some(slint::Color::from_rgb_u8(0xff, 0xaa, 0)));
        assert_eq!(color_of("red"), None);
        for (key, ..) in TYPES {
            assert_eq!(plain_type(key, 872.).is_none(), ["webLink", "newPage", "fileLink"].contains(&key), "{key}");
            assert!(!Lang::Zh.text(&format!("block.{key}")).contains("block."), "{key}");
        }
        assert_eq!(plain_type("table", 872.), Some(BlockType::Table(vec![291, 291, 290])));
    }

}
