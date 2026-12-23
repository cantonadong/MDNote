//! Tables with the pointer: the grips, borders and strips around the one under it, and choosing
//! cells (Editor.svelte, nodes/table.ts).

use super::*;
use crate::{
    TableBit,
    blitz_view::{Area, TableShape},
    blocks::leaves,
    tables::{self, Grid},
};
use mdnote_core::table::{self, Content, Coord, Direction, Map, Rect};

/// Beside the borders of a cell, a press chooses the cell and not a place in its text.
const EDGE: f32 = 8.;
/// What the strips have to be dragged before that counts.
const DEAD: f32 = 12.;
const NEW_ROW: f32 = 32.;
const NEW_COLUMN: f32 = 200.;
const STRIP: f32 = 18.;

/// What can be pressed around a table. Rows and columns are counted without the generated
/// column, borders with it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Zone {
    Border(usize),
    Row(usize),
    AddRow,
    Column(usize),
    /// Between a table that is cut off and the strip to add columns.
    Bridge,
    AddColumn,
}

struct Press {
    table: BlockId,
    zone: Zone,
    at: (f32, f32),
    now: (f32, f32),
    started: bool,
    shape: TableShape,
    /// Generated columns.
    offset: usize,
    /// How many rows or columns at the end are empty and may go.
    spare: usize,
    slot: usize,
    /// How many rows or columns come or, with `true`, go.
    adjust: Option<(usize, bool)>,
    label: String,
}

/// A rectangle of cells from the one to the other, with the selection that stands for it.
#[derive(Clone, Copy, PartialEq)]
struct Cells {
    table: BlockId,
    anchor: BlockId,
    head: BlockId,
    selection: Selection,
}

/// A press inside a cell.
struct CellPress {
    cell: BlockId,
    at: (f32, f32),
    /// Chooses cells; from inside a cell it does so once it leaves it.
    choosing: bool,
}

const FADE: std::time::Duration = std::time::Duration::from_millis(120);

#[derive(Default)]
pub struct Tabling {
    /// The table with the pointer, its row and column, and what is under the pointer.
    over: Option<BlockId>,
    row: Option<usize>,
    column: Option<usize>,
    lit: Option<Zone>,
    press: Option<Press>,
    cells: Option<Cells>,
    cell_press: Option<CellPress>,
    /// The menu of the chosen cells: shown, and whether it stays until the pointer moves.
    menu: bool,
    pinned: bool,
    /// Since when the bars of a picture are fading away.
    leaving: Option<std::time::Instant>,
    hiding: slint::Timer,
    /// What the row or column menu is for.
    target: Option<(BlockId, usize)>,
}

fn contains(area: Area, x: f32, y: f32) -> bool {
    (area.x..=area.x + area.width).contains(&x) && (area.y..=area.y + area.height).contains(&y)
}

impl TableShape {
    /// The part of the table that is not scrolled away sideways.
    fn visible(&self) -> (f32, f32) {
        let left = self.xs[0].max(self.left);
        (left, self.xs[self.xs.len() - 1].min(self.right).max(left))
    }

    fn top(&self) -> f32 {
        self.ys[0]
    }

    fn bottom(&self) -> f32 {
        self.ys[self.ys.len() - 1]
    }

    /// A row or column between two of these edges.
    fn at(edges: &[f32], at: f32) -> Option<usize> {
        edges.windows(2).position(|e| (e[0]..=e[1]).contains(&at))
    }

    /// Where the strip that adds columns is: at the last one, or at the edge of the pane.
    fn add_column(&self, pane: f32) -> f32 {
        let right = self.xs[self.xs.len() - 1];
        if right <= self.right { right } else { pane - STRIP - 2. }
    }

    fn widths(&self) -> Vec<f64> {
        self.xs.windows(2).map(|x| (x[1] - x[0]) as f64).collect()
    }

    fn row_grip(&self, row: usize) -> Area {
        // On the first line of the grid in sight.
        let line = self.xs.iter().copied().find(|x| (self.left - 2. ..=self.right).contains(x)).unwrap_or(self.left);
        Area { x: line - 8., y: (self.ys[row] + self.ys[row + 1]) / 2. - 15., width: 16., height: 30. }
    }

    fn column_grip(&self, column: usize, height: f32) -> Option<Area> {
        let (from, to) = self.visible();
        let (left, right) = (self.xs[column].max(from), self.xs[column + 1].min(to));
        let line = self.ys.iter().copied().find(|y| (0. ..=height).contains(y)).unwrap_or(0.);
        (right - left >= 24.).then(|| Area { x: (left + right) / 2. - 15., y: line - 15., width: 30., height: 30. })
    }
}

/// Where dropping on `slot` puts a row or column.
fn drop_line(edges: &[f32], slot: usize) -> f32 {
    edges[slot.min(edges.len() - 1)]
}

impl State {
    /// Changes a table without scrolling to the caret.
    fn work_on(&mut self, table: BlockId, change: impl FnOnce(&mut Grid, &Content<blocks::Nodes>) -> bool) {
        match self.document.change_table(table, |grid, content| (change(grid, content), None)) {
            Ok(Some(revision)) => {
                self.foreign = None;
                self.edit(Ok(revision), false);
                self.reveal = false;
            }
            Ok(None) => {}
            Err(ReadOnly) => self.notice = Some(READ_ONLY.into()),
        }
    }

    fn generated(&self, table: BlockId) -> usize {
        self.document.find(table).map_or(0, |t| usize::from(matches!(t.kind, Kind::Table { index: true, .. })))
    }

    /// The cell at a point: its table, itself and where it is.
    fn cell_at(&mut self, x: f32, y: f32) -> Option<(BlockId, BlockId, Area)> {
        let leaf = self.view.leaf_at(x, y)??;
        let (table, (row, i)) = self.document.cell_of(leaf)?;
        let cell = self.document.find(table)?.children.get(row)?.children.get(i)?.id;
        let area = self.view.area(cell)?;
        let shape = self.view.table_shape(table)?;
        (contains(area, x, y) && (shape.left..=shape.right).contains(&x)).then_some((table, cell, area))
    }

    fn zone_at(&self, table: BlockId, shape: &TableShape, x: f32, y: f32) -> Option<Zone> {
        let (left, right) = shape.visible();
        let (top, bottom) = (shape.top(), shape.bottom());
        let offset = self.generated(table);
        let strip = shape.add_column(self.view.width());
        let inside = (top..=bottom).contains(&y);
        if inside && (strip..=strip + STRIP).contains(&x) {
            return Some(Zone::AddColumn);
        }
        if inside && x > right && x < strip {
            return Some(Zone::Bridge);
        }
        let grip = self.over.table.column.and_then(|c| Some((c, shape.column_grip(c + offset, self.view.height())?)));
        if let Some((column, _)) = grip.filter(|(_, area)| contains(*area, x, y)) {
            return Some(Zone::Column(column));
        }
        if (bottom..=bottom + STRIP).contains(&y) && (left..=right).contains(&x) {
            return Some(Zone::AddRow);
        }
        if let Some(row) = self.over.table.row.filter(|r| contains(shape.row_grip(*r), x, y)) {
            return Some(Zone::Row(row));
        }
        let border = shape.xs.iter().skip(1 + offset).position(|b| (x - b).abs() <= 5.)?;
        (inside && (left - 5. ..=right + 5.).contains(&x)).then_some(Zone::Border(border + offset))
    }

    /// Follows the pointer (`None`: it left). Returns the pointer's shape over the table's own
    /// controls.
    pub fn hover_table(&mut self, at: Option<(f32, f32)>) -> Option<i32> {
        if self.over.table.press.is_some() {
            return None;
        }
        let Some((x, y)) = at else {
            self.leave_table();
            return None;
        };
        if let Some((table, _, _)) = self.cell_at(x, y) {
            let shape = self.view.table_shape(table)?;
            let offset = self.generated(table);
            let column = TableShape::at(&shape.xs[offset..], x);
            let shown = column.filter(|c| shape.column_grip(c + offset, self.view.height()).is_some());
            let known = &mut self.over.table;
            (known.over, known.row, known.column) = (Some(table), TableShape::at(&shape.ys, y), shown);
        }
        let table = self.over.table.over?;
        let zone = self.view.table_shape(table).and_then(|shape| {
            let known = &mut self.over.table;
            known.row = known.row.filter(|r| r + 1 < shape.ys.len());
            let zone = self.zone_at(table, &shape, x, y);
            let (left, right) = shape.visible();
            let inside = (left..=right).contains(&x) && (shape.top()..=shape.bottom()).contains(&y);
            (zone.is_some() || inside).then_some(zone)
        });
        let Some(zone) = zone else {
            self.leave_table();
            return None;
        };
        self.over.table.lit = zone;
        zone.map(|zone| match zone {
            Zone::Border(_) => 3,
            Zone::Row(_) | Zone::Column(_) => 4,
            Zone::AddRow | Zone::AddColumn => 2,
            Zone::Bridge => 1,
        })
    }

    /// Lets go of the table's controls and of a press in a cell.
    pub fn leave_strip(&mut self) {
        self.over.table.cell_press = None;
        if self.over.table.press.take().is_some() {
            self.view.size_columns(None);
            self.leave_table();
        }
    }

    /// It is text that is selected now, or the caret that was moved.
    pub fn leave_cells(&mut self) {
        let known = &mut self.over.table;
        if known.cells.take().is_some() {
            known.menu = false;
            known.pinned = false;
            self.moved = true;
        }
    }

    fn leave_table(&mut self) {
        let known = &mut self.over.table;
        (known.over, known.row, known.column, known.lit) = (None, None, None, None);
    }

    /// A press on one of the table's controls; returns whether it was.
    pub fn press_table(&mut self, ui: &BlitzWindow, x: f32, y: f32) -> bool {
        self.hover_table(Some((x, y)));
        let known = &self.over.table;
        let Some((table, zone)) = known.over.zip(known.lit).filter(|(_, zone)| *zone != Zone::Bridge) else { return false };
        let Some(block) = self.document.find(table) else { return false };
        let grid = tables::grid(block);
        let spare = match zone {
            Zone::AddRow => grid.trailing_empty_row_count(tables::is_empty).min(grid.row_count().saturating_sub(1)),
            Zone::AddColumn => grid.trailing_empty_column_count(tables::is_empty).min(grid.col_count().saturating_sub(1)),
            _ => 0,
        };
        let offset = self.generated(table);
        let label = self.table_label(&grid, zone);
        let Some(shape) = self.view.table_shape(table) else { return false };
        ui.set_page_cursor(match zone {
            Zone::Border(_) => 3,
            Zone::Row(_) | Zone::Column(_) => 5,
            Zone::AddRow => 6,
            _ => 7,
        });
        self.over.table.press = Some(Press {
            table,
            zone,
            at: (x, y),
            now: (x, y),
            started: false,
            shape,
            offset,
            spare,
            slot: 0,
            adjust: None,
            label,
        });
        self.moved = true;
        true
    }

    /// What the row or column that is dragged says.
    fn table_label(&self, grid: &Grid, zone: Zone) -> String {
        let map = Map::new(grid);
        let text = |at: Coord| {
            let (row, i) = map.owner(at)?;
            let leaves = leaves(&grid.rows[row][i].content);
            let text: String = leaves.iter().map(|l| l.text.plain()).collect();
            Some(text.trim().to_owned()).filter(|t| !t.is_empty())
        };
        let (parts, key, n): (Vec<String>, _, _) = match zone {
            Zone::Row(row) => {
                let cells = grid.rows[row].iter().map(|c| leaves(&c.content).iter().map(|l| l.text.plain()).collect::<String>());
                (cells.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect(), "table.rowLabel", row)
            }
            Zone::Column(column) => {
                let x = column + usize::from(grid.show_index_column);
                ((0..map.height.min(3)).filter_map(|y| text((y, x))).collect(), "table.colLabel", column)
            }
            _ => return String::new(),
        };
        let text = parts.join(" · ");
        if text.is_empty() {
            return self.shell.lang.format(key, &[("n", &(n + 1).to_string())]);
        }
        let short: String = text.chars().take(40).collect();
        if short.len() < text.len() { format!("{short}…") } else { short }
    }

    /// The pointer moved with one of the table's controls held, or let go of it (`done`).
    /// Returns whether there is one.
    pub fn drag_table(&mut self, ui: &BlitzWindow, x: f32, y: f32, done: bool) -> bool {
        let Some(press) = &mut self.over.table.press else { return false };
        press.now = (x, y);
        let (dx, dy) = (x - press.at.0, y - press.at.1);
        // New rows and columns count what the pointer went on the screen.
        let zoom = self.shell.zoom as f32 / 100.;
        let (wide, high) = (dx * zoom, dy * zoom);
        let shape = &press.shape;
        match press.zone {
            Zone::Border(_) => press.started |= dx.abs() > 3.,
            Zone::Row(_) | Zone::Column(_) => {
                press.started |= dx.hypot(dy) >= 4.;
                let row = matches!(press.zone, Zone::Row(_));
                let (edges, at) = if row { (&shape.ys[..], y) } else { (&shape.xs[press.offset..], x) };
                let middles: Vec<f64> = edges.windows(2).map(|e| ((e[0] + e[1]) / 2.) as f64).collect();
                press.slot = table::slot_index(&middles, at as f64);
            }
            Zone::AddRow => {
                let row = (shape.bottom() - shape.top()) / (shape.ys.len() - 1).max(1) as f32;
                press.adjust = if high > DEAD {
                    Some(((high / NEW_ROW).ceil() as usize, false))
                } else if high < -DEAD {
                    Some((((-dy / row).ceil() as usize).min(press.spare), true)).filter(|a| a.0 > 0)
                } else {
                    None
                };
            }
            Zone::AddColumn => {
                press.adjust = if wide > DEAD {
                    Some(((wide / NEW_COLUMN).ceil() as usize, false))
                } else if wide < -DEAD {
                    // Every column that the pointer has got into.
                    let end = shape.xs[shape.xs.len() - 1];
                    let within = shape.xs[press.offset + 1..].iter().filter(|x| end - **x < -dx).count();
                    Some((within.min(press.spare), true)).filter(|a| a.0 > 0)
                } else {
                    None
                };
            }
            Zone::Bridge => {}
        }
        self.moved = true;
        if !done {
            if let Press { table, zone: Zone::Border(border), started: true, .. } = *press {
                let widths = self.resized(border, dx);
                self.view.size_columns(Some((table, widths)));
                self.repaint = true;
            }
            return true;
        }
        let Some(press) = self.over.table.press.take() else { return true };
        self.view.size_columns(None);
        self.repaint = true;
        let (table, started, slot) = (press.table, press.started, press.slot);
        match press.zone {
            Zone::Border(border) => {
                let widths = press.shape.widths();
                if started {
                    self.work_on(table, |grid, _| grid.resize_column(&widths, border, dx as f64));
                } else {
                    let natural = self.view.cell_widths(table);
                    let measure = |at: Coord, _: &blocks::Nodes| natural.get(&at).copied().unwrap_or(0.);
                    self.work_on(table, |grid, _| grid.fit_column_to_content(&widths, border, measure));
                }
            }
            Zone::Row(row) if started => {
                self.work_on(table, |grid, content| grid.move_row(row, table::slot_to_target_index(slot, row), content));
            }
            Zone::Column(column) if started => {
                let to = table::slot_to_target_index(slot, column);
                self.work_on(table, |grid, content| grid.move_column(column, to, content));
            }
            Zone::Row(row) => {
                self.over.table.target = Some((table, row));
                ui.set_table_lines(press.shape.ys.len() as i32 - 1);
                self.open_table_menu(ui, "table-row", x, y);
                return true;
            }
            Zone::Column(column) => {
                let grip = press.shape.column_grip(column + press.offset, self.view.height()).unwrap_or_default();
                self.over.table.target = Some((table, column));
                ui.set_table_lines((press.shape.xs.len() - 1 - press.offset) as i32);
                self.open_table_menu(ui, "table-column", grip.x + 15., grip.y + 15. + 18.);
                return true;
            }
            Zone::AddRow => match press.adjust {
                Some((count, true)) => self.work_on(table, |grid, content| grid.remove_rows(count, tables::is_empty, content)),
                adjust => {
                    let count = adjust.map_or(1, |a| a.0);
                    self.work_on(table, |grid, content| grid.add_rows(grid.row_count(), count, content));
                }
            },
            Zone::AddColumn => match press.adjust {
                Some((count, true)) => self.work_on(table, |grid, content| grid.remove_columns(count, tables::is_empty, content)),
                adjust => {
                    let count = adjust.map_or(1, |a| a.0);
                    self.work_on(table, |grid, content| grid.add_columns(grid.col_count(), count, content));
                }
            },
            Zone::Bridge => {}
        }
        self.leave_table();
        true
    }

    /// The columns' widths with a border dragged by `delta`.
    fn resized(&self, border: usize, delta: f32) -> Vec<u32> {
        let Some(press) = &self.over.table.press else { return Vec::new() };
        let Some(block) = self.document.find(press.table) else { return Vec::new() };
        let widths = press.shape.widths();
        let mut grid = tables::grid(block);
        grid.resize_column(&widths, border, delta as f64);
        let map = Map::new(&grid);
        let set = map.widths.iter().zip(&widths);
        set.map(|(set, was)| if *set > 0 { *set } else { was.round() as u32 }).collect()
    }

    fn open_table_menu(&mut self, ui: &BlitzWindow, name: &str, x: f32, y: f32) {
        let zoom = self.zoom();
        ui.set_popup_x(ui.get_area_x() + x * zoom);
        ui.set_popup_y(ui.get_area_y() + y * zoom);
        ui.set_popup(name.into());
    }

    /// Whether one of the table's controls is held.
    pub fn table_held(&self) -> bool {
        self.over.table.press.is_some()
    }

    pub fn table_menu_closed(&mut self) {
        self.over.table.target = None;
        self.leave_table();
    }

    /// An entry of the row, column, cell or block menus.
    pub fn table_command(&mut self, ui: &BlitzWindow, command: &str) {
        ui.invoke_focus_editor();
        if let Some((table, i)) = self.over.table.target.take() {
            match command {
                "above" | "below" => {
                    let at = i + usize::from(command == "below");
                    self.work_on(table, |grid, content| grid.add_row(at, content));
                }
                "left" | "right" => {
                    let at = i + usize::from(command == "right");
                    self.work_on(table, |grid, content| grid.add_column(at, content));
                }
                "delete-row" => self.work_on(table, |grid, content| grid.row_count() > 1 && grid.delete_row(i, content)),
                "delete-column" => {
                    self.work_on(table, |grid, content| grid.col_count() > 1 && grid.delete_column(i, content));
                }
                _ => {}
            }
            ui.set_popup(Default::default());
            self.leave_table();
            return;
        }
        let Some((table, rect)) = self.cells() else { return };
        match command {
            "copy" => {
                let done = self.copy();
                let message = self.shell.lang.text(if done { "block.copied" } else { "block.copyFailed" });
                self.shell.say(message);
            }
            "clear" => self.clear_cells(),
            "merge" | "split" => {
                self.work_on(table, |grid, _| match command {
                    "merge" => grid.merge_cells(rect, tables::is_blank, |into, from| into.extend(from.iter().cloned())),
                    _ => grid.split_cell((rect.top, rect.left)),
                });
                self.choose_rect(table, rect);
                self.over.table.menu = true;
                self.over.table.pinned = true;
            }
            _ => {
                let rows = if command == "delete-columns" { (0, 0) } else { (rect.top, rect.bottom) };
                let columns = if command == "delete-rows" { (0, 0) } else { (rect.left, rect.right) };
                let cut = Rect { top: rows.0, bottom: rows.1, left: columns.0, right: columns.1 };
                self.over.table.cells = None;
                self.work_on(table, |grid, content| grid.delete_selected_rows_and_columns(cut, content));
            }
        }
        self.moved = true;
    }

    /// The entries that the block menu has for tables.
    pub fn table_block_command(&mut self, table: BlockId, command: &str) {
        let natural = if command == "fit" { self.view.cell_widths(table) } else { Default::default() };
        let total = self.view.table_shape(table).map_or(0., |s| s.xs[s.xs.len() - 1] - s.xs[0]);
        self.work_on(table, |grid, content| match command {
            "index" => grid.set_show_index_column(!grid.show_index_column, content),
            "fit" => grid.fit_columns_to_content(|at, _| natural.get(&at).copied().unwrap_or(0.)),
            _ => grid.distribute_columns_evenly(total.round() as u32),
        });
    }

    // Chosen cells.

    /// The chosen cells: their table and place on its grid.
    pub fn cells(&self) -> Option<(BlockId, Rect)> {
        let cells = self.over.table.cells.filter(|c| c.selection == self.document.selection)?;
        let table = self.document.find(cells.table)?;
        let map = Map::new(&tables::grid(table));
        let origin = |id: BlockId| {
            let mut rows = table.children.iter().enumerate();
            let at = rows.find_map(|(y, row)| Some((y, row.children.iter().position(|c| c.id == id)?)))?;
            map.find_cell(at).map(|r| (r.top, r.left))
        };
        Some((cells.table, map.rect_between(origin(cells.anchor)?, origin(cells.head)?)?))
    }

    fn choose_cells(&mut self, table: BlockId, anchor: BlockId, head: BlockId) {
        let first = self.document.find(head).and_then(|c| leaves(&c.children).first().map(|l| l.id));
        let Some(first) = first else { return };
        let selection = Selection::caret(first, 0);
        let cells = Some(Cells { table, anchor, head, selection });
        if self.over.table.cells == cells && self.document.selection == selection {
            return;
        }
        self.over.table.cells = cells;
        self.document.selection = selection;
        self.foreign = None;
        self.typing = None;
        self.literal = None;
        self.show_selection();
        self.repaint = true;
    }

    pub fn choose_rect(&mut self, table: BlockId, rect: Rect) {
        let Some(block) = self.document.find(table) else { return };
        let map = Map::new(&tables::grid(block));
        let id = |at| map.owner(at).and_then(|(row, i)| Some(block.children.get(row)?.children.get(i)?.id));
        if let Some((a, b)) = id((rect.top, rect.left)).zip(id((rect.bottom - 1, rect.right - 1))) {
            self.choose_cells(table, a, b);
        }
    }

    /// A press in a cell; returns whether it is not one in the text.
    pub fn press_cell(&mut self, x: f32, y: f32) -> bool {
        self.over.table.cell_press = None;
        self.over.table.menu = false;
        let Some((table, cell, area)) = self.cell_at(x, y) else { return false };
        let special = self.view.link_at(x, y).is_some() || self.atom_at(x, y);
        let twice = self.over.unit == Unit::Word;
        // Only two presses are special here.
        self.over.unit = Unit::Character;
        if twice && !special {
            let ends = self.document.find(cell).and_then(|c| {
                let leaves = leaves(&c.children);
                let (first, last) = (leaves.first()?, leaves.last()?);
                Some(Selection { anchor: Pos { block: first.id, offset: 0 }, focus: Pos { block: last.id, offset: last.text.len() } })
            });
            match ends {
                Some(selection) if !selection.collapsed() => {
                    self.over.table.cells = None;
                    self.document.selection = selection;
                    self.foreign = None;
                    self.show_selection();
                }
                _ => {
                    self.choose_cells(table, cell, cell);
                    self.over.table.menu = true;
                    self.over.table.pinned = true;
                }
            }
            self.dragging = false;
            return true;
        }
        let edge = x - area.x <= EDGE || area.x + area.width - x <= EDGE || y - area.y <= EDGE || area.y + area.height - y <= EDGE;
        self.over.table.cell_press = Some(CellPress { cell, at: (x, y), choosing: edge });
        if edge {
            self.choose_cells(table, cell, cell);
        }
        edge
    }

    fn atom_at(&mut self, x: f32, y: f32) -> bool {
        let leaf = self.view.leaf_at(x, y).flatten();
        leaf.and_then(|leaf| self.document.find(leaf)).is_some_and(|b| b.kind.atom())
    }

    /// The pointer moved after a press in a cell; returns whether that does not select text.
    pub fn drag_cell(&mut self, x: f32, y: f32) -> bool {
        let Some(press) = &self.over.table.cell_press else { return false };
        let (cell, choosing) = (press.cell, press.choosing);
        let near = (x - press.at.0).hypot(y - press.at.1) < 5.;
        if !choosing && near {
            return true;
        }
        let Some((table, over, _)) = self.cell_at(x, y) else { return true };
        if !choosing && over == cell {
            return false;
        }
        let same = self.document.find(cell).is_some()
            && self.document.find(table).is_some_and(|t| t.children.iter().any(|row| row.children.iter().any(|c| c.id == cell)));
        if same {
            if let Some(press) = &mut self.over.table.cell_press {
                press.choosing = true;
            }
            self.choose_cells(table, cell, over);
        }
        true
    }

    /// The press in a cell is over; returns whether it chose cells.
    pub fn release_cell(&mut self) -> bool {
        let chose = self.over.table.cell_press.take().is_some_and(|p| p.choosing);
        if chose {
            self.over.table.menu = true;
            self.over.table.pinned = true;
            self.over.table.hiding.stop();
            self.moved = true;
        }
        chose
    }

    /// Shows the menu of the chosen cells while the pointer is there or over them.
    pub fn hover_cells(&mut self, x: f32, y: f32) {
        let over = self.cells().is_some_and(|(table, rect)| {
            self.cells_area(table, rect).is_some_and(|area| contains(area, x, y))
        });
        if self.over.table.cells.is_some() {
            self.hover_cell_menu(over);
        }
    }

    pub fn hover_cell_menu(&mut self, over: bool) {
        let known = &mut self.over.table;
        if over {
            known.hiding.stop();
            known.pinned = false;
            if !std::mem::replace(&mut known.menu, true) {
                self.moved = true;
            }
        } else if std::mem::take(&mut known.pinned) {
        } else if known.menu {
            known.hiding.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(180), || {
                with_app(|_, state| {
                    state.over.table.menu = false;
                    state.moved = true;
                });
            });
        }
    }

    fn cells_area(&mut self, table: BlockId, rect: Rect) -> Option<Area> {
        let shape = self.view.table_shape(table)?;
        let (x, y) = (*shape.xs.get(rect.left)?, *shape.ys.get(rect.top)?);
        Some(Area { x, y, width: shape.xs.get(rect.right)? - x, height: shape.ys.get(rect.bottom)? - y })
    }

    pub fn in_cells(&mut self, x: f32, y: f32) -> bool {
        self.cells().and_then(|(table, rect)| self.cells_area(table, rect)).is_some_and(|area| contains(area, x, y))
    }

    /// Shift and an arrow at the edge of a cell choose it and the next one.
    pub fn cells_from_caret(&mut self, logical: &Key) -> bool {
        let direction = match logical {
            Key::Named(NamedKey::ArrowLeft) => Direction::Left,
            Key::Named(NamedKey::ArrowRight) => Direction::Right,
            Key::Named(NamedKey::ArrowUp) => Direction::Up,
            Key::Named(NamedKey::ArrowDown) => Direction::Down,
            _ => return false,
        };
        let focus = self.document.selection.focus;
        if self.foreign.is_some() {
            return false;
        }
        let Some((table, (row, i))) = self.document.cell_of(focus.block) else { return false };
        let Some(block) = self.document.find(table) else { return false };
        let cell = &block.children[row].children[i];
        let cell_id = cell.id;
        let inside = leaves(&cell.children);
        let back = matches!(direction, Direction::Left | Direction::Up);
        let Some(edge) = (if back { inside.first() } else { inside.last() }) else { return false };
        if edge.id != focus.block {
            return false;
        }
        let map = Map::new(&tables::grid(block));
        let next = map.find_cell((row, i)).and_then(|r| map.next_cell((r.top, r.left), direction)).and_then(|at| map.owner(at));
        let next = next.and_then(|(row, i)| Some(block.children.get(row)?.children.get(i)?.id));
        let end = if back { 0 } else { edge.text.len() };
        if matches!(direction, Direction::Left | Direction::Right) {
            if focus.offset != end {
                return false;
            }
        } else {
            // On the first or last line of the cell.
            let place = Place { block: focus.block, offset: focus.offset, upstream: self.upstream };
            let x = self.view.column(place).unwrap_or(0.);
            if self.view.line_move(place, back, x).is_some_and(|p| p.block == focus.block && p.offset != focus.offset) {
                return false;
            }
        }
        let Some(next) = next else { return false };
        self.choose_cells(table, cell_id, next);
        true
    }

    pub fn clear_cells(&mut self) {
        if let Some((table, rect)) = self.cells() {
            self.work_on(table, |grid, content| grid.clear(rect, content));
            self.choose_rect(table, rect);
        }
    }

    /// Something else takes the place of the chosen cells' content.
    pub fn replace_cells(&mut self) {
        let whole = self.over.all == Some(self.document.selection);
        let block = self.document.find(self.document.selection.focus.block);
        if whole || (self.document.selection.collapsed() && block.is_some_and(|b| b.kind.container())) {
            let revision = self.document.delete_backward(self.document.selection);
            let before = self.document.state();
            self.edit(revision, false);
            self.over.cleared = self.document.state() != before;
            self.over.all = None;
        } else if let Some((table, _)) = self.cells() {
            let head = self.over.table.cells.map(|c| c.head);
            let before = self.document.state();
            self.clear_cells();
            self.over.cleared = self.document.state() != before;
            // It goes where the choosing ended.
            let first = self.document.find(table).and_then(|t| {
                let cell = t.children.iter().flat_map(|row| &row.children).find(|c| Some(c.id) == head)?;
                Some(leaves(&cell.children).first()?.id)
            });
            self.over.table.cells = None;
            if let Some(first) = first {
                self.document.selection = Selection::caret(first, 0);
            }
        }
    }

    /// The note without what `replace_cells` would clear, to try on what an input method has not
    /// decided yet. `None`: there is nothing to clear.
    pub fn without_cells(&self) -> Option<Document> {
        let selection = self.document.selection;
        let block = self.document.find(selection.focus.block);
        if self.over.all == Some(selection) || (selection.collapsed() && block.is_some_and(|b| b.kind.container())) {
            return Some(self.document.after(&self.document.delete_backward(selection).ok()?));
        }
        let (table, rect) = self.cells()?;
        let head = self.over.table.cells?.head;
        let cleared = self.document.change_table(table, |grid, content| (grid.clear(rect, content), None)).ok()?;
        let mut document = self.document.after(&cleared.unwrap_or_else(|| self.document.unchanged(selection)));
        let first = document.find(head).and_then(|c| leaves(&c.children).first().map(|l| l.id));
        document.selection = first.map_or(selection, |id| Selection::caret(id, 0));
        Some(document)
    }

    pub fn paste_into_cells(&mut self, slice: &Slice) -> bool {
        let Some((table, rect)) = self.cells() else { return false };
        match self.document.paste_cells(table, rect, slice) {
            Ok(Some(revision)) => {
                self.edit(Ok(revision), false);
                self.choose_rect(table, rect);
            }
            Ok(None) => {}
            Err(ReadOnly) => self.notice = Some(READ_ONLY.into()),
        }
        true
    }

    /// The formattable text in the chosen cells.
    pub fn cell_spans(&self) -> Option<Vec<(BlockId, usize, usize)>> {
        let (table, rect) = self.cells()?;
        let block = self.document.find(table)?;
        let map = Map::new(&tables::grid(block));
        let cells = map.cells_in_rect(rect).filter_map(|(row, i)| block.children.get(row)?.children.get(i));
        let text = |l: &&blocks::Block| l.kind.is_text() && !matches!(l.kind, Kind::Code(_)) && !l.text.is_empty();
        Some(cells.flat_map(|c| leaves(&c.children)).map(|l| &**l).filter(text).map(|l| (l.id, 0, l.text.len())).collect())
    }

    /// The keys that chosen cells take; returns whether it was one.
    pub fn cell_key(&mut self, logical: &Key) -> bool {
        let Some((table, _)) = self.cells() else { return false };
        let direction = match logical {
            Key::Named(NamedKey::Backspace | NamedKey::Delete) => {
                let all = self.cells().is_some_and(|(_, rect)| {
                    let map = self.document.find(table).map(|t| Map::new(&tables::grid(t)));
                    map.is_some_and(|m| rect == Rect { top: 0, left: 0, bottom: m.height, right: m.width })
                });
                if all {
                    self.over.table.cells = None;
                    self.work_on(table, |grid, _| grid.delete_table());
                } else {
                    self.clear_cells();
                }
                return true;
            }
            Key::Named(NamedKey::ArrowLeft) => Direction::Left,
            Key::Named(NamedKey::ArrowRight) => Direction::Right,
            Key::Named(NamedKey::ArrowUp) => Direction::Up,
            Key::Named(NamedKey::ArrowDown) => Direction::Down,
            _ => return false,
        };
        let Some(cells) = self.over.table.cells else { return false };
        let Some(block) = self.document.find(table) else { return false };
        if self.modifiers.shift_key() {
            let map = Map::new(&tables::grid(block));
            let mut rows = block.children.iter().enumerate();
            let at = rows.find_map(|(y, row)| Some((y, row.children.iter().position(|c| c.id == cells.head)?)));
            let next = at.and_then(|at| map.find_cell(at)).and_then(|r| map.next_cell((r.top, r.left), direction));
            let next = next.and_then(|at| map.owner(at));
            if let Some(head) = next.and_then(|(row, i)| Some(block.children.get(row)?.children.get(i)?.id)) {
                self.choose_cells(table, cells.anchor, head);
            }
            return true;
        }
        self.over.table.cells = None;
        let back = matches!(direction, Direction::Left | Direction::Up);
        let leaf = self.document.find(cells.head).and_then(|c| {
            let leaves = leaves(&c.children);
            if back { leaves.first() } else { leaves.last() }.map(|l| (l.id, if back { 0 } else { l.text.len() }))
        });
        if let Some((block, offset)) = leaf {
            self.go(Place { block, offset, upstream: false }, false);
            self.repaint = true;
        }
        true
    }

    // Showing it.

    pub fn place_table(&mut self, ui: &BlitzWindow) {
        let zoom = self.zoom();
        let mut bits: Vec<TableBit> = Vec::new();
        let mut put = |kind: i32, a: Area, lit: bool, text: &str| {
            bits.push(TableBit {
                kind,
                lit,
                x: a.x * zoom,
                y: a.y * zoom,
                width: a.width * zoom,
                height: a.height * zoom,
                text: text.into(),
            });
        };
        // The chosen cells.
        let chosen = self.cells().filter(|_| self.composition.is_none());
        let mut menu = None;
        let (mut merge, mut split) = (false, false);
        if let Some((table, rect)) = chosen {
            if let Some(area) = self.cells_area(table, rect) {
                put(5, area, false, "");
                put(6, area, false, "");
                if self.over.table.menu && !self.over.table.cell_press.as_ref().is_some_and(|p| p.choosing) {
                    menu = Some((area.x + area.width / 2., area.y));
                }
            }
            if let Some(block) = self.document.find(table).filter(|_| menu.is_some()) {
                let grid = tables::grid(block);
                let first = Map::new(&grid).rect_at((rect.top, rect.left));
                merge = grid.clone().merge_cells(rect, tables::is_blank, |_, _| {});
                split = first == Some(rect) && grid.clone().split_cell((rect.top, rect.left));
            }
        }
        ui.set_cell_menu(menu.is_some());
        ui.set_cells_merge(merge);
        ui.set_cells_split(split);
        if let Some((x, y)) = menu {
            ui.set_cell_menu_x(x * zoom);
            ui.set_cell_menu_y(y * zoom);
        }

        // Around the table with the pointer.
        let held = self.over.table.press.as_ref().map(|p| (p.table, p.zone, p.started, p.slot, p.adjust, p.offset));
        let table = held.map(|h| h.0).or(self.over.table.over).filter(|t| self.document.find(*t).is_some());
        let shape = table.and_then(|t| self.view.table_shape(t));
        ui.set_table_bar(false);
        if let Some((table, shape)) = table.zip(shape) {
            let zone = held.map(|h| h.1).or(self.over.table.lit);
            let (left, right) = shape.visible();
            let (top, bottom, height) = (shape.top(), shape.bottom(), self.view.height());
            let offset = self.generated(table);
            let adjusting = matches!(held, Some((_, Zone::AddRow | Zone::AddColumn, ..)));
            if let Some(Zone::Border(border)) = zone.filter(|_| !adjusting) {
                let x = shape.xs[border + 1];
                put(4, Area { x: x - 1.5, y: top, width: 3., height: bottom - top }, false, "");
            }
            if let Some(row) = self.over.table.row.filter(|r| r + 1 < shape.ys.len()) {
                put(0, shape.row_grip(row), zone == Some(Zone::Row(row)), "");
            }
            if !matches!(held, Some((_, Zone::AddRow, ..))) {
                let strip = Area { x: left, y: bottom, width: right - left, height: STRIP };
                put(2, strip, zone == Some(Zone::AddRow), "");
            }
            let column = self.over.table.column.filter(|c| c + offset + 1 < shape.xs.len());
            if let Some((column, grip)) = column.and_then(|c| Some((c, shape.column_grip(c + offset, height)?))) {
                put(1, grip, zone == Some(Zone::Column(column)), "");
            }
            if !matches!(held, Some((_, Zone::AddColumn, ..))) {
                let x = shape.add_column(self.view.width());
                let lit = zone == Some(Zone::AddColumn);
                put(if lit || zone == Some(Zone::Bridge) { 12 } else { 3 }, Area { x, y: top, width: STRIP, height: bottom - top }, lit, "");
            }
            // The scrollbar, when the table's own is below the window.
            if shape.max_scroll > 1. && shape.outer.y < height && shape.outer.y + shape.outer.height > height {
                ui.set_table_bar(true);
                ui.set_table_bar_x(shape.outer.x * zoom);
                ui.set_table_bar_y(height * zoom - 14.);
                ui.set_table_bar_width(shape.outer.width * zoom);
                ui.set_table_bar_content((shape.outer.width + shape.max_scroll) * zoom);
                ui.set_table_bar_offset(shape.scroll * zoom);
            }
            match held {
                Some((_, Zone::Row(_), true, slot, ..)) => {
                    let y = drop_line(&shape.ys, slot);
                    put(4, Area { x: left, y: y - 1.5, width: right - left, height: 3. }, false, "");
                }
                Some((_, Zone::Column(_), true, slot, ..)) => {
                    let x = drop_line(&shape.xs[offset..], slot);
                    put(4, Area { x: x - 1.5, y: top, width: 3., height: bottom - top }, false, "");
                }
                Some((_, zone, _, _, Some((count, removing)), _)) => {
                    let row = zone == Zone::AddRow;
                    let edges = if row { &shape.ys[..] } else { &shape.xs[offset..] };
                    let end = edges[edges.len() - 1];
                    let step = if row { NEW_ROW } else { NEW_COLUMN };
                    // The lines of what comes or goes.
                    let (from, to, inner): (f32, f32, Vec<f32>) = if removing {
                        let first = edges.len() - 1 - count.min(edges.len() - 1);
                        (edges[first], end, edges[first + 1..edges.len() - 1].to_vec())
                    } else {
                        (end, end + step * count as f32, (1..count).map(|i| end + step * i as f32).collect())
                    };
                    let area = match (row, removing) {
                        (true, _) => Area { x: left, y: from, width: right - left, height: to - from },
                        (false, true) => {
                            let (from, to) = (from.max(left), to.min(right));
                            Area { x: from, y: top, width: (to - from).max(0.), height: bottom - top }
                        }
                        (false, false) => Area { x: right, y: top, width: to - from, height: bottom - top },
                    };
                    put(if removing { 8 } else { 7 }, area, false, "");
                    let moved = if row || removing { 0. } else { right - end };
                    let across = if row { &inner } else { &shape.ys };
                    let down = if row { &shape.xs } else { &inner };
                    let line = if removing { 10 } else { 9 };
                    let inside = |at: f32, from: f32, size: f32| at > from && at < from + size;
                    for y in across.iter().filter(|y| inside(**y, area.y, area.height)) {
                        put(line, Area { y: *y, height: 1., ..area }, false, "");
                    }
                    for x in down.iter().map(|x| x + moved).filter(|x| inside(*x, area.x, area.width)) {
                        put(line, Area { x, width: 1., ..area }, false, "");
                    }
                    let sign = if removing { -(count as i64) } else { count as i64 };
                    let (columns, rows) = (shape.xs.len() as i64 - 1, shape.ys.len() as i64 - 1);
                    let (columns, rows) = if row { (columns, rows + sign) } else { (columns + sign, rows) };
                    let text = format!("{} × {}", columns.max(1), rows.max(1));
                    let (x, y) = if row { ((left + right) / 2., bottom + 28.) } else { (right + 34., (top + bottom) / 2.) };
                    put(11, Area { x, y, width: 0., height: 0. }, false, &text);
                }
                _ => {}
            }
        }
        let bars = self.picture_bars();
        if bars.is_empty() {
            // They fade away where they were.
            use slint::Model;
            let last: Vec<TableBit> = self.shell.shown_bits.iter().filter(|b| b.kind == 13).collect();
            let since = *self.over.table.leaving.get_or_insert_with(std::time::Instant::now);
            if !last.is_empty() && since.elapsed() < FADE {
                if last.iter().any(|b| !b.lit) {
                    slint::Timer::single_shot(FADE, || shell::with_app(|ui, state| state.place_table(ui)));
                }
                bits.extend(last.into_iter().map(|b| TableBit { lit: true, ..b }));
            } else if last.is_empty() {
                self.over.table.leaving = None;
            }
        } else {
            self.over.table.leaving = None;
        }
        for a in bars {
            let at = |v: f32| v * zoom;
            let (x, y, width, height) = (at(a.x), at(a.y), at(a.width), at(a.height));
            bits.push(TableBit { kind: 13, lit: false, x, y, width, height, text: Default::default() });
        }
        let hint = match bits.iter().find(|b| b.lit).map(|b| b.kind) {
            Some(0) => "table.rowGrip",
            Some(1) => "table.colGrip",
            Some(2) => "table.addRow",
            Some(3 | 12) => "table.addCol",
            _ => "",
        };
        ui.set_table_hint(if hint.is_empty() { hint } else { self.shell.lang.text(hint) }.into());
        shell::set(&self.shell.shown_bits, bits);
    }

    /// The row or column being dragged, and where the pointer has it.
    pub fn table_ghost(&self) -> Option<(String, (f32, f32))> {
        let press = self.over.table.press.as_ref().filter(|p| p.started && !p.label.is_empty())?;
        Some((press.label.clone(), press.now))
    }

    pub fn scroll_table(&mut self, offset: f32) {
        if let Some(table) = self.over.table.over {
            let zoom = self.zoom();
            self.view.scroll_table(table, offset / zoom);
            self.repaint = true;
        }
    }
}
