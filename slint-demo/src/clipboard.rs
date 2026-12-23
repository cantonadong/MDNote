//! Copying and pasting, as the old editor did it: prosemirror-view's clipboard, tiptap-markdown's
//! text parser and Editor.svelte's paste handler. Nothing here touches the system's clipboard.

use crate::{
    blocks::{
        Block, BlockId, CHIP, CellAttrs, Chip, Document, Kind, Marks, Nodes, Picture, Pos, ReadOnly, Revision, Rich, Selection, Underline,
        events, leaves, leaves_of, with_element,
    },
    edit::Draft,
    markdown_out::stored,
    tables,
    tiptap_dom::{self, is_space},
};
use ego_tree::NodeRef;
use mdnote_core::{
    linkify::{address, find_links},
    table::Rect,
};
use pulldown_cmark::{Event, html};
use scraper::{ElementRef, Html, Node};
use std::{collections::HashMap, sync::Arc};
use windows::Win32::{
    Foundation::{GlobalFree, HANDLE, HGLOBAL},
    System::{DataExchange, Memory},
};

/// Content cut out of a note. Its blocks have no ids of their own yet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slice {
    pub blocks: Nodes,
    /// Whether the first and the last text are parts of blocks, which join the text they are
    /// pasted into.
    pub open: (bool, bool),
}

/// What copying puts on the clipboard.
pub struct Clip {
    pub text: String,
    pub html: String,
    /// Cells alone, which other programs get as text only, for the old editor.
    pub table: String,
    pub slice: Slice,
}

/// What a paste brings.
#[derive(Debug, PartialEq)]
pub enum Paste {
    Slice(Slice),
    /// The picture files on the clipboard.
    Pictures,
    /// The address or path of a picture.
    Picture(String),
}

/// The parts of `blocks` in `spans`; numbered lists go on from where they are cut with `renumber`.
fn cut(blocks: &[Arc<Block>], spans: &HashMap<BlockId, (usize, usize)>, renumber: bool) -> Nodes {
    let mut out = Vec::new();
    for block in blocks {
        if !block.kind.container() {
            if let Some((from, to)) = spans.get(&block.id) {
                out.push(Arc::new(Block { text: block.text.slice(*from, *to), source: None, ..Block::clone(block) }));
            }
            continue;
        }
        let children = cut(&block.children, spans, renumber);
        if children.is_empty() {
            continue;
        }
        let mut kind = block.kind.clone();
        if let (Kind::Ordered { start, .. }, true) = (&mut kind, renumber) {
            *start += block.children.iter().position(|c| c.id == children[0].id).unwrap_or(0) as u64;
        }
        out.push(Arc::new(Block { kind, children, source: None, ..Block::clone(block) }));
    }
    out
}

/// What a block says as plain text (editor/clipboardText.ts).
fn plain(blocks: &[Arc<Block>], indent: usize) -> String {
    let mut out = Vec::new();
    for block in blocks {
        match &block.kind {
            kind if kind.is_list() => {
                for (i, item) in block.children.iter().enumerate() {
                    let marker = match (kind, &item.kind) {
                        (Kind::Ordered { start, .. }, _) => format!("{}. ", start + i as u64),
                        (_, Kind::Task(true)) => "- [x] ".into(),
                        (_, Kind::Task(false)) => "- [ ] ".into(),
                        _ => "- ".into(),
                    };
                    let next = " ".repeat(indent + marker.len());
                    for (j, child) in item.children.iter().enumerate() {
                        let text = plain(std::slice::from_ref(child), indent + marker.len());
                        out.push(if child.kind.is_list() {
                            text
                        } else {
                            let first = if j == 0 { " ".repeat(indent) + &marker } else { next.clone() };
                            first + &text.replace('\n', &format!("\n{next}"))
                        });
                    }
                }
            }
            Kind::Opaque => {
                let text: String = Html::parse_fragment(&block.markup).root_element().text().collect();
                out.push(text.trim().into());
            }
            Kind::Table { .. } => out.push(tables::tsv(block, |cell| plain(cell, 0))),
            _ if block.kind.container() => out.push(plain(&block.children, indent)),
            _ => out.push(block.text.plain()),
        }
    }
    out.join("\n")
}

/// What a cell shows: names of links to pages and files, but no marks for lists.
fn seen(blocks: &Nodes) -> String {
    let leaf = |b: &&Block| match b.kind {
        Kind::Opaque => Html::parse_fragment(&b.markup).root_element().text().collect(),
        _ => b.text.seen(),
    };
    leaves(blocks).iter().map(|b| leaf(&&***b)).collect::<Vec<String>>().join("\n")
}

/// The format in which the old editor, being a web page, puts whole tables on the clipboard.
const OLD_TABLE: &str = "application/x-mdnote-table";

/// Chromium's list of formats that Windows does not know: sizes, then names and data as UTF-16,
/// each filled up to four bytes.
fn pickle(kind: &str, data: &str) -> Vec<u8> {
    let mut out = 1u32.to_le_bytes().to_vec();
    for text in [kind, data] {
        let units: Vec<u16> = text.encode_utf16().collect();
        out.extend((units.len() as u32).to_le_bytes());
        out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        out.resize(out.len().next_multiple_of(4), 0);
    }
    [&(out.len() as u32).to_le_bytes()[..], &out].concat()
}

fn unpickle(bytes: &[u8], kind: &str) -> Option<String> {
    fn number(rest: &mut &[u8]) -> Option<usize> {
        let (first, more) = rest.split_first_chunk::<4>()?;
        *rest = more;
        Some(u32::from_le_bytes(*first) as usize)
    }
    fn text(rest: &mut &[u8]) -> Option<String> {
        let size = number(rest)?.checked_mul(2)?;
        let units: Vec<u16> = rest.get(..size)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        *rest = rest.get(size.checked_next_multiple_of(4)?..).unwrap_or_default();
        Some(String::from_utf16_lossy(&units))
    }
    let mut rest = bytes;
    number(&mut rest)?;
    for _ in 0..number(&mut rest)? {
        let (name, data) = (text(&mut rest)?, text(&mut rest)?);
        if name == kind {
            return Some(data);
        }
    }
    None
}

fn web_format() -> u32 {
    unsafe { DataExchange::RegisterClipboardFormatW(windows::core::w!("Chromium Web Custom MIME Data Format")) }
}

/// The table that the old editor put on the clipboard, as HTML.
pub fn old_table() -> Option<String> {
    let format = web_format();
    unsafe {
        DataExchange::IsClipboardFormatAvailable(format).ok()?;
        DataExchange::OpenClipboard(None).ok()?;
        let bytes = DataExchange::GetClipboardData(format).ok().and_then(|handle| {
            let memory = HGLOBAL(handle.0);
            let at = Memory::GlobalLock(memory);
            let bytes = (!at.is_null()).then(|| std::slice::from_raw_parts(at as *const u8, Memory::GlobalSize(memory)).to_vec());
            let _ = Memory::GlobalUnlock(memory);
            bytes
        });
        let _ = DataExchange::CloseClipboard();
        unpickle(&bytes?, OLD_TABLE).filter(|html| !html.is_empty())
    }
}

/// Adds a table for the old editor to what was just put on the clipboard.
pub fn add_old_table(html: &str) {
    let bytes = pickle(OLD_TABLE, html);
    unsafe {
        let Ok(memory) = Memory::GlobalAlloc(Memory::GMEM_MOVEABLE, bytes.len()) else { return };
        let at = Memory::GlobalLock(memory) as *mut u8;
        let mut given = false;
        if !at.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            let _ = Memory::GlobalUnlock(memory);
            if DataExchange::OpenClipboard(None).is_ok() {
                given = DataExchange::SetClipboardData(web_format(), Some(HANDLE(memory.0))).is_ok();
                let _ = DataExchange::CloseClipboard();
            }
        }
        if !given {
            let _ = GlobalFree(Some(memory));
        }
    }
}

/// How many levels lie above the text at one end, which is how ProseMirror counts openness.
fn depth(blocks: &[Arc<Block>], last: bool) -> usize {
    match if last { blocks.last() } else { blocks.first() } {
        Some(block) if block.kind.is_text() => 1,
        Some(block) if block.kind.container() => 1 + depth(&block.children, last),
        _ => 0,
    }
}

/// The path up to the outermost table that `a` and `b` are in different cells of.
fn split_table(draft: &Draft, a: &[usize], b: &[usize]) -> Option<usize> {
    let common = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    (1..=common.min(a.len() - 1)).find(|d| {
        matches!(draft.get(&a[..*d]).kind, Kind::Table { .. }) && a.get(..d + 2) != b.get(..d + 2)
    })
}

impl Slice {
    /// Cells copied from a table, to be put into the cells of another.
    fn table(&self) -> Option<&Arc<Block>> {
        self.blocks.first().filter(|b| self.blocks.len() == 1 && matches!(b.kind, Kind::Table { .. }))
    }

    /// Rows and columns, if it is cells.
    pub fn grid_size(&self) -> Option<(usize, usize)> {
        let map = mdnote_core::table::Map::new(&tables::grid(self.table()?));
        Some((map.height, map.width))
    }

    /// Whole blocks without text.
    pub fn of(kinds: Vec<Kind>) -> Self {
        Self { blocks: kinds.into_iter().map(|kind| block(kind, Rich::default(), Vec::new())).collect(), open: (false, false) }
    }

    fn html(&self) -> String {
        let mut html: String = self
            .blocks
            .iter()
            .map(|b| if b.kind == Kind::Opaque { b.markup.clone() } else { stored(b, false, Rich::clone) })
            .collect();
        // Tells both editors how to join the ends.
        let ends = |open: bool, last: bool| if open { depth(&self.blocks, last) } else { 0 };
        let mark = format!(" data-pm-slice=\"{} {} []\"", ends(self.open.0, false), ends(self.open.1, true));
        if let Some(at) = html.find(['>', ' ']).filter(|_| html.starts_with('<')) {
            html.insert_str(at, &mark);
        }
        html
    }
}

impl Document {
    /// The selected content; `None` if there is none.
    pub fn copy(&self, selection: Selection) -> Option<Clip> {
        let span = self.span(selection);
        if let [(block, from, to)] = span.as_slice()
            && block.kind.is_text()
        {
            // Part of one block is just text.
            let text = block.text.slice(*from, *to);
            let slice = Slice { blocks: vec![Arc::new(Block::new(Kind::Paragraph, text, Vec::new()))], open: (true, true) };
            return (from != to).then(|| Clip { text: slice.blocks[0].text.plain(), html: slice.html(), table: String::new(), slice });
        }
        let (first, last) = (span.first()?.0, span.last()?.0);
        let draft = Draft::new(self);
        let (a, b) = (draft.path(first.id).ok()?, draft.path(last.id).ok()?);
        let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count().min(a.len() - 1);
        let common = split_table(&draft, &a, &b).map_or(common, |table| table - 1);
        // Inside a list, the list comes along.
        let listed = (1..=common).any(|d| draft.get(&a[..d]).kind.is_list());
        let holder = if common == 0 || listed { &self.blocks } else { &draft.get(&a[..common]).children };
        let spans = span.iter().map(|(b, from, to)| (b.id, (*from, *to))).collect();
        let open = (first.kind.is_text(), last.kind.is_text());
        Some(self.clip(holder, &spans, open))
    }

    /// Whole rows, from the one to the other: what the block menu copies.
    pub fn copy_rows(&self, first: BlockId, last: BlockId) -> Option<Clip> {
        let ids: Vec<Vec<BlockId>> = [first, last]
            .iter()
            .map(|id| Some(leaves_of(self.find(*id)?).iter().map(|l| l.id).collect()))
            .collect::<Option<_>>()?;
        let selection = Selection {
            anchor: Pos { block: *ids[0].first()?, offset: 0 },
            focus: Pos { block: *ids[1].last()?, offset: usize::MAX },
        };
        let spans = self.span(selection).iter().map(|(b, from, to)| (b.id, (*from, *to))).collect();
        Some(self.clip(&self.blocks, &spans, (false, false)))
    }

    /// A rectangle of a table's cells.
    pub fn copy_cells(&self, table: BlockId, rect: Rect) -> Option<Clip> {
        let old = self.find(table)?;
        let part = self.from_grid(old, tables::grid(old).copy_table(rect)?);
        let slice = Slice { blocks: vec![self.numbered(&part)], open: (false, false) };
        let pictures = leaves_of(&part).iter().any(|l| l.kind.atom());
        let table = slice.html();
        let html = if pictures { table.clone() } else { String::new() };
        Some(Clip { text: tables::tsv(&part, |cell| seen(cell)), html, table, slice })
    }

    fn clip(&self, holder: &[Arc<Block>], spans: &HashMap<BlockId, (usize, usize)>, open: (bool, bool)) -> Clip {
        // Parts of a toggle or of columns are ordinary blocks elsewhere.
        let free = |blocks: Nodes| -> Nodes {
            let part = |b: Arc<Block>| match b.kind {
                Kind::Column => b.children.clone(),
                Kind::Summary => vec![block(Kind::Paragraph, b.text.clone(), Vec::new())],
                _ => vec![b],
            };
            blocks.into_iter().flat_map(part).collect()
        };
        let slice = Slice { blocks: free(cut(holder, spans, false)), open };
        // Chat programs would squeeze an HTML table into their input; a table alone goes out as
        // text, unless there are pictures in it.
        let alone = slice.table().is_some_and(|t| !leaves_of(t).iter().any(|l| l.kind.atom()));
        let (html, table) = if alone { (String::new(), slice.html()) } else { (slice.html(), String::new()) };
        Clip { text: plain(&free(cut(holder, spans, true)), 0), html, table, slice }
    }

    /// The blocks of `slice`, for this document.
    fn fresh(&self, slice: &Slice) -> Nodes {
        let mut nodes: Nodes = Vec::new();
        for block in &slice.blocks {
            if block.kind == Kind::Opaque {
                nodes.extend(parse_html(&block.markup).blocks.iter().map(|b| self.numbered(b)));
            } else {
                nodes.push(self.numbered(block));
            }
        }
        nodes
    }

    fn cells_of(&self, slice: &Slice) -> Option<tables::Grid> {
        let mut source = tables::grid(&self.numbered(slice.table()?));
        self.with_content(|content| source.fix_tables(content));
        Some(source)
    }

    /// Fills a rectangle of cells with cells, or each of them with something else.
    pub fn paste_cells(&self, table: BlockId, rect: Rect, slice: &Slice) -> Result<Option<Revision>, ReadOnly> {
        let source = self.cells_of(slice).unwrap_or_else(|| {
            let cell = mdnote_core::table::Cell { content: self.fresh(slice), ..Default::default() };
            tables::Grid { rows: vec![vec![cell]], ..Default::default() }
        });
        let at = (rect.top, rect.left);
        self.change_table(table, |grid, content| (grid.paste_selection(rect, &source, content), Some(at)))
    }

    /// Replaces the selection with `slice`.
    pub fn paste(&self, selection: Selection, slice: &Slice) -> Result<Revision, ReadOnly> {
        let mut nodes = self.fresh(slice);
        if nodes.is_empty() {
            return Ok(self.unchanged(selection));
        }
        // Cells go into cells.
        if let Some((table, rect)) = self.cell_rect(selection.focus.block)
            && let Some(source) = self.cells_of(slice)
        {
            let at = (rect.top, rect.left);
            let done = self.change_table(table, |grid, content| (grid.paste(at, &source, content), Some(at)))?;
            return done.ok_or(ReadOnly);
        }
        // An address pasted over text links it.
        if !selection.collapsed()
            && let Some(href) = address(&nodes.iter().map(|b| leaves_of(b).iter().map(|l| l.text.text()).collect::<String>()).collect::<String>())
            && let Ok(selected) = self.selected(selection)
            && selected.iter().any(|(id, ..)| self.find(*id).is_some_and(|b| !matches!(b.kind, Kind::Code(_))))
        {
            return self.format(selection, &|marks| marks.link = Some(vec![("href".into(), href.clone())]));
        }
        let mut draft = Draft::new(self);
        let caret = draft.make_room(selection)?;
        let path = draft.path(caret.block)?;
        let (index, parent) = (path[path.len() - 1], path[..path.len() - 1].to_vec());
        let target = draft.get(&path).clone();
        let single = nodes.len() == 1 && nodes[0].kind.is_text() && slice.open == (true, true);
        let first_in_item = index == 0 && draft.container(&parent).is_some_and(Kind::is_item);
        // Pictures have no place in code: they part it, or go beside it.
        if matches!(target.kind, Kind::Code(_)) && nodes.iter().all(|n| n.kind.atom()) {
            let head = target.text.slice(0, caret.offset);
            let tail = target.text.slice(caret.offset, target.text.len());
            let last = Pos { block: nodes[nodes.len() - 1].id, offset: 0 };
            let mut at = path.clone();
            if !head.is_empty() || tail.is_empty() {
                *at.last_mut().unwrap() += 1;
                if !tail.is_empty() {
                    draft.edit(&path).text = head;
                    nodes.push(draft.block(target.kind.clone(), tail, Vec::new()));
                }
            }
            draft.insert(&at, nodes);
            return self.allowed(draft.caret(last));
        }
        let into_text = matches!(target.kind, Kind::Code(_) | Kind::Summary);
        let as_it_is = !target.text.is_empty() || first_in_item || matches!(nodes[0].kind, Kind::Paragraph);
        if into_text || (single && as_it_is) {
            let mut text = Rich::default();
            for (i, leaf) in leaves(&nodes).iter().enumerate() {
                if i > 0 {
                    text.push("\n", &Marks::default());
                }
                text.append(&leaf.text);
            }
            if matches!(target.kind, Kind::Code(_)) {
                text = Rich::new(&text.plain(), Marks::default());
            }
            draft.type_text(caret, &text)?;
            return Ok(draft.caret(Pos { offset: caret.offset + text.len(), ..caret }));
        }
        let head = target.text.slice(0, caret.offset);
        let tail = target.text.slice(caret.offset, target.text.len());
        let end = |nodes: &[Arc<Block>]| leaves(nodes).last().map(|l| Pos { block: l.id, offset: l.text.len() });

        // A list pasted into a list item goes on with that list.
        if slice.open.0 && nodes[0].kind.is_list() && draft.container(&parent).is_some_and(Kind::is_item) {
            let kind = draft.get(&parent).kind.clone();
            let mut items = nodes.remove(0).children.clone();
            for item in items.iter_mut().filter(|item| (item.kind == Kind::Item) != (kind == Kind::Item)) {
                Arc::make_mut(item).kind = kind.split();
            }
            let first = Arc::unwrap_or_clone(items.remove(0));
            let mut children = first.children.clone();
            let mut start = head.clone();
            if children[0].kind.is_text() {
                start.append(&children.remove(0).text);
            }
            if head.is_empty() && first_in_item {
                draft.edit(&parent).kind = first.kind.clone();
            }
            draft.edit(&path).text = start.clone();
            let rest = draft.edit(&parent).children.split_off(index + 1);
            draft.edit(&parent).children.extend(children);
            let mut to = parent.clone();
            *to.last_mut().unwrap() += 1;
            let count = items.len();
            draft.insert(&to, items);
            *to.last_mut().unwrap() += count;
            *to.last_mut().unwrap() -= 1;
            let last = draft.edit(&to);
            last.children.extend(nodes);
            let caret = end(&last.children).ok_or(ReadOnly)?;
            let path = draft.path(caret.block)?;
            if draft.get(&path).kind.is_text() {
                draft.edit(&path).append(&tail);
            } else if !tail.is_empty() {
                let block = draft.paragraph(tail);
                draft.edit(&to).children.push(block);
            }
            draft.edit(&to).children.extend(rest);
            return self.allowed(draft.caret(caret));
        }

        let mut at = path.clone();
        let (mut before, mut tail) = (None, Some(tail).filter(|t| !t.is_empty()));
        if target.text.is_empty() && !first_in_item {
            draft.remove(&path);
        } else if slice.open.0 && joins(&nodes) {
            let mut start = head;
            start.append(&take_first(&mut nodes));
            before = Some(Pos { block: target.id, offset: start.len() });
            draft.edit(&path).text = start;
            at[parent.len()] += 1;
        } else if head.is_empty() && !first_in_item {
            // In front of the text, which stays as it is.
            tail = None;
        } else {
            draft.edit(&path).text = head;
            at[parent.len()] += 1;
        }
        let caret = end(&nodes).or(before).ok_or(ReadOnly)?;
        if let Some(tail) = tail {
            let open = nodes.is_empty() || (slice.open.1 && joins_at_end(&nodes));
            if !open {
                nodes.push(draft.paragraph(tail));
                draft.insert(&at, nodes);
                return self.allowed(draft.caret(caret));
            }
            draft.insert(&at, nodes);
            let path = draft.path(caret.block)?;
            draft.edit(&path).append(&tail);
        } else {
            draft.insert(&at, nodes);
        }
        self.allowed(draft.caret(caret))
    }
}

/// Whether the text at the start can leave its blocks to join other text.
fn joins(blocks: &[Arc<Block>]) -> bool {
    let Some(first) = blocks.first() else { return false };
    let through = first.kind.is_list() || first.kind.is_item() || first.kind == Kind::Quote;
    first.kind.is_text() || (through && joins(&first.children))
}

fn joins_at_end(blocks: &[Arc<Block>]) -> bool {
    let Some(last) = blocks.last() else { return false };
    let through = last.kind.is_list() || last.kind.is_item() || last.kind == Kind::Quote;
    last.kind.is_text() || (through && joins_at_end(&last.children))
}

/// Takes out the first text, and the containers this empties.
fn take_first(blocks: &mut Nodes) -> Rich {
    let first = Arc::make_mut(&mut blocks[0]);
    let text = if first.kind.is_text() { std::mem::take(&mut first.text) } else { take_first(&mut first.children) };
    if first.children.is_empty() {
        blocks.remove(0);
    }
    text
}

/// Reads HTML from anywhere. What it does not know, it reads for its content.
struct Reader {
    /// Spaces and line breaks in the text mean what they say.
    keep: bool,
    out: Nodes,
    line: Rich,
}

/// CSS declarations of an element's `style`.
fn style<'a>(element: ElementRef<'a>, name: &str) -> Option<&'a str> {
    element.value().attr("style")?.split(';').filter_map(|d| d.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// Schemes a link may have (@tiptap/extension-link's isAllowedUri).
fn harmless(href: &str) -> bool {
    let href: String = href.chars().filter(|c| !c.is_whitespace() && !c.is_control()).collect();
    match href.split_once(':') {
        Some((scheme, _)) if scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) => {
            ["http", "https", "ftp", "ftps", "mailto", "tel", "callto", "sms", "cid", "xmpp"]
                .contains(&scheme.to_ascii_lowercase().as_str())
        }
        _ => true,
    }
}

fn marks_in(marks: &Marks, element: ElementRef<'_>) -> Marks {
    let value = element.value();
    let attr = |name: &str| value.attr(name);
    if value.name() == "a" {
        let mut marks = marks.clone();
        if let Some(href) = attr("href").filter(|h| harmless(h) && attr("data-type").is_none()) {
            let title = attr("title").map(|t| ("title".into(), t.into()));
            marks.link = Some([("href".to_owned(), href.to_owned())].into_iter().chain(title).collect());
        }
        if let Some(color) = style(element, "color").filter(|c| !c.is_empty() && *c != "inherit") {
            marks.color = Some(color.into());
        }
        return marks;
    }
    if let Some(marks) = with_element(marks, element) {
        return if marks.code { Marks { code: true, ..Marks::default() } } else { marks };
    }
    let mut marks = marks.clone();
    match value.name() {
        "strong" | "b" => marks.bold = true,
        "em" | "i" => marks.italic = true,
        "s" | "del" | "strike" => marks.strike = true,
        "u" if attr("data-wavy").is_some() => marks.underline = Some(Underline::Wavy),
        "u" => marks.underline = Some(Underline::Solid),
        "code" => return Marks { code: true, ..Marks::default() },
        "mark" => {
            let color = attr("data-color").or(style(element, "background-color")).unwrap_or("");
            marks.highlight = Some(color.into());
        }
        _ => {}
    }
    match style(element, "font-weight") {
        Some("normal" | "400") => marks.bold = false,
        Some("bold" | "bolder") => marks.bold = true,
        Some(weight) if weight.parse::<u32>().is_ok_and(|w| (500..1000).contains(&w)) => marks.bold = true,
        _ => {}
    }
    match style(element, "font-style") {
        Some("italic") => marks.italic = true,
        Some("normal") => marks.italic = false,
        _ => {}
    }
    let line = style(element, "text-decoration").or(style(element, "text-decoration-line")).unwrap_or("");
    marks.strike |= line.contains("line-through");
    if line.contains("underline") {
        marks.underline.get_or_insert(Underline::Solid);
    }
    if let Some(color) = style(element, "color").filter(|c| !c.is_empty() && *c != "inherit") {
        marks.color = Some(color.into());
    }
    if let Some(color) = attr("data-underline-color").or(style(element, "text-decoration-color")) {
        marks.underline_color = Some(color.into()).filter(|c: &String| !c.is_empty() && !c.starts_with("var("));
    }
    marks
}

fn block(kind: Kind, text: Rich, children: Nodes) -> Arc<Block> {
    Arc::new(Block::new(kind, text, children))
}

fn elements<'a>(parent: ElementRef<'a>) -> impl Iterator<Item = ElementRef<'a>> + use<'a> {
    parent.children().filter_map(ElementRef::wrap)
}

impl Reader {
    fn new(keep: bool) -> Self {
        Self { keep, out: Vec::new(), line: Rich::default() }
    }

    /// The blocks inside `element`.
    fn inside<'a>(&self, nodes: &mut dyn Iterator<Item = NodeRef<'a, Node>>, marks: &Marks) -> Nodes {
        let mut inner = Self::new(self.keep);
        nodes.for_each(|node| inner.node(node, marks));
        inner.flush();
        inner.out
    }

    /// Ends a run of text between blocks.
    fn flush(&mut self) -> bool {
        let mut line = std::mem::take(&mut self.line);
        let len = line.len() - usize::from(line.text().ends_with(if self.keep { &['\n'][..] } else { &['\n', ' '] }));
        line = line.slice(0, len);
        let some = !line.is_empty();
        if some {
            self.out.push(block(Kind::Paragraph, line, Vec::new()));
        }
        some
    }

    fn text(&mut self, node: NodeRef<'_, Node>, text: &str, marks: &Marks) {
        if self.line.is_empty() && text.chars().all(is_space) {
            return;
        }
        if self.keep {
            let text = text.replace("\r\n", "\n");
            let after = node.prev_sibling().is_some_and(|n| n.value().is_element());
            self.line.push(if after { text.strip_prefix('\n').unwrap_or(&text) } else { &text }, marks);
            return;
        }
        let mut strip = self.line.0.last().is_none_or(|(t, _)| t.ends_with(is_space));
        let mut out = String::new();
        for c in text.chars() {
            let space = is_space(c);
            if !(space && strip) {
                out.push(if space { ' ' } else { c });
            }
            strip = space;
        }
        self.line.push(&out, marks);
    }

    fn node(&mut self, node: NodeRef<'_, Node>, marks: &Marks) {
        if let Node::Text(text) = node.value() {
            return self.text(node, text, marks);
        }
        let Some(element) = ElementRef::wrap(node) else { return };
        let attr = |name: &str| element.value().attr(name);
        let kind = attr("data-type");
        if let Some(chip) = Chip::read(element) {
            let marks = Marks { chip: Some(Arc::new(chip)), code: false, link: None, ..marks.clone() };
            return self.line.push(&CHIP.to_string(), &marks);
        }
        let marks = &marks_in(marks, element);
        // A block between runs of text.
        let holder = |reader: &mut Self, kind: Kind| {
            let mut children = reader.inside(&mut element.children(), marks);
            if children.is_empty() {
                children.push(block(Kind::Paragraph, Rich::default(), Vec::new()));
            }
            reader.flush();
            reader.out.push(block(kind, Rich::default(), children));
        };
        match element.value().name() {
            "head" | "script" | "style" | "title" | "noscript" | "object" | "template" | "input" | "meta" | "link" => {}
            "br" => {
                const INLINE: &[&str] = &[
                    "a", "abbr", "acronym", "b", "cite", "code", "del", "em", "i", "ins", "kbd", "label", "output",
                    "q", "ruby", "s", "samp", "span", "strong", "sub", "sup", "time", "u", "tt", "var",
                ];
                let inline = node.parent().and_then(ElementRef::wrap).is_some_and(|p| INLINE.contains(&p.value().name()));
                if node.next_sibling().is_some() || inline {
                    self.line.push("\n", marks);
                }
            }
            "p" => {
                self.flush();
                let before = self.out.len();
                element.children().for_each(|n| self.node(n, marks));
                if !self.flush() && self.out.len() == before {
                    self.out.push(block(Kind::Paragraph, Rich::default(), Vec::new()));
                }
            }
            name @ ("h1" | "h2" | "h3" | "h4" | "h5" | "h6") => {
                let mut text = Rich::default();
                let inside = self.inside(&mut element.children(), marks);
                for leaf in leaves(&inside) {
                    text.append(&leaf.text);
                }
                self.flush();
                self.out.push(block(Kind::Heading(name.as_bytes()[1] - b'0'), text, Vec::new()));
            }
            "pre" => {
                let code = elements(element).find(|e| e.value().name() == "code");
                let language = code.and_then(|c| c.value().classes().find_map(|c| c.strip_prefix("language-")));
                let mut text = String::new();
                for node in element.descendants() {
                    match node.value() {
                        Node::Text(t) => text.push_str(&t.replace("\r\n", "\n")),
                        Node::Element(e) if e.name() == "br" => text.push('\n'),
                        _ => {}
                    }
                }
                let text = text.strip_suffix('\n').unwrap_or(&text);
                self.flush();
                let kind = Kind::Code(language.map(String::from));
                self.out.push(block(kind, Rich::new(text, Marks::default()), Vec::new()));
            }
            name @ ("ul" | "ol") => {
                self.flush();
                let mut items: Nodes = Vec::new();
                for child in elements(element) {
                    match child.value().name() {
                        "li" => items.push(self.item(child, marks)),
                        // Some programs put a sublist next to the item it belongs to.
                        "ul" | "ol" => {
                            let list = self.inside(&mut std::iter::once(*child), marks);
                            match items.last_mut() {
                                Some(item) => Arc::make_mut(item).children.extend(list),
                                None => items.extend(list.iter().flat_map(|l| l.children.iter().cloned())),
                            }
                        }
                        _ => {}
                    }
                }
                if items.is_empty() {
                    return;
                }
                let tight = attr("data-tight") == Some("true")
                    || !element.descendants().filter_map(ElementRef::wrap).any(|e| e.value().name() == "p");
                let start = attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                // One checkbox makes it a task list.
                let tasks = kind == Some("taskList") || items.iter().any(|i| i.kind != Kind::Item);
                if tasks {
                    for item in items.iter_mut().filter(|i| i.kind == Kind::Item) {
                        Arc::make_mut(item).kind = Kind::Task(false);
                    }
                }
                let kind = match name {
                    _ if tasks => Kind::Tasks,
                    "ol" => Kind::Ordered { start, tight },
                    _ => Kind::Bullet { tight },
                };
                self.out.push(block(kind, Rich::default(), items));
            }
            "li" => {
                self.flush();
                let item = self.item(element, marks);
                let list = if item.kind == Kind::Item { Kind::Bullet { tight: true } } else { Kind::Tasks };
                self.out.push(block(list, Rich::default(), vec![item]));
            }
            "blockquote" => holder(self, Kind::Quote),
            "aside" => {
                holder(self, Kind::Callout);
                if let Some(callout) = self.out.last_mut() {
                    without_bulb(&mut Arc::make_mut(callout).children);
                }
            }
            "div" if kind == Some("callout") => holder(self, Kind::Callout),
            "div" if kind == Some("columns") => {
                let mut columns = self.inside(&mut element.children(), marks);
                self.flush();
                if columns.is_empty() || columns.iter().any(|c| c.kind != Kind::Column) {
                    self.out.append(&mut columns);
                } else {
                    let count = attr("data-count").and_then(|c| c.parse().ok()).filter(|c| *c > 0).unwrap_or(2);
                    self.out.push(block(Kind::Columns(count), Rich::default(), columns));
                }
            }
            "div" if kind == Some("column") => holder(self, Kind::Column),
            "details" => {
                self.flush();
                let mut title = Rich::default();
                if let Some(summary) = elements(element).find(|e| e.value().name() == "summary") {
                    let inside = self.inside(&mut summary.children(), marks);
                    leaves(&inside).iter().for_each(|l| title.append(&l.text));
                }
                let body = self.inside(
                    &mut element.children().filter(|n| {
                        ElementRef::wrap(*n).is_none_or(|e| e.value().name() != "summary")
                    }),
                    marks,
                );
                let children = std::iter::once(block(Kind::Summary, title, Vec::new())).chain(body).collect();
                self.out.push(block(Kind::Toggle(attr("open").is_some()), Rich::default(), children));
            }
            "hr" => {
                self.flush();
                self.out.push(block(Kind::Rule, Rich::default(), Vec::new()));
            }
            name @ ("figure" | "img") if name == "img" || kind == Some("mdnote-image") => {
                let src = attr("data-src").or(attr("src")).unwrap_or("");
                if !src.is_empty() {
                    self.flush();
                    let picture = Picture {
                        src: src.into(),
                        alt: attr("alt").unwrap_or("").into(),
                        centered: attr("data-centered") == Some("true"),
                        width: attr("data-width-percent").and_then(|w| w.parse().ok()).filter(|w| *w > 0.).unwrap_or(100.),
                    };
                    self.out.push(block(Kind::Image(picture), Rich::default(), Vec::new()));
                }
            }
            "table" => {
                self.flush();
                let rows = tiptap_dom::rows(element).into_iter().map(|row| {
                    let cells = elements(row).filter(|c| matches!(c.value().name(), "td" | "th"));
                    let cell = |cell: ElementRef<'_>| {
                        let number = |name: &str| cell.value().attr(name).and_then(|n| n.trim().parse().ok());
                        let widths = cell.value().attr("colwidth");
                        let align = style(cell, "text-align").or(cell.value().attr("align"));
                        let attrs = CellAttrs {
                            header: cell.value().name() == "th",
                            colspan: number("colspan").unwrap_or(1).clamp(1, 1000),
                            rowspan: number("rowspan").unwrap_or(1).clamp(1, 1000),
                            widths: widths.and_then(|w| w.split(',').map(|w| w.trim().parse().ok()).collect()),
                            align: align.filter(|a| matches!(*a, "left" | "center" | "right")).map(String::from),
                        };
                        (attrs, self.inside(&mut cell.children(), &marks_in(marks, cell)))
                    };
                    cells.map(cell).collect()
                });
                let set = |name: &str| attr(name) == Some("true");
                let kind = Kind::Table {
                    header_row: set("data-show-header-row"),
                    header_column: set("data-show-header-column"),
                    index: set("data-show-index-column"),
                };
                self.out.extend(table(kind, rows.collect()));
            }
            "address" | "article" | "canvas" | "dd" | "div" | "dl" | "dt" | "fieldset" | "figcaption" | "figure"
            | "footer" | "form" | "header" | "hgroup" | "main" | "nav" | "output" | "section" | "summary" | "tr" => {
                self.flush();
                element.children().for_each(|n| self.node(n, marks));
                self.flush();
            }
            _ => element.children().for_each(|n| self.node(n, marks)),
        }
    }

    fn item(&self, li: ElementRef<'_>, marks: &Marks) -> Arc<Block> {
        let marks = &marks_in(marks, li);
        let checkbox = li
            .descendants()
            .filter_map(ElementRef::wrap)
            .take_while(|e| !matches!(e.value().name(), "ul" | "ol"))
            .find(|e| e.value().name() == "input" && e.value().attr("type") == Some("checkbox"));
        let own = li.value().attr("data-type") == Some("taskItem");
        let kind = match (own.then(|| li.value().attr("data-checked")), checkbox) {
            (Some(checked), _) => Kind::Task(checked == Some("true")),
            (_, Some(input)) => Kind::Task(input.value().attr("checked").is_some()),
            _ => Kind::Item,
        };
        let label = |n: &NodeRef<'_, Node>| ElementRef::wrap(*n).is_some_and(|e| e.value().name() == "label");
        let children = self.inside(&mut li.children().filter(|n| !own || !label(n)), marks);
        let children = if children.is_empty() { vec![block(Kind::Paragraph, Rich::default(), Vec::new())] } else { children };
        block(kind, Rich::default(), children)
    }
}

/// Notion's callouts begin with an icon, which may be in a line of its own.
fn without_bulb(blocks: &mut Nodes) {
    fn strip(blocks: &mut Nodes) -> bool {
        for block in blocks {
            let text = block.text.text();
            if text.trim().is_empty() {
                if strip(&mut Arc::make_mut(block).children) {
                    return true;
                }
                continue;
            }
            let start = text.len() - text.trim_start().len();
            if let Some(rest) = text[start..].strip_prefix('💡') {
                let block = Arc::make_mut(block);
                let mut kept = block.text.slice(0, start);
                kept.append(&block.text.slice(text.len() - rest.trim_start().len(), text.len()));
                block.text = kept;
            }
            return true;
        }
        false
    }
    strip(blocks);
    if blocks.len() > 1 && blocks[0].kind == Kind::Paragraph && blocks[0].text.text().trim().is_empty() {
        blocks.remove(0);
    }
}

/// `None` if it has no cells.
fn table(kind: Kind, rows: Vec<Vec<(CellAttrs, Nodes)>>) -> Option<Arc<Block>> {
    let cell = |(attrs, mut content): (CellAttrs, Nodes)| {
        if content.is_empty() {
            content.push(block(Kind::Paragraph, Rich::default(), Vec::new()));
        }
        block(Kind::Cell(attrs), Rich::default(), content)
    };
    let row = |row: Vec<_>| block(Kind::Row, Rich::default(), row.into_iter().map(cell).collect());
    let rows: Nodes = rows.into_iter().map(row).collect();
    rows.iter().any(|r| !r.children.is_empty()).then(|| block(kind, Rich::default(), rows))
}

/// Links the addresses in pasted text.
fn link(blocks: &mut Nodes) {
    for child in blocks.iter_mut().map(Arc::make_mut) {
        link(&mut child.children);
        if !child.kind.is_text() || matches!(child.kind, Kind::Code(_)) {
            continue;
        }
        for (range, href) in find_links(&child.text.text()) {
            let mut linked = child.text.slice(0, range.start);
            for (part, mut marks) in child.text.slice(range.start, range.end).0 {
                if !marks.code && marks.link.is_none() {
                    marks.link = Some(vec![("href".into(), href.clone())]);
                }
                linked.push(&part, &marks);
            }
            linked.append(&child.text.slice(range.end, child.text.len()));
            child.text = linked;
        }
    }
}

fn read(html: &str, keep: bool) -> Nodes {
    let page = Html::parse_document(html);
    let mut reader = Reader::new(keep);
    reader.node(*page.root_element(), &Marks::default());
    reader.flush();
    link(&mut reader.out);
    reader.out
}

pub fn parse_html(html: &str) -> Slice {
    // Both editors say how the ends join; other programs' ends always do.
    let own = html.find("data-pm-slice=\"").map(|at| &html[at + 15..]);
    let mut depths = own.unwrap_or("").split(' ').map(|d| d != "0");
    let open = (depths.next().unwrap_or(true), own.is_none() || depths.next().unwrap_or(true));
    Slice { blocks: read(html, own.is_some()), open }
}

/// Text from elsewhere is Markdown, but its line breaks and spaces stay.
pub fn parse_text(text: &str) -> Slice {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut markup = String::new();
    let events = events(&text).map(|(event, _)| if event == Event::SoftBreak { Event::HardBreak } else { event });
    html::push_html(&mut markup, events);
    let mut blocks = read(&markup, true);
    if let [only] = blocks.as_mut_slice()
        && only.kind == Kind::Paragraph
    {
        // The spaces around a single line are part of it.
        let space = |text: &str| text.chars().filter(|c| *c != '\n').collect::<String>();
        let mut whole = Rich::new(&space(&text[..text.len() - text.trim_start().len()]), Marks::default());
        whole.append(&only.text);
        whole.push(&space(&text[text.trim_end().len()..]), &Marks::default());
        Arc::make_mut(only).text = whole;
    } else if blocks.is_empty() && !text.is_empty() {
        blocks.push(block(Kind::Paragraph, Rich::new(&text, Marks::default()), Vec::new()));
    }
    Slice { blocks, open: (true, true) }
}

/// Text without any meaning of its own (Ctrl+Shift+V): a paragraph for each line.
pub fn parse_plain(text: &str, marks: &Marks) -> Slice {
    let text = text.replace('\r', "\n");
    let mut lines: Vec<&str> = text.split('\n').collect();
    let (first, last) = (lines[0], lines[lines.len() - 1]);
    let several = lines.len() > 1;
    lines.retain(|line| !line.is_empty());
    if several && first.is_empty() {
        lines.insert(0, "");
    }
    if several && last.is_empty() {
        lines.push("");
    }
    let blocks = lines.iter().map(|l| block(Kind::Paragraph, Rich::new(l, marks.clone()), Vec::new())).collect();
    Slice { blocks, open: (true, true) }
}

pub fn is_picture_path(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap().to_ascii_lowercase();
    [".apng", ".avif", ".bmp", ".gif", ".jpg", ".jpeg", ".png", ".svg", ".webp"].iter().any(|e| path.ends_with(e))
}

/// What to do with the formats on the clipboard; `pictures` is whether there are picture files.
pub fn choose(text: &str, html: &str, pictures: bool, plain: bool, marks: &Marks) -> Paste {
    let trimmed = text.trim();
    // A callout copied from Notion.
    if trimmed.len() > 13
        && trimmed.get(..6).is_some_and(|t| t.eq_ignore_ascii_case("<aside"))
        && trimmed.get(trimmed.len() - 8..).is_some_and(|t| t.eq_ignore_ascii_case("</aside>"))
        && let Some(start) = trimmed.find('>').filter(|i| *i + 8 < trimmed.len())
    {
        let inside = trimmed[start + 1..trimmed.len() - 8].trim();
        let mut children = parse_text(inside.strip_prefix('💡').unwrap_or(inside).trim_start()).blocks;
        if children.is_empty() {
            children.push(block(Kind::Paragraph, Rich::default(), Vec::new()));
        }
        return Paste::Slice(Slice { blocks: vec![block(Kind::Callout, Rich::default(), children)], open: (false, false) });
    }
    let html = if plain { "" } else { html };
    // Spreadsheets also offer a picture of the cells.
    if html.to_ascii_lowercase().contains("<table") {
        return Paste::Slice(parse_html(html));
    }
    if text.contains('\t') {
        let lines = text.replace("\r\n", "\n").replace('\r', "\n");
        let rows = lines.strip_suffix('\n').unwrap_or(&lines).split('\n').enumerate().map(|(i, line)| {
            let cell = |t: &str| {
                let attrs = CellAttrs { header: i == 0, colspan: 1, rowspan: 1, widths: None, align: None };
                (attrs, vec![block(Kind::Paragraph, Rich::new(t.trim(), Marks::default()), Vec::new())])
            };
            line.split('\t').map(cell).collect()
        });
        let kind = Kind::Table { header_row: false, header_column: false, index: false };
        let blocks = table(kind, rows.collect()).into_iter().collect();
        return Paste::Slice(Slice { blocks, open: (false, false) });
    }
    if pictures {
        return Paste::Pictures;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:image/") || (is_picture_path(trimmed) && !trimmed.contains('\n')) {
        return Paste::Picture(trimmed.into());
    }
    Paste::Slice(match (plain, html.is_empty()) {
        (true, _) => parse_plain(text, marks),
        (_, true) => parse_text(text),
        _ => parse_html(html),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        edit::sound,
        markdown_out::serialize,
        tests::{NESTED, Random, SAMPLE, outline, rounds},
    };

    /// `⟦` and `⟧` mark the selection.
    fn marked(source: &str) -> Document {
        let plain = Document::parse(source.into());
        let find = |mark: char| {
            leaves(&plain.blocks).iter().enumerate().find_map(|(i, b)| Some((i, b.text.text().find(mark)?)))
        };
        let (a, b) = (find('⟦').unwrap(), find('⟧').unwrap());
        let mut document = Document::parse(source.replace(['⟦', '⟧'], ""));
        let ids: Vec<BlockId> = leaves(&document.blocks).iter().map(|b| b.id).collect();
        let end = if a.0 == b.0 && a != b { b.1 - '⟦'.len_utf8() } else { b.1 };
        document.selection =
            Selection { anchor: Pos { block: ids[a.0], offset: a.1 }, focus: Pos { block: ids[b.0], offset: end } };
        document
    }

    fn pasted(source: &str, slice: &Slice) -> String {
        // An empty paragraph cannot be written in the source.
        let mut document = if source.contains('|') { Document::parse(source.into()) } else { marked(source) };
        if source.contains('|') {
            let (id, at) = leaves(&document.blocks).iter().find_map(|b| Some((b.id, b.text.text().find('|')?))).unwrap();
            let mark = Selection { anchor: Pos { block: id, offset: at }, focus: Pos { block: id, offset: at + 1 } };
            document.commit(document.replace_rich(mark, &[Rich::default()]).unwrap(), false);
        }
        let revision = document.paste(document.selection, slice).unwrap();
        document.commit(revision, false);
        assert!(document.blocks.iter().all(|b| sound(b)), "{}", outline(&document.blocks));
        serialize(&document).unwrap().trim_end().into()
    }

    fn copied(source: &str) -> Clip {
        let document = marked(source);
        document.copy(document.selection).unwrap()
    }

    #[test]
    fn blocks_pass_their_own_style_on() {
        let red = pasted("|", &parse_html("<p style=\"color: red\">重要</p>"));
        assert!(red.contains("color: red") && red.contains("重要"), "{red}");
        let items = pasted("|", &parse_html("<ul><li style=\"font-weight: bold\">一</li><li>二</li></ul>"));
        assert_eq!(items, "- **一**\n- 二");
    }

    #[test]
    fn tables_for_and_from_the_old_editor() {
        for html in ["<table><tr><td>甲</td></tr></table>", "ab", ""] {
            let bytes = pickle(OLD_TABLE, html);
            assert_eq!(bytes.len() % 4, 0);
            assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize, bytes.len() - 4);
            assert_eq!(unpickle(&bytes, OLD_TABLE).as_deref(), Some(html));
            assert_eq!(unpickle(&bytes, "text/x"), None);
            // Whatever is there, it is not read past its end.
            (0..bytes.len()).for_each(|n| drop(unpickle(&bytes[..n], OLD_TABLE)));
        }
        assert_eq!(unpickle(&[0xff; 40], OLD_TABLE), None);
        let chip = r##"<a data-path="D:\甲.md" data-type="page-link" href="#" class="link-chip" title="D:\甲.md"><span class="link-chip-icon">📄</span>甲</a>"##;
        let document = Document::parse(format!("| a | b |\n| --- | --- |\n| {chip} | 2 |\n"));
        let clip = document.copy_cells(document.blocks[0].id, Rect { top: 1, left: 0, bottom: 2, right: 2 }).unwrap();
        assert_eq!(clip.text, "📄甲\t2");
        assert!(clip.html.is_empty() && clip.table.contains("<table"));
        assert!(parse_html(&clip.table).table().is_some());
    }

    #[test]
    fn what_other_programs_mark_differently() {
        for html in ["<aside><p>💡 内容</p></aside>", "<aside><div>💡</div><p>内容</p></aside>", "<aside><p>内容</p></aside>"] {
            let slice = parse_html(html);
            assert_eq!(slice.blocks[0].kind, Kind::Callout);
            let text: Vec<String> = leaves(&slice.blocks).iter().map(|l| l.text.text()).collect();
            assert_eq!(text, ["内容"], "{html}");
        }
        let marks = |html: &str| leaves(&parse_html(html).blocks)[0].text.0[0].1.clone();
        assert_eq!(marks("<p><u data-wavy=\"\">示例</u></p>").underline, Some(Underline::Wavy));
        let link = marks("<p><a href=\"https://a.b\" style=\"color: red\">示例</a></p>");
        assert!(link.link.is_some() && link.color.as_deref() == Some("red"));
    }

    #[test]
    fn pictures_go_together_and_beside_code() {
        let picture = |src: &str| Kind::Image(Picture { src: src.into(), alt: String::new(), centered: false, width: 100. });
        let two = Slice::of(vec![picture("Images/a.png"), picture("Images/b.png")]);
        let both = pasted("甲|乙", &two);
        assert!(both.starts_with("甲") && both.ends_with("乙") && both.contains("a.png") && both.contains("b.png"), "{both}");
        let one = Slice::of(vec![picture("Images/a.png")]);
        let code = pasted("```sql\nab|cd\n```", &one);
        assert!(code.starts_with("```sql\nab\n```") && code.contains("a.png") && code.ends_with("```sql\ncd\n```"), "{code}");
        let end = pasted("```sql\nabcd|\n```", &one);
        assert!(end.starts_with("```sql\nabcd\n```") && end.contains("a.png"), "{end}");
        // Taken out again, its address is still known.
        let mut document = Document::parse("![](Images/c.png)\n\n甲\n".into());
        document.commit(document.delete_rows(document.blocks[0].id, document.blocks[0].id).unwrap(), false);
        assert!(!serialize(&document).unwrap().contains("c.png") && document.pictures_kept().contains("c.png"));
    }

    #[test]
    fn everything_selected_goes_as_a_whole() {
        let mut document = marked("## ⟦标题⟧");
        document.commit(document.delete_backward(document.selection).unwrap(), false);
        assert_eq!(document.blocks[0].kind, Kind::Paragraph);
        // The two steps are one to undo.
        document.commit(document.replace(document.selection, "x", &Marks::default()).unwrap(), true);
        document.fuse();
        assert!(document.undo());
        assert_eq!(serialize(&document).unwrap().trim_end(), "## 标题");
        assert!(document.redo());
        assert_eq!(serialize(&document).unwrap().trim_end(), "x");
        let part = marked("## 标⟦题⟧");
        assert_eq!(part.preview(&part.delete_backward(part.selection).unwrap())[0].kind, Kind::Heading(2));
    }

    #[test]
    fn replacing_words_takes_the_selection_along() {
        let mut document = marked("abc ⟦abc⟧ d");
        let id = document.blocks[0].id;
        let revision = document.replace_ranges(&[(id, 0, 3), (id, 4, 7)], "x").unwrap();
        document.commit(revision, false);
        let at = |offset| Pos { block: id, offset };
        assert_eq!(document.selection, Selection { anchor: at(2), focus: at(3) });
    }

    #[test]
    fn copying_as_text() {
        assert_eq!(copied("a⟦b**c**⟧d").text, "bc");
        assert_eq!(copied("# 一⟦二\n\n三⟧四").text, "二\n三");
        assert_eq!(copied("- 一\n- ⟦二\n- 三⟧").text, "- 二\n- 三");
        assert_eq!(copied("3. 一\n4. ⟦二\n5. 三⟧").text, "4. 二\n5. 三");
        assert_eq!(copied("- [ ] ⟦一\n- [x] 二⟧").text, "- [ ] 一\n- [x] 二");
        assert_eq!(copied("- ⟦一\n  - 二⟧").text, "- 一\n  - 二");
        assert_eq!(copied("> ⟦一\n>\n> 二⟧").text, "一\n二");
        let document = Document::parse("- 一\n- 二\n- 三".into());
        let items = &document.blocks[0].children;
        assert_eq!(document.copy_rows(items[1].id, items[2].id).unwrap().text, "- 二\n- 三");
        assert!(document.copy(document.selection).is_none());
    }

    #[test]
    fn copies_read_back() {
        for source in ["⟦a **b** `c`\n\n## 二\n\n- x\n  1. y\n- z\n\n> q⟧", "# 一⟦二\n\n```sql\na\n\nb\n```\n\n三⟧四", "- [x] ⟦一\n- [ ] 二⟧"] {
            let clip = copied(source);
            let read = parse_html(&clip.html);
            assert_eq!(read.open, clip.slice.open);
            assert_eq!(outline(&read.blocks), outline(&clip.slice.blocks), "{}", clip.html);
        }
    }

    #[test]
    fn pasting_markdown() {
        assert_eq!(pasted("前|后", &parse_text("**粗** x")), "前**粗** x后");
        assert_eq!(pasted("前|后", &parse_text(" x ")), "前 x 后");
        assert_eq!(pasted("前|后", &parse_text("a\nb")), "前a\\\nb后");
        assert_eq!(pasted("前|后", &parse_text("a\n\nb")), "前a\n\nb后");
        assert_eq!(pasted("前|", &parse_text("- a\n- b")), "前a\n\n- b");
        assert_eq!(pasted("|", &parse_text("# a\n\n- b")), "# a\n\n- b");
        assert_eq!(pasted("a\n\n|", &parse_text("# b")), "a\n\n# b");
        assert_eq!(pasted("- 前|后\n- 尾", &parse_text("1. a\n2. b\n3. c")), "- 前a\n- b\n- c后\n- 尾");
        assert_eq!(pasted("- [ ] |\n- [ ] 尾", &parse_text("- [x] a\n- [ ] b")), "- [x] a\n\n- [ ] b\n\n- [ ] 尾");
        assert_eq!(pasted("```\na|b\n```", &parse_text("x\n\ny")), "```\nax\nyb\n```");
        assert_eq!(pasted("看|", &parse_text("去 https://a.b/c 吧")), "看去 <https://a.b/c> 吧");
        assert_eq!(pasted("前|后", &parse_text("```\nx\n```\n\ny")), "前x\n\ny后");
    }

    #[test]
    fn tables() {
        let choose = |text: &str| match choose(text, "", false, false, &Marks::default()) {
            Paste::Slice(slice) => slice,
            _ => panic!(),
        };
        let table = "| a | b |\n| --- | --- |\n| 1 | 2 |";
        assert_eq!(pasted("前\n\n|", &choose("a\tb\r\n1\t2\r\n")), format!("前\n\n{table}"));
        assert_eq!(pasted("前|后", &choose("a\tb\r\n1\t2")), format!("前\n\n{table}\n\n后"));
        // Into cells, growing the table where it has to.
        let mut document = Document::parse(table.into());
        document.selection = Selection::caret(leaves(&document.blocks)[3].id, 0);
        let revision = document.paste(document.selection, &choose("x\ty\nz\tw")).unwrap();
        document.commit(revision, false);
        assert_eq!(serialize(&document).unwrap(), "| a | b |  |\n| --- | --- | --- |\n| 1 | x | y |\n|  | z | w |");
        let all = document.copy_rows(document.blocks[0].id, document.blocks[0].id).unwrap();
        assert_eq!((all.text.as_str(), all.html.as_str()), ("a\tb\t\r\n1\tx\ty\r\n\tz\tw", ""));
        assert_eq!(copied("| a | b⟦b |\n| --- | --- |\n| 1 | 2 |\n\n后⟧文").text, "b\r\n1\t2\n后");
    }

    #[test]
    fn rectangles_of_cells() {
        let mut document = Document::parse("| a | b | c |\n| --- | --- | --- |\n| 1 | 2 | 3 |\n| 4 | 5 | 6 |\n".into());
        let table = document.blocks[0].id;
        let rect = |top, left, bottom, right| Rect { top, left, bottom, right };
        let clip = document.copy_cells(table, rect(1, 0, 3, 2)).unwrap();
        assert_eq!((clip.text.as_str(), clip.html.as_str()), ("1\t2\r\n4\t5", ""));
        let revision = document.paste_cells(table, rect(0, 1, 2, 3), &clip.slice).unwrap().unwrap();
        document.commit(revision, false);
        let saved = crate::markdown_out::serialize(&document).unwrap();
        assert_eq!(saved, "| a | 1 | 2 |\n| --- | --- | --- |\n| 1 | 4 | 5 |\n| 4 | 5 | 6 |\n");
        // Something else fills every cell, with blocks of their own.
        let revision = document.paste_cells(table, rect(1, 0, 3, 2), &parse_text("x **y**")).unwrap().unwrap();
        document.commit(revision, false);
        let saved = crate::markdown_out::serialize(&document).unwrap();
        assert_eq!(saved.matches("x **y** | x **y**").count(), 2, "{saved}");
        let mut ids: Vec<BlockId> = leaves(&document.blocks).iter().map(|l| l.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 9);
    }

    #[test]
    fn pasting_an_address_over_text_links_it() {
        assert_eq!(pasted("看⟦这里⟧吧", &parse_text("https://a.b/c")), "看[这里](https://a.b/c)吧");
    }

    #[test]
    fn pasting_plain_text() {
        let lines = |text: &str| pasted("前|后", &parse_plain(text, &Marks::default()));
        assert_eq!(lines("# a"), "前# a后");
        assert_eq!(lines("a\r\n\r\nb"), "前a\n\nb后");
    }

    #[test]
    fn pasting_from_other_programs() {
        let html = |html: &str| pasted("a\n\n|", &parse_html(html)).split_once("\n\n").unwrap().1.to_owned();
        assert_eq!(html("<meta charset='utf-8'><b style=\"font-weight:normal\"><p>一 <span style=\"font-weight:700\">二</span></p></b>"), "一 **二**");
        assert_eq!(html("<html><head><title>t</title><style>p{}</style></head><body><!--StartFragment--><div>一\n  二<div>三</div></div><!--EndFragment--></body></html>"), "一 二\n\n三");
        assert_eq!(html("<ul><li>一<ul><li>二</li></ul></li><ul><li>三</li></ul></ul>"), "- 一\n  - 二\n  - 三");
        assert_eq!(html("<ul><li><input type=checkbox checked> 一</li></ul>"), "- [x] 一");
        assert_eq!(html("<pre>a\n  b</pre>"), "```\na\n  b\n```");
        assert_eq!(html("<p>一<br></p><p>二<br>三</p>"), "一\n\n二\\\n三");
        assert_eq!(html("<a href=\"javascript:x()\">一</a> <a href=\"http://b.c\" class=x>二</a>"), "一 [二](http://b.c)");
        assert_eq!(html("<foo>一</foo><hr><h2>二</h2>"), "一\n\n---\n\n## 二");
        let picture = parse_html("<p>一<img src=\"http://a.b/c.png\" alt=x>二</p>");
        assert!(matches!(&picture.blocks[1].kind, Kind::Image(p) if p.src == "http://a.b/c.png" && p.alt == "x"));
    }

    #[test]
    fn whole_blocks_stay_whole() {
        let document = Document::parse("## 二".into());
        let rows = document.copy_rows(document.blocks[0].id, document.blocks[0].id).unwrap().slice;
        assert_eq!(pasted("前|后", &rows), "前\n\n## 二\n\n后");
        assert_eq!(pasted("|后", &rows), "## 二\n\n后");
        assert_eq!(pasted("a\n\n|", &rows), "a\n\n## 二");
    }

    #[test]
    fn choosing() {
        let choose = |text: &str, html: &str, pictures: bool| choose(text, html, pictures, false, &Marks::default());
        assert_eq!(choose("", "", true), Paste::Pictures);
        assert_eq!(choose("https://a.b/c.PNG?x=1", "", false), Paste::Picture("https://a.b/c.PNG?x=1".into()));
        assert_eq!(choose("data:image/png;base64,AA", "", false), Paste::Picture("data:image/png;base64,AA".into()));
        let kind = |paste: Paste| match paste {
            Paste::Slice(slice) => slice.blocks[0].kind.clone(),
            _ => panic!(),
        };
        assert_eq!(kind(choose("<aside>\n💡 a\n</aside>", "", false)), Kind::Callout);
        let table = Kind::Table { header_row: false, header_column: false, index: false };
        assert_eq!(kind(choose("a\tb", "<table><tr><td>a<td>b</table>", true)), table);
        assert_eq!(kind(choose("x", "<h1>x</h1>", false)), Kind::Heading(1));
        assert_eq!(kind(choose("# x", "", false)), Kind::Heading(1));
    }

    #[test]
    fn random_pastes_can_be_saved_and_undone() {
        for seed in 1..=(12 * rounds() as u64) {
            let mut random = Random(seed * 0x9E37_79B9);
            let source = *random.pick(&[SAMPLE, NESTED]);
            let mut document = Document::parse(source.into());
            for step in 0..12 {
                let mut pick = || {
                    let all: Vec<_> = leaves(&document.blocks).into_iter().filter(|l| l.editable()).cloned().collect();
                    let leaf = random.pick(&all).clone();
                    let text = leaf.text.text();
                    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
                    Pos { block: leaf.id, offset: *random.pick(&ends) }
                };
                let (a, b, to, end) = (pick(), pick(), pick(), pick());
                let rows = random.below(4) == 0;
                let clip = if rows { document.copy_rows(a.block, a.block) } else { document.copy(Selection { anchor: a, focus: b }) };
                let Some(clip) = clip else { continue };
                let slice = match random.below(3) {
                    0 => clip.slice,
                    1 => parse_html(&clip.html),
                    _ => parse_text(&clip.text),
                };
                let focus = if random.below(3) == 0 { end } else { to };
                let Ok(revision) = document.paste(Selection { anchor: to, focus }, &slice) else { continue };
                document.commit(revision, false);
                for block in document.blocks.iter().filter(|b| b.source.is_none()) {
                    assert!(sound(block), "seed {seed} step {step}\n{}", outline(&document.blocks));
                }
                assert!(document.find(document.selection.focus.block).is_some(), "seed {seed} step {step}");
                if let Err(error) = serialize(&document) {
                    panic!("{error} seed {seed} step {step}\n{}", outline(&document.blocks));
                }
            }
            while document.undo() {}
            assert_eq!(serialize(&document).unwrap(), source, "seed {seed}");
        }
    }
}
