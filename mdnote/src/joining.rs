//! What Backspace and Delete do at the edges of a block, and the keys that switch block types on
//! and off: the algorithms of prosemirror-commands, prosemirror-transform and Tiptap's list,
//! quote and code block keymaps, on the block tree.
//!
//! `against_old.rs` compares them with the old editor.

use crate::{
    blocks::{Block, BlockId, Document, Kind, Mark, Marks, Nodes, Pos, ReadOnly, Revision, Rich, Selection, leaves_of},
    edit::Draft,
    fitting::Point,
};
use std::sync::Arc;

/// What the keys for block types switch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Switch {
    Paragraph,
    Heading(u8),
    Code,
    Bullet,
    Ordered,
    Tasks,
    Quote,
}

impl Switch {
    fn kind(self) -> Kind {
        match self {
            Self::Paragraph => Kind::Paragraph,
            Self::Heading(level) => Kind::Heading(level),
            Self::Code => Kind::Code(Some("plaintext".into())),
            Self::Bullet => Kind::Bullet { tight: true },
            Self::Ordered => Kind::Ordered { start: 1, tight: true },
            Self::Tasks => Kind::Tasks,
            Self::Quote => Kind::Quote,
        }
    }
}

fn same_type(a: &Kind, b: &Kind) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

/// Whether it can stand where any block can.
fn free(kind: &Kind) -> bool {
    !matches!(kind, Kind::Summary | Kind::Item | Kind::Task(_) | Kind::Column | Kind::Row | Kind::Cell(_))
}

/// Whether `parent` (`None` is the document) may hold exactly `children`.
pub(crate) fn holds<'a>(parent: Option<&Kind>, children: impl IntoIterator<Item = &'a Kind>) -> bool {
    let mut children = children.into_iter();
    let first = children.next();
    let blocks = |mut rest: &mut dyn Iterator<Item = &'a Kind>| (&mut rest).all(free);
    match parent {
        None | Some(Kind::Quote | Kind::Callout | Kind::Column | Kind::Cell(_)) => {
            first.is_some_and(free) && blocks(&mut children)
        }
        Some(Kind::Item) => first == Some(&Kind::Paragraph) && blocks(&mut children),
        Some(Kind::Task(_)) => first == Some(&Kind::Paragraph) && children.all(|k| *k == Kind::Paragraph),
        Some(Kind::Toggle(_)) => {
            first == Some(&Kind::Summary) && children.next().is_some_and(free) && blocks(&mut children)
        }
        Some(Kind::Bullet { .. } | Kind::Ordered { .. }) => {
            first == Some(&Kind::Item) && children.all(|k| *k == Kind::Item)
        }
        Some(Kind::Tasks) => first.into_iter().chain(children).all(|k| matches!(k, Kind::Task(_))) && first.is_some(),
        Some(Kind::Columns(_)) => first == Some(&Kind::Column) && children.all(|k| *k == Kind::Column),
        Some(Kind::Table { .. }) => first == Some(&Kind::Row) && children.all(|k| *k == Kind::Row),
        Some(Kind::Row) => first.into_iter().chain(children).all(|k| matches!(k, Kind::Cell(_))),
        _ => false,
    }
}

/// Kinds whose content can begin with the same thing (NodeType.compatibleContent).
pub(crate) fn compatible(a: &Kind, b: &Kind) -> bool {
    let class = |kind: &Kind| match kind {
        k if k.is_text() => 1,
        Kind::Quote | Kind::Callout | Kind::Column | Kind::Cell(_) | Kind::Item | Kind::Task(_) => 2,
        Kind::Bullet { .. } | Kind::Ordered { .. } => 3,
        Kind::Tasks => 4,
        Kind::Toggle(_) => 5,
        Kind::Columns(_) => 6,
        Kind::Table { .. } => 7,
        Kind::Row => 8,
        _ => 0,
    };
    class(a) != 0 && class(a) == class(b)
}

/// Nothing outside takes part in what happens inside.
pub(crate) fn isolating(kind: &Kind) -> bool {
    matches!(kind, Kind::Columns(_) | Kind::Table { .. } | Kind::Cell(_))
}

fn opaque(block: &Block) -> bool {
    leaves_of(block).iter().any(|l| l.kind == Kind::Opaque)
}

/// The text at the very end of a block, if that is what it ends in.
fn last_text(block: &Block) -> Option<&Block> {
    if block.kind.is_text() { Some(block) } else { last_text(block.children.last()?) }
}

fn first_text(block: &Block, only: bool) -> Option<&Block> {
    match block.children.first() {
        _ if block.kind.is_text() => Some(block),
        Some(first) if !only || block.children.len() == 1 => first_text(first, only),
        _ => None,
    }
}

/// Code takes only plain text.
fn takes(into: &Block, text: &Rich) -> bool {
    !matches!(into.kind, Kind::Code(_)) || text.0.iter().all(|(t, marks)| *marks == Marks::default() && !t.contains('\n'))
}

fn joinable(a: &Block, b: &Block) -> bool {
    match (a.kind.is_text(), b.kind.is_text()) {
        (true, true) => !matches!(a.kind, Kind::Code(_)) || b.text.0.iter().all(|(_, marks)| *marks == Marks::default()),
        (false, false) if a.kind.container() && b.kind.container() => {
            holds(Some(&a.kind), a.children.iter().chain(&b.children).map(|c| &c.kind))
        }
        _ => false,
    }
}

/// A row of blocks inside one parent.
#[derive(Clone, Debug)]
struct Range {
    parent: Vec<usize>,
    first: usize,
    last: usize,
}

impl Range {
    fn of(path: &[usize]) -> Self {
        let (last, parent) = path.split_last().unwrap();
        Self { parent: parent.to_vec(), first: *last, last: *last }
    }
}

impl Draft<'_> {
    /// Whether the container stays sound with `with` in place of its children from `a` to `b`.
    pub(crate) fn can_replace<'k>(&self, path: &[usize], a: usize, b: usize, with: impl IntoIterator<Item = &'k Kind>) -> bool {
        let kids: Vec<&Kind> = self.kids(path).iter().map(|k| &k.kind).collect();
        let with: Vec<&Kind> = with.into_iter().collect();
        holds(self.kind_like(path).as_ref(), kids[..a].iter().copied().chain(with).chain(kids[b..].iter().copied()))
    }

    /// How far out a range can go (liftTarget): the length of the path of its new parent.
    fn lift_target(&self, range: &Range) -> Option<usize> {
        let content: Vec<Kind> =
            self.kids(&range.parent)[range.first..=range.last].iter().map(|k| k.kind.clone()).collect();
        let (mut before, mut after) = (0, 0);
        let mut depth = range.parent.len();
        loop {
            let path = &range.parent[..depth];
            let outer = depth < range.parent.len();
            let (from, to) =
                if outer { (range.parent[depth] + before, range.parent[depth] + 1 - after) } else { (range.first, range.last + 1) };
            if outer && self.can_replace(path, from, to, &content) {
                return Some(depth);
            }
            let kids = self.kids(path);
            let kind = self.container(path);
            let part = |part: &[Arc<Block>]| holds(kind, part.iter().map(|k| &k.kind));
            let cuts = (from == 0 || part(&kids[..from])) && (to == kids.len() || part(&kids[to..]));
            if depth == 0 || kind.is_some_and(isolating) || !cuts {
                return None;
            }
            before = before.max(usize::from(from > 0));
            after = after.max(usize::from(to < kids.len()));
            depth -= 1;
        }
    }

    /// Takes the range out, up to the container at `parent[..target]`. What was around it splits.
    fn lift_to(&mut self, range: &Range, target: usize) {
        fn part(draft: &Draft, node: &Block, inner: &[usize], range: &Range) -> (Option<Arc<Block>>, Nodes, Option<Arc<Block>>) {
            let (mut left, out, mut right);
            if let Some((i, rest)) = inner.split_first() {
                let (l, o, r) = part(draft, &node.children[*i], rest, range);
                left = node.children[..*i].to_vec();
                left.extend(l);
                right = r.into_iter().collect::<Nodes>();
                right.extend_from_slice(&node.children[i + 1..]);
                out = o;
            } else {
                left = node.children[..range.first].to_vec();
                out = node.children[range.first..=range.last].to_vec();
                right = node.children[range.last + 1..].to_vec();
            }
            let whole = left.is_empty();
            let left = (!left.is_empty()).then(|| Arc::new(Block { children: left, source: None, ..node.clone() }));
            // The first part that is left keeps being the block it was.
            let right = (!right.is_empty()).then(|| {
                if whole {
                    Arc::new(Block { children: right, source: None, ..node.clone() })
                } else {
                    draft.block(node.kind.clone(), Rich::default(), right)
                }
            });
            (left, out, right)
        }
        let at = range.parent[target];
        let node = self.kids(&range.parent[..target])[at].clone();
        let (left, out, right) = part(self, &node, &range.parent[target + 1..], range);
        self.children(&range.parent[..target]).splice(at..=at, left.into_iter().chain(out).chain(right));
    }

    fn lift_range(&mut self, range: &Range) -> bool {
        let target = self.lift_target(range);
        target.inspect(|target| self.lift_to(range, *target)).is_some()
    }

    pub(crate) fn lift_leaf(&mut self, path: &[usize]) -> bool {
        self.lift_range(&Range::of(path))
    }

    /// Joins the child `at` of `parent` onto the one before it.
    fn join_children(&mut self, parent: &[usize], at: usize) {
        let after = self.children(parent).remove(at);
        let mut path = parent.to_vec();
        path.push(at - 1);
        let before = self.edit(&path);
        if before.kind.is_text() {
            before.append(&after.text);
        } else {
            before.children.extend(after.children.iter().cloned());
        }
    }

    /// Lists of the same type that stand on both sides of the cut become one.
    fn join_same(&mut self, parent: &[usize], at: usize) {
        let kids = self.kids(parent);
        if at > 0
            && at < kids.len()
            && same_type(&kids[at - 1].kind, &kids[at].kind)
            && joinable(&kids[at - 1], &kids[at])
        {
            self.join_children(parent, at);
        }
    }

    /// deleteBarrier: brings what is on both sides of the cut before `parent`'s child `at` closer.
    fn delete_barrier(&mut self, parent: &[usize], at: usize, forward: bool) -> bool {
        let (before, after) = (self.kids(parent)[at - 1].clone(), self.kids(parent)[at].clone());
        let isolated = isolating(&before.kind) || isolating(&after.kind);
        if !isolated && compatible(&before.kind, &after.kind) {
            if before.kind.is_text() && before.text.is_empty() && self.can_replace(parent, at - 1, at, []) {
                self.children(parent).remove(at - 1);
                return true;
            }
            if self.can_replace(parent, at, at + 1, []) && (after.kind.is_text() || joinable(&before, &after)) {
                self.join_children(parent, at);
                return true;
            }
        }
        let removable = !isolated && self.can_replace(parent, at, at + 1, []);
        if removable {
            // What the one before needs around the one after to take it in.
            let wrap = match before.kind {
                Kind::Quote | Kind::Callout | Kind::Column | Kind::Toggle(_) | Kind::Item if free(&after.kind) =>
                {
                    Some(None)
                }
                Kind::Bullet { .. } | Kind::Ordered { .. } if after.kind == Kind::Paragraph => Some(Some(Kind::Item)),
                Kind::Tasks if after.kind == Kind::Paragraph => Some(Some(Kind::Task(false))),
                _ => None,
            };
            if let Some(wrap) = wrap {
                let after = self.children(parent).remove(at);
                let after = match wrap {
                    Some(kind) => self.block(kind, Rich::default(), vec![after]),
                    None => after,
                };
                let mut path = parent.to_vec();
                path.push(at - 1);
                self.edit(&path).children.push(after);
                self.join_same(parent, at);
                return true;
            }
        }
        if !(isolating(&after.kind) || (forward && isolated)) {
            let mut path = parent.to_vec();
            path.push(at);
            while !self.get(&path).children.is_empty() {
                path.push(0);
            }
            let range = Range::of(&path);
            if let Some(target) = self.lift_target(&range).filter(|target| *target >= parent.len()) {
                self.lift_to(&range, target);
                return true;
            }
        }
        if removable
            && let (Some(text), Some(into)) = (first_text(&after, true), last_text(&before))
            && takes(into, &text.text)
        {
            self.children(parent).remove(at);
            let Ok(path) = self.path(into.id) else { return true };
            self.edit(&path).append(&text.text);
            return true;
        }
        false
    }

    /// The nearest cut before (or after) a leaf: its parent and the child after the cut.
    fn cut_near(&self, path: &[usize], forward: bool) -> Option<(Vec<usize>, usize)> {
        for level in (0..path.len()).rev() {
            let (parent, i) = (&path[..level], path[level]);
            if forward && i + 1 < self.kids(parent).len() {
                return Some((parent.to_vec(), i + 1));
            }
            if !forward && i > 0 {
                return Some((parent.to_vec(), i));
            }
            if self.container(parent).is_some_and(isolating) {
                return None;
            }
        }
        None
    }

    /// clearNodes: every block that the leaves from `a` to `b` are in goes out as far as it can,
    /// and they become paragraphs.
    fn clear_nodes(&mut self, a: BlockId, b: BlockId) -> Result<(), ReadOnly> {
        for id in self.touched(a, b)? {
            let Ok(path) = self.path(id) else { continue };
            // Its place can only take a paragraph if it is not the title of a toggle.
            let text = self.get(&path).kind.is_text();
            let range = Range::of(&path);
            let target = self.lift_target(&range);
            if text && self.can_replace(&range.parent, range.first, range.first + 1, [&Kind::Paragraph]) {
                self.edit(&path).kind = Kind::Paragraph;
            }
            if let Some(target) = target {
                self.lift_to(&range, target);
            }
        }
        Ok(())
    }

    /// The blocks that the part of the document from the leaf `a` to `b` touches, outer ones first.
    fn touched(&self, a: BlockId, b: BlockId) -> Result<Vec<BlockId>, ReadOnly> {
        fn walk(nodes: &[Arc<Block>], a: BlockId, b: BlockId, on: &mut Option<bool>, out: &mut Vec<BlockId>) {
            for node in nodes {
                let at = out.len();
                out.push(node.id);
                let was = *on == Some(true);
                if node.children.is_empty() {
                    let ends = (node.id == a) as u8 + (node.id == b) as u8;
                    if ends == 0 && !was {
                        out.pop();
                    }
                    if ends == 1 {
                        *on = Some(!was);
                    }
                    continue;
                }
                walk(&node.children, a, b, on, out);
                if out.len() == at + 1 {
                    out.pop();
                }
            }
        }
        self.path(a).and(self.path(b))?;
        let mut out = Vec::new();
        walk(&self.blocks, a, b, &mut None, &mut out);
        Ok(out)
    }

    /// The innermost list with items of type `kind` around the range between two leaves
    /// (liftListItem's blockRange).
    fn item_range(&self, a: &[usize], b: &[usize], task: bool) -> Option<Range> {
        let common = a.iter().zip(b).take_while(|(x, y)| x == y).count().min(a.len() - 1).min(b.len() - 1);
        (1..=common).rev().find_map(|depth| {
            let first = &self.get(&a[..depth]).children.first()?.kind;
            let fits = if task { matches!(first, Kind::Task(_)) } else { *first == Kind::Item };
            fits.then(|| Range { parent: a[..depth].to_vec(), first: a[depth], last: b[depth] })
        })
    }

    fn lift_item(&mut self, a: &[usize], b: &[usize], task: bool) -> bool {
        let Some(range) = self.item_range(a, b, task) else { return false };
        self.lift_items(&range.parent, range.first, range.last);
        true
    }

    fn inside_item(&self, path: &[usize], task: bool) -> bool {
        (1..path.len()).any(|d| match self.get(&path[..d]).kind {
            Kind::Item => !task,
            Kind::Task(_) => task,
            _ => false,
        })
    }

    /// Tiptap's list keymap for Backspace, for one type of item. Returns where the caret goes.
    fn list_backspace(&mut self, id: BlockId, offset: usize, task: bool) -> Result<Option<Pos>, ReadOnly> {
        let path = self.path(id)?;
        if self.inside_item(&path, task) {
            return Ok((offset == 0 && self.lift_item(&path, &path, task)).then_some(Pos { block: id, offset }));
        }
        let (at, parent) = (path[path.len() - 1], &path[..path.len() - 1]);
        if offset > 0 || at == 0 {
            return Ok(None);
        }
        let list = self.kids(parent)[at - 1].clone();
        let fits = if task { list.kind == Kind::Tasks } else { list.kind.is_list() && list.kind != Kind::Tasks };
        if !fits {
            return Ok(None);
        }
        // Into the last item, however deep, and joined with its last line.
        fn last_item(list: &Block, task: bool) -> Option<&Block> {
            list.children.iter().rev().find_map(|c| {
                let is = if task { matches!(c.kind, Kind::Task(_)) } else { c.kind == Kind::Item };
                last_item(c, task).or(is.then_some(c))
            })
        }
        let Some(item) = last_item(&list, task).map(|i| i.id) else { return Ok(None) };
        let leaf = self.remove(&path);
        let to = self.path(item)?;
        self.edit(&to).children.push(leaf);
        let count = self.get(&to).children.len();
        if self.get(&to).children[count - 2].kind.is_text() {
            let into = &self.get(&to).children[count - 2];
            let caret = Pos { block: into.id, offset: into.text.len() };
            if caret.offset == 0 {
                self.children(&to).remove(count - 2);
                return Ok(Some(Pos { block: id, offset: 0 }));
            }
            self.join_children(&to, count - 1);
            return Ok(Some(caret));
        }
        Ok(Some(Pos { block: id, offset: 0 }))
    }

    /// Backspace at the start of a leaf.
    pub(crate) fn join_backward(&mut self, id: BlockId) -> Result<Option<Pos>, ReadOnly> {
        let here = Pos { block: id, offset: 0 };
        let path = self.path(id)?;
        let leaf = self.get(&path).clone();
        let (at, parent) = (path[path.len() - 1], &path[..path.len() - 1]);
        let first = path.iter().all(|i| *i == 0);
        let alone = self.container(parent).is_some_and(isolating) && self.kids(parent).len() == 1;
        let empty = leaf.text.is_empty();
        if matches!(leaf.kind, Kind::Code(_)) && (empty || (first && path.len() == 1)) {
            self.clear_nodes(id, id)?;
            return Ok(Some(here));
        }
        let mut caret = here;
        let mut lists = false;
        for task in [false, true] {
            if let Some(now) = self.list_backspace(caret.block, caret.offset, task)? {
                (caret, lists) = (now, true);
            }
        }
        if lists {
            return Ok(Some(caret));
        }
        if at > 0 {
            if self.container(parent) == Some(&Kind::Quote) {
                return Ok(self.lift_range(&Range::of(&path)).then_some(here));
            }
            let previous = &self.kids(parent)[at - 1];
            if previous.kind == Kind::Quote
                && let Some(into) = previous.children.last().filter(|l| l.kind.is_text())
            {
                let caret = Pos { block: into.id, offset: into.text.len() };
                self.remove(&path);
                let into = self.path(caret.block)?;
                self.edit(&into).append(&leaf.text);
                return Ok(Some(caret));
            }
        }
        if empty && leaf.kind != Kind::Paragraph && (first || alone) {
            self.clear_nodes(id, id)?;
            return Ok(Some(here));
        }
        let Some((parent, cut)) = self.cut_near(&path, false) else {
            return Ok(self.lift_range(&Range::of(&path)).then_some(here));
        };
        let before = self.kids(&parent)[cut - 1].clone();
        if opaque(&before) {
            return Ok(None);
        }
        let end = last_text(&before).map(|t| Pos { block: t.id, offset: t.text.len() });
        if self.delete_barrier(&parent, cut, false) {
            // Its text went into the block before, or it is where it was.
            return Ok(Some(if self.path(id).is_ok() { here } else { end.unwrap_or(here) }));
        }
        let whole = Pos { block: before.id, offset: 0 };
        if empty && (end.is_some() || !before.kind.is_text()) {
            for depth in (1..=path.len()).rev() {
                let (i, holder) = (path[depth - 1], &path[..depth - 1]);
                if self.can_replace(holder, i, i + 1, []) {
                    self.remove(&path[..depth]);
                    return Ok(Some(end.unwrap_or(whole)));
                }
                if self.kids(holder).len() > 1 {
                    break;
                }
            }
        }
        if before.kind.atom() && parent.len() + 1 == path.len() {
            self.children(&parent).remove(cut - 1);
            return Ok(Some(here));
        }
        // Selected as a whole; the next press deletes it.
        self.whole = Some(before.id);
        Ok(Some(whole))
    }

    /// Delete at the end of an item: the next one is joined onto it (joinItemForward).
    fn join_item(&mut self, path: &[usize], task: bool) -> bool {
        let Some(depth) = (1..path.len()).rev().find(|d| match self.get(&path[..*d]).kind {
            Kind::Item => !task,
            Kind::Task(_) => task,
            _ => false,
        }) else {
            return false;
        };
        if depth + 1 != path.len() || path[depth] + 1 != self.get(&path[..depth]).children.len() {
            return false;
        }
        // The innermost container that can be joined with what follows it.
        for level in (1..path.len()).rev() {
            let (parent, i) = (&path[..level - 1], path[level - 1]);
            let kids = self.kids(parent);
            // Never the cells of a table, which the old editor ran together.
            if matches!(kids[i].kind, Kind::Cell(_)) {
                return false;
            }
            let Some(next) = kids.get(i + 1) else { continue };
            if next.children.is_empty() && next.text.is_empty() {
                return false;
            }
            if opaque(next) || !joinable(&kids[i], next) || !self.can_replace(parent, i + 1, i + 2, []) {
                continue;
            }
            let (a, b) = (kids[i].children.last().unwrap().clone(), next.children[0].clone());
            if !joinable(&a, &b) {
                return false;
            }
            self.join_children(parent, i + 1);
            let mut holder = parent.to_vec();
            holder.push(i);
            let seam = self.get(&holder).children.iter().position(|c| c.id == b.id).unwrap();
            self.join_children(&holder, seam);
            return true;
        }
        false
    }

    /// Delete at the end of an item's line before a sublist whose items have more than a line:
    /// they go into the list that the item is in.
    fn hoist(&mut self, path: &[usize]) -> bool {
        let Some(depth) = (1..path.len()).rev().find(|d| self.get(&path[..*d]).kind.is_item()) else { return false };
        let item = self.get(&path[..depth]);
        let task = item.kind != Kind::Item;
        let Some(list) = item.children.get(path[depth] + 1) else { return false };
        let fits = list.kind.is_list() && (list.kind == Kind::Tasks) == task;
        if depth + 1 != path.len() || !fits || !list.children.iter().any(|c| c.children.len() > 1) {
            return false;
        }
        let items = self.edit(&path[..depth]).children.remove(path[depth] + 1).children.clone();
        let mut to = path[..depth].to_vec();
        *to.last_mut().unwrap() += 1;
        self.insert(&to, items);
        true
    }

    /// Delete at the end of a leaf.
    pub(crate) fn join_forward(&mut self, id: BlockId) -> Result<Option<Pos>, ReadOnly> {
        let path = self.path(id)?;
        let here = Pos { block: id, offset: self.get(&path).text.len() };
        if self.hoist(&path) {
            return Ok(Some(here));
        }
        // At the end of a sublist, what follows is joined twice: into the item around it, and then
        // into the sublist.
        let ends = |level: usize| path[level] + 1 == self.kids(&path[..level]).len();
        let depth = path.len();
        let sublist = depth > 3
            && self.get(&path[..depth - 1]).kind.is_item()
            && ends(depth - 1)
            && ends(depth - 2)
            && self.get(&path[..depth - 3]).kind.is_item()
            && (self.get(&path[..depth - 1]).kind == Kind::Item) == (self.get(&path[..depth - 3]).kind == Kind::Item);
        if sublist {
            let before = self.blocks.clone();
            let once = self.join_next(id)?;
            // Not when that only selected something.
            let same = before.iter().zip(&self.blocks).all(|(a, b)| Arc::ptr_eq(a, b));
            return if once == Some(here) && !same { Ok(self.join_next(id)?.or(once)) } else { Ok(once) };
        }
        if self.join_item(&path, false) || self.join_item(&path, true) {
            return Ok(Some(here));
        }
        self.join_next(id)
    }

    fn join_next(&mut self, id: BlockId) -> Result<Option<Pos>, ReadOnly> {
        let path = self.path(id)?;
        let leaf = self.get(&path).clone();
        let here = Pos { block: id, offset: leaf.text.len() };
        if leaf.text.is_empty() {
            return Ok(Some(self.drop_block(id)?));
        }
        let Some((parent, cut)) = self.cut_near(&path, true) else { return Ok(None) };
        let after = self.kids(&parent)[cut].clone();
        // A row of a table never gives its cells to the one before.
        if opaque(&after) || matches!(after.kind, Kind::Row | Kind::Cell(_)) {
            return Ok(None);
        }
        if self.delete_barrier(&parent, cut, true) {
            return Ok(Some(here));
        }
        if after.kind.atom() && parent.len() + 1 == path.len() {
            self.children(&parent).remove(cut);
            return Ok(Some(here));
        }
        self.whole = Some(after.id);
        Ok(Some(Pos { block: after.id, offset: 0 }))
    }
}

/// The size that ProseMirror gives a block, and where the blocks inside it begin.
fn size(block: &Block) -> usize {
    if block.kind.atom() || block.kind == Kind::Opaque {
        return 1;
    }
    2 + block.text.text().chars().map(char::len_utf16).sum::<usize>() + block.children.iter().map(|c| size(c)).sum::<usize>()
}

impl Document {
    /// Whether the selection is in blocks of this type (isNodeActive).
    fn active(&self, a: Pos, b: Pos, is: impl Fn(&Kind) -> bool) -> bool {
        fn walk(nodes: &[Arc<Block>], mut at: usize, f: &mut dyn FnMut(&Block, usize)) {
            for node in nodes {
                f(node, at);
                walk(&node.children, at + 1, f);
                at += size(node);
            }
        }
        let place = |pos: Pos| {
            let mut found = 0;
            walk(&self.blocks, 0, &mut |block, at| {
                if block.id == pos.block {
                    let text = block.text.text();
                    found = at + 1 + text[..pos.offset.min(text.len())].chars().map(char::len_utf16).sum::<usize>();
                }
            });
            found
        };
        let (from, to) = (place(a), place(b));
        let (mut any, mut sum) = (false, 0);
        walk(&self.blocks, 0, &mut |block, at| {
            let end = at + size(block);
            if is(&block.kind) && at < to.max(from + 1) && end > from {
                any = true;
                sum += end.min(to) - at.max(from).min(to);
            }
        });
        any && (from == to || sum >= to - from)
    }

    /// Shift+Enter and Ctrl+Enter: a line break, or out of a code block.
    pub fn break_line(&self, selection: Selection) -> Result<Revision, ReadOnly> {
        let (a, b) = self.ordered(selection)?;
        if a.block == b.block && self.find(a.block).is_some_and(|l| matches!(l.kind, Kind::Code(_))) {
            let mut draft = Draft::new(self);
            let caret = draft.leave(a.block)?;
            return self.allowed(draft.caret(caret));
        }
        self.replace(selection, "\n", &self.marks_for(selection))
    }

    /// The keys for block types. A second press takes the block back to a paragraph.
    pub fn switch_block(&self, selection: Selection, to: Switch) -> Result<Revision, ReadOnly> {
        let (a, b) = self.ordered(selection)?;
        let mut draft = Draft::new(self);
        let kind = to.kind();
        match to {
            Switch::Paragraph | Switch::Heading(_) | Switch::Code => {
                let on = to != Switch::Paragraph
                    && self.active(a, b, |k| *k == kind || matches!((k, to), (Kind::Code(_), Switch::Code)));
                draft.set_text_kind(a.block, b.block, &if on { Kind::Paragraph } else { kind })?;
            }
            Switch::Quote => {
                let range = draft.common(a.block, b.block)?;
                if self.active(a, b, |k| *k == Kind::Quote) {
                    if !draft.lift_range(&range) {
                        return self.toggle_mark(selection, Mark::Bold);
                    }
                } else if draft.can_replace(&range.parent, range.first, range.last + 1, [&Kind::Quote]) {
                    let kids: Nodes = draft.kids(&range.parent)[range.first..=range.last].to_vec();
                    let quote = draft.block(Kind::Quote, Rich::default(), kids);
                    draft.children(&range.parent).splice(range.first..=range.last, [quote]);
                } else {
                    // The old editor's Ctrl+B sees the key then.
                    return self.toggle_mark(selection, Mark::Bold);
                }
            }
            Switch::Bullet | Switch::Ordered | Switch::Tasks => draft.switch_list(a.block, b.block, &kind)?,
        }
        self.allowed(draft.finish(selection))
    }
}

impl Draft<'_> {
    /// An empty paragraph after a block, for the caret.
    pub(crate) fn leave(&mut self, id: BlockId) -> Result<Pos, ReadOnly> {
        let path = self.path(id)?;
        let block = self.paragraph(Rich::default());
        let caret = Pos { block: block.id, offset: 0 };
        let to = Point::after(&path);
        self.children(&to.path).insert(to.at, block);
        Ok(caret)
    }

    /// The blocks side by side that hold two leaves (blockRange).
    fn common(&self, a: BlockId, b: BlockId) -> Result<Range, ReadOnly> {
        let (a, b) = (self.path(a)?, self.path(b)?);
        let depth = a.iter().zip(&b).take_while(|(x, y)| x == y).count().min(a.len() - 1).min(b.len() - 1);
        Ok(Range { parent: a[..depth].to_vec(), first: a[depth], last: b[depth] })
    }

    /// setNode: all text blocks between two leaves become `kind`, out of what does not take it.
    fn set_text_kind(&mut self, a: BlockId, b: BlockId, kind: &Kind) -> Result<(), ReadOnly> {
        let texts: Vec<BlockId> = self.touched(a, b)?;
        let fits = |draft: &Self, id: BlockId| {
            let path = draft.path(id).ok()?;
            let block = draft.get(&path);
            let at = path[path.len() - 1];
            let same = block.kind == *kind;
            (block.kind.is_text() && !same && draft.can_replace(&path[..path.len() - 1], at, at + 1, [kind])).then_some(path)
        };
        if !texts.iter().any(|id| fits(self, *id).is_some()) {
            self.clear_nodes(a, b)?;
        }
        for id in texts {
            if let Some(path) = fits(self, id) {
                let block = self.edit(&path);
                if matches!(kind, Kind::Code(_)) {
                    block.text = Rich::new(&block.text.plain(), Marks::default());
                }
                block.kind = kind.clone();
            }
        }
        Ok(())
    }

    /// toggleList.
    fn switch_list(&mut self, a: BlockId, b: BlockId, kind: &Kind) -> Result<(), ReadOnly> {
        let range = self.common(a, b)?;
        let task = *kind == Kind::Tasks;
        let path = self.path(a)?;
        let list = (1..path.len()).rev().find(|d| self.get(&path[..*d]).kind.is_list());
        if let Some(depth) = list.filter(|d| !range.parent.is_empty() && range.parent.len() <= d + 1) {
            let list = path[..depth].to_vec();
            let now = self.get(&list).kind.clone();
            if same_type(&now, kind) {
                let end = self.path(b)?;
                self.lift_item(&path, &end, task);
                return Ok(());
            }
            if now != Kind::Tasks && !task {
                self.edit(&list).kind = match (kind, now) {
                    (Kind::Bullet { .. }, Kind::Ordered { tight, .. }) => Kind::Bullet { tight },
                    (_, Kind::Bullet { tight }) => Kind::Ordered { start: 1, tight },
                    _ => kind.clone(),
                };
                let (at, parent) = list.split_last().unwrap();
                self.join_same(parent, at + 1);
                self.join_same(parent, *at);
                return Ok(());
            }
        }
        let item = if task { Kind::Task(false) } else { Kind::Item };
        let wrap = |draft: &mut Self| -> Result<bool, ReadOnly> {
            let range = draft.common(a, b)?;
            let kids: Nodes = draft.kids(&range.parent)[range.first..=range.last].to_vec();
            if !holds(Some(&item), kids.iter().map(|k| &k.kind))
                || !draft.can_replace(&range.parent, range.first, range.last + 1, [kind])
            {
                return Ok(false);
            }
            // Every paragraph begins an item; what else there is goes on in it.
            let mut items: Vec<Nodes> = Vec::new();
            for block in kids {
                match items.last_mut().filter(|_| block.kind != Kind::Paragraph) {
                    Some(last) => last.push(block),
                    None => items.push(vec![block]),
                }
            }
            let items: Nodes = items.into_iter().map(|kids| draft.block(item.clone(), Rich::default(), kids)).collect();
            let list = draft.block(kind.clone(), Rich::default(), items);
            draft.children(&range.parent).splice(range.first..=range.last, [list]);
            draft.join_same(&range.parent, range.first + 1);
            draft.join_same(&range.parent, range.first);
            Ok(true)
        };
        if !wrap(self)? {
            self.clear_nodes(a, b)?;
            wrap(self)?;
        }
        Ok(())
    }
}