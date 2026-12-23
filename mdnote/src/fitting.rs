//! Taking out what is between two places in the block tree: `deleteRange` and the `Fitter` of
//! prosemirror-transform, for an empty slice or text.

use crate::{
    blocks::{Block, BlockId, Kind, Marks, Nodes, Pos, ReadOnly, Rich, leaves},
    edit::Draft,
    joining::{compatible, holds, isolating},
};
use std::sync::Arc;

/// A place between blocks or in a text: the blocks it is in, and the child it is before in the
/// innermost one (or the byte in its text).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Point {
    pub path: Vec<usize>,
    pub at: usize,
}

impl Point {
    pub fn before(path: &[usize]) -> Self {
        let (at, path) = path.split_last().unwrap();
        Self { path: path.to_vec(), at: *at }
    }

    pub fn after(path: &[usize]) -> Self {
        let before = Self::before(path);
        Self { at: before.at + 1, ..before }
    }

    fn depth(&self) -> usize {
        self.path.len()
    }

    fn index(&self, depth: usize) -> usize {
        self.path.get(depth).copied().unwrap_or(self.at)
    }

    fn index_after(&self, depth: usize) -> usize {
        self.path.get(depth).map_or(self.at, |i| i + 1)
    }

    fn same(&self, other: &Self, depth: usize) -> bool {
        self.path[..depth] == other.path[..depth]
    }

    /// Whether nothing is before it in the block at `depth`.
    fn first_in(&self, depth: usize) -> bool {
        self.at == 0 && self.path[depth..].iter().all(|i| *i == 0)
    }
}

/// What to put between `existing` and `after` to make a whole container.
fn fill(kind: Option<&Kind>, existing: &[&Kind], after: &[&Kind]) -> Option<Vec<Kind>> {
    let ways: &[&[Kind]] = match kind {
        Some(Kind::Toggle(_)) => &[&[], &[Kind::Summary], &[Kind::Summary, Kind::Paragraph], &[Kind::Paragraph]],
        Some(Kind::Bullet { .. } | Kind::Ordered { .. }) => &[&[], &[Kind::Item]],
        Some(Kind::Tasks) => &[&[], &[Kind::Task(false)]],
        Some(Kind::Columns(_)) => &[&[], &[Kind::Column]],
        Some(Kind::Table { .. }) => &[&[], &[Kind::Row]],
        Some(Kind::Row) => return after.iter().all(|k| matches!(k, Kind::Cell(_))).then(Vec::new),
        Some(kind) if kind.is_text() => return after.is_empty().then(Vec::new),
        _ => &[&[], &[Kind::Paragraph]],
    };
    ways.iter().find(|way| holds(kind, existing.iter().copied().chain(way.iter()).chain(after.iter().copied()))).map(|w| w.to_vec())
}

struct Level {
    depth: usize,
    fit: Vec<Kind>,
    to: Point,
}

impl Draft<'_> {
    pub(crate) fn kids(&self, path: &[usize]) -> &Nodes {
        if path.is_empty() { &self.blocks } else { &self.get(path).children }
    }

    fn text_at(&self, path: &[usize]) -> bool {
        self.container(path).is_some_and(Kind::is_text)
    }

    fn size(&self, path: &[usize]) -> usize {
        if self.text_at(path) { self.get(path).text.len() } else { self.kids(path).len() }
    }

    fn last_in(&self, point: &Point, depth: usize) -> bool {
        (depth..=point.depth()).all(|d| point.index_after(d) == self.size(&point.path[..d]))
    }

    /// Old notes may have more than paragraphs in their tasks; then that has to go on working.
    pub(crate) fn kind_like(&self, path: &[usize]) -> Option<Kind> {
        let kind = self.container(path)?;
        let nested = matches!(kind, Kind::Task(_)) && self.kids(path).iter().any(|k| k.kind != Kind::Paragraph);
        Some(if nested { Kind::Item } else { kind.clone() })
    }

    fn filled(&self, kind: &Kind) -> Arc<Block> {
        let inside = match kind {
            Kind::Item | Kind::Task(_) | Kind::Column => vec![self.paragraph(Rich::default())],
            _ => Vec::new(),
        };
        self.block(kind.clone(), Rich::default(), inside)
    }

    /// The place of a caret; for a rule or picture, the one before it (or `after` it).
    pub(crate) fn point(&self, pos: Pos, after: bool) -> Result<Point, ReadOnly> {
        let path = self.path(pos.block)?;
        Ok(match self.get(&path).kind.is_text() {
            true => Point { path, at: pos.offset },
            false if after => Point::after(&path),
            false => Point::before(&path),
        })
    }

    /// The caret at a place, or at the nearest one after it, else before it.
    pub(crate) fn near_point(&self, point: &Point) -> Pos {
        if self.text_at(&point.path) {
            return Pos { block: self.get(&point.path).id, offset: point.at };
        }
        let fits = |block: &Block| block.kind != Kind::Opaque;
        for depth in (0..=point.depth()).rev() {
            let next = &self.kids(&point.path[..depth])[point.index_after(depth)..];
            if let Some(leaf) = leaves(next).into_iter().find(|l| fits(l)) {
                return Pos { block: leaf.id, offset: 0 };
            }
        }
        for depth in (0..=point.depth()).rev() {
            let previous = &self.kids(&point.path[..depth])[..point.index(depth)];
            if let Some(leaf) = leaves(previous).into_iter().rev().find(|l| fits(l)) {
                return Pos { block: leaf.id, offset: leaf.text.len() };
            }
        }
        Pos::default()
    }

    fn covered(&self, a: &Point, b: &Point) -> Vec<usize> {
        let text = self.text_at(&a.path) && self.text_at(&b.path);
        let mut out = Vec::new();
        for d in (0..=a.depth().min(b.depth())).rev() {
            let apart = |p: &Point| self.container(&p.path[..d]).is_some_and(isolating);
            if !a.first_in(d) || !self.last_in(b, d) || apart(a) || apart(b) {
                break;
            }
            let beside = d > 0 && d == a.depth() && d == b.depth() && text && a.path[d - 1] == 0 && a.same(b, d - 1);
            if a.same(b, d) || beside {
                out.push(d);
            }
        }
        out
    }

    /// deleteRange: also takes the blocks away that the range covers.
    pub(crate) fn delete_range(&mut self, a: Point, b: Point) -> Pos {
        let (mut a, mut b) = (a, b);
        if self.text_at(&a.path) && self.text_at(&b.path) && a.path != b.path && a.at == 0 && b.at == 0 {
            let shared = a.path.iter().zip(&b.path).take_while(|(x, y)| x == y).count();
            let apart = |p: &Point| (shared + 1..=p.depth()).any(|d| self.container(&p.path[..d]).is_some_and(isolating));
            if !apart(&a) && !apart(&b) {
                for p in [&mut a, &mut b] {
                    while p.at == 0 && p.depth() > 0 {
                        *p = Point::before(&p.path);
                    }
                }
            }
        }
        let covered = self.covered(&a, &b);
        for (i, depth) in covered.iter().copied().enumerate() {
            let last = i + 1 == covered.len();
            if (last && depth == 0) || self.text_at(&a.path[..depth]) || self.container(&a.path[..depth]) == Some(&Kind::Row) {
                let end = self.size(&b.path[..depth]);
                return self.cut(&Point { path: a.path[..depth].to_vec(), at: 0 }, &Point { path: b.path[..depth].to_vec(), at: end });
            }
            if depth > 0 && (last || self.can_replace(&a.path[..depth - 1], a.path[depth - 1], b.index_after(depth - 1), [])) {
                return self.cut(&Point::before(&a.path[..depth]), &Point::after(&b.path[..depth]));
            }
        }
        for d in 1..=a.depth().min(b.depth()) {
            if a.first_in(d)
                && !a.same(&b, d)
                && !self.last_in(&b, d)
                && a.same(&b, d - 1)
                && self.can_replace(&a.path[..d - 1], a.path[d - 1], b.index(d - 1), [])
            {
                return self.cut(&Point::before(&a.path[..d]), &b);
            }
        }
        self.cut(&a, &b)
    }

    /// Deletes just what is between two places.
    pub(crate) fn cut(&mut self, a: &Point, b: &Point) -> Pos {
        let end = self.fit(a, b, None).unwrap_or_else(|| a.clone());
        self.near_point(&end)
    }

    /// What follows `to` at `depth`, if it can follow what is open at a level of the frontier.
    fn after_fits(&self, to: &Point, depth: usize, open: &[Block], level: usize, inner: bool) -> Option<Vec<Kind>> {
        let path = &to.path[..depth];
        let kind = (level > 0).then_some(&open[level].kind);
        let node = self.kind_like(path);
        let index = if inner { to.index_after(depth) } else { to.index(depth) };
        let like = |a: Option<&Kind>, b: Option<&Kind>| compatible(a.unwrap_or(&Kind::Quote), b.unwrap_or(&Kind::Quote));
        if index == self.size(path) && !like(kind, node.as_ref()) {
            return None;
        }
        if self.text_at(path) {
            let text = &self.get(path).text;
            let rest = text.slice(to.at.min(text.len()), text.len());
            let code = matches!(kind, Some(Kind::Code(_))) && !matches!(node, Some(Kind::Code(_)));
            let plain = rest.0.iter().all(|(t, marks)| *marks == Marks::default() && !t.contains('\n'));
            return (kind.is_some_and(Kind::is_text) && (!code || plain)).then(Vec::new);
        }
        let mut existing: Vec<&Kind> = open[level].children.iter().map(|c| &c.kind).collect();
        existing.extend(open.get(level + 1).map(|b| &b.kind));
        let after: Vec<&Kind> = self.kids(path)[index..].iter().map(|c| &c.kind).collect();
        let nested = matches!(kind, Some(Kind::Task(_))) && node == Some(Kind::Item) && self.container(path) != Some(&Kind::Item);
        fill(if nested { Some(&Kind::Item) } else { kind }, &existing, &after)
    }

    fn close_level(&self, to: &Point, open: &[Block]) -> Option<Level> {
        (0..open.len().min(to.depth() + 1)).rev().find_map(|i| {
            let whole = i < to.depth() && self.last_in(to, i + 1);
            let fit = self.after_fits(to, i, open, i, whole)?;
            let below = (0..i).all(|d| self.after_fits(to, d, open, d, true).is_some_and(|fit| fit.is_empty()));
            let to = if whole { Point::after(&to.path[..i + 1]) } else { to.clone() };
            below.then_some(Level { depth: i, fit, to })
        })
    }

    fn close(&self, open: &mut Vec<Block>) {
        let mut block = open.pop().unwrap();
        let existing: Vec<&Kind> = block.children.iter().map(|c| &c.kind).collect();
        let fill = fill(Some(&block.kind), &existing, &[]).unwrap_or_default();
        block.children.extend(fill.iter().map(|kind| self.filled(kind)));
        open.last_mut().unwrap().children.push(Arc::new(block));
    }

    /// Joins what is before `a` with what is after `b`, as far as their blocks go together, with
    /// `text` in between. Returns where that ended up, or `None` if nothing can be done.
    pub(crate) fn fit(&mut self, a: &Point, b: &Point, text: Option<&Rich>) -> Option<Point> {
        // Every block around `a`, with what is before it.
        let mut open: Vec<Block> = (0..=a.depth())
            .map(|d| {
                let path = &a.path[..d];
                let mut block = match d {
                    0 => Block::new(Kind::Quote, Rich::default(), self.blocks.clone()),
                    _ => Block { source: None, ..self.get(path).clone() },
                };
                if self.text_at(path) {
                    block.text = block.text.slice(0, a.at);
                } else {
                    block.children.truncate(a.index(d));
                }
                block
            })
            .collect();
        let end = |open: &[Block]| {
            let top = open.last().unwrap();
            Point {
                path: open[..open.len() - 1].iter().map(|b| b.children.len()).collect(),
                at: if open.len() > 1 && top.kind.is_text() { top.text.len() } else { top.children.len() },
            }
        };
        let is_text = |open: &[Block]| open.len() > 1 && open.last().unwrap().kind.is_text();
        let mut place = None;
        if let Some(text) = text {
            if !is_text(&open) {
                loop {
                    let top = open.last().unwrap();
                    let kinds = top.children.iter().map(|c| &c.kind).chain([&Kind::Paragraph]);
                    if holds((open.len() > 1).then_some(&top.kind), kinds) {
                        break;
                    }
                    if open.len() == 1 {
                        return None;
                    }
                    self.close(&mut open);
                }
                open.push(Block::clone(&self.paragraph(Rich::default())));
            }
            open.last_mut().unwrap().append(text);
            place = Some(end(&open));
        }
        let mut b = b.clone();
        let top = open.len() - 1;
        if self.text_at(&b.path)
            && is_text(&open)
            && self.after_fits(&b, b.depth(), &open, top, false).is_some()
            && !(b.depth() == top && self.close_level(&b, &open).is_some_and(|l| l.depth == top))
        {
            // What follows in the line goes into the open text; the rest of its blocks goes on.
            place = place.or_else(|| Some(end(&open)));
            let text = &self.get(&b.path).text;
            let rest = text.slice(b.at, text.len());
            open.last_mut().unwrap().append(&rest);
            let mut depth = b.depth();
            while depth > 1 && b.path[depth - 1] + 1 == self.size(&b.path[..depth - 1]) {
                depth -= 1;
            }
            b = Point::after(&b.path[..depth]);
        }
        let Level { depth, fit, to } = self.close_level(&b, &open)?;
        while open.len() > depth + 1 {
            self.close(&mut open);
        }
        open[depth].children.extend(fit.iter().map(|kind| self.filled(kind)));
        for d in depth + 1..=to.depth() {
            let node = self.get(&to.path[..d]);
            let after: Vec<&Kind> = node.children[to.index(d).min(node.children.len())..].iter().map(|c| &c.kind).collect();
            let kind = self.kind_like(&to.path[..d]);
            let fill = if node.kind.is_text() { Vec::new() } else { fill(kind.as_ref(), &[], &after).unwrap_or_default() };
            let children: Nodes = fill.iter().map(|kind| self.filled(kind)).collect();
            let taken = d <= a.depth() && a.same(&to, d);
            let id = if taken { self.paragraph(Rich::default()).id } else { node.id };
            open.push(Block { id, children, text: Rich::default(), source: None, ..node.clone() });
        }
        let place = place.unwrap_or_else(|| end(&open));
        for d in (0..=to.depth()).rev() {
            let path = &to.path[..d];
            let mut top = open.pop().unwrap();
            if self.text_at(path) {
                let text = &self.get(path).text;
                top.append(&text.slice(to.at, text.len()));
            } else {
                top.children.extend_from_slice(&self.kids(path)[to.index_after(d)..]);
            }
            match open.last_mut() {
                Some(outer) => outer.children.push(Arc::new(top)),
                None => self.blocks = top.children,
            }
        }
        Some(place)
    }

    /// The leaf that text typed over a selection goes on in.
    pub(crate) fn clear_for_text(&mut self, a: Pos, b: Pos) -> Result<Pos, ReadOnly> {
        let (from, to) = (self.point(a, false)?, self.point(b, true)?);
        let place = self.fit(&from, &to, Some(&Rich::default())).ok_or(ReadOnly)?;
        Ok(self.near_point(&place))
    }

    /// Removes a block; what has to be there comes in its place.
    pub(crate) fn drop_block(&mut self, id: BlockId) -> Result<Pos, ReadOnly> {
        let path = self.path(id)?;
        Ok(self.cut(&Point::before(&path), &Point::after(&path)))
    }
}