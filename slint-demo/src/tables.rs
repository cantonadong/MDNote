//! Tables in the block tree: the bridge to the grid operations in mdnote_core::table, and the
//! markup around the cells.

use crate::{
    blocks::{Block, BlockId, CellAttrs, Document, Kind, Marks, Nodes, Pos, ReadOnly, Revision, Rich, Selection, leaves, leaves_of},
    edit::Draft,
    tiptap_dom::escape_attr,
};
use mdnote_core::table::{Cell, Content, Coord, Map, Rect, Table};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// The heading of the generated column.
const INDEX_LABEL: &str = "序号";
/// Tiptap's cellMinWidth.
const MIN_WIDTH: u32 = 25;

pub type Grid = Table<Nodes>;

pub fn grid(table: &Block) -> Grid {
    let (row, column, index) = match table.kind {
        Kind::Table { header_row, header_column, index } => (header_row, header_column, index),
        _ => Default::default(),
    };
    let cell = |cell: &Arc<Block>| {
        let Kind::Cell(attrs) = &cell.kind else { return Cell::default() };
        Cell {
            header: attrs.header,
            colspan: attrs.colspan,
            rowspan: attrs.rowspan,
            widths: attrs.widths.clone(),
            align: attrs.align.clone(),
            content: cell.children.clone(),
        }
    };
    Table {
        rows: table.children.iter().map(|row| row.children.iter().map(cell).collect()).collect(),
        show_header_row: row,
        show_header_column: column,
        show_index_column: index,
    }
}

/// Whether nothing in a cell would be lost with it.
pub fn is_empty(content: &Nodes) -> bool {
    let blank = |text: &str| text.chars().all(|c| c != '\n' && c.is_whitespace());
    leaves(content).iter().all(|leaf| leaf.kind.is_text() && blank(&leaf.text.text()))
}

/// Whether merging leaves a cell out: only an empty line, not an empty task.
pub fn is_blank(content: &Nodes) -> bool {
    match content.as_slice() {
        [] => true,
        [only] => only.kind.is_text() && only.text.is_empty(),
        _ => false,
    }
}

fn alike_text(a: &Nodes, b: &Nodes) -> bool {
    let text = |nodes: &Nodes| match nodes.as_slice() {
        [] => Some(Rich::default()),
        [only] if only.kind == Kind::Paragraph => Some(only.text.clone()),
        _ => None,
    };
    text(a).is_some_and(|a| Some(a) == text(b))
}

impl Document {
    /// Runs an operation that needs to fill generated cells.
    pub(crate) fn with_content<R>(&self, run: impl FnOnce(&Content<Nodes>) -> R) -> R {
        let text = |text: &str| vec![self.block(Kind::Paragraph, Rich::new(text, Marks::default()), Vec::new())];
        // Only the first line is the label; what somebody added below stays.
        let labelled = |old: &Nodes, label: &str| {
            let Some(first) = old.first() else { return Some(text(label)) };
            if first.kind != Kind::Paragraph || first.text.text() == label {
                return None;
            }
            let mut new = old.clone();
            new[0] = Arc::new(Block { text: Rich::new(label, first.text.marks_after(0)), source: None, ..Block::clone(first) });
            Some(new)
        };
        run(&Content { index_label: INDEX_LABEL, text: &text, equal: &alike_text, labelled: &labelled })
    }

    /// The table `old` with the content of `grid`. Rows and cells that go on existing keep their
    /// ids, so that only what changed is shown anew.
    pub(crate) fn from_grid(&self, old: &Block, grid: Grid) -> Block {
        let mut known: HashMap<BlockId, (&Arc<Block>, usize)> = HashMap::new();
        for (i, row) in old.children.iter().enumerate() {
            for cell in &row.children {
                known.extend(cell.children.first().map(|first| (first.id, (cell, i))));
            }
        }
        let mut used = vec![false; old.children.len()];
        let mut seen = HashSet::new();
        let kind = Kind::Table {
            header_row: grid.show_header_row,
            header_column: grid.show_header_column,
            index: grid.show_index_column,
        };
        let rows = grid.rows.into_iter().map(|row| {
            let mut from = None;
            let cells: Nodes = row
                .into_iter()
                .map(|cell| {
                    let was = cell.content.first().and_then(|first| known.remove(&first.id));
                    from = from.or(was.map(|w| w.1));
                    let attrs = CellAttrs {
                        header: cell.header,
                        colspan: cell.colspan,
                        rowspan: cell.rowspan,
                        widths: cell.widths,
                        align: cell.align,
                    };
                    let mut content = cell.content;
                    // Pasted into several cells.
                    if content.first().is_some_and(|first| !seen.insert(first.id)) {
                        content = content.iter().map(|b| self.numbered(b)).collect();
                    }
                    if content.is_empty() {
                        content.push(self.block(Kind::Paragraph, Rich::default(), Vec::new()));
                    }
                    let kind = Kind::Cell(attrs);
                    match was {
                        Some((was, _)) if was.kind == kind && alike(&was.children, &content) => was.clone(),
                        Some((was, _)) => Arc::new(Block { kind, children: content, ..Block::clone(was) }),
                        None => self.block(kind, Rich::default(), content),
                    }
                })
                .collect();
            match from.filter(|i| !std::mem::replace(&mut used[*i], true)).map(|i| &old.children[i]) {
                Some(row) if alike(&row.children, &cells) => row.clone(),
                Some(row) => Arc::new(Block { children: cells, ..Block::clone(row) }),
                None => self.block(Kind::Row, Rich::default(), cells),
            }
        });
        let children = rows.collect();
        Block { kind, children, source: None, ..old.clone() }
    }

    /// The table a leaf is in, and its cell there (row, index in the row).
    pub fn cell_of(&self, leaf: BlockId) -> Option<(BlockId, Coord)> {
        let draft = Draft::new(self);
        let path = draft.path(leaf).ok()?;
        let depth = (1..path.len()).rev().find(|d| matches!(draft.get(&path[..*d]).kind, Kind::Cell(_)))?;
        Some((draft.get(&path[..depth - 2]).id, (path[depth - 2], path[depth - 1])))
    }

    /// The place on the grid of a leaf's cell.
    pub fn cell_rect(&self, leaf: BlockId) -> Option<(BlockId, Rect)> {
        let (table, cell) = self.cell_of(leaf)?;
        Some((table, Map::new(&grid(self.find(table)?)).find_cell(cell)?))
    }

    /// Changes the table `id` with `change`, which returns whether it did. The caret goes to the
    /// grid position it wants, or stays; if its cell is gone, it goes to what is there now.
    pub fn change_table(
        &self,
        id: BlockId,
        change: impl FnOnce(&mut Grid, &Content<Nodes>) -> (bool, Option<Coord>),
    ) -> Result<Option<Revision>, ReadOnly> {
        let mut draft = Draft::new(self);
        let path = draft.path(id)?;
        let old = draft.get(&path).clone();
        let mut new = grid(&old);
        let (changed, target) = self.with_content(|content| change(&mut new, content));
        if !changed && target.is_none() {
            return Ok(None);
        }
        if new.rows.is_empty() {
            let order: Vec<BlockId> = leaves(&self.blocks).iter().map(|l| l.id).collect();
            let inside: Vec<BlockId> = leaves_of(&old).iter().map(|l| l.id).collect();
            let first = inside.first().and_then(|f| order.iter().position(|id| id == f)).unwrap_or(0);
            draft.remove(&path);
            let before = first.checked_sub(1).map(|i| order[i]);
            let caret = draft.near(before, order.get(first + inside.len()).copied()).unwrap_or_default();
            return Ok(Some(draft.caret(caret)));
        }
        let before = self.cell_rect(self.selection.focus.block).filter(|(table, _)| *table == id);
        let map = Map::new(&new);
        let table = if changed { self.from_grid(&old, new) } else { old };
        let first = |at: Coord| {
            let (row, cell) = map.owner(at)?;
            leaves(&table.children.get(row)?.children.get(cell)?.children).first().map(|l| Pos { block: l.id, offset: 0 })
        };
        let stays = leaves_of(&table).iter().any(|l| l.id == self.selection.focus.block);
        let after = match target.and_then(first) {
            Some(caret) => Selection { anchor: caret, focus: caret },
            None => match before.filter(|_| !stays) {
                Some((_, rect)) => {
                    let at = (rect.top.min(map.height.saturating_sub(1)), rect.left.min(map.width.saturating_sub(1)));
                    first(at).map_or(self.selection, |caret| Selection { anchor: caret, focus: caret })
                }
                None => self.selection,
            },
        };
        if changed {
            *draft.edit(&path) = table;
        }
        Ok(Some(draft.finish(after)))
    }

    /// Tab and Shift+Tab in a table: the next or previous cell, or a new row after the last one.
    pub fn next_cell(&self, leaf: BlockId, back: bool) -> Option<Revision> {
        let (table, rect) = self.cell_rect(leaf)?;
        let result = self.change_table(table, |grid, content| {
            let rows = grid.rows.len();
            let target = grid.tab((rect.top, rect.left), back, content);
            (grid.rows.len() != rows, target)
        });
        let mut revision = result.ok()??;
        // ProseMirror selects what is in the cell.
        let blocks = self.preview(&revision);
        let order = leaves(&blocks);
        let first = order.iter().position(|l| l.id == revision.after.focus.block)?;
        let path = crate::blocks::find(&blocks, order[first].id)?;
        let depth = (1..path.len()).rev().find(|d| matches!(crate::blocks::at(&blocks, &path[..*d]).kind, Kind::Cell(_)))?;
        let last = *leaves_of(crate::blocks::at(&blocks, &path[..depth])).last()?;
        revision.after.focus = Pos { block: last.id, offset: last.text.len() };
        Some(revision)
    }
}

fn alike(a: &Nodes, b: &Nodes) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
}

/// Whether the grid keeps the rules every edit restores; `None` for a table without any cells.
pub(crate) fn fixed(document: &Document, table: &Block) -> Option<Grid> {
    let mut grid = grid(table);
    document.with_content(|content| grid.fix_tables(content)).then_some(grid)
}

/// The width of every column, as far as they are set.
pub fn columns(table: &Block) -> Vec<Option<u32>> {
    let cells = table.children.first().map_or(&[][..], |row| &row.children);
    let mut out = Vec::new();
    for cell in cells {
        let Kind::Cell(attrs) = &cell.kind else { continue };
        let width = |i: usize| attrs.widths.as_ref().and_then(|w| w.get(i)).copied().filter(|w| *w > 0);
        out.extend((0..attrs.colspan).map(width));
    }
    out
}

/// The tag of a table and its columns. `shown` is for Blitz, which counts the borders between
/// columns apart from the columns, where Chromium has them inside.
pub fn table_open(table: &Block, shown: bool) -> (String, String) {
    let border = u32::from(shown);
    let mut out = String::from("<table");
    if let Kind::Table { header_row, header_column, index } = table.kind {
        for (on, name) in [(header_row, "header-row"), (header_column, "header-column"), (index, "index-column")] {
            if on {
                out.push_str(&format!(" data-show-{name}=\"true\""));
            }
        }
    }
    let columns = columns(table);
    let fixed = !columns.is_empty() && columns.iter().all(Option::is_some);
    let total: u32 = columns.iter().map(|w| w.unwrap_or(MIN_WIDTH)).sum();
    out.push_str(&format!(" style=\"{}width: {}px;\">", if fixed { "" } else { "min-" }, total + if fixed { border } else { 0 }));
    let tag = std::mem::replace(&mut out, "<colgroup>".into());
    for width in columns {
        out.push_str(&match width {
            Some(width) => format!("<col style=\"width: {}px;\">", width.max(MIN_WIDTH) - border),
            None => format!("<col style=\"min-width: {MIN_WIDTH}px;\">"),
        });
    }
    out.push_str("</colgroup>");
    (tag, out)
}

pub fn cell_open(cell: &CellAttrs) -> String {
    let tag = if cell.header { "th" } else { "td" };
    let mut out = format!("<{tag} colspan=\"{}\" rowspan=\"{}\"", cell.colspan, cell.rowspan);
    if let Some(widths) = &cell.widths {
        let widths: Vec<String> = widths.iter().map(u32::to_string).collect();
        out.push_str(&format!(" colwidth=\"{}\"", widths.join(",")));
    }
    if let Some(align) = &cell.align {
        out.push_str(&format!(" style=\"text-align: {};\"", escape_attr(align)));
    }
    out + ">"
}

/// The text of a table as other programs take it: tabs between cells.
pub fn tsv(table: &Block, text: impl Fn(&Nodes) -> String) -> String {
    let cell = |cell: &Arc<Block>| {
        let line = text(&cell.children).replace("\r\n", " ").replace(['\n', '\t'], " ");
        line.trim().to_owned()
    };
    let row = |row: &Arc<Block>| row.children.iter().map(cell).collect::<Vec<_>>().join("\t");
    table.children.iter().map(row).collect::<Vec<_>>().join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{edit::sound, markdown_out::serialize, tests::outline};
    use mdnote_core::table::Direction;

    pub const PLAIN: &str = "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n";

    /// Runs `change` on the first table, saves, undoes; returns what was saved.
    fn changed(source: &str, change: impl FnOnce(&mut Grid, &Content<Nodes>) -> bool) -> String {
        let mut document = Document::parse(source.into());
        let table = document.blocks.iter().find(|b| matches!(b.kind, Kind::Table { .. })).unwrap().id;
        let revision = document.change_table(table, |g, c| (change(g, c), None)).unwrap().unwrap();
        document.commit(revision, false);
        assert!(document.blocks.iter().all(|b| sound(b)), "{}", outline(&document.blocks));
        let saved = serialize(&document).unwrap();
        document.undo();
        assert_eq!(serialize(&document).unwrap(), source);
        saved
    }

    #[test]
    fn grid_operations_are_saved_as_the_old_app_does() {
        assert_eq!(changed(PLAIN, |g, c| g.add_row(3, c)), format!("{PLAIN}|  |  |\n"));
        assert_eq!(changed(PLAIN, |g, c| g.delete_row(1, c)), "| a | b |\n| --- | --- |\n| 3 | 4 |\n");
        // What was the second row is a heading now.
        assert_eq!(changed(PLAIN, |g, c| g.delete_row(0, c)), "| 1 | 2 |\n| --- | --- |\n| 3 | 4 |\n");
        assert_eq!(changed(PLAIN, |g, c| g.move_row(1, 2, c)), "| a | b |\n| --- | --- |\n| 3 | 4 |\n| 1 | 2 |\n");
        let toggled = changed(PLAIN, |g, c| g.set_table_header_attrs(Some(true), None, c));
        assert!(toggled.starts_with("<table data-show-header-row=\"true\" style=\"min-width: 50px;\">\n<colgroup>"), "{toggled}");
        let sized = changed(PLAIN, |g, _| g.set_column_widths(&[100, 200]));
        assert!(
            sized.starts_with("<table style=\"width: 300px;\">\n<colgroup><col style=\"width: 100px;\"><col style=\"width: 200px;\"></colgroup><tbody><tr><th colspan=\"1\" rowspan=\"1\" colwidth=\"100\"><p>a</p></th>"),
            "{sized}"
        );
        assert!(sized.ends_with("</tr></tbody>\n</table>\n"), "{sized}");
        assert_eq!(changed(&sized, |g, _| g.set_column_widths(&[0, 0])), PLAIN);
        let indexed = changed(PLAIN, |g, c| g.set_show_index_column(true, c));
        assert!(indexed.contains("colwidth=\"40\"><p>3</p>"), "{indexed}");
        assert_eq!(changed(PLAIN, |g, _| g.delete_table()).trim(), "<p data-mdnote-empty=\"true\"></p>");
    }

    #[test]
    fn nothing_in_a_cell_is_lost_on_the_way() {
        const EXTRA: &str = "<table data-show-index-column=\"true\"><tbody><tr><th><p>1</p><p>note</p></th><th><p>a</p></th></tr><tr><th><p>7</p></th><td><ul data-type=\"taskList\"><li data-type=\"taskItem\" data-checked=\"true\"><p></p></li></ul></td></tr></tbody></table>\n";
        let mut document = Document::parse(String::new());
        let pasted = document.paste(document.selection, &crate::clipboard::parse_html(EXTRA)).unwrap();
        document.commit(pasted, false);
        let table = document.blocks.iter().find(|b| matches!(b.kind, Kind::Table { .. })).unwrap().id;
        let edit = |document: &mut Document, change: &dyn Fn(&mut Grid, &Content<Nodes>) -> bool| {
            let revision = document.change_table(table, |g, c| (change(g, c), None)).unwrap();
            document.commit(revision.unwrap_or_else(|| panic!("{:?}", grid(document.find(table).unwrap()))), false);
            serialize(document).unwrap()
        };
        let saved = edit(&mut document, &|g, c| g.add_row(2, c));
        assert!(saved.contains("<p>1</p><p>note</p>") && saved.contains("<p>2</p>") && saved.contains("<p>3</p>"), "{saved}");
        let merged = Rect { top: 0, left: 1, bottom: 2, right: 2 };
        let saved = edit(&mut document, &|g, _| g.merge_cells(merged, is_blank, |into, from| into.extend(from.iter().cloned())));
        assert!(saved.contains("data-checked=\"true\""), "{saved}");
        // The same words, but bold.
        let bold = |old: &Nodes| {
            let text = Rich::new(&old[0].text.text(), Marks { bold: true, ..Marks::default() });
            vec![Arc::new(Block { text, source: None, ..Block::clone(&old[0]) })]
        };
        let saved = changed(PLAIN, |g, c| {
            let mut source = g.clone();
            source.rows.truncate(1);
            source.rows[0].truncate(1);
            source.rows[0][0].content = bold(&source.rows[0][0].content);
            g.paste((0, 0), &source, c)
        });
        assert!(saved.starts_with("| **a** | b |"), "{saved}");
    }

    #[test]
    fn tab_goes_through_the_cells() {
        let mut document = Document::parse(PLAIN.into());
        let text = |document: &Document| {
            let selection = document.selection;
            assert_eq!(selection.anchor.offset, 0);
            document.find(selection.focus.block).unwrap().text.text()
        };
        for want in ["b", "1", "2", "3", "4", ""] {
            let revision = document.next_cell(document.selection.focus.block, false).unwrap();
            document.commit(revision, false);
            assert_eq!(text(&document), want);
        }
        assert_eq!(document.find(document.blocks[0].id).unwrap().children.len(), 4);
        let revision = document.next_cell(document.selection.focus.block, true).unwrap();
        document.commit(revision, false);
        assert_eq!(text(&document), "4");
        let (_, rect) = document.cell_rect(document.selection.focus.block).unwrap();
        assert_eq!((rect.top, rect.left), (2, 1));
        let map = Map::new(&grid(&document.blocks[0]));
        assert_eq!(map.next_cell((2, 1), Direction::Left), Some((2, 0)));
    }
}
