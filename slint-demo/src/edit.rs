//! Edit operations. Each one changes a draft of the block tree freely (subtrees are shared, so a
//! draft costs next to nothing) and `Draft::finish` turns the difference into one `Splice`.
//!
//! The behaviour follows the old editor: Tiptap's list keymap and prosemirror-commands.

use crate::blocks::{
    Block, BlockId, Chip, Document, Kind, Mark, Marks, Nodes, Pos, ReadOnly, Revision, Rich, Selection, Splice, at, find,
    leaves, leaves_of, next_grapheme, previous_grapheme,
};
use crate::{fitting::Point, tables};
use std::sync::Arc;

type Edit = Result<Revision, ReadOnly>;

pub(crate) struct Draft<'a> {
    document: &'a Document,
    pub(crate) blocks: Nodes,
    /// The block that a key selected as a whole instead of changing anything.
    pub(crate) whole: Option<BlockId>,
}

fn joinable(a: &Block, b: &Block) -> bool {
    matches!(
        (&a.kind, &b.kind),
        (Kind::Bullet { .. }, Kind::Bullet { .. }) | (Kind::Ordered { .. }, Kind::Ordered { .. })
    )
}

/// Whether every container below holds what it has to.
pub fn sound(block: &Block) -> bool {
    let children = &block.children;
    let first = children.first().map(|b| &b.kind);
    (match block.kind {
        Kind::Item | Kind::Task(_) => first == Some(&Kind::Paragraph),
        Kind::Toggle(_) => {
            first == Some(&Kind::Summary) && children.len() > 1 && children[1..].iter().all(|b| b.kind != Kind::Summary)
        }
        Kind::Table { .. } => children.iter().any(|r| !r.children.is_empty()),
        Kind::Row => true,
        _ => !block.kind.container() || !children.is_empty(),
    }) && !children.windows(2).any(|w| joinable(&w[0], &w[1]))
        && children.iter().all(|b| sound(b))
}

impl<'a> Draft<'a> {
    pub(crate) fn new(document: &'a Document) -> Self {
        Self { document, blocks: document.blocks.clone(), whole: None }
    }

    pub(crate) fn block(&self, kind: Kind, text: Rich, children: Nodes) -> Arc<Block> {
        self.document.block(kind, text, children)
    }

    pub(crate) fn paragraph(&self, text: Rich) -> Arc<Block> {
        self.block(Kind::Paragraph, text, Vec::new())
    }

    pub(crate) fn path(&self, id: BlockId) -> Result<Vec<usize>, ReadOnly> {
        find(&self.blocks, id).ok_or(ReadOnly)
    }

    pub(crate) fn get(&self, path: &[usize]) -> &Block {
        at(&self.blocks, path)
    }

    /// The kind of the container at `path`; `None` for the document itself.
    pub(crate) fn container(&self, path: &[usize]) -> Option<&Kind> {
        (!path.is_empty()).then(|| &self.get(path).kind)
    }

    pub(crate) fn edit(&mut self, path: &[usize]) -> &mut Block {
        let mut block = Arc::make_mut(&mut self.blocks[path[0]]);
        block.source = None;
        for i in &path[1..] {
            block = Arc::make_mut(&mut block.children[*i]);
        }
        block
    }

    pub(crate) fn children(&mut self, path: &[usize]) -> &mut Nodes {
        if path.is_empty() { &mut self.blocks } else { &mut self.edit(path).children }
    }

    pub(crate) fn remove(&mut self, path: &[usize]) -> Arc<Block> {
        let (last, parent) = path.split_last().unwrap();
        self.children(parent).remove(*last)
    }

    /// Puts `blocks` in front of what is at `path` now.
    pub(crate) fn insert(&mut self, path: &[usize], blocks: impl IntoIterator<Item = Arc<Block>>) {
        let (last, parent) = path.split_last().unwrap();
        self.children(parent).splice(*last..*last, blocks);
    }

    /// Both ends in document order, offsets kept inside the text.
    pub(crate) fn ordered(&self, selection: Selection) -> Result<(Pos, Pos), ReadOnly> {
        let leaves = leaves(&self.blocks);
        let mut selection = selection;
        if selection.collapsed()
            && let Some(block) = find(&self.blocks, selection.focus.block).map(|p| at(&self.blocks, &p)).filter(|b| b.kind.container())
        {
            // A block that is selected as a whole.
            let inside = leaves_of(block);
            let (Some(first), Some(last)) = (inside.first(), inside.last()) else { return Err(ReadOnly) };
            selection.anchor = Pos { block: first.id, offset: 0 };
            selection.focus = Pos { block: last.id, offset: last.text.len() };
        }
        let resolve = |pos: Pos| {
            let index = leaves.iter().position(|b| b.id == pos.block).ok_or(ReadOnly)?;
            Ok((index, leaves[index].text.floor(pos.offset)))
        };
        let (a, b) = (resolve(selection.anchor)?, resolve(selection.focus)?);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        if leaves[a.0..=b.0].iter().any(|l| l.kind == Kind::Opaque) {
            return Err(ReadOnly);
        }
        let pos = |(index, offset): (usize, usize)| Pos { block: leaves[index].id, offset };
        Ok((pos(a), pos(b)))
    }

    /// Removes a leaf and the containers it leaves empty. A table keeps its cells.
    fn prune(&mut self, id: BlockId) {
        let Some(mut path) = find(&self.blocks, id) else { return };
        loop {
            self.remove(&path);
            path.pop();
            if !path.is_empty() && matches!(self.get(&path).kind, Kind::Cell(_)) {
                if self.get(&path).children.is_empty() {
                    let block = self.paragraph(Rich::default());
                    self.edit(&path).children.push(block);
                }
                return;
            }
            if path.is_empty() || !self.get(&path).children.is_empty() {
                return;
            }
        }
    }

    /// The innermost table cell around what is at path.
    pub(crate) fn cell(&self, path: &[usize]) -> Option<BlockId> {
        let cells = (1..path.len()).rev().map(|d| self.get(&path[..d]));
        cells.into_iter().find(|b| matches!(b.kind, Kind::Cell(_))).map(|b| b.id)
    }

    /// Removes the tables that have nothing but gone in them.
    fn prune_tables(&mut self, gone: &[BlockId]) {
        for id in gone {
            let Some(path) = find(&self.blocks, *id) else { continue };
            let whole = (1..path.len()).find(|d| {
                let block = self.get(&path[..*d]);
                matches!(block.kind, Kind::Table { .. }) && leaves(&block.children).iter().all(|l| gone.contains(&l.id))
            });
            if let Some(depth) = whole {
                let table = self.get(&path[..depth]).id;
                self.prune(table);
            }
        }
    }

    /// Where the caret goes when its block is gone: the next leaf, else the one before.
    pub(crate) fn near(&self, before: Option<BlockId>, after: Option<BlockId>) -> Option<Pos> {
        if let Some(block) = after.filter(|id| find(&self.blocks, *id).is_some()) {
            return Some(Pos { block, offset: 0 });
        }
        let id = before?;
        let path = find(&self.blocks, id)?;
        Some(Pos { block: id, offset: self.get(&path).text.len() })
    }

    /// Deletes everything between two ordered positions; returns where the caret goes.
    pub(crate) fn delete(&mut self, a: Pos, b: Pos) -> Result<Pos, ReadOnly> {
        let order: Vec<(BlockId, bool, usize)> =
            leaves(&self.blocks).iter().map(|l| (l.id, l.kind.is_text(), l.text.len())).collect();
        let index = |id| order.iter().position(|l| l.0 == id).ok_or(ReadOnly);
        let (first, last) = (index(a.block)?, index(b.block)?);
        let (a_text, b_text) = (order[first].1, order[last].1);
        if first == last && a_text {
            if a != b {
                let path = self.path(a.block)?;
                let block = self.edit(&path);
                let mut text = block.text.slice(0, a.offset);
                text.append(&block.text.slice(b.offset, block.text.len()));
                block.text = text;
            }
            return Ok(a);
        }
        if first == 0 && a.offset == 0 && last + 1 == order.len() && b.offset == order[last].2 {
            // Everything was selected.
            let block = self.paragraph(Rich::default());
            let caret = Pos { block: block.id, offset: 0 };
            self.blocks = vec![block];
            return Ok(caret);
        }
        let (a_path, b_path) = (self.path(a.block)?, self.path(b.block)?);
        let cells = (self.cell(&a_path), self.cell(&b_path));
        if cells.0 != cells.1 && self.table(&a_path) == self.table(&b_path) {
            // What is left stays where it is.
            for (pos, text, from, to) in [(a, a_text, 0, a.offset), (b, b_text, b.offset, order[last].2)] {
                if text {
                    let path = self.path(pos.block)?;
                    let block = self.edit(&path);
                    block.text = block.text.slice(from, to);
                }
            }
            let from = if a_text && (a.offset > 0 || cells.0.is_some()) { first + 1 } else { first };
            let to = if b_text && (b.offset < order[last].2 || cells.1.is_some_and(|_| last + 1 < order.len())) { last } else { last + 1 };
            let gone: Vec<BlockId> = order[from..to.max(from)].iter().map(|l| l.0).collect();
            self.prune_tables(&gone);
            gone.iter().for_each(|id| self.prune(*id));
            if from > first {
                return Ok(a);
            }
            let before = first.checked_sub(1).map(|i| order[i].0);
            return Ok(self.near(before, order.get(to).map(|l| l.0)).unwrap_or(a));
        }
        let (from, to) = (self.point(a, false)?, self.point(b, true)?);
        Ok(self.delete_range(from, to))
    }

    fn table(&self, path: &[usize]) -> Option<BlockId> {
        let blocks = (1..path.len()).rev().map(|d| self.get(&path[..d]));
        blocks.into_iter().find(|b| matches!(b.kind, Kind::Table { .. })).map(|b| b.id)
    }

    /// The list items a selection covers: the list's path and the first and last item.
    fn items(&self, a: Pos, b: Pos) -> Option<(Vec<usize>, usize, usize)> {
        let (a, b) = (find(&self.blocks, a.block)?, find(&self.blocks, b.block)?);
        let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        (1..=common.min(a.len() - 1).min(b.len() - 1))
            .rev()
            .find(|depth| self.get(&a[..*depth]).kind.is_list())
            .map(|depth| (a[..depth].to_vec(), a[depth], b[depth]))
    }

    /// Shift+Tab, and Backspace at the start of an item.
    pub(crate) fn lift_items(&mut self, list: &[usize], first: usize, last: usize) {
        let kind = self.get(list).kind.clone();
        let task = kind == Kind::Tasks;
        let mut items = self.get(list).children.clone();
        let after: Nodes = items.drain(last + 1..).collect();
        let mut lifted: Nodes = items.drain(first..).collect();
        self.edit(list).children = items;
        let outer = &list[..list.len() - 1];
        let same = match self.container(outer) {
            Some(Kind::Item) => !task,
            Some(Kind::Task(_)) => task,
            _ => false,
        };
        if same {
            // Into the outer list, right after the item they were in; what followed them in
            // their list becomes the last one's sublist.
            if !after.is_empty() {
                let item = Arc::make_mut(lifted.last_mut().unwrap());
                item.children.push(self.block(kind, Rich::default(), after));
            }
            let mut to = outer.to_vec();
            *to.last_mut().unwrap() += 1;
            self.insert(&to, lifted);
        } else {
            let mut nodes: Nodes = lifted.iter().flat_map(|item| item.children.iter().cloned()).collect();
            if !after.is_empty() {
                nodes.push(self.block(kind, Rich::default(), after));
            }
            let mut to = list.to_vec();
            *to.last_mut().unwrap() += 1;
            self.insert(&to, nodes);
        }
        if self.get(list).children.is_empty() {
            self.remove(list);
        }
    }

    /// Backspace or Delete in a list item without any text removes the item.
    fn delete_empty_item(&mut self, path: &[usize]) -> Option<Pos> {
        let depth = (1..path.len()).rev().find(|d| self.get(&path[..*d]).kind.is_item())?;
        let item = self.get(&path[..depth]);
        let inside = leaves(&item.children);
        if inside.iter().any(|l| !l.text.is_empty() || l.kind == Kind::Opaque || l.kind.atom()) {
            return None;
        }
        let list = self.get(&path[..depth - 1]);
        let id = if list.children.len() == 1 { list.id } else { item.id };
        self.drop_block(id).ok()
    }

    /// Enter with a collapsed caret; `empty` lines leave the block they are in.
    pub(crate) fn enter(&mut self, caret: Pos, leaves_empty: bool) -> Result<Pos, ReadOnly> {
        let path = self.path(caret.block)?;
        let (index, parent) = (path[path.len() - 1], &path[..path.len() - 1]);
        let leaf = self.get(&path).clone();
        let count = self.kids(parent).len();
        match leaf.kind {
            Kind::Code(_) => {
                let text = leaf.text.text();
                if leaves_empty && caret.offset == text.len() && text.ends_with("\n\n") {
                    // The third Enter goes on below.
                    self.edit(&path).text = leaf.text.slice(0, text.len() - 2);
                    return self.leave(leaf.id);
                }
                let line = &text[text[..caret.offset].rfind('\n').map_or(0, |i| i + 1)..caret.offset];
                let indent: String = line.chars().take_while(|c| matches!(c, ' ' | '\t')).collect();
                let added = format!("\n{indent}");
                self.type_text(caret, &Rich::new(&added, Marks::default()))?;
                return Ok(Pos { offset: caret.offset + added.len(), ..caret });
            }
            Kind::Summary if leaves_empty => {
                let toggle = self.edit(parent);
                toggle.kind = Kind::Toggle(true);
                let first = leaves(&toggle.children[1..]).first().map(|l| l.id).ok_or(ReadOnly)?;
                return Ok(Pos { block: first, offset: 0 });
            }
            _ if !leaf.kind.is_text() => {
                // Above a rule or picture that begins the note, below any other.
                if index == 0 && (parent.is_empty() || count > 1) {
                    let block = self.paragraph(Rich::default());
                    let caret = Pos { block: block.id, offset: 0 };
                    self.insert(&path, [block]);
                    return Ok(caret);
                }
                return self.leave(leaf.id);
            }
            _ => {}
        }
        let holder = self.container(parent).cloned();
        let last = index + 1 == count;
        let item = holder.as_ref().is_some_and(Kind::is_item);
        if leaves_empty && leaf.text.is_empty() && (!item || last) {
            if matches!(holder, Some(Kind::Toggle(_))) && count == 2 && leaf.kind == Kind::Paragraph {
                // The body's only line stays; writing goes on below the toggle.
                return self.leave(self.get(parent).id);
            }
            if let Some(kind) = holder.as_ref().filter(|_| item) {
                let list = &parent[..parent.len() - 1];
                let outer = &list[..list.len() - 1];
                let same = self.container(outer).is_some_and(|k| std::mem::discriminant(k) == std::mem::discriminant(kind));
                if same && parent[parent.len() - 1] + 1 == self.get(list).children.len() {
                    // The last line of a sublist goes on in the outer list.
                    let leaf = self.remove(&path);
                    if self.get(parent).children.is_empty() {
                        self.remove(parent);
                        if self.get(list).children.is_empty() {
                            self.remove(list);
                        }
                    }
                    let item = self.block(kind.split(), Rich::default(), vec![leaf]);
                    let mut to = outer.to_vec();
                    *to.last_mut().unwrap() += 1;
                    self.insert(&to, [item]);
                    return Ok(caret);
                }
            }
            // An empty line in the middle splits what it is in. (The old editor even made a new
            // column of it, in a block of as many columns as before.)
            let splits = |kind: &Kind| matches!(kind, Kind::Quote | Kind::Callout);
            if !last && index > 0 && holder.as_ref().is_some_and(splits) {
                let rest = self.edit(parent).children.split_off(index);
                let second = self.block(holder.unwrap(), Rich::default(), rest);
                let mut to = parent.to_vec();
                *to.last_mut().unwrap() += 1;
                self.insert(&to, [second]);
                return Ok(caret);
            }
            if self.lift_leaf(&path) {
                return Ok(caret);
            }
        }
        // What a heading is split into goes on as a paragraph; so does an empty line before it.
        let left = leaf.text.slice(0, caret.offset);
        let right = leaf.text.slice(caret.offset, leaf.text.len());
        let whole = leaf.kind == Kind::Paragraph;
        let (new, old_is_right) = if left.is_empty() && !right.is_empty() {
            (self.paragraph(left), true)
        } else {
            self.edit(&path).text = left;
            (self.paragraph(right), false)
        };
        let after = Pos { block: if old_is_right { leaf.id } else { new.id }, offset: 0 };
        let mut second = path.clone();
        *second.last_mut().unwrap() += 1;
        self.insert(if old_is_right { &path } else { &second }, [new]);
        // An item cannot begin with a heading.
        if let Some(kind) = holder.filter(|_| item && whole) {
            let rest = self.edit(parent).children.split_off(index + 1);
            let item = self.block(kind.split(), Rich::default(), rest);
            let mut to = parent.to_vec();
            *to.last_mut().unwrap() += 1;
            self.insert(&to, [item]);
        }
        Ok(after)
    }

    /// Enter over a selection of several blocks: what is left is split where they were.
    fn split_range(&mut self, a: Pos, b: Pos) -> Result<Pos, ReadOnly> {
        let (first, last) = (self.path(a.block)?, self.path(b.block)?);
        let kind = self.get(&first).kind.clone();
        let at_end = b.offset == self.get(&last).text.len();
        let caret = self.delete(a, b)?;
        let path = self.path(caret.block)?;
        let leaf = self.get(&path).clone();
        if !leaf.kind.is_text() {
            return Ok(caret);
        }
        let next = if at_end || kind == Kind::Summary || leaf.kind == Kind::Summary { Kind::Paragraph } else { leaf.kind.clone() };
        let block = self.block(next, leaf.text.slice(caret.offset, leaf.text.len()), Vec::new());
        let after = Pos { block: block.id, offset: 0 };
        let edited = self.edit(&path);
        edited.text = leaf.text.slice(0, caret.offset);
        if !at_end && a.offset == 0 && kind != Kind::Paragraph && kind != Kind::Summary && leaf.kind != Kind::Summary {
            edited.kind = Kind::Paragraph;
        }
        let mut to = path.clone();
        *to.last_mut().unwrap() += 1;
        self.insert(&to, [block]);
        Ok(after)
    }

    /// Deletes the selection to put something in its place; a selected picture or rule makes way for
    /// a paragraph.
    pub(crate) fn make_room(&mut self, selection: Selection) -> Result<Pos, ReadOnly> {
        let (a, b) = self.ordered(selection)?;
        let path = self.path(a.block)?;
        let (first, last) = (path.clone(), self.path(b.block)?);
        let apart = self.cell(&first) != self.cell(&last) && self.table(&first) == self.table(&last);
        let order = leaves(&self.blocks);
        let all = order[0].id == a.block && order.last().is_some_and(|l| l.id == b.block && l.text.len() == b.offset) && a.offset == 0;
        let caret = if a.block == b.block && self.get(&path).kind.atom() {
            self.remove(&path);
            None
        } else if a == b {
            return Ok(a);
        } else if all || a.block == b.block || apart {
            Some(self.delete(a, b)?)
        } else {
            return self.clear_for_text(a, b);
        };
        let path = match caret {
            Some(caret) => self.path(caret.block)?,
            None => path,
        };
        if let Some(caret) = caret.filter(|_| self.get(&path).kind.is_text()) {
            return Ok(caret);
        }
        let block = self.paragraph(Rich::default());
        let caret = Pos { block: block.id, offset: 0 };
        self.insert(&path, [block]);
        Ok(caret)
    }

    /// Inserts formatted text into a text leaf.
    pub(crate) fn type_text(&mut self, at: Pos, text: &Rich) -> Result<(), ReadOnly> {
        let path = self.path(at.block)?;
        let block = self.edit(&path);
        let rest = block.text.slice(at.offset, block.text.len());
        block.text = block.text.slice(0, at.offset);
        block.append(text);
        block.append(&rest);
        Ok(())
    }

    /// Restores what containers require after blocks were taken out of them, and joins lists
    /// that have come to stand next to each other.
    fn repair(&self, nodes: &mut Nodes) {
        let mut i = 0;
        while i < nodes.len() {
            let table = matches!(nodes[i].kind, Kind::Table { .. });
            if nodes[i].source.is_some() || (sound(&nodes[i]) && !table) {
                i += 1;
                continue;
            }
            let block = Arc::make_mut(&mut nodes[i]);
            self.repair(&mut block.children);
            let first = block.children.first().map(|b| b.kind.clone());
            match (&block.kind, first) {
                (Kind::Column | Kind::Cell(_), None) => block.children.push(self.paragraph(Rich::default())),
                (Kind::Row, None) => {}
                (Kind::Table { .. }, Some(_)) => {
                    if let Some(grid) = tables::fixed(self.document, block) {
                        *block = self.document.from_grid(block, grid);
                    }
                    if block.children.is_empty() {
                        nodes.remove(i);
                        continue;
                    }
                }
                (_, None) => {
                    nodes.remove(i);
                    continue;
                }
                (Kind::Item | Kind::Task(_), Some(kind)) if kind != Kind::Paragraph => {
                    let task = block.kind != Kind::Item;
                    if kind.is_list() && (kind == Kind::Tasks) == task {
                        // Its text is gone: the sublist takes the item's place.
                        let mut items = block.children[0].children.clone();
                        let rest = block.children[1..].to_vec();
                        Arc::make_mut(items.last_mut().unwrap()).children.extend(rest);
                        nodes.splice(i..=i, items);
                        continue;
                    }
                    block.children.insert(0, self.paragraph(Rich::default()));
                }
                (Kind::Toggle(_), Some(Kind::Summary)) => {
                    for child in &mut block.children[1..] {
                        if child.kind == Kind::Summary {
                            Arc::make_mut(child).kind = Kind::Paragraph;
                        }
                    }
                    if block.children.len() == 1 {
                        block.children.push(self.paragraph(Rich::default()));
                    }
                }
                (Kind::Toggle(_), Some(_)) => {
                    let body = std::mem::take(&mut block.children);
                    nodes.splice(i..=i, body);
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        let mut i = 1;
        while i < nodes.len() {
            // Lists that were next to each other in the file are two lists there.
            let index = |i: usize| nodes[i].source.as_ref().map(|s| s.index);
            let before = index(i - 1).is_some_and(|a| index(i) == Some(a + 1));
            if !before && joinable(&nodes[i - 1], &nodes[i]) {
                let second = nodes.remove(i);
                let first = Arc::make_mut(&mut nodes[i - 1]);
                first.source = None;
                first.children.extend(second.children.iter().cloned());
                self.repair(&mut first.children);
            } else {
                i += 1;
            }
        }
    }

    pub(crate) fn finish(mut self, after: Selection) -> Revision {
        let mut blocks = std::mem::take(&mut self.blocks);
        self.repair(&mut blocks);
        if blocks.is_empty() {
            blocks.push(self.paragraph(Rich::default()));
        }
        let old = &self.document.blocks;
        let shared = |new: &[Arc<Block>]| {
            let start = old.iter().zip(new).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
            let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
            (start, end)
        };
        let (start, end) = shared(&blocks);
        // What ended up as it was keeps its bytes in the file.
        let (count, removed) = (blocks.len() - end, &old[start..old.len() - end]);
        for block in &mut blocks[start..count] {
            if let Some(same) = removed.iter().find(|o| o.id == block.id && o.same(block)) {
                *block = same.clone();
            }
        }
        let (start, end) = shared(&blocks);
        let (removed, inserted) = (&old[start..old.len() - end], &blocks[start..blocks.len() - end]);
        let after = if find(&blocks, after.anchor.block).is_some() && find(&blocks, after.focus.block).is_some() {
            after
        } else {
            Selection::caret(leaves(&blocks)[0].id, 0)
        };
        let splices = if removed.is_empty() && inserted.is_empty() {
            Vec::new()
        } else {
            vec![Splice { at: start, removed: removed.to_vec(), inserted: inserted.to_vec() }]
        };
        Revision { splices, before: self.document.selection, after }
    }

    pub(crate) fn caret(self, pos: Pos) -> Revision {
        self.finish(Selection { anchor: pos, focus: pos })
    }
}

impl Document {
    pub(crate) fn unchanged(&self, after: Selection) -> Revision {
        Revision { splices: Vec::new(), before: self.selection, after }
    }

    /// The selection in document order, if all of it can be edited.
    pub fn ordered(&self, selection: Selection) -> Result<(Pos, Pos), ReadOnly> {
        Draft::new(self).ordered(selection)
    }

    /// Text typed over `selection` takes these marks.
    pub fn marks_for(&self, selection: Selection) -> Marks {
        let Ok((a, b)) = self.ordered(selection) else { return Marks::default() };
        let Some(block) = self.find(a.block).filter(|b| !matches!(b.kind, Kind::Code(_))) else {
            return Marks::default();
        };
        if a == b { block.text.marks_at(a.offset) } else { block.text.marks_after(a.offset) }
    }

    pub fn replace(&self, selection: Selection, text: &str, marks: &Marks) -> Edit {
        self.replace_rich(selection, &[Rich::new(text, marks.clone())])
    }

    /// Replaces the selection with `parts`, one per paragraph (at least one; an empty one
    /// deletes).
    pub fn replace_rich(&self, selection: Selection, parts: &[Rich]) -> Edit {
        let mut draft = Draft::new(self);
        if parts.iter().all(Rich::is_empty) && parts.len() < 2 {
            let (a, b) = draft.ordered(selection)?;
            let path = draft.path(a.block)?;
            let caret = if a != b || draft.get(&path).kind.atom() { draft.delete(a, b)? } else { a };
            return Ok(draft.caret(caret));
        }
        let mut caret = draft.make_room(selection)?;
        let mut path = draft.path(caret.block)?;
        let single = match &draft.get(&path).kind {
            Kind::Code(_) | Kind::Summary => {
                let mut whole = Rich::default();
                for (i, part) in parts.iter().enumerate() {
                    if i > 0 {
                        whole.push("\n", &Marks::default());
                    }
                    whole.append(part);
                }
                Some(whole)
            }
            _ => (parts.len() == 1).then(|| parts[0].clone()),
        };
        if let Some(text) = single {
            draft.type_text(caret, &text)?;
            caret.offset += text.len();
            return Ok(draft.caret(caret));
        }
        let [start, middle @ .., end] = parts else { return Err(ReadOnly) };
        let block = draft.edit(&path);
        let rest = block.text.slice(caret.offset, block.text.len());
        block.text = block.text.slice(0, caret.offset);
        block.append(start);
        let mut last = end.clone();
        last.append(&rest);
        let mut added: Nodes = middle.iter().map(|p| draft.paragraph(p.clone())).collect();
        added.push(draft.paragraph(last));
        let after = Pos { block: added.last().unwrap().id, offset: end.len() };
        *path.last_mut().unwrap() += 1;
        draft.insert(&path, added);
        Ok(draft.caret(after))
    }

    /// Enter.
    pub fn split(&self, selection: Selection) -> Edit {
        let mut draft = Draft::new(self);
        let (a, b) = draft.ordered(selection)?;
        if let Some(block) = self.taken(selection) {
            // Above what begins its container, below any other.
            let path = draft.path(block)?;
            let caret = if path[path.len() - 1] == 0 && (path.len() == 1 || draft.kids(&path[..path.len() - 1]).len() > 1) {
                let block = draft.paragraph(Rich::default());
                let caret = Pos { block: block.id, offset: 0 };
                draft.insert(&path, [block]);
                caret
            } else {
                draft.leave(block)?
            };
            return Ok(draft.caret(caret));
        }
        let path = draft.path(a.block)?;
        let kind = &draft.get(&path).kind;
        let code = matches!(kind, Kind::Code(_));
        // The rest of a heading stays one, and a toggle keeps its title.
        let item = draft.container(&path[..path.len() - 1]).is_some_and(Kind::is_item);
        let title = matches!(kind, Kind::Heading(_) | Kind::Summary) && !item;
        let caret = if a == b {
            draft.enter(a, true)?
        } else if (a.block == b.block && !title) || code {
            let caret = draft.make_room(selection)?;
            draft.enter(caret, false)?
        } else {
            draft.split_range(a, b)?
        };
        Ok(draft.caret(caret))
    }

    /// Whether some text is all that there is.
    fn whole(&self, a: Pos, b: Pos) -> bool {
        let order = leaves(&self.blocks);
        let ends = order.first().zip(order.last());
        a != b && ends.is_some_and(|(f, l)| a == Pos { block: f.id, offset: 0 } && b == Pos { block: l.id, offset: l.text.len() })
    }

    /// The block that is selected as a whole, other than a rule or picture.
    pub fn taken(&self, selection: Selection) -> Option<BlockId> {
        let block = self.find(selection.focus.block)?;
        (selection.collapsed() && block.kind.container()).then_some(block.id)
    }

    /// Text is not selected across the edge of a cell when it would end at the start of a line;
    /// then it is the first block that is.
    pub fn settled(&self, selection: Selection) -> Selection {
        let draft = Draft::new(self);
        let Ok((a, b)) = draft.ordered(selection) else { return selection };
        if selection.collapsed() || b.offset > 0 {
            return selection;
        }
        let (Ok(first), Ok(last)) = (draft.path(a.block), draft.path(b.block)) else { return selection };
        let leaf = draft.get(&first);
        if draft.cell(&first) == draft.cell(&last) || !leaf.kind.is_text() || !draft.get(&last).kind.is_text() {
            return selection;
        }
        Selection { anchor: Pos { offset: 0, ..a }, focus: Pos { offset: leaf.text.len(), ..a } }
    }

    pub fn delete_backward(&self, selection: Selection) -> Edit {
        self.delete_at(selection, true)
    }

    pub fn delete_forward(&self, selection: Selection) -> Edit {
        self.delete_at(selection, false)
    }

    fn delete_at(&self, selection: Selection, back: bool) -> Edit {
        let mut draft = Draft::new(self);
        let (a, b) = draft.ordered(selection)?;
        if let Some(block) = self.taken(selection) {
            let path = draft.path(block)?;
            let caret = draft.delete_range(Point::before(&path), Point::after(&path));
            return Ok(draft.caret(caret));
        }
        let path = draft.path(a.block)?;
        if a.block == b.block && self.whole(a, b) {
            let block = draft.paragraph(Rich::default());
            let caret = Pos { block: block.id, offset: 0 };
            draft.blocks = vec![block];
            return Ok(draft.caret(caret));
        }
        if a != b || draft.get(&path).kind.atom() {
            let caret = draft.delete(a, b)?;
            return Ok(draft.caret(caret));
        }
        if let Some(caret) = draft.delete_empty_item(&path) {
            return Ok(draft.caret(caret));
        }
        let text = draft.get(&path).text.text();
        if a.offset != if back { 0 } else { text.len() } {
            let other = if back { previous_grapheme(&text, a.offset) } else { next_grapheme(&text, a.offset) };
            let (from, to) = (a.offset.min(other), a.offset.max(other));
            let caret = draft.delete(Pos { offset: from, ..a }, Pos { offset: to, ..a })?;
            return Ok(draft.caret(caret));
        }
        let caret = if back { draft.join_backward(a.block)? } else { draft.join_forward(a.block)? };
        Ok(match caret {
            // A line that is selected as a whole.
            Some(caret) if draft.whole.is_some_and(|id| self.find(id).is_some_and(|b| b.kind.is_text())) => {
                let path = draft.path(caret.block)?;
                let end = Pos { offset: draft.get(&path).text.len(), ..caret };
                draft.finish(Selection { anchor: Pos { offset: 0, ..caret }, focus: end })
            }
            Some(caret) => draft.caret(caret),
            None => self.unchanged(selection),
        })
    }

    /// Tab and Shift+Tab; `None` where they mean nothing.
    pub fn indent(&self, selection: Selection, out: bool) -> Result<Option<Revision>, ReadOnly> {
        let mut draft = Draft::new(self);
        let (a, b) = draft.ordered(selection)?;
        let path = draft.path(a.block)?;
        if a.block == b.block && matches!(draft.get(&path).kind, Kind::Code(_)) && !(out && draft.items(a, b).is_some()) {
            return self.indent_code(draft, selection, a, b, out).map(Some);
        }
        let Some((list, first, last)) = draft.items(a, b) else { return Ok(None) };
        let kind = draft.get(&list).kind.clone();
        if out {
            draft.lift_items(&list, first, last);
        } else {
            // Task items do not nest in the old editor.
            if first == 0 || kind == Kind::Tasks {
                return Ok(Some(self.unchanged(selection)));
            }
            let moved: Nodes = draft.edit(&list).children.drain(first..=last).collect();
            let mut previous = list.clone();
            previous.push(first - 1);
            let nested = match kind {
                Kind::Ordered { .. } => Kind::Ordered { start: 1, tight: true },
                _ => Kind::Bullet { tight: true },
            };
            let sublist = draft.block(nested, Rich::default(), moved);
            // `finish` joins it with a sublist of the same type already there.
            draft.edit(&previous).children.push(sublist);
        }
        Ok(Some(draft.finish(selection)))
    }

    fn indent_code(&self, mut draft: Draft, selection: Selection, a: Pos, b: Pos, out: bool) -> Edit {
        let path = draft.path(a.block)?;
        let text = draft.get(&path).text.text();
        let start = text[..a.offset].rfind('\n').map_or(0, |i| i + 1);
        if !out && a == b {
            return self.replace(selection, "\t", &Marks::default());
        }
        let mut result = text[..start].to_owned();
        // Where the ends of the selection move to.
        let mut ends = [selection.anchor.offset, selection.focus.offset];
        let mut position = start;
        for line in text[start..].split_inclusive('\n') {
            let old = [selection.anchor.offset, selection.focus.offset];
            // Taking tabs out includes the line that the selection ends at the start of.
            if position < b.offset || position == start || (out && position == b.offset) {
                if out {
                    let cut = if line.starts_with('\t') {
                        1
                    } else {
                        line.bytes().take(2).take_while(|c| *c == b' ').count()
                    };
                    for (end, old) in ends.iter_mut().zip(old) {
                        *end -= cut.min(old.saturating_sub(position));
                    }
                    result.push_str(&line[cut..]);
                } else {
                    for (end, old) in ends.iter_mut().zip(old) {
                        *end += usize::from(old >= position);
                    }
                    result.push('\t');
                    result.push_str(line);
                }
            } else {
                result.push_str(line);
            }
            position += line.len();
        }
        draft.edit(&path).text = Rich::new(&result, Marks::default());
        let pos = |offset: usize| Pos { block: a.block, offset: offset.min(result.len()) };
        Ok(draft.finish(Selection { anchor: pos(ends[0]), focus: pos(ends[1]) }))
    }

    /// Changes the formatting of the selected text.
    pub fn format(&self, selection: Selection, change: &dyn Fn(&mut Marks)) -> Edit {
        self.format_parts(selection, &self.selected(selection)?, change)
    }

    pub fn format_parts(&self, selection: Selection, parts: &[(BlockId, usize, usize)], change: &dyn Fn(&mut Marks)) -> Edit {
        let mut draft = Draft::new(self);
        for (id, from, to) in parts.iter().copied() {
            let path = draft.path(id)?;
            let block = draft.edit(&path);
            let mut text = block.text.slice(0, from);
            for (run, mut marks) in block.text.slice(from, to).0 {
                // Inline code takes no other formatting, as in the old schema.
                if !marks.code {
                    let before = marks.clone();
                    change(&mut marks);
                    // A chip stays one, and is neither code nor a link.
                    if before.chip.is_some() && (marks.code || marks.link.is_some()) {
                        marks = before;
                    } else {
                        marks.chip = before.chip;
                    }
                }
                text.push(&run, &marks);
            }
            text.append(&block.text.slice(to, block.text.len()));
            block.text = text;
        }
        Ok(draft.finish(selection))
    }

    /// The parts of formattable leaves inside the selection.
    pub fn selected(&self, selection: Selection) -> Result<Vec<(BlockId, usize, usize)>, ReadOnly> {
        let (a, b) = self.ordered(selection)?;
        let order = leaves(&self.blocks);
        let index = |id| order.iter().position(|l| l.id == id).ok_or(ReadOnly);
        Ok(order[index(a.block)?..=index(b.block)?]
            .iter()
            .filter(|l| l.kind.is_text() && !matches!(l.kind, Kind::Code(_)))
            .map(|l| {
                let from = if l.id == a.block { a.offset } else { 0 };
                (l.id, from, if l.id == b.block { b.offset } else { l.text.len() })
            })
            .filter(|(_, from, to)| from < to)
            .collect())
    }

    /// Switches `mark` for the selected text: off if all of it has the mark, on otherwise.
    pub fn toggle_mark(&self, selection: Selection, mark: Mark) -> Edit {
        self.toggle_parts(selection, &self.selected(selection)?, mark)
    }

    /// The same for these parts of the text; the selection stays.
    pub fn toggle_parts(&self, selection: Selection, parts: &[(BlockId, usize, usize)], mark: Mark) -> Edit {
        let on = !parts
            .iter()
            .filter_map(|(id, from, to)| Some(self.find(*id)?.text.slice(*from, *to)))
            .flat_map(|text| text.0)
            .filter(|(text, marks)| !marks.code && text != "\n")
            .all(|(_, marks)| marks.has(mark));
        self.format_parts(selection, parts, &|marks| {
            if on || marks.has(mark) {
                marks.set(mark, on);
            }
        })
    }

    /// Puts `with` in place of each of `ranges` (block, from, to), which are in document order.
    pub fn replace_ranges(&self, ranges: &[(BlockId, usize, usize)], with: &str) -> Edit {
        let mut draft = Draft::new(self);
        let mut after = self.selection;
        for (id, from, to) in ranges.iter().rev() {
            for pos in [&mut after.anchor, &mut after.focus].into_iter().filter(|p| p.block == *id && p.offset > *from) {
                pos.offset = if pos.offset >= *to { pos.offset - (to - from) } else { *from } + with.len();
            }
            let path = draft.path(*id)?;
            let block = draft.edit(&path);
            let mut text = block.text.slice(0, *from);
            text.push(with, &block.text.marks_after(*from));
            text.append(&block.text.slice(*to, block.text.len()));
            block.text = text;
        }
        Ok(draft.finish(after))
    }

    /// Changes the page and file links for which `change` returns another; `None` without any.
    pub fn change_chips(&self, change: impl Fn(&Chip) -> Option<Chip>) -> Option<Revision> {
        let mut draft = Draft::new(self);
        let mut any = false;
        for leaf in leaves(&self.blocks) {
            let mut text = leaf.text.clone();
            let mut changed = false;
            for (_, marks) in &mut text.0 {
                if let Some(chip) = marks.chip.as_deref().and_then(&change) {
                    marks.chip = Some(Arc::new(chip));
                    changed = true;
                }
            }
            if changed {
                let path = draft.path(leaf.id).ok()?;
                draft.edit(&path).text = text;
                any = true;
            }
        }
        any.then(|| draft.finish(self.selection))
    }

    /// Changes what a block is without touching its content: a check box, an open toggle, a code
    /// language, a picture's width.
    pub fn set_kind(&self, id: BlockId, kind: Kind) -> Edit {
        let mut draft = Draft::new(self);
        let path = draft.path(id)?;
        if draft.get(&path).kind == Kind::Opaque {
            return Err(ReadOnly);
        }
        draft.edit(&path).kind = kind;
        Ok(draft.finish(self.selection))
    }

    /// Adds an empty paragraph at the end (a click on the empty line shown below the note).
    pub fn append_paragraph(&self) -> Edit {
        if self.sealed && self.blocks.last().is_some_and(|b| b.source.is_some()) {
            return Err(ReadOnly);
        }
        let mut draft = Draft::new(self);
        let block = draft.paragraph(Rich::default());
        let caret = Pos { block: block.id, offset: 0 };
        draft.blocks.push(block);
        Ok(draft.caret(caret))
    }
}
