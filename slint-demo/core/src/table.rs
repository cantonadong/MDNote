//! Coordinates are (row, physical column). Logical column commands omit the generated index.
//! An empty rows vector represents deletion of the table.

use std::ops::Range;

pub type Coord = (usize, usize);
pub type Row<T> = Vec<Cell<T>>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table<T> {
    pub rows: Vec<Row<T>>,
    pub show_header_row: bool,
    pub show_header_column: bool,
    pub show_index_column: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cell<T> {
    pub header: bool,
    pub colspan: usize,
    pub rowspan: usize,
    pub widths: Option<Vec<u32>>,
    pub align: Option<String>,
    pub content: T,
}

impl<T: Default> Default for Cell<T> {
    fn default() -> Self {
        Self { header: false, colspan: 1, rowspan: 1, widths: None, align: None, content: T::default() }
    }
}

pub struct Content<'a, T> {
    pub index_label: &'a str,
    pub text: &'a dyn Fn(&str) -> T,
    pub equal: &'a dyn Fn(&T, &T) -> bool,
    /// The content of a cell of the index column with this label; None if it stays as it is.
    pub labelled: &'a dyn Fn(&T, &str) -> Option<T>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Gfm,
    Html,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
}

impl Rect {
    pub const fn new(top: usize, left: usize, bottom: usize, right: usize) -> Self {
        Self { top, left, bottom, right }
    }

    fn origin(self) -> Coord {
        (self.top, self.left)
    }

    fn contains(self, (row, col): Coord) -> bool {
        (self.top..self.bottom).contains(&row) && (self.left..self.right).contains(&col)
    }

    fn union(self, b: Self) -> Self {
        Self::new(self.top.min(b.top), self.left.min(b.left), self.bottom.max(b.bottom), self.right.max(b.right))
    }

    fn intersection(self, b: Self) -> Option<Self> {
        let r = Self::new(
            self.top.max(b.top),
            self.left.max(b.left),
            self.bottom.min(b.bottom),
            self.right.min(b.right),
        );
        (r.top < r.bottom && r.left < r.right).then_some(r)
    }
}

// Bound allocations before expanding untrusted spans into a dense grid.
const MAX_SLOTS: usize = 4 * 1024 * 1024;
const INDEX_WIDTH: u32 = 40;
const NEW_WIDTH: u32 = 200;
const MIN_CONTENT: u32 = 50;

fn fits(height: usize, width: usize) -> bool {
    height > 0 && width > 0 && width <= MAX_SLOTS / height
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Map {
    pub width: usize,
    pub height: usize,
    slots: Vec<Option<Coord>>,
    rects: Vec<Vec<Rect>>,
    /// What the columns are set to; 0 for those that are not.
    pub widths: Vec<u32>,
    complete: bool,
    consistent: bool,
}

fn widths(values: &[u32]) -> Option<Vec<u32>> {
    values.iter().any(|&w| w != 0).then(|| values.to_vec())
}

impl Map {
    pub fn new<T>(table: &Table<T>) -> Self {
        let height = table.rows.len();
        if height == 0 || height > MAX_SLOTS {
            return Self::default();
        }
        let span = |n: usize| if n == 0 || n > MAX_SLOTS / height { 1 } else { n };
        let mut totals = vec![0usize; height];
        for (y, row) in table.rows.iter().enumerate() {
            for cell in row {
                let bottom = y + cell.rowspan.clamp(1, height - y);
                for n in &mut totals[y..bottom] {
                    *n += span(cell.colspan);
                    if !fits(height, *n) {
                        return Self::default();
                    }
                }
            }
        }
        let width = totals.into_iter().max().unwrap_or(0);
        if width == 0 {
            return Self::default();
        }
        let mut map = Self {
            width,
            height,
            slots: vec![None; width * height],
            rects: Vec::with_capacity(height),
            widths: vec![0; width],
            complete: true,
            consistent: true,
        };
        let mut votes = vec![0; width];
        for (y, row) in table.rows.iter().enumerate() {
            let mut x = 0;
            let mut rects = Vec::with_capacity(row.len());
            for (i, cell) in row.iter().enumerate() {
                while x < width && map.slots[y * width + x].is_some() {
                    x += 1;
                }
                if x == width {
                    return Self::default();
                }
                let bottom = y + cell.rowspan.clamp(1, height - y);
                let mut right = (x + span(cell.colspan)).min(width);
                // A collision truncates the new cell at the first occupied column.
                for col in x..right {
                    if map.slots[y * width + col].is_some() {
                        right = col;
                        break;
                    }
                    for r in y..bottom {
                        map.slots[r * width + col] = Some((y, i));
                    }
                    let w = cell.widths.as_ref().and_then(|v| v.get(col - x)).copied().unwrap_or(0);
                    if w == 0 {
                        continue;
                    }
                    // TableMap replaces a conflicting width only while it has a single vote.
                    if votes[col] <= 1 && map.widths[col] != w {
                        map.widths[col] = w;
                        votes[col] = 0;
                    }
                    if map.widths[col] == w {
                        votes[col] += bottom - y;
                    }
                }
                map.complete &= right - x == cell.colspan && bottom - y == cell.rowspan;
                map.consistent &= cell.widths.as_ref().is_none_or(|v| v.len() == right - x);
                rects.push(Rect::new(y, x, bottom, right));
                x = right;
            }
            map.rects.push(rects);
        }
        map.complete &= map.slots.iter().all(Option::is_some);
        map.consistent &= votes.iter().all(|&n| n == 0 || n == height);
        map
    }

    pub fn is_valid(&self) -> bool {
        self.complete && self.consistent
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.height, self.width)
    }

    /// The pair returned here indexes rows and their stored cells, even under a span.
    pub fn owner(&self, (row, col): Coord) -> Option<Coord> {
        if row >= self.height || col >= self.width {
            return None;
        }
        self.slots.get(row.checked_mul(self.width)?.checked_add(col)?).copied().flatten()
    }

    pub fn find_cell(&self, (row, index): Coord) -> Option<Rect> {
        self.rects.get(row)?.get(index).copied()
    }

    pub fn rect_at(&self, pos: Coord) -> Option<Rect> {
        self.find_cell(self.owner(pos)?)
    }

    /// Only the top-left slot of a span contributes a stored cell to a selection.
    pub fn cells_in_rect(&self, rect: Rect) -> impl Iterator<Item = Coord> + '_ {
        self.entries().filter_map(move |(id, r)| rect.contains(r.origin()).then_some(id))
    }

    fn entries(&self) -> impl Iterator<Item = (Coord, Rect)> + '_ {
        self.rects.iter().enumerate().flat_map(|(y, row)| row.iter().enumerate().map(move |(i, &r)| ((y, i), r)))
    }

    fn inside(&self, r: Rect) -> bool {
        self.complete && r.top < r.bottom && r.left < r.right && r.bottom <= self.height && r.right <= self.width
    }

    fn expand(&self, mut r: Rect) -> Option<Rect> {
        if !self.inside(r) {
            return None;
        }
        loop {
            let old = r;
            for y in old.top..old.bottom {
                r = r.union(self.rect_at((y, old.left))?).union(self.rect_at((y, old.right - 1))?);
            }
            for x in old.left..old.right {
                r = r.union(self.rect_at((old.top, x))?).union(self.rect_at((old.bottom - 1, x))?);
            }
            if old == r {
                return Some(r);
            }
        }
    }

    pub fn rect_between(&self, a: Coord, b: Coord) -> Option<Rect> {
        self.expand(self.rect_at(a)?.union(self.rect_at(b)?))
    }

    fn move_ranges(&self, from: usize, to: usize, rows: bool) -> Option<(Range<usize>, Range<usize>)> {
        let limit = if rows { self.height } else { self.width };
        if from >= limit || to >= limit {
            return None;
        }
        let group = |i| {
            if rows {
                self.expand(Rect::new(i, 0, i + 1, self.width)).map(|r| r.top..r.bottom)
            } else {
                self.expand(Rect::new(0, i, self.height, i + 1)).map(|r| r.left..r.right)
            }
        };
        let src = group(from)?;
        let mut dst = group(to)?;
        if src == dst {
            return None;
        }
        if src.start < dst.start && src.len() > 2 {
            // moveRowInArrayOfRows subtracts one for even groups after extracting the source.
            let end = (dst.end - 1 - usize::from(src.len() % 2 == 0) + src.len()).min(limit);
            if group(end - 1)?.end == end {
                dst.end = end;
            }
        }
        Some((src, dst))
    }

    pub fn next_cell(&self, pos: Coord, dir: Direction) -> Option<Coord> {
        let r = self.rect_at(pos)?;
        let p = match dir {
            Direction::Left => (r.top, r.left.checked_sub(1)?),
            Direction::Right => (r.top, r.right),
            Direction::Up => (r.top.checked_sub(1)?, r.left),
            Direction::Down => (r.bottom, r.left),
        };
        Some(self.rect_at(p)?.origin())
    }
}

impl<T: Clone + Default> Cell<T> {
    fn crop(&self, from: Rect, part: Rect) -> Self {
        Self {
            header: self.header,
            align: self.align.clone(),
            rowspan: part.bottom - part.top,
            colspan: part.right - part.left,
            content: if from.origin() == part.origin() { self.content.clone() } else { T::default() },
            widths: self.widths.as_ref().and_then(|v| widths(&v[part.left - from.left..part.right - from.left])),
        }
    }
}

impl<T: Clone + Default> Table<T> {
    pub fn new(rows: usize, cols: usize) -> Self {
        if !fits(rows, cols) {
            return Self::default();
        }
        let mut table = Self { rows: vec![vec![Cell::default(); cols]; rows], ..Self::default() };
        for cell in &mut table.rows[0] {
            cell.header = true;
        }
        table
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn col_count(&self) -> usize {
        Map::new(self).width.saturating_sub(self.offset())
    }

    fn offset(&self) -> usize {
        usize::from(self.show_index_column)
    }

    pub fn has_merged_cells(&self) -> bool {
        self.rows.iter().flatten().any(|c| c.colspan > 1 || c.rowspan > 1)
    }

    pub fn is_plain_gfm_table(&self, plain: impl Fn(&T) -> bool) -> bool {
        self.rows.iter().enumerate().all(|(y, row)| {
            row.iter().all(|c| {
                c.header == (y == 0) && c.widths.is_none() && c.colspan == 1 && c.rowspan == 1 && plain(&c.content)
            })
        })
    }

    pub fn format(&self, plain: impl Fn(&T) -> bool) -> Format {
        if !self.show_header_row
            && !self.show_header_column
            && !self.show_index_column
            && self.is_plain_gfm_table(plain)
        {
            Format::Gfm
        } else {
            Format::Html
        }
    }

    fn normalize(&mut self, map: &Map, content: &Content<T>) -> bool {
        let mut changed = !map.consistent && self.write_widths(map, &map.widths);
        for ((y, i), r) in map.entries() {
            let cell = &mut self.rows[y][i];
            changed |= cell.header != (y == 0);
            cell.header = y == 0;
            if self.show_index_column && r.left == 0 {
                let value = if self.show_header_row && y == 0 {
                    content.index_label.to_owned()
                } else {
                    (y + usize::from(!self.show_header_row)).to_string()
                };
                if let Some(value) = (content.labelled)(&cell.content, &value) {
                    cell.content = value;
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn fix_tables(&mut self, content: &Content<T>) -> bool {
        let map = Map::new(self);
        if map.complete {
            return self.normalize(&map, content);
        }
        if self.rows.iter().all(Vec::is_empty) {
            return self.delete_table();
        }
        if map.width == 0 {
            return false;
        }
        let mut next = self.clone();
        let missing: Vec<_> =
            map.slots.chunks(map.width).map(|row| row.iter().filter(|s| s.is_none()).count()).collect();
        let first = missing.iter().position(|&n| n > 0);
        let last = missing.iter().rposition(|&n| n > 0);
        for ((y, i), r) in map.entries() {
            let c = &mut next.rows[y][i];
            c.rowspan = r.bottom - y;
            c.colspan = r.right - r.left;
            if let Some(v) = &mut c.widths {
                v.resize(c.colspan, 0);
            }
        }
        for (row, &n) in next.rows.iter_mut().zip(&missing) {
            row.resize_with(row.len() + n, Cell::default);
        }
        // fixTables prepends on the last affected row unless that shifts spans into a collision.
        if let Some(y) = last
            && (y == 0 || first == Some(y - 1))
        {
            next.rows[y].rotate_right(missing[y]);
            if !Map::new(&next).complete {
                next.rows[y].rotate_left(missing[y]);
            }
        }
        self.replace(next, content)
    }

    pub fn delete_table(&mut self) -> bool {
        if self.rows.is_empty() {
            return false;
        }
        *self = Self::default();
        true
    }

    pub fn set_table_header_attrs(
        &mut self,
        row: Option<bool>,
        column: Option<bool>,
        content: &Content<T>,
    ) -> bool {
        let row = row.unwrap_or(self.show_header_row);
        let column = column.unwrap_or(self.show_header_column);
        if (row, column) == (self.show_header_row, self.show_header_column) {
            return false;
        }
        let map = Map::new(self);
        if !map.complete {
            return false;
        }
        self.show_header_row = row;
        self.show_header_column = column;
        self.normalize(&map, content);
        true
    }

    pub fn set_show_index_column(&mut self, show: bool, content: &Content<T>) -> bool {
        if self.show_index_column == show {
            return false;
        }
        let map = Map::new(self);
        if !map.complete || (show && !fits(map.height, map.width + 1)) {
            return false;
        }
        if !show {
            return self.delete_selected_rows_and_columns(Rect::new(0, 0, 0, 1), content);
        }
        for row in &mut self.rows {
            row.insert(0, Cell { widths: Some(vec![INDEX_WIDTH]), ..Cell::default() });
        }
        self.show_index_column = true;
        self.fix_tables(content);
        true
    }

    pub fn add_row(&mut self, at: usize, content: &Content<T>) -> bool {
        self.add_rows(at, 1, content)
    }

    pub fn add_rows(&mut self, at: usize, count: usize, content: &Content<T>) -> bool {
        let map = Map::new(self);
        if !map.complete || count == 0 || at > map.height || !fits(map.height.saturating_add(count), map.width) {
            return false;
        }
        let mut free = map.width;
        for ((y, i), r) in map.entries() {
            if y < at && at < r.bottom {
                self.rows[y][i].rowspan += count;
                free -= r.right - r.left;
            }
        }
        self.rows.splice(at..at, std::iter::repeat_with(|| vec![Cell::default(); free]).take(count));
        self.fix_tables(content);
        true
    }

    pub fn add_column(&mut self, at: usize, content: &Content<T>) -> bool {
        self.add_columns(at, 1, content)
    }

    pub fn add_columns(&mut self, at: usize, count: usize, content: &Content<T>) -> bool {
        let map = Map::new(self);
        let at = at.saturating_add(self.offset());
        if !map.complete || count == 0 || at > map.width || !fits(map.height, map.width.saturating_add(count)) {
            return false;
        }
        let new_width = (!self.has_merged_cells()).then(|| vec![NEW_WIDTH]);
        for y in 0..map.height {
            if let Some((a, i)) = map.owner((y, at)) {
                let left = map.rects[a][i].left;
                if left < at {
                    if a == y {
                        let c = &mut self.rows[a][i];
                        c.colspan += count;
                        if let Some(v) = &mut c.widths {
                            v.resize(c.colspan - count, 0);
                            v.splice(at - left..at - left, std::iter::repeat_n(0, count));
                        }
                    }
                    continue;
                }
            }
            let i = map.rects[y].partition_point(|r| r.left < at);
            self.rows[y].splice(
                i..i,
                std::iter::repeat_with(|| Cell { widths: new_width.clone(), ..Cell::default() }).take(count),
            );
        }
        self.fix_tables(content);
        true
    }

    pub fn add_checkbox_column(&mut self, task: T, empty: impl Fn(&T) -> bool, content: &Content<T>) -> bool {
        let map = Map::new(self);
        if !map.complete {
            return false;
        }
        let reuse = !self.has_merged_cells()
            && map.width > self.offset()
            && self.rows.iter().all(|r| empty(&r[map.width - 1].content));
        if !reuse && !fits(map.height, map.width + 1) {
            return false;
        }
        let mut changed = !reuse;
        for (y, row) in self.rows.iter_mut().enumerate() {
            let cell =
                Cell { header: y == 0, content: task.clone(), widths: Some(vec![NEW_WIDTH]), ..Cell::default() };
            if reuse {
                let old = &mut row[map.width - 1];
                changed |= !old.same(&cell, content);
                *old = cell;
            } else {
                row.push(cell);
            }
        }
        changed |= self.fix_tables(content);
        changed
    }

    pub fn delete_row(&mut self, row: usize, content: &Content<T>) -> bool {
        if self.rows.len() <= 1 || row >= self.rows.len() {
            return false;
        }
        self.delete_selected_rows_and_columns(Rect::new(row, 0, row + 1, 0), content)
    }

    pub fn delete_column(&mut self, col: usize, content: &Content<T>) -> bool {
        let n = self.col_count();
        if n <= 1 || col >= n {
            return false;
        }
        let x = col + self.offset();
        self.delete_selected_rows_and_columns(Rect::new(0, x, 0, x + 1), content)
    }

    /// An empty interval on either axis leaves that axis untouched.
    pub fn delete_selected_rows_and_columns(&mut self, cut: Rect, content: &Content<T>) -> bool {
        let map = Map::new(self);
        if !map.complete
            || cut.top > cut.bottom
            || cut.left > cut.right
            || cut.bottom > map.height
            || cut.right > map.width
            || cut.origin() == (cut.bottom, cut.right)
        {
            return false;
        }
        let height = map.height - (cut.bottom - cut.top);
        if height == 0 || cut.right - cut.left == map.width {
            return self.delete_table();
        }
        let mut rows = vec![Vec::new(); height];
        for ((y, i), r) in map.entries() {
            let dy = r.bottom.min(cut.bottom).saturating_sub(y.max(cut.top));
            let dx = r.right.min(cut.right).saturating_sub(r.left.max(cut.left));
            let cell = &self.rows[y][i];
            if dy == cell.rowspan || dx == cell.colspan {
                continue;
            }
            let mut c = cell.clone();
            c.rowspan -= dy;
            c.colspan -= dx;
            if dx > 0
                && let Some(v) = &mut c.widths
            {
                v.resize(cell.colspan, 0);
                let start = cut.left.saturating_sub(r.left);
                v.drain(start..start + dx);
                if v.iter().all(|&w| w == 0) {
                    c.widths = None;
                }
            }
            let new_y = y - y.min(cut.bottom).saturating_sub(cut.top);
            rows[new_y].push((r.left, c));
        }
        // Cells surviving removal of their anchor row join the next row in grid order.
        self.rows = rows
            .into_iter()
            .map(|mut row| {
                row.sort_unstable_by_key(|p| p.0);
                row.into_iter().map(|p| p.1).collect()
            })
            .collect();
        if cut.left == 0 && cut.right > 0 {
            self.show_index_column = false;
        }
        self.fix_tables(content);
        true
    }

    pub fn trailing_empty_row_count(&self, empty: impl Fn(&T) -> bool) -> usize {
        let map = Map::new(self);
        if !map.complete {
            return 0;
        }
        (0..map.height)
            .rev()
            .take_while(|&y| {
                (self.offset()..map.width)
                    .all(|x| map.owner((y, x)).is_some_and(|(a, b)| empty(&self.rows[a][b].content)))
            })
            .count()
    }

    pub fn trailing_empty_column_count(&self, empty: impl Fn(&T) -> bool) -> usize {
        let map = Map::new(self);
        if !map.complete {
            return 0;
        }
        (self.offset()..map.width)
            .rev()
            .take_while(|&x| {
                (0..map.height).all(|y| map.owner((y, x)).is_some_and(|(a, b)| empty(&self.rows[a][b].content)))
            })
            .count()
    }

    pub fn remove_rows(&mut self, count: usize, empty: impl Fn(&T) -> bool, content: &Content<T>) -> bool {
        let n = self.row_count();
        let count = count.min(n.saturating_sub(1)).min(self.trailing_empty_row_count(empty));
        count > 0 && self.delete_selected_rows_and_columns(Rect::new(n - count, 0, n, 0), content)
    }

    pub fn remove_columns(&mut self, count: usize, empty: impl Fn(&T) -> bool, content: &Content<T>) -> bool {
        let n = self.col_count();
        let count = count.min(n.saturating_sub(1)).min(self.trailing_empty_column_count(empty));
        let end = n + self.offset();
        count > 0 && self.delete_selected_rows_and_columns(Rect::new(0, end - count, 0, end), content)
    }

    fn replace(&mut self, mut next: Self, content: &Content<T>) -> bool {
        let map = Map::new(&next);
        if !map.complete {
            return false;
        }
        next.normalize(&map, content);
        if self.rows.len() == next.rows.len()
            && self
                .rows
                .iter()
                .zip(&next.rows)
                .all(|(a, b)| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same(b, content)))
        {
            return false;
        }
        *self = next;
        true
    }

    pub fn move_row(&mut self, from: usize, to: usize, content: &Content<T>) -> bool {
        let map = Map::new(self);
        let Some((src, dst)) = map.move_ranges(from, to, true) else {
            return false;
        };
        let mut next = self.clone();
        move_group(&mut next.rows, src, dst);
        self.replace(next, content)
    }

    pub fn move_column(&mut self, from: usize, to: usize, content: &Content<T>) -> bool {
        let map = Map::new(self);
        let from = from.saturating_add(self.offset());
        let to = to.saturating_add(self.offset());
        let Some((src, dst)) = map.move_ranges(from, to, false) else {
            return false;
        };
        if src.start < self.offset() || dst.start < self.offset() {
            return false;
        }
        let mut next = self.clone();
        for (row, rects) in next.rows.iter_mut().zip(&map.rects) {
            let index = |x| rects.partition_point(|r| r.left < x);
            move_group(row, index(src.start)..index(src.end), index(dst.start)..index(dst.end));
        }
        self.replace(next, content)
    }

    pub fn tab(&mut self, pos: Coord, backwards: bool, content: &Content<T>) -> Option<Coord> {
        let map = Map::new(self);
        if !map.complete {
            return None;
        }
        let (y, i) = map.owner(pos)?;
        if backwards {
            if i > 0 {
                return Some(map.rects[y][i - 1].origin());
            }
            return map.rects[..y].iter().rev().find_map(|row| row.last().map(|r| r.origin()));
        }
        if let Some(r) = map.rects[y].get(i + 1) {
            return Some(r.origin());
        }
        if let Some(r) = map.rects[y + 1..].iter().find_map(|row| row.first()) {
            return Some(r.origin());
        }
        self.add_row(map.height, content).then_some((map.height, 0))
    }

    pub fn clear(&mut self, rect: Rect, content: &Content<T>) -> bool {
        let map = Map::new(self);
        if !map.inside(rect) {
            return false;
        }
        let mut changed = false;
        let rect = Rect { left: rect.left.max(self.offset()), ..rect };
        for (y, i) in map.cells_in_rect(rect) {
            let c = &mut self.rows[y][i];
            let blank = T::default();
            if !(content.equal)(&c.content, &blank) {
                c.content = blank;
                changed = true;
            }
        }
        changed
    }

    pub fn merge_cells(&mut self, rect: Rect, empty: impl Fn(&T) -> bool, append: impl Fn(&mut T, &T)) -> bool {
        let map = Map::new(self);
        if rect.left < self.offset() || map.expand(rect) != Some(rect) || map.rect_at(rect.origin()) == Some(rect)
        {
            return false;
        }
        let Some((y, i)) = map.owner(rect.origin()) else {
            return false;
        };
        let mut merged = self.rows[y][i].clone();
        merged.colspan = rect.right - rect.left;
        merged.rowspan = rect.bottom - rect.top;
        if let Some(v) = &mut merged.widths {
            v.resize(merged.colspan, 0);
        }
        let mut has_content = !empty(&merged.content);
        for (a, b) in map.cells_in_rect(rect).skip(1) {
            let value = &self.rows[a][b].content;
            if empty(value) {
                continue;
            }
            if has_content {
                append(&mut merged.content, value);
            } else {
                merged.content = value.clone();
                has_content = true;
            }
        }
        for a in rect.top..rect.bottom {
            let rects = &map.rects[a];
            let start = rects.partition_point(|r| r.left < rect.left);
            let end = rects.partition_point(|r| r.left < rect.right);
            self.rows[a].drain(start..end);
        }
        self.rows[y].insert(i, merged);
        let map = Map::new(self);
        if !map.consistent {
            self.write_widths(&map, &map.widths);
        }
        true
    }

    pub fn split_cell(&mut self, pos: Coord) -> bool {
        let map = Map::new(self);
        if !map.is_valid() {
            return false;
        }
        let Some((y, i)) = map.owner(pos) else {
            return false;
        };
        let r = map.rects[y][i];
        let cell = &self.rows[y][i];
        if cell.rowspan == 1 && cell.colspan == 1 {
            return false;
        }
        let cell = self.rows[y].remove(i);
        for a in y..r.bottom {
            let index = map.rects[a].partition_point(|c| c.left < r.left);
            self.rows[a].splice(
                index..index,
                (r.left..r.right).map(|x| {
                    let mut c = cell.crop(r, Rect::new(a, x, a + 1, x + 1));
                    c.header = a == 0;
                    c
                }),
            );
        }
        true
    }

    pub fn copy_tsv(&self, rect: Rect, text: impl Fn(&T) -> String) -> Option<String> {
        self.tsv(Some(rect), text)
    }

    pub fn whole_table_tsv(&self, text: impl Fn(&T) -> String) -> Option<String> {
        self.tsv(None, text)
    }

    fn tsv(&self, selection: Option<Rect>, text: impl Fn(&T) -> String) -> Option<String> {
        let map = Map::new(self);
        let rect = selection.unwrap_or(map.bounds());
        if !map.inside(rect) {
            return None;
        }
        let mut lines = Vec::new();
        for y in rect.top..rect.bottom {
            let mut fields = Vec::new();
            for (i, r) in map.rects[y].iter().enumerate() {
                if rect.contains(r.origin()) {
                    let s = text(&self.rows[y][i].content).replace("\r\n", " ").replace(['\n', '\t'], " ");
                    fields.push(s.trim().to_owned());
                }
            }
            if selection.is_none() || !fields.is_empty() {
                lines.push(fields.join("\t"));
            }
        }
        Some(lines.join("\r\n"))
    }

    pub fn copy_table(&self, rect: Rect) -> Option<Self> {
        let map = Map::new(self);
        if !map.is_valid() || !map.inside(rect) {
            return None;
        }
        if rect == map.bounds() {
            return Some(self.clone());
        }
        let mut table = Self { rows: vec![vec![]; rect.bottom - rect.top], ..Self::default() };
        for y in rect.top..rect.bottom {
            for x in rect.left..rect.right {
                let (a, i) = map.owner((y, x))?;
                let r = map.rects[a][i];
                let part = r.intersection(rect)?;
                if part.origin() == (y, x) {
                    let mut c = self.rows[a][i].crop(r, part);
                    c.header = y == rect.top;
                    table.rows[y - rect.top].push(c);
                }
            }
        }
        Some(table)
    }

    pub fn paste(&mut self, pos: Coord, source: &Self, content: &Content<T>) -> bool {
        let map = Map::new(self);
        let Some(r) = map.rect_at(pos) else {
            return false;
        };
        let src = Map::new(source);
        let rect = Rect::new(r.top, r.left, r.top + src.height, r.left + src.width);
        self.insert_cells(&map, rect, source, &src, content)
    }

    pub fn paste_selection(&mut self, rect: Rect, source: &Self, content: &Content<T>) -> bool {
        let map = Map::new(self);
        if !map.inside(rect) {
            return false;
        }
        self.insert_cells(&map, rect, source, &Map::new(source), content)
    }

    fn insert_cells(&mut self, map: &Map, target: Rect, source: &Self, src: &Map, content: &Content<T>) -> bool {
        let bounds = map.bounds().union(target);
        if !map.is_valid() || !src.is_valid() || !fits(bounds.bottom, bounds.right) {
            return false;
        }
        let mut next = Self { rows: vec![vec![]; bounds.bottom], ..*self };
        for (y, row) in next.rows.iter_mut().enumerate() {
            for x in 0..bounds.right {
                if target.contains((y, x)) {
                    let p = ((y - target.top) % src.height, (x - target.left) % src.width);
                    let Some((a, i)) = src.owner(p) else {
                        return false;
                    };
                    let r = src.rects[a][i];
                    if r.origin() != p {
                        continue;
                    }
                    let part = Rect::new(
                        a,
                        p.1,
                        r.bottom.min(a + target.bottom - y),
                        r.right.min(p.1 + target.right - x),
                    );
                    let cell = source.rows[a][i].crop(r, part);
                    if self.show_index_column && x == 0 && (cell.colspan > 1 || cell.rowspan > 1) {
                        return false;
                    }
                    row.push(cell);
                } else if let Some((a, i)) = map.owner((y, x)) {
                    let r = map.rects[a][i];
                    let mut part = r;
                    // insertCells isolates horizontal cuts before vertical ones.
                    if let Some(hit) = r.intersection(target) {
                        if y < hit.top {
                            part.bottom = hit.top;
                        } else if y >= hit.bottom {
                            part.top = hit.bottom;
                        } else {
                            part.top = hit.top;
                            part.bottom = hit.bottom;
                            if x < hit.left {
                                part.right = hit.left;
                            } else {
                                part.left = hit.right;
                            }
                        }
                    }
                    if part.origin() == (y, x) {
                        row.push(self.rows[a][i].crop(r, part));
                    }
                } else {
                    row.push(Cell::default());
                }
            }
        }
        self.replace(next, content)
    }

    fn write_widths(&mut self, map: &Map, values: &[u32]) -> bool {
        let mut changed = false;
        for ((y, i), r) in map.entries() {
            let cell = &mut self.rows[y][i];
            let next = widths(&values[r.left..r.right]);
            if cell.widths != next {
                cell.widths = next;
                changed = true;
            }
        }
        changed
    }

    /// Zero denotes automatic sizing, including within a mixed-width span.
    pub fn set_column_widths(&mut self, values: &[u32]) -> bool {
        let map = Map::new(self);
        if !map.complete {
            return false;
        }
        let mut physical = if self.has_merged_cells() { vec![0; map.width] } else { map.widths.clone() };
        if self.show_index_column {
            physical[0] = INDEX_WIDTH;
        }
        for (v, w) in physical[self.offset()..].iter_mut().zip(values) {
            *v = *w;
        }
        self.write_widths(&map, &physical)
    }

    pub fn set_physical_column_widths(&mut self, values: &[u32]) -> bool {
        let map = Map::new(self);
        if !map.complete {
            return false;
        }
        let mut physical = vec![0; map.width];
        for (v, w) in physical.iter_mut().zip(values) {
            *v = *w;
        }
        if self.show_index_column && !self.has_merged_cells() {
            physical[0] = INDEX_WIDTH;
        }
        self.write_widths(&map, &physical)
    }

    pub fn distribute_columns_evenly(&mut self, total: u32) -> bool {
        let n = self.col_count();
        if n == 0 {
            return false;
        }
        let per = total.saturating_sub(self.offset() as u32 * INDEX_WIDTH) / n as u32;
        self.set_column_widths(&vec![per.max(25); n])
    }

    fn min_width(&self, x: usize) -> u32 {
        if x < self.offset() { INDEX_WIDTH } else { MIN_CONTENT }
    }

    pub fn current_physical_column_widths(&self, measured: &[f64]) -> Vec<u32> {
        (0..Map::new(self).width)
            .map(|x| {
                let w = measured.get(x).copied().unwrap_or(MIN_CONTENT as f64);
                (w.round() as u32).max(self.min_width(x))
            })
            .collect()
    }

    pub fn resize_column(&mut self, measured: &[f64], left: usize, delta: f64) -> bool {
        let mut sizes = self.current_physical_column_widths(measured);
        if left >= sizes.len() || !delta.is_finite() {
            return false;
        }
        let mut delta = delta.max(self.min_width(left) as f64 - sizes[left] as f64);
        if let Some(right) = sizes.get_mut(left + 1) {
            delta = delta.min((*right - self.min_width(left + 1)) as f64);
            *right = (*right as f64 - delta).round() as u32;
        }
        sizes[left] = (sizes[left] as f64 + delta).round() as u32;
        self.set_physical_column_widths(&sizes)
    }

    pub fn measure_content_widths(&self, measure: impl Fn(Coord, &T) -> f64) -> Vec<f64> {
        let map = Map::new(self);
        if !map.complete {
            return vec![];
        }
        let off = self.offset();
        let mut sizes = vec![MIN_CONTENT as f64; map.width - off];
        for ((y, i), r) in map.entries() {
            if r.left < off {
                continue;
            }
            let c = &self.rows[y][i];
            let share = measure(r.origin(), &c.content).ceil() / c.colspan as f64;
            for w in &mut sizes[r.left - off..r.right - off] {
                *w = w.max(share);
            }
        }
        sizes
    }

    pub fn fit_columns_to_content(&mut self, measure: impl Fn(Coord, &T) -> f64) -> bool {
        let sizes = self.measure_content_widths(measure);
        let values: Vec<_> = sizes.into_iter().map(|v| v.ceil() as u32).collect();
        self.set_column_widths(&values)
    }

    pub fn fit_column_to_content(
        &mut self,
        measured: &[f64],
        x: usize,
        measure: impl Fn(Coord, &T) -> f64,
    ) -> bool {
        let mut sizes = self.current_physical_column_widths(measured);
        let map = Map::new(self);
        if !map.complete || x >= sizes.len() {
            return false;
        }
        sizes[x] = self.min_width(x);
        for ((y, i), r) in map.entries() {
            if (r.left..r.right).contains(&x) {
                let c = &self.rows[y][i];
                let share = measure(r.origin(), &c.content).ceil() / c.colspan as f64;
                sizes[x] = sizes[x].max(share.ceil() as u32);
            }
        }
        self.set_physical_column_widths(&sizes)
    }

    /// Available width includes the index column.
    pub fn fit_to_width(&mut self, available: u32, measure: impl Fn(Coord, &T) -> f64) -> bool {
        let sizes = self.measure_content_widths(measure);
        let total: f64 = sizes.iter().sum();
        if sizes.is_empty() || !total.is_finite() {
            return false;
        }
        let goal =
            available.saturating_sub(self.offset() as u32 * INDEX_WIDTH).max(MIN_CONTENT * sizes.len() as u32);
        let mut values: Vec<_> =
            sizes.iter().map(|w| ((*w / total * goal as f64).floor() as u32).max(MIN_CONTENT)).collect();
        let used: u64 = values.iter().map(|&v| u64::from(v)).sum();
        let rest = u64::from(goal).saturating_sub(used);
        for v in values.iter_mut().take(rest as usize) {
            *v += 1;
        }
        self.set_column_widths(&values)
    }
}

impl<T> Cell<T> {
    fn same(&self, other: &Self, content: &Content<T>) -> bool {
        self.header == other.header
            && self.colspan == other.colspan
            && self.rowspan == other.rowspan
            && self.align == other.align
            && self.widths == other.widths
            && (content.equal)(&self.content, &other.content)
    }
}

fn move_group<T>(row: &mut [T], from: Range<usize>, to: Range<usize>) {
    if from.start < to.start {
        row[from.start..to.end].rotate_left(from.len());
    } else {
        row[to.start..from.end].rotate_right(from.len());
    }
}

pub fn slot_index(mids: &[f64], coord: f64) -> usize {
    mids.iter().filter(|&&mid| coord > mid).count()
}

pub fn slot_to_target_index(slot: usize, from: usize) -> usize {
    if slot > from { slot - 1 } else { slot }
}

pub fn default_column_widths(available: u32) -> [u32; 3] {
    let total = if available == 0 { 872 } else { available.max(240) };
    std::array::from_fn(|i| total / 3 + u32::from((i as u32) < total % 3))
}

pub fn visible_table_width(width: f64, padding_left: f64, padding_right: f64, wide: bool) -> u32 {
    let gutter = if wide { 36.0 } else { 0.0 };
    (width - padding_left - padding_right - gutter).floor() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTX: Content<String> = Content { index_label: "序", text: &str::to_owned, equal: &String::eq, labelled: &|old, label| (old != label).then(|| label.to_owned()) };
    const MID: Rect = Rect::new(1, 1, 3, 3);

    fn empty(v: &String) -> bool {
        v.is_empty()
    }

    fn merge(t: &mut Table<String>, rect: Rect) -> bool {
        t.merge_cells(rect, empty, |a, b| {
            a.push('\n');
            a.push_str(b);
        })
    }

    fn fixture(merged: bool) -> Table<String> {
        let mut t = Table::new(4, 4);
        for (y, row) in t.rows.iter_mut().enumerate() {
            for (x, c) in row.iter_mut().enumerate() {
                c.content = format!("{y},{x}");
            }
        }
        if merged {
            assert!(merge(&mut t, MID));
        }
        t
    }

    fn valid(t: &Table<String>, w: usize, h: usize) {
        let map = Map::new(t);
        assert!(map.is_valid(), "{t:?}");
        assert_eq!((map.width, map.height), (w, h));
        let mut grid = vec![vec![None; w]; h];
        for (y, row) in t.rows.iter().enumerate() {
            let mut x = 0;
            for (i, c) in row.iter().enumerate() {
                while grid[y][x].is_some() {
                    x += 1;
                }
                assert_eq!(c.header, y == 0);
                assert!(c.rowspan > 0 && c.colspan > 0);
                assert!(c.widths.as_ref().is_none_or(|v| v.len() == c.colspan));
                assert_eq!(map.find_cell((y, i)), Some(Rect::new(y, x, y + c.rowspan, x + c.colspan)));
                for a in y..y + c.rowspan {
                    for b in x..x + c.colspan {
                        assert!(grid[a][b].replace((y, i)).is_none());
                        assert_eq!(map.owner((a, b)), Some((y, i)));
                    }
                }
            }
            if t.show_index_column {
                let index = if t.show_header_row && y == 0 {
                    "序".to_owned()
                } else {
                    (y + usize::from(!t.show_header_row)).to_string()
                };
                assert_eq!(row[0].content, index);
                assert_eq!((row[0].rowspan, row[0].colspan), (1, 1));
            }
        }
        assert!(grid.iter().flatten().all(Option::is_some));
    }

    #[test]
    fn merge_and_split_preserve_content_dimensions_and_undo_redo() {
        let mut t = fixture(true);
        let cell = &t.rows[1][1];
        assert_eq!((cell.colspan, cell.rowspan), (2, 2));
        assert_eq!(cell.content, "1,1\n1,2\n2,1\n2,2");
        valid(&t, 4, 4);
        let merged = t.clone();
        assert!(t.split_cell((1, 1)));
        valid(&t, 4, 4);
        assert_eq!(t.rows[1][1].content, merged.rows[1][1].content);
        assert!(t.rows[2][2].content.is_empty());
        let split = t.clone();
        let redo = std::mem::replace(&mut t, merged.clone());
        assert_eq!(t, merged);
        t = redo;
        assert_eq!(t, split);
        valid(&t, 4, 4);
        assert_eq!(merged.rows[1][1].colspan, 2);
    }

    #[test]
    fn single_ordinary_cells_cannot_merge_or_split_merged_single_cells_can_split() {
        let mut t = fixture(false);
        assert!(!merge(&mut t, Rect::new(1, 1, 2, 2)));
        assert!(!t.split_cell((1, 1)));
        assert!(merge(&mut t, MID));
        assert!(!merge(&mut t, MID));
        assert!(t.split_cell((2, 2)));
    }

    #[test]
    fn adding_and_deleting_through_spans_keeps_a_rectangular_grid() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            assert!(t.add_rows(2, 2, &CTX));
            valid(&t, 4, 6);
            assert!(t.add_columns(2, 2, &CTX));
            valid(&t, 6, 6);
            if merged {
                assert_eq!(Map::new(&t).rect_at((2, 2)), Some(Rect::new(1, 1, 5, 5)));
            } else {
                assert_eq!(t.rows[2][2].widths, Some(vec![200]));
            }
            assert!(t.delete_row(1, &CTX));
            valid(&t, 6, 5);
            assert!(t.delete_column(1, &CTX));
            valid(&t, 5, 5);
            assert!(t.delete_selected_rows_and_columns(Rect::new(1, 1, 2, 2), &CTX));
            valid(&t, 4, 4);
            if merged {
                assert!(t.rows[1][1].content.starts_with("1,1"));
            }
        }
    }

    #[test]
    fn column_widths_and_index_toggles_preserve_a_merged_header_and_empty_spanned_rows() {
        let mut t = fixture(false);
        assert!(merge(&mut t, Rect::new(0, 0, 2, 4)));
        assert_eq!(t.col_count(), 4);
        assert_eq!(t.trailing_empty_column_count(empty), 0);
        assert!(t.set_physical_column_widths(&[80, 100, 120, 140]));
        assert_eq!(t.rows[0][0].widths, Some(vec![80, 100, 120, 140]));
        assert!(t.set_show_index_column(true, &CTX));
        valid(&t, 5, 4);
        assert!(t.set_show_index_column(false, &CTX));
        valid(&t, 4, 4);
        assert!(t.add_checkbox_column("taskList".into(), empty, &CTX));
        valid(&t, 5, 4);
        assert_eq!(t.rows[1].last().unwrap().content, "taskList");
    }

    #[test]
    fn moving_rows_and_columns_containing_merged_cells_preserves_the_grid() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            assert_eq!(t.move_row(1, 2, &CTX), !merged);
            if !merged {
                assert!(t.move_row(2, 1, &CTX));
            }
            assert!(t.move_row(1, 3, &CTX));
            valid(&t, 4, 4);
            assert!(t.move_column(1, 3, &CTX));
            valid(&t, 4, 4);
            let (y, i) = Map::new(&t).owner((3, 3)).unwrap();
            assert!(t.rows[y][i].content.starts_with("1,1"));
            assert!(t.move_row(3, 0, &CTX));
            assert!(t.move_column(3, 0, &CTX));
            valid(&t, 4, 4);
            assert!(t.rows[0][0].content.starts_with("1,1"));
        }
    }

    // The pointer and menu wiring contracts live only in the legacy editor.
    mod menu {
        use super::*;

        const EDITOR: &str = include_str!("../../../frontend/src/lib/components/Editor.svelte");

        fn handler(name: &str) -> &'static str {
            EDITOR.split_once(&format!("function {name}(")).unwrap().1.split("\n  function ").next().unwrap()
        }

        fn actions() -> &'static str {
            EDITOR
                .split_once("{#if menuMode === \"actions\"}")
                .unwrap()
                .1
                .split("class=\"format-menu-entry\"")
                .next()
                .unwrap()
        }

        #[test]
        fn pressing_a_table_block_menu_item_keeps_its_deletion_target_alive_until_click() {
            assert!(handler("targetKeepsTableHandle").contains(".block-menu"));
            assert!(
                handler("onWindowPointerDown")
                    .contains("if (!targetKeepsTableHandle(e.target)) hideTableBlockHandle()")
            );
        }

        #[test]
        fn pressing_outside_the_table_controls_still_dismisses_the_handle() {
            assert!(!handler("targetKeepsTableHandle").contains(".editor-content-col"));
            for s in ["hoverBlockPos = null", "handleTop = null"] {
                assert!(handler("hideTableBlockHandle").contains(s));
            }
        }

        #[test]
        fn whole_table_hover_menu_offers_add_or_delete_index_column() {
            let labels = include_str!("../../../frontend/src/lib/i18n.svelte.ts");
            for s in [
                "handleFormatIcon === \"table\"",
                "handleTableHasIndexColumn()",
                "table.deleteIndexColumn",
                "table.addIndexColumn",
            ] {
                assert!(actions().contains(s));
            }
            let header = EDITOR.split_once("{#if tableHeaderMenu.showIndexColumn}").unwrap().1;
            assert!(
                header
                    .split_once("table.deleteIndexColumn")
                    .unwrap()
                    .1
                    .split_once("{:else}")
                    .unwrap()
                    .1
                    .contains("table.addIndexColumn")
            );
            assert!(labels.contains("\"table.addIndexColumn\": \"添加序号列\""));
            assert!(labels.contains("\"table.deleteIndexColumn\": \"删除序号列\""));
            for merged in [false, true] {
                let mut t = fixture(merged);
                let before = t.clone();
                assert!(t.set_show_index_column(true, &CTX));
                assert!(!t.set_show_index_column(true, &CTX));
                valid(&t, 5, 4);
                assert!(t.set_show_index_column(false, &CTX));
                assert_eq!(t, before);
            }
        }

        #[test]
        fn whole_table_hover_menu_offers_content_fit_and_evenly_distributed_widths() {
            for s in [
                "handleFormatIcon === \"table\"",
                "onclick={fitHandleTableColumnsToContent}",
                "table.fitColumnsToContent",
                "onclick={distributeHandleTableColumns}",
                "table.distributeColumnsEvenly",
            ] {
                assert!(actions().contains(s));
            }
            for merged in [false, true] {
                let mut t = fixture(merged);
                assert!(t.fit_columns_to_content(|_, _| 120.0));
                assert_eq!(t.rows[0][1].widths, Some(vec![120]));
                assert!(t.distribute_columns_evenly(403));
                assert_eq!(t.rows[0][1].widths, Some(vec![100]));
                valid(&t, 4, 4);
            }
        }

        #[test]
        fn add_row_and_column_drags_stay_bound_to_table_captured_at_pointerdown() {
            for name in ["onAddRowPointerDown", "onAddColPointerDown"] {
                let body = handler(name);
                assert_eq!(body.matches("currentTableRef()").count(), 1);
                assert!(body.contains("const maybeRef = currentTableRef();"));
                assert!(body.contains("const ref: TableRef = maybeRef;"));
                assert!(body.contains("tableDragActive = true;"));
            }
            assert!(
                EDITOR
                    .split_once("if (!tableDragActive) {")
                    .unwrap()
                    .1
                    .trim_start()
                    .starts_with("updateTableGutter(tableEl);")
            );
            assert_eq!(slot_index(&[10., 20., 30.], 20.), 1);
            assert_eq!(slot_to_target_index(3, 0), 2);
            assert_eq!(slot_to_target_index(0, 2), 0);
        }
    }

    #[test]
    fn repairs_missing_colliding_overlong_and_inconsistent_cells() {
        let mut t = fixture(false);
        t.rows[0].remove(0);
        t.rows[1][0].widths = Some(vec![72]);
        t.rows[2][0].widths = Some(vec![84]);
        t.rows[3][0].widths = Some(vec![90]);
        t.rows[3][0].rowspan = usize::MAX;
        t.rows[2][1].colspan = 0;
        t.rows[2][2].header = true;
        assert!(!Map::new(&t).is_valid());
        assert!(t.fix_tables(&CTX));
        valid(&t, 4, 4);
        assert_eq!(t.rows[0][0].content, "");
        assert_eq!(t.rows[0][1].content, "0,1");
        assert_eq!(t.rows[0][0].widths, Some(vec![90]));
        assert!(!t.fix_tables(&CTX));

        let mut t = Table::<String>::new(2, 3);
        t.rows[0][1].rowspan = 2;
        t.rows[1].truncate(1);
        t.rows[1][0].colspan = 2;
        t.rows[1][0].content = "keep".into();
        assert!(!Map::new(&t).is_valid());
        assert!(t.fix_tables(&CTX));
        valid(&t, 3, 2);
        assert_eq!(t.rows[1][0].content, "keep");
        t.rows[0][0].colspan = usize::MAX;
        t.rows[0][0].rowspan = 0;
        assert!(t.fix_tables(&CTX));
        valid(&t, 3, 2);
        t.rows = vec![vec![]];
        assert!(t.fix_tables(&CTX));
        assert!(t.rows.is_empty());
        assert!(!t.delete_table());
    }

    #[test]
    fn selection_expands_until_no_boundary_cuts_a_span() {
        let mut t = fixture(true);
        assert!(merge(&mut t, Rect::new(2, 0, 4, 1)));
        let map = Map::new(&t);
        assert_eq!(map.rect_between((1, 0), (1, 2)), Some(Rect::new(1, 0, 4, 3)));
        assert_eq!(map.rect_between((2, 2), (1, 1)), Some(MID));
        assert_eq!(map.rect_between((99, 0), (0, 0)), None);
        assert_eq!(map.owner((2, 0)), Some((2, 0)));
        assert_eq!(map.owner((2, 3)), Some((2, 1)));
        let old = t.clone();
        assert!(!merge(&mut t, Rect::new(0, 0, 2, 2)));
        assert!(!t.add_column(usize::MAX, &CTX));
        assert!(!t.add_rows(1, usize::MAX, &CTX));
        assert!(!t.delete_selected_rows_and_columns(Rect::new(2, 0, 1, 1), &CTX));
        assert!(!t.paste((4, 0), &old, &CTX));
        assert_eq!(t, old);
    }

    #[test]
    fn headers_numbering_column_offset_and_selection_deletion() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            assert!(t.set_show_index_column(true, &CTX));
            assert!(t.set_table_header_attrs(Some(true), Some(true), &CTX));
            assert_eq!(t.rows[0][0].content, "序");
            assert_eq!(t.rows[1][0].content, "1");
            assert!(!merge(&mut t, Rect::new(0, 0, 1, 2)));
            assert!(t.add_row(0, &CTX));
            assert!(t.add_column(0, &CTX));
            assert_eq!(t.rows[1][2].content, "0,0");
            assert_eq!(t.rows[1][0].widths, Some(vec![40]));
            assert_eq!(t.col_count(), 5);
            valid(&t, 6, 5);
            assert!(t.move_column(0, 4, &CTX));
            assert!(t.move_row(1, 0, &CTX));
            assert!(t.delete_column(4, &CTX));
            assert!(t.delete_row(0, &CTX));
            valid(&t, 5, 4);
            assert!(t.delete_selected_rows_and_columns(Rect::new(0, 0, 1, 1), &CTX));
            assert!(!t.show_index_column);
            valid(&t, 4, 3);
            assert!(t.delete_selected_rows_and_columns(Rect::new(0, 0, 0, 4), &CTX));
            assert_eq!(t, Table::default());
        }
    }

    #[test]
    fn trailing_removal_never_discards_content_or_the_last_row_or_column() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            assert!(t.set_show_index_column(true, &CTX));
            assert!(t.add_rows(4, 3, &CTX));
            assert!(t.add_columns(4, 2, &CTX));
            if merged {
                assert!(merge(&mut t, Rect::new(3, 4, 5, 6)));
            }
            let extra = usize::from(merged);
            assert_eq!(t.trailing_empty_row_count(empty), 3 - extra);
            assert_eq!(t.trailing_empty_column_count(empty), 2 - extra);
            assert!(t.remove_rows(10, empty, &CTX));
            assert!(t.remove_columns(10, empty, &CTX));
            assert!(!t.remove_columns(1, empty, &CTX));
            assert!(!t.remove_rows(1, empty, &CTX));
            valid(&t, 5 + extra, 4 + extra);
            let all = Map::new(&t).bounds();
            assert!(t.clear(all, &CTX));
            assert!(!t.clear(all, &CTX));
            assert!(t.remove_rows(99, empty, &CTX));
            assert!(t.remove_columns(99, empty, &CTX));
            valid(&t, 2, 1);
            assert!(!t.delete_row(0, &CTX));
            assert!(!t.delete_column(0, &CTX));
        }
    }

    #[test]
    fn checkboxes_reuse_only_an_empty_plain_last_column() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            assert!(t.clear(Rect::new(0, 3, 4, 4), &CTX));
            assert!(t.add_checkbox_column("task".to_owned(), empty, &CTX));
            let n = 4 + usize::from(merged);
            valid(&t, n, 4);
            assert!(t.rows.iter().all(|r| r.last().unwrap().content == "task"));
            assert!(t.add_checkbox_column("task".to_owned(), empty, &CTX));
            valid(&t, n + 1, 4);
        }
    }

    #[test]
    fn merge_skips_empty_blocks_split_preserves_alignment_and_column_widths() {
        let mut t = fixture(false);
        t.rows[1][1].align = Some("center".into());
        t.rows[1][1].content.clear();
        t.rows[2][1].content.clear();
        assert!(t.set_column_widths(&[0, 80, 104, 0]));
        assert!(merge(&mut t, MID));
        assert_eq!(t.rows[1][1].content, "1,2\n2,2");
        assert_eq!(t.rows[1][1].widths, Some(vec![80, 104]));
        assert!(t.add_column(2, &CTX));
        assert_eq!(t.rows[1][1].widths, Some(vec![80, 0, 104]));
        assert!(t.delete_column(2, &CTX));
        assert!(t.split_cell((2, 1)));
        assert_eq!(t.rows[2][2].widths, Some(vec![104]));
        assert_eq!(t.rows[2][2].align.as_deref(), Some("center"));
        valid(&t, 4, 4);
    }

    #[test]
    fn gfm_requires_plain_cells_correct_header_types_and_no_metadata() {
        let mut t = fixture(false);
        let plain = |v: &String| !v.contains('\n');
        assert_eq!(t.format(plain), Format::Gfm);
        t.rows[1][0].header = true;
        assert!(!t.is_plain_gfm_table(plain));
        assert!(t.fix_tables(&CTX));
        assert!(t.set_table_header_attrs(None, Some(true), &CTX));
        assert!(t.is_plain_gfm_table(plain));
        assert_eq!(t.format(plain), Format::Html);
        t.set_table_header_attrs(Some(true), Some(false), &CTX);
        assert_eq!(t.format(plain), Format::Html);
        t.set_table_header_attrs(Some(false), None, &CTX);
        t.set_column_widths(&[0, 0, 0, 50]);
        assert_eq!(t.format(plain), Format::Html);
        t.set_column_widths(&[0; 4]);
        assert_eq!(t.format(|_| false), Format::Html);
        assert_eq!(t.format(plain), Format::Gfm);
        assert!(merge(&mut t, MID));
        assert_eq!(t.format(|_| true), Format::Html);
        t.set_show_index_column(true, &CTX);
        assert_eq!(t.format(plain), Format::Html);
    }

    #[test]
    fn width_minima_distribution_measurement_and_drag() {
        assert_eq!(default_column_widths(0), [291, 291, 290]);
        assert_eq!(default_column_widths(222), [80; 3]);
        assert_eq!(visible_table_width(501.5, 10., 12., true), 443);
        for merged in [false, true] {
            let mut t = fixture(merged);
            t.set_show_index_column(true, &CTX);
            assert!(t.distribute_columns_evenly(80));
            assert!(!t.distribute_columns_evenly(80));
            assert_eq!(t.rows[0][1].widths, Some(vec![25]));
            let measure = |p, _: &String| if p == (1, 2) { 200.5 } else { 10. };
            assert!(t.fit_columns_to_content(measure));
            assert_eq!(t.rows[0][2].widths, Some(vec![if merged { 101 } else { 201 }]));
            assert_eq!(t.rows[0][3].widths, Some(vec![if merged { 101 } else { 50 }]));
            assert!(t.fit_column_to_content(&[40., 80., 80., 80., 80.], 2, measure));
            assert_eq!(Map::new(&t).widths, [40, 80, if merged { 101 } else { 201 }, 80, 80]);
            assert!(t.fit_to_width(443, |_, _| 10.));
            assert_eq!(Map::new(&t).widths, [40, 101, 101, 101, 100]);
            assert!(t.resize_column(&[40., 100., 100., 100., 100.], 2, 90.));
            assert_eq!(Map::new(&t).widths, [40, 100, 150, 50, 100]);
            assert!(t.resize_column(&[40., 100., 100., 100., 100.], 4, -90.));
            assert_eq!(Map::new(&t).widths, [40, 100, 100, 100, 50]);
            assert!(t.set_physical_column_widths(&[60, 100, 0, 60, 0]));
            assert_eq!(Map::new(&t).widths[0], if merged { 60 } else { 40 });
            valid(&t, 5, 4);
        }
    }

    #[test]
    fn tsv_and_subtables_preserve_stored_cells_and_clip_spans() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            t.rows[1][0].content = " A\r\nB\tC\nD ".into();
            let r = Rect::new(1, 0, 3, 3);
            let expected =
                if merged { "A B C D\t1,1 1,2 2,1 2,2\r\n2,0" } else { "A B C D\t1,1\t1,2\r\n2,0\t2,1\t2,2" };
            assert_eq!(t.copy_tsv(r, String::clone).unwrap(), expected);
            let sub = t.copy_table(r).unwrap();
            valid(&sub, 3, 2);
            assert_eq!(sub.has_merged_cells(), merged);
            assert_eq!(t.copy_table(Map::new(&t).bounds()), Some(t.clone()));
            let clipped = t.copy_table(Rect::new(2, 2, 4, 4)).unwrap();
            valid(&clipped, 2, 2);
            assert_eq!(clipped.rows[0][0].content, if merged { "" } else { "2,2" });
        }
    }

    #[test]
    fn paste_grows_isolates_repeats_and_clips_without_duplicating_content() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            let src = fixture(merged);
            assert!(!t.paste((0, 0), &src, &CTX));
            assert!(t.paste((3, 3), &src, &CTX));
            valid(&t, 7, 7);
            assert_eq!(t.rows[3][3].content, "0,0");
            assert!(t.rows[0][6].content.is_empty());
            let tile = src.copy_table(MID).unwrap();
            if merged {
                let mut indexed = fixture(false);
                indexed.set_show_index_column(true, &CTX);
                let before = indexed.clone();
                assert!(!indexed.paste((3, 0), &tile, &CTX));
                assert_eq!(indexed, before);
            }
            assert!(t.paste_selection(Rect::new(0, 0, 3, 3), &tile, &CTX));
            valid(&t, 7, 7);
            assert_eq!(t.rows[0][0].content, t.rows[2][0].content);
            assert_eq!(Map::new(&t).rect_at((2, 2)), Some(Rect::new(2, 2, 3, 3)));
        }
        let mut t = fixture(false);
        assert!(merge(&mut t, Rect::new(0, 0, 4, 4)));
        let old = t.rows[0][0].content.clone();
        let one = Table::new(1, 1);
        assert!(t.paste_selection(MID, &one, &CTX));
        valid(&t, 4, 4);
        assert_eq!(t.rows[0][0].content, old);
        assert_eq!(t.rows[0][0].colspan, 4);
        assert_eq!(t.rows[1][0].rowspan, 2);
        assert!(t.rows[1..].iter().flatten().all(|c| empty(&c.content)));
        let mut t = fixture(true);
        assert!(t.paste((2, 2), &one, &CTX));
        assert_eq!(t.rows[1][1].content, "");
        valid(&t, 4, 4);
    }

    #[test]
    fn navigation_uses_cell_origins_and_tab_skips_covered_rows() {
        for merged in [false, true] {
            let mut t = fixture(merged);
            let map = Map::new(&t);
            let edge = if merged { 3 } else { 2 };
            assert_eq!(map.next_cell((1, 1), Direction::Right), Some((1, edge)));
            assert_eq!(map.next_cell((1, 1), Direction::Down), Some((edge, 1)));
            assert_eq!(map.next_cell((1, edge), Direction::Left), Some((1, 1)));
            assert_eq!(map.next_cell((edge, 1), Direction::Up), Some((1, 1)));
            assert_eq!(map.next_cell((0, 0), Direction::Up), None);
            assert_eq!(t.tab((0, 0), true, &CTX), None);
            assert_eq!(t.tab((1, 1), false, &CTX), Some((1, edge)));
            assert_eq!(t.tab((1, edge), true, &CTX), Some((1, 1)));
            assert_eq!(t.tab((3, 3), false, &CTX), Some((4, 0)));
            valid(&t, 4, 5);
        }
        let mut t = fixture(false);
        assert!(merge(&mut t, Rect::new(1, 0, 4, 4)));
        assert_eq!(t.tab((1, 0), false, &CTX), Some((4, 0)));
        assert_eq!(t.tab((4, 0), true, &CTX), Some((1, 0)));
        t.set_show_index_column(true, &CTX);
        assert_eq!(t.tab((4, 4), false, &CTX), Some((5, 0)));
        valid(&t, 5, 6);
    }

    #[test]
    fn fully_covered_rows_appear_only_in_whole_table_tsv() {
        let mut t = Table::<String>::new(3, 2);
        t.rows[0][0].content = "A".into();
        t.rows[2][1].content = "B".into();
        assert!(merge(&mut t, Rect::new(0, 0, 2, 2)));
        assert_eq!(t.copy_tsv(Map::new(&t).bounds(), String::clone).unwrap(), "A\r\n\tB");
        assert_eq!(t.whole_table_tsv(String::clone).unwrap(), "A\r\n\r\n\tB");
    }

    #[test]
    fn moving_a_three_row_group_uses_the_post_extraction_slot() {
        let mut t = fixture(false);
        t.add_rows(4, 4, &CTX);
        t.add_columns(4, 4, &CTX);
        assert!(merge(&mut t, Rect::new(0, 0, 3, 3)));
        assert!(t.move_row(0, 3, &CTX));
        assert!(t.move_column(0, 3, &CTX));
        valid(&t, 8, 8);
        assert_eq!(Map::new(&t).rect_at((3, 3)), Some(Rect::new(3, 3, 6, 6)));
    }

    #[test]
    fn repair_preserves_all_anchors_and_is_idempotent() {
        let mut seed = 13u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as usize % 6
        };
        for _ in 0..250 {
            let mut t = Table::<String>::default();
            let mut n = 0;
            for _ in 0..1 + next() {
                let mut row = vec![];
                for _ in 0..next() {
                    n += 1;
                    row.push(Cell {
                        content: n.to_string(),
                        rowspan: next(),
                        colspan: next(),
                        widths: Some(vec![80; next()]),
                        ..Cell::default()
                    });
                }
                t.rows.push(row);
            }
            t.fix_tables(&CTX);
            if n == 0 {
                assert!(t.rows.is_empty());
                continue;
            }
            valid(&t, Map::new(&t).width, t.row_count());
            assert_eq!(t.rows.iter().flatten().filter(|c| !empty(&c.content)).count(), n);
            assert!(!t.fix_tables(&CTX));
        }
    }

    #[test]
    fn random_edits_preserve_grid_headers_and_index() {
        let mut seed = 0x7b12_2026u32;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize % n
        };
        let mut t = fixture(true);
        let original = t.clone();
        let mut undo = Vec::new();
        for step in 0..2500 {
            let before = t.clone();
            let map = Map::new(&t);
            let (h, w) = (map.height, t.col_count());
            let (y, x) = (pick(h), pick(w));
            let (b, a) = (pick(h), pick(w));
            let pos = (y, x + t.offset());
            let rect = map.rect_between(pos, (b, a + t.offset())).unwrap();
            let changed = match pick(20) {
                0 if h < 12 => t.add_rows(y, 2, &CTX),
                1 if w < 12 => t.add_columns(x, 2, &CTX),
                2 => t.delete_row(y, &CTX),
                3 => t.delete_column(x, &CTX),
                4 => t.move_row(y, b, &CTX),
                5 => t.move_column(x, a, &CTX),
                6 | 7 => merge(&mut t, rect),
                8 | 9 => t.split_cell(pos),
                10 => t.set_show_index_column(!t.show_index_column, &CTX),
                11 => t.set_table_header_attrs(Some(!t.show_header_row), Some(!t.show_header_column), &CTX),
                12 => t.remove_rows(2, empty, &CTX),
                13 => t.remove_columns(2, empty, &CTX),
                14 => t.clear(rect, &CTX),
                15 => t.distribute_columns_evenly(500),
                16 if w < 12 => t.add_checkbox_column("task".into(), empty, &CTX),
                17 if h < 12 && w < 12 => t.paste(pos, &original, &CTX),
                18 if h > 1 && w > 1 => {
                    t.delete_selected_rows_and_columns(Rect::new(y, pos.1, y + 1, pos.1 + 1), &CTX)
                }
                _ => t.paste_selection(rect, &original, &CTX),
            };
            assert_eq!(changed, before != t, "step {step}");
            if changed {
                undo.push(before);
            }
            valid(&t, Map::new(&t).width, t.row_count());
        }
        assert!(undo.len() >= 1000);
        while let Some(old) = undo.pop() {
            t = old;
        }
        assert_eq!(t, original);
    }
}
