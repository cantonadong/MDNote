//! What the slash menu, the block handle's menu and dragging a block do (Editor.svelte:
//! insertBlock, applySlash, convertListItem, commitBlockMove).
//!
//! They act on rows: a list item, or else a whole top-level block.

use crate::{
    blocks::{Block, BlockId, CellAttrs, Chip, Document, Kind, Marks, Nodes, Pos, ReadOnly, Revision, Rich, Selection, leaves, leaves_of},
    edit::Draft,
};
use std::sync::Arc;

type Edit = Result<Revision, ReadOnly>;

/// The block types on offer.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockType {
    Paragraph,
    Heading(u8),
    Bullet,
    Ordered,
    Tasks,
    Toggle,
    Callout,
    Quote,
    Code,
    Columns(u32),
    Rule,
    /// Three rows, with columns of these widths.
    Table(Vec<u32>),
    /// A link to a page or file, on a line of its own.
    Chip(Chip),
    /// A web link: address and title.
    Link(String, String),
}

/// Lists that become one when they come to stand next to each other here.
fn same_list(a: &Kind, b: &Kind) -> bool {
    a.is_list() && std::mem::discriminant(a) == std::mem::discriminant(b)
}

/// The text of everything inside, run together as one line. Pictures and rules have none.
fn inline(block: &Block) -> Result<Rich, ReadOnly> {
    let mut text = Rich::default();
    for leaf in leaves_of(block) {
        if leaf.kind == Kind::Opaque {
            return Err(ReadOnly);
        }
        text.append(&leaf.text);
    }
    Ok(text)
}

/// The same, split at line breaks; those of a code block are part of its text.
fn lines(block: &Block) -> Result<Vec<Rich>, ReadOnly> {
    let mut lines = vec![Rich::default()];
    for leaf in leaves_of(block) {
        if leaf.kind == Kind::Opaque {
            return Err(ReadOnly);
        }
        if matches!(leaf.kind, Kind::Code(_)) {
            lines.last_mut().unwrap().append(&leaf.text);
            continue;
        }
        for (text, marks) in &leaf.text.0 {
            for (i, part) in text.split('\n').enumerate() {
                if i > 0 {
                    lines.push(Rich::default());
                }
                lines.last_mut().unwrap().push(part, marks);
            }
        }
    }
    Ok(lines)
}

/// Nothing in it that replacing it would lose.
fn is_empty(block: &Block) -> bool {
    leaves_of(block).iter().all(|leaf| leaf.kind.is_text() && leaf.text.is_empty())
}

impl Draft<'_> {
    /// Blocks of type `to` holding `text`, or new ones. What has no place to write after it, or
    /// in it, comes with a paragraph.
    fn build(&self, to: &BlockType, text: Option<Rich>) -> Nodes {
        let new = text.is_none();
        let text = text.unwrap_or_default();
        let holder = |kind: Kind, children: Nodes| self.block(kind, Rich::default(), children);
        let list = |list: Kind, item: Kind, text: Rich| holder(list, vec![holder(item, vec![self.paragraph(text)])]);
        vec![match to {
            BlockType::Paragraph => self.paragraph(text),
            BlockType::Heading(level) => self.block(Kind::Heading(*level), text, Vec::new()),
            BlockType::Bullet => list(Kind::Bullet { tight: true }, Kind::Item, text),
            BlockType::Ordered => list(Kind::Ordered { start: 1, tight: true }, Kind::Item, text),
            BlockType::Tasks => list(Kind::Tasks, Kind::Task(false), text),
            BlockType::Toggle => holder(
                Kind::Toggle(true),
                vec![self.block(Kind::Summary, text, Vec::new()), self.paragraph(Rich::default())],
            ),
            BlockType::Callout => holder(Kind::Callout, vec![self.paragraph(text)]),
            BlockType::Quote => holder(Kind::Quote, vec![self.paragraph(text)]),
            BlockType::Code => {
                let text = Rich::new(&text.plain(), Marks::default());
                self.block(Kind::Code(Some("plaintext".into())), text, Vec::new())
            }
            BlockType::Columns(count) => {
                let mut text = Some(text);
                let column = |_| holder(Kind::Column, vec![self.paragraph(text.take().unwrap_or_default())]);
                let columns = holder(Kind::Columns(*count), (0..*count).map(column).collect());
                return vec![columns, self.paragraph(Rich::default())];
            }
            BlockType::Table(widths) => {
                let mut text = Some(text);
                let mut row = |header: bool| {
                    let cell = |width: &u32| {
                        let attrs = CellAttrs { header, colspan: 1, rowspan: 1, widths: Some(vec![*width]), align: None };
                        holder(Kind::Cell(attrs), vec![self.paragraph(text.take().unwrap_or_default())])
                    };
                    holder(Kind::Row, widths.iter().map(cell).collect())
                };
                let rows = vec![row(true), row(false), row(false)];
                holder(Kind::Table { header_row: false, header_column: false, index: false }, rows)
            }
            BlockType::Chip(chip) => {
                let link = self.paragraph(Rich::chip(chip.clone()));
                return if new { vec![link] } else { vec![link, self.paragraph(text)] };
            }
            BlockType::Link(href, title) => {
                let link = Some(vec![("href".to_owned(), href.clone())]);
                let mut linked = Rich::default();
                if new {
                    linked.push(title, &Marks { link: link.clone(), ..Marks::default() });
                }
                for (text, marks) in &text.0 {
                    linked.push(text, &Marks { link: link.clone(), ..marks.clone() });
                }
                self.paragraph(linked)
            }
            BlockType::Rule => return vec![self.block(Kind::Rule, Rich::default(), Vec::new()), self.paragraph(text)],
        }]
    }

    fn is_item(&self, path: &[usize]) -> bool {
        self.get(path).kind.is_item()
    }

    /// Puts `nodes` in the place of the row at `path`, or after it. A list splits around them.
    fn place(&mut self, path: &[usize], nodes: Nodes, replace: bool) {
        let (last, parent) = path.split_last().unwrap();
        if !self.is_item(path) {
            if replace {
                self.remove(path);
            }
            let mut to = parent.to_vec();
            to.push(last + usize::from(!replace));
            self.insert(&to, nodes);
            return;
        }
        let kind = self.get(parent).kind.clone();
        let items = self.children(parent);
        let after = items.split_off(last + 1);
        if replace {
            items.pop();
        }
        let gone = items.is_empty();
        let mut to = parent.to_vec();
        if gone {
            self.remove(parent);
        } else {
            *to.last_mut().unwrap() += 1;
        }
        let rest = (!after.is_empty()).then(|| self.block(kind, Rich::default(), after));
        self.insert(&to, nodes.into_iter().chain(rest));
    }

    /// Removes a row, and its list with the last item.
    fn remove_row(&mut self, path: &[usize]) -> Arc<Block> {
        let item = self.is_item(path);
        let row = self.remove(path);
        let list = &path[..path.len() - 1];
        if item && self.get(list).children.is_empty() {
            self.remove(list);
        }
        row
    }
}

impl Document {
    /// The row a leaf belongs to: its innermost list item, or else its top-level block.
    pub fn row(&self, leaf: BlockId) -> Option<BlockId> {
        let draft = Draft::new(self);
        let path = draft.path(leaf).ok()?;
        let depth = (1..=path.len()).rev().find(|depth| draft.is_item(&path[..*depth])).unwrap_or(1);
        Some(draft.get(&path[..depth]).id)
    }

    /// What the handle shows for a row; `None` for plain text and what is not on offer.
    pub fn block_type(&self, row: BlockId) -> Option<BlockType> {
        let draft = Draft::new(self);
        let path = draft.path(row).ok()?;
        let block = draft.get(&path);
        let of = |kind: &Kind| {
            Some(match kind {
                Kind::Heading(level) => BlockType::Heading(*level),
                Kind::Bullet { .. } => BlockType::Bullet,
                Kind::Ordered { .. } => BlockType::Ordered,
                Kind::Tasks => BlockType::Tasks,
                Kind::Toggle(_) => BlockType::Toggle,
                Kind::Callout => BlockType::Callout,
                Kind::Quote => BlockType::Quote,
                Kind::Code(_) => BlockType::Code,
                Kind::Columns(count) => BlockType::Columns(*count),
                Kind::Rule => BlockType::Rule,
                Kind::Table { .. } => BlockType::Table(Vec::new()),
                _ => return None,
            })
        };
        if block.kind.is_item() { of(&draft.get(&path[..path.len() - 1]).kind) } else { of(&block.kind) }
    }

    /// Nothing can follow a block that runs to the end of the file.
    pub(crate) fn allowed(&self, revision: Revision) -> Edit {
        let open = self.blocks.last().filter(|b| self.sealed && b.source.is_some());
        let blocked = open.is_some_and(|open| {
            self.preview(&revision).iter().rev().skip(1).any(|b| b.id == open.id && b.source.is_some())
        });
        if blocked { Err(ReadOnly) } else { Ok(revision) }
    }

    /// Replaces a row, or adds after it, and puts the caret into the first text of `nodes`.
    fn placed(&self, mut draft: Draft, path: &[usize], nodes: Nodes, replace: bool) -> Edit {
        let first = leaves(&nodes).into_iter().find(|leaf| leaf.kind.is_text()).ok_or(ReadOnly)?.id;
        draft.place(path, nodes, replace);
        self.allowed(draft.finish(Selection::caret(first, 0)))
    }

    /// Choosing from the slash menu: what was typed to find the entry goes, and the row with it if
    /// there is nothing else in it. (The old editor deleted whatever else there was.)
    pub fn replace_row(&self, row: BlockId, typed: Selection, to: BlockType) -> Edit {
        let mut draft = Draft::new(self);
        let (from, until) = draft.ordered(typed)?;
        let leaf = draft.path(from.block)?;
        if from.block != until.block {
            return Err(ReadOnly);
        }
        let block = draft.edit(&leaf);
        let mut text = block.text.slice(0, from.offset);
        text.append(&block.text.slice(until.offset, block.text.len()));
        block.text = text;
        let path = draft.path(row)?;
        let nodes = draft.build(&to, None);
        let empty = is_empty(draft.get(&path)) && !matches!(draft.get(&path).kind, Kind::Table { .. });
        self.placed(draft, &path, nodes, empty)
    }

    /// The handle's "+" menu: after the row, or in its place if it is empty.
    pub fn add_block(&self, row: BlockId, to: BlockType) -> Edit {
        let draft = Draft::new(self);
        let path = draft.path(row)?;
        let nodes = draft.build(&to, None);
        let empty = is_empty(draft.get(&path)) && !matches!(draft.get(&path).kind, Kind::Table { .. });
        self.placed(draft, &path, nodes, empty)
    }

    /// "Turn into" for one row.
    pub fn convert_row(&self, row: BlockId, to: BlockType) -> Edit {
        let now = self.block_type(row);
        if now.as_ref() == Some(&to) || matches!((&now, &to), (Some(BlockType::Table(_)), BlockType::Table(_))) {
            return Ok(self.unchanged(self.selection));
        }
        let draft = Draft::new(self);
        let path = draft.path(row)?;
        let nodes = draft.build(&to, Some(inline(draft.get(&path))?));
        self.placed(draft, &path, nodes, true)
    }

    /// "Turn into" for all top-level blocks and list items a selection touches, line by line.
    pub fn convert_selection(&self, selection: Selection, to: BlockType) -> Edit {
        let mut draft = Draft::new(self);
        let (a, b) = draft.ordered(selection)?;
        let (from, until) = (draft.path(a.block)?, draft.path(b.block)?);
        let mut out: Nodes = Vec::new();
        let append = |out: &mut Nodes, block: Arc<Block>| match out.last_mut() {
            Some(last) if same_list(&last.kind, &block.kind) => {
                Arc::make_mut(last).children.extend(block.children.iter().cloned());
            }
            _ => out.push(block),
        };
        for i in from[0]..=until[0] {
            let block = draft.blocks[i].clone();
            if !block.kind.is_list() {
                for line in lines(&block)? {
                    draft.build(&to, Some(line)).into_iter().for_each(|b| append(&mut out, b));
                }
                continue;
            }
            let first = if i == from[0] { from[1] } else { 0 };
            let last = if i == until[0] { until[1] } else { block.children.len() - 1 };
            for (j, item) in block.children.iter().enumerate() {
                if (first..=last).contains(&j) {
                    for line in lines(item)? {
                        draft.build(&to, Some(line)).into_iter().for_each(|b| append(&mut out, b));
                    }
                } else {
                    append(&mut out, draft.block(block.kind.clone(), Rich::default(), vec![item.clone()]));
                }
            }
        }
        let end = *leaves(&out).last().ok_or(ReadOnly)?;
        let caret = Pos { block: end.id, offset: end.text.len() };
        draft.blocks.splice(from[0]..=until[0], out);
        self.allowed(draft.caret(caret))
    }

    /// "Clear formatting" of the handle's menu: a plain paragraph with the row's text. Pictures
    /// stay, with the text before and after them in paragraphs of their own.
    pub fn clear_row(&self, row: BlockId) -> Edit {
        let draft = Draft::new(self);
        let path = draft.path(row)?;
        let mut nodes: Nodes = Vec::new();
        let mut text: Option<Rich> = None;
        for leaf in leaves_of(draft.get(&path)) {
            match leaf.kind {
                Kind::Opaque => return Err(ReadOnly),
                Kind::Rule => {}
                Kind::Image(_) => {
                    nodes.extend(text.take().filter(|t| !t.is_empty()).map(|t| draft.paragraph(t)));
                    nodes.push(draft.block(leaf.kind.clone(), Rich::default(), Vec::new()));
                }
                _ => {
                    let text = match &mut text {
                        Some(text) => {
                            text.push("\n", &Marks::default());
                            text
                        }
                        None => text.insert(Rich::default()),
                    };
                    text.append(&leaf.text.cleared());
                }
            }
        }
        if draft.get(&path).kind.atom() && !nodes.is_empty() {
            return Ok(self.unchanged(self.selection));
        }
        if nodes.is_empty() || text.as_ref().is_some_and(|t| !t.is_empty()) || !nodes.iter().any(|n| n.kind.is_text()) {
            nodes.push(draft.paragraph(text.unwrap_or_default()));
        }
        self.placed(draft, &path, nodes, true)
    }

    /// "Clear formatting" of the selection toolbar; unlike `format`, it also clears code.
    pub fn clear_marks(&self, selection: Selection) -> Edit {
        let mut draft = Draft::new(self);
        for (id, from, to) in self.selected(selection)? {
            let path = draft.path(id)?;
            let block = draft.edit(&path);
            let mut text = block.text.slice(0, from);
            text.append(&block.text.slice(from, to).cleared());
            text.append(&block.text.slice(to, block.text.len()));
            block.text = text;
        }
        Ok(draft.finish(selection))
    }

    /// Deletes the rows from `first` to `last`: one row, or a run of top-level blocks. The user
    /// chose them as a whole, so this may include what cannot be edited.
    pub fn delete_rows(&self, first: BlockId, last: BlockId) -> Edit {
        let mut draft = Draft::new(self);
        let (from, to) = draft.run(first, last)?;
        let order: Vec<BlockId> = leaves(&self.blocks).iter().map(|l| l.id).collect();
        let edge = |path: &[usize], end: bool| {
            let inside = leaves_of(draft.get(path));
            let id = if end { inside.last() } else { inside.first() }?.id;
            order.iter().position(|l| *l == id)
        };
        let (start, end) = edge(&from, false).zip(edge(&to, true)).ok_or(ReadOnly)?;
        let held = |pos: Pos| order[start..=end].contains(&pos.block);
        // Link definitions are not shown, but other text may need them.
        let hidden = |block: &Block| block.kind == Kind::Opaque && block.markup.is_empty();
        if hidden(draft.get(&from)) {
            return Err(ReadOnly);
        }
        for i in (from[from.len() - 1]..=to[to.len() - 1]).rev() {
            let mut path = from.clone();
            *path.last_mut().unwrap() = i;
            if !hidden(draft.get(&path)) {
                draft.remove_row(&path);
            }
        }
        let before = start.checked_sub(1).map(|i| order[i]);
        let after = order.get(end + 1).copied();
        let near = draft.near(before, after).unwrap_or_default();
        let kept = |pos: Pos| if held(pos) { near } else { pos };
        let Selection { anchor, focus } = self.selection;
        Ok(draft.finish(Selection { anchor: kept(anchor), focus: kept(focus) }))
    }

    /// Drops the dragged rows (one row, or a run of top-level blocks) before or after the row
    /// `target`. `None` where that means nothing.
    pub fn move_rows(
        &self,
        first: BlockId,
        last: BlockId,
        target: BlockId,
        after: bool,
    ) -> Result<Option<Revision>, ReadOnly> {
        let mut draft = Draft::new(self);
        let (from, to) = draft.run(first, last)?;
        let onto = draft.path(target)?;
        let depth = from.len() - 1;
        if onto.len() > depth
            && onto[..depth] == from[..depth]
            && (from[depth]..=to[depth]).contains(&onto[depth])
        {
            return Ok(None);
        }
        let mut nodes: Nodes = Vec::new();
        for _ in from[depth]..=to[depth] {
            let row = draft.remove_row(&from);
            if row.kind.is_item() { nodes.extend(row.children.iter().cloned()) } else { nodes.push(row) }
        }
        let mut place = draft.path(target)?;
        let kind = draft.get(&place).kind.clone();
        if kind.is_item() {
            if nodes.iter().any(|b| b.kind == Kind::Opaque) {
                return Err(ReadOnly);
            }
            if nodes.first().is_none_or(|b| b.kind != Kind::Paragraph) {
                nodes.insert(0, draft.paragraph(Rich::default()));
            }
            // Only top-level blocks have a place in the file.
            for node in nodes.iter_mut().filter(|n| n.source.is_some()) {
                Arc::make_mut(node).source = None;
            }
            nodes = vec![draft.block(kind.split(), Rich::default(), nodes)];
        }
        *place.last_mut().unwrap() += usize::from(after);
        draft.insert(&place, nodes);
        self.allowed(draft.finish(self.selection)).map(Some)
    }
}

impl Draft<'_> {
    /// The paths of two rows side by side in the same parent, the first one first.
    fn run(&self, first: BlockId, last: BlockId) -> Result<(Vec<usize>, Vec<usize>), ReadOnly> {
        let (a, b) = (self.path(first)?, self.path(last)?);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        // A picture can also be dragged out of what it is in.
        let picture = a == b && matches!(self.get(&a).kind, Kind::Image(_));
        let row = a.len() == 1 || self.is_item(&a) || picture;
        let together = a.len() == b.len() && a[..a.len() - 1] == b[..b.len() - 1] && (a == b || a.len() == 1);
        if row && together { Ok((a, b)) } else { Err(ReadOnly) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        edit::sound,
        markdown_out::serialize,
        tests::{NESTED, Random, SAMPLE, outline, rounds},
    };

    const TYPES: &[BlockType] = &[
        BlockType::Paragraph,
        BlockType::Heading(1),
        BlockType::Heading(6),
        BlockType::Bullet,
        BlockType::Ordered,
        BlockType::Tasks,
        BlockType::Toggle,
        BlockType::Callout,
        BlockType::Quote,
        BlockType::Code,
        BlockType::Columns(2),
        BlockType::Columns(5),
        BlockType::Rule,
    ];

    /// Those and the ones that carry something.
    fn types() -> Vec<BlockType> {
        let chip = Chip { page: true, path: "C:\\a\\页 面.md".into(), id: Some("x1".into()) };
        let link = BlockType::Link("https://a.b/c?d=1&e=2".into(), "标题".into());
        TYPES.iter().cloned().chain([BlockType::Table(vec![291, 291, 290]), BlockType::Chip(chip), link]).collect()
    }

    fn leaf(document: &Document, text: &str) -> BlockId {
        leaves(&document.blocks).iter().find(|b| b.text.text() == text).unwrap_or_else(|| panic!("no {text}")).id
    }

    fn row(document: &Document, text: &str) -> BlockId {
        document.row(leaf(document, text)).unwrap()
    }

    /// The outline after an edit, and the caret's text and offset.
    fn after(document: &mut Document, revision: Revision) -> (String, String, usize) {
        document.commit(revision, false);
        serialize(document).unwrap();
        let caret = document.selection.focus;
        (outline(&document.blocks), document.find(caret.block).unwrap().text.text(), caret.offset)
    }

    #[test]
    fn rows_and_types() {
        let document = Document::parse(NESTED.into());
        assert_eq!(document.block_type(row(&document, "二")), Some(BlockType::Bullet));
        assert_eq!(document.block_type(row(&document, "五")), Some(BlockType::Ordered));
        assert_eq!(document.block_type(row(&document, "完成")), Some(BlockType::Tasks));
        // Text in other containers belongs to the whole of it.
        assert_eq!(document.block_type(row(&document, "正文")), Some(BlockType::Toggle));
        assert_eq!(document.block_type(row(&document, "右 斜")), Some(BlockType::Columns(2)));
        assert_eq!(document.block_type(row(&document, "尾")), None);
    }

    #[test]
    fn converting_splits_the_list() {
        let mut document = Document::parse("3. 一\n4. **二**\n5. 三\n".into());
        let revision = document.convert_row(row(&document, "二"), BlockType::Heading(2)).unwrap();
        let (tree, caret, offset) = after(&mut document, revision);
        assert_eq!((caret.as_str(), offset), ("二", 0));
        assert_eq!(tree.matches("Ordered { start: 3").count(), 2, "{tree}");
        assert!(serialize(&document).unwrap().contains("## **二**"));
        assert!(document.undo());
        assert_eq!(serialize(&document).unwrap(), "3. 一\n4. **二**\n5. 三\n");
        // Its own type changes nothing.
        let same = document.convert_row(row(&document, "二"), BlockType::Ordered).unwrap();
        assert!(same.splices.is_empty());
    }

    #[test]
    fn adding_and_replacing() {
        let mut document = Document::parse("- 一\n- 二\n\n正文\n".into());
        let revision = document.add_block(row(&document, "一"), BlockType::Quote).unwrap();
        let (tree, caret, _) = after(&mut document, revision);
        assert!(caret.is_empty() && tree.matches("Bullet").count() == 2 && tree.contains("Quote"), "{tree}");
        // The new quote is empty, so the next choice takes its place.
        let quote = document.row(document.selection.focus.block).unwrap();
        let revision = document.add_block(quote, BlockType::Rule).unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(tree.contains("Rule") && !tree.contains("Quote"), "{tree}");
        let whole = typed(&document, "正文", 0);
        let revision = document.replace_row(row(&document, "正文"), whole, BlockType::Columns(3)).unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(!tree.contains("正文") && tree.matches("Column ").count() == 3, "{tree}");
    }

    /// From `from` to the end of a text.
    fn typed(document: &Document, text: &str, from: usize) -> Selection {
        let block = leaf(document, text);
        Selection { anchor: Pos { block, offset: from }, focus: Pos { block, offset: text.len() } }
    }

    #[test]
    fn the_slash_menu_leaves_what_else_is_there() {
        for source in ["正文 /h1\n", "> 甲\n>\n> /h1\n", "| a | b |\n| --- | --- |\n| 甲 | /h1 |\n", "- /h1\n  - 甲\n"] {
            let mut document = Document::parse(source.into());
            let text = if source.starts_with("正文") { "正文 /h1" } else { "/h1" };
            let block = document.find(leaf(&document, text)).unwrap().id;
            let revision = document.replace_row(document.row(block).unwrap(), typed(&document, text, text.len() - 3), BlockType::Heading(1));
            let (tree, caret, _) = after(&mut document, revision.unwrap());
            assert!(caret.is_empty() && !tree.contains("/h1") && tree.contains("Heading(1)"), "{tree}");
            assert!(tree.contains(if text == "/h1" { "甲" } else { "正文" }), "{tree}");
        }
        // A quote with nothing else in it goes.
        let mut document = Document::parse("> /h1\n".into());
        let revision = document.replace_row(row(&document, "/h1"), typed(&document, "/h1", 0), BlockType::Heading(1)).unwrap();
        assert!(!after(&mut document, revision).0.contains("Quote"));
    }

    #[test]
    fn pictures_stay_and_can_be_dragged_out() {
        let source = "- 甲\n\n  ![](Images/a.png)\n\n尾\n";
        let mut document = Document::parse(source.into());
        let revision = document.clear_row(row(&document, "甲")).unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(tree.starts_with("Paragraph 甲\nImage"), "{tree}");
        let mut document = Document::parse(source.into());
        let picture = leaves(&document.blocks).iter().find(|l| l.kind.atom()).unwrap().id;
        let revision = document.move_rows(picture, picture, row(&document, "尾"), true).unwrap().unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(tree.contains("Paragraph 甲\nParagraph 尾\nImage"), "{tree}");
    }

    #[test]
    fn links_and_tables() {
        let chip = Chip { page: false, path: "D:\\x.pdf".into(), id: None };
        let link = BlockType::Link("https://a.b".into(), "站点".into());
        let mut document = Document::parse("甲 **乙**\n\n尾\n".into());
        let revision = document.convert_row(row(&document, "甲 乙"), link.clone()).unwrap();
        after(&mut document, revision);
        assert!(serialize(&document).unwrap().starts_with("[甲 **乙**](https://a.b)\n"));
        let revision = document.add_block(row(&document, "尾"), link).unwrap();
        let (_, caret, _) = after(&mut document, revision);
        assert_eq!(caret, "站点");
        let revision = document.convert_row(row(&document, "尾"), BlockType::Chip(chip)).unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(tree.contains("Paragraph \u{fffc}\nParagraph 尾"), "{tree}");
        let revision = document.convert_row(row(&document, "尾"), BlockType::Table(vec![100, 100, 99])).unwrap();
        let (tree, caret, _) = after(&mut document, revision);
        assert_eq!((tree.matches("Row").count(), tree.matches("Cell(").count(), caret.as_str()), (3, 9, "尾"), "{tree}");
        let same = document.convert_row(row(&document, "尾"), BlockType::Table(Vec::new())).unwrap();
        assert!(same.splices.is_empty());
    }

    #[test]
    fn converting_a_selection_goes_line_by_line() {
        let mut document = Document::parse("- 一\n- 二\n- 三\n\n甲\\\n乙\n\n尾\n".into());
        let selection = Selection {
            anchor: Pos { block: leaf(&document, "甲\n乙"), offset: 1 },
            focus: Pos { block: leaf(&document, "二"), offset: 0 },
        };
        let revision = document.convert_selection(selection, BlockType::Tasks).unwrap();
        let (tree, caret, offset) = after(&mut document, revision);
        assert_eq!((caret.as_str(), offset), ("乙", 3));
        assert_eq!((tree.matches("Bullet").count(), tree.matches("Tasks").count()), (1, 1), "{tree}");
        assert_eq!(tree.matches("Task(false)").count(), 4, "{tree}");
    }

    #[test]
    fn clearing() {
        let mut document = Document::parse("> **甲**\n>\n> - `乙`\n\n```sql\nselect\n```\n\n[a](b) `c`\n".into());
        let revision = document.clear_row(row(&document, "甲")).unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(tree.starts_with("Paragraph 甲⏎乙"), "{tree}");
        let id = leaf(&document, "a c");
        let all = Selection { anchor: Pos { block: id, offset: 0 }, focus: Pos { block: id, offset: 3 } };
        let revision = document.clear_marks(all).unwrap();
        after(&mut document, revision);
        assert_eq!(document.find(id).unwrap().text, Rich::new("a c", Marks::default()));
    }

    #[test]
    fn moving() {
        let mut document = Document::parse("- [x] 一\n- [ ] 二\n\n# 标题\n\n尾\n".into());
        // Into a list it becomes an item, which has to begin with a paragraph.
        let heading = row(&document, "标题");
        let revision = document.move_rows(heading, heading, row(&document, "一"), true).unwrap().unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(tree.contains("Task(false) \n  Paragraph \n  Heading(1) 标题"), "{tree}");
        // Out of it, an item is what it holds.
        let (one, end) = (row(&document, "一"), row(&document, "尾"));
        let revision = document.move_rows(one, one, end, true).unwrap().unwrap();
        let (tree, ..) = after(&mut document, revision);
        assert!(tree.trim_end().ends_with("Paragraph 尾\nParagraph 一"), "{tree}");
        // Onto itself, or something in it.
        assert!(document.move_rows(end, end, end, true).unwrap().is_none());
        // The last item takes its list along.
        let mut document = Document::parse("- 一\n\n尾\n".into());
        let (one, end) = (row(&document, "一"), row(&document, "尾"));
        let revision = document.move_rows(one, one, end, true).unwrap().unwrap();
        assert_eq!(after(&mut document, revision).0.trim_end(), "Paragraph 尾\nParagraph 一");
    }

    #[test]
    fn what_cannot_be_edited_is_never_changed() {
        let source = "甲\n\n<kbd>键</kbd>\n\n- 乙\n\n```\n开着";
        let mut document = Document::parse(source.into());
        let table = document.blocks[1].id;
        for to in TYPES {
            assert!(document.convert_row(table, to.clone()).is_err() && document.clear_row(table).is_err());
        }
        assert!(document.clear_row(table).is_err());
        assert!(document.move_rows(table, table, row(&document, "乙"), true).is_err());
        // Nothing can come after the open code block, and it cannot go before anything.
        let (first, code) = (document.blocks[0].id, document.blocks[3].id);
        assert!(document.move_rows(first, first, code, true).is_err());
        assert!(document.move_rows(code, code, first, false).is_err());
        assert!(document.add_block(code, BlockType::Paragraph).is_err());
        let revision = document.move_rows(table, table, first, false).unwrap().unwrap();
        document.commit(revision, false);
        assert!(serialize(&document).unwrap().starts_with("<kbd>键</kbd>\n"));
        let revision = document.delete_rows(table, table).unwrap();
        document.commit(revision, false);
        assert!(!serialize(&document).unwrap().contains("kbd"));
    }

    #[test]
    fn random_row_edits_can_be_saved_and_undone() {
        for seed in 1..=(12 * rounds() as u64) {
            let mut random = Random(seed * 0x9E37_79B9);
            for source in [SAMPLE, NESTED] {
                let mut document = Document::parse(source.into());
                let opaque = |document: &Document| -> Vec<String> {
                    document.blocks.iter().filter(|b| b.kind == Kind::Opaque).map(|b| b.markup.clone()).collect()
                };
                for round in 0..12 {
                    let ids: Vec<BlockId> = leaves(&document.blocks).iter().map(|b| b.id).collect();
                    let (a, b) = (*random.pick(&ids), *random.pick(&ids));
                    let (row_a, row_b) = (document.row(a).unwrap(), document.row(b).unwrap());
                    let to = random.pick(&types()).clone();
                    let selection = Selection { anchor: Pos { block: a, offset: 0 }, focus: Pos { block: b, offset: 0 } };
                    let choice = random.below(8);
                    let revision = match choice {
                        0 => document.add_block(row_a, to.clone()),
                        1 => document.convert_row(row_a, to.clone()),
                        2 => document.convert_selection(selection, to.clone()),
                        3 => document.clear_row(row_a),
                        4 => document.delete_rows(row_a, row_a),
                        _ => match document.move_rows(row_a, row_a, row_b, random.below(2) == 0) {
                            Ok(Some(revision)) => Ok(revision),
                            Ok(None) => continue,
                            Err(error) => Err(error),
                        },
                    };
                    let Ok(revision) = revision else { continue };
                    let (tree, kept) = (outline(&document.blocks), opaque(&document));
                    document.commit(revision, false);
                    let context = format!("seed {seed} round {round} choice {choice} {to:?}\n{tree}=>\n{}", outline(&document.blocks));
                    for block in document.blocks.iter().filter(|b| b.source.is_none()) {
                        assert!(sound(block), "{context}");
                    }
                    for pos in [document.selection.anchor, document.selection.focus] {
                        assert!(document.find(pos.block).is_some_and(|b| !b.kind.container()), "{context}");
                    }
                    if choice != 4 {
                        let (mut old, mut new) = (kept, opaque(&document));
                        old.sort();
                        new.sort();
                        assert_eq!(old, new, "{context}");
                    }
                    if let Err(error) = serialize(&document) {
                        panic!("{error}: {context}");
                    }
                }
                while document.undo() {}
                assert_eq!(serialize(&document).unwrap(), source, "seed {seed}");
            }
        }
    }
}
