//! The note as a list of blocks: the content the editor owns, its edit operations and history.
//!
//! Every change is a `Splice` (replace a run of top-level blocks; edit.rs makes them), so undo
//! and the modified state only have to understand that one operation. Whatever the editor does
//! not understand becomes an `Opaque` block: shown, copied and saved verbatim, never edited.

use crate::{
    tables,
    tiptap_dom::{self, Spaces, TRAILING_BREAK, escape_attr, escape_text},
};
use ego_tree::NodeRef;
use html5gum::{DefaultEmitter, Token, Tokenizer};
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use scraper::{ElementRef, Html, Node};
use std::{
    cell::Cell,
    collections::{HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

/// Unique for the session, never reused.
pub type BlockId = u64;

/// A picture block (nodes/image.ts).
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub src: String,
    pub alt: String,
    pub centered: bool,
    /// Percent of the text column.
    pub width: f64,
}

/// A table cell apart from its content.
#[derive(Clone, Debug, PartialEq)]
pub struct CellAttrs {
    pub header: bool,
    pub colspan: usize,
    pub rowspan: usize,
    /// Of every column it spans; 0 for one without a set width.
    pub widths: Option<Vec<u32>>,
    pub align: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Paragraph,
    Heading(u8),
    /// The language, if the note names one.
    Code(Option<String>),
    /// A toggle's title, its first child.
    Summary,
    Rule,
    Image(Picture),
    Bullet { tight: bool },
    Ordered { start: u64, tight: bool },
    Tasks,
    Item,
    Task(bool),
    Quote,
    /// Whether it is open.
    Toggle(bool),
    Callout,
    /// The stored count, which only the style sheet uses.
    Columns(u32),
    Column,
    Table { header_row: bool, header_column: bool, index: bool },
    Row,
    Cell(CellAttrs),
    /// Read-only: anything the editor cannot represent without losing something.
    Opaque,
}

impl Kind {
    pub fn is_text(&self) -> bool {
        matches!(self, Self::Paragraph | Self::Heading(_) | Self::Code(_) | Self::Summary)
    }

    /// Selected as a whole.
    pub fn atom(&self) -> bool {
        matches!(self, Self::Rule | Self::Image(_))
    }

    pub fn container(&self) -> bool {
        !self.is_text() && !self.atom() && *self != Self::Opaque
    }

    pub fn is_list(&self) -> bool {
        matches!(self, Self::Bullet { .. } | Self::Ordered { .. } | Self::Tasks)
    }

    pub fn is_item(&self) -> bool {
        matches!(self, Self::Item | Self::Task(_))
    }

    /// What Enter makes of the second half of an item.
    pub fn split(&self) -> Self {
        if matches!(self, Self::Task(_)) { Self::Task(false) } else { self.clone() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Underline {
    Solid,
    Wavy,
    Dots,
}

/// The user's formatting only; how links or code look is the stylesheet's business.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Marks {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub underline: Option<Underline>,
    pub underline_color: Option<String>,
    pub color: Option<String>,
    /// `<mark data-color>`; empty for a bare `<mark>`.
    pub highlight: Option<String>,
    /// Every attribute of the `<a>`.
    pub link: Option<Vec<(String, String)>>,
    /// Makes each `CHIP` character a page or file link; never together with a link or code.
    pub chip: Option<Arc<Chip>>,
    /// Where the "@" of a mention is. Only `Rich::mentions` sets it, for output.
    pub mention: Option<usize>,
}

/// Stands for a chip in the text.
pub const CHIP: char = '\u{fffc}';
/// Follows a chip on screen and is as long as `CHIP`, so that offsets there are those of the
/// text: the layout has no text for the chip itself.
const AFTER_CHIP: &str = "\u{200b}";

/// A link to a page or file, shown with its name.
#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    /// Opens in the editor rather than in another program.
    pub page: bool,
    pub path: String,
    /// In the link registry.
    pub id: Option<String>,
}

impl Chip {
    fn name(&self) -> &str {
        let name = self.path.rsplit(['\\', '/']).next().unwrap_or_default();
        let end = name.len().wrapping_sub(3);
        let page = self.page && name.get(end..).is_some_and(|e| e.eq_ignore_ascii_case(".md"));
        if page { &name[..end] } else { name }
    }

    fn html(&self) -> String {
        let mut label = String::new();
        escape_text(self.name(), &mut label);
        let path = escape_attr(&self.path);
        let id = self.id.as_ref().map_or(String::new(), |id| format!(" data-id=\"{}\"", escape_attr(id)));
        let (kind, icon) = if self.page { ("page-link", "📄") } else { ("file-link", "📎") };
        format!(
            "<a data-path=\"{path}\"{id} data-type=\"{kind}\" href=\"#\" class=\"link-chip\" title=\"{path}\"><span class=\"link-chip-icon\">{icon}</span>{label}</a>"
        )
    }

    pub(crate) fn read(element: ElementRef<'_>) -> Option<Self> {
        let value = element.value();
        let page = match value.attr("data-type") {
            Some("page-link") => true,
            Some("file-link") => false,
            _ => return None,
        };
        let known = ["data-path", "data-id", "data-type", "href", "class", "title"];
        let whole = value.attrs().all(|(k, _)| known.contains(&k))
            && element.descendants().skip(1).all(|n| match n.value() {
                Node::Text(_) => true,
                Node::Element(e) => e.name() == "span" && e.attr("class") == Some("link-chip-icon"),
                _ => false,
            });
        let path = value.attr("data-path").filter(|p| whole && value.name() == "a" && !p.is_empty())?;
        Some(Self { page, path: path.into(), id: value.attr("data-id").filter(|i| !i.is_empty()).map(String::from) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Bold,
    Italic,
    Strike,
    Underline(Underline),
}

impl Marks {
    pub fn has(&self, mark: Mark) -> bool {
        match mark {
            Mark::Bold => self.bold,
            Mark::Italic => self.italic,
            Mark::Strike => self.strike,
            Mark::Underline(kind) => self.underline == Some(kind),
        }
    }

    pub fn set(&mut self, mark: Mark, on: bool) {
        match mark {
            Mark::Bold => self.bold = on,
            Mark::Italic => self.italic = on,
            Mark::Strike => self.strike = on,
            Mark::Underline(kind) => self.underline = on.then_some(kind),
        }
    }

    fn cost(&self) -> usize {
        let text = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
        self.chip.as_ref().map_or(0, |c| c.path.capacity() + 64)
            + text(&self.underline_color)
            + text(&self.color)
            + text(&self.highlight)
            + self.link.iter().flatten().map(|(k, v)| k.capacity() + v.capacity()).sum::<usize>()
    }

    /// The HTML tags the old app's marks render to, outermost first (its schema order; code
    /// innermost, as in Markdown).
    pub fn tags(&self) -> Vec<(String, &'static str)> {
        let mut tags = Vec::new();
        if let Some(color) = &self.underline_color {
            let c = escape_attr(color);
            tags.push((
                format!("<span data-underline-color=\"{c}\" style=\"{}\">", escape_attr(&underline_color_style(color))),
                "</span>",
            ));
        }
        if self.underline == Some(Underline::Wavy) {
            tags.push(("<span data-wavy=\"\">".into(), "</span>"));
        }
        if let Some(attrs) = &self.link {
            let mut open = String::from("<a");
            for (key, value) in attrs {
                open.push_str(&format!(" {key}=\"{}\"", escape_attr(value)));
            }
            open.push('>');
            tags.push((open, "</a>"));
        }
        if self.bold {
            tags.push(("<strong>".into(), "</strong>"));
        }
        if self.italic {
            tags.push(("<em>".into(), "</em>"));
        }
        if self.strike {
            tags.push(("<s>".into(), "</s>"));
        }
        if self.underline == Some(Underline::Solid) {
            tags.push(("<u>".into(), "</u>"));
        }
        if let Some(color) = &self.highlight {
            tags.push((
                if color.is_empty() {
                    "<mark>".into()
                } else {
                    format!(
                        "<mark data-color=\"{}\" style=\"{}\">",
                        escape_attr(color),
                        escape_attr(&highlight_style(color))
                    )
                },
                "</mark>",
            ));
        }
        if self.underline == Some(Underline::Dots) {
            tags.push((
                format!("<span data-dot-underline=\"\" style=\"{DOTS_STYLE}\">"),
                "</span>",
            ));
        }
        if let Some(color) = &self.color {
            tags.push((format!("<span style=\"color: {};\">", escape_attr(color)), "</span>"));
        }
        if self.code {
            tags.push(("<code>".into(), "</code>"));
        }
        if let Some(at) = self.mention {
            tags.push((format!("<span data-mention-token=\"mention-{at}\" data-type=\"mention\">"), "</span>"));
        }
        tags
    }
}

/// As the old app's files hold it (its `renderHTML` style after browser normalization).
const DOTS_STYLE: &str = "text-emphasis: none; background-image: radial-gradient(circle, var(--mdnote-underline-color, currentColor) 1.15px, transparent 1.3px); background-repeat: repeat-x; background-size: 7px 4px; background-position: left calc(100% - 0.02em); padding-bottom: 0.18em; box-decoration-break: clone; -webkit-box-decoration-break: clone;";

fn underline_color_style(color: &str) -> String {
    format!(
        "--mdnote-underline-color: {color}; text-decoration-color: {color}; text-underline-offset: 2px;"
    )
}

/// Browsers write hex colours back as `rgb()`.
fn css_color(color: &str) -> String {
    let hex = color.strip_prefix('#').filter(|h| h.is_ascii());
    let channel = |h: &str| u8::from_str_radix(h, 16).ok();
    let rgb = hex.and_then(|h| match h.len() {
        6 => Some([channel(&h[0..2])?, channel(&h[2..4])?, channel(&h[4..6])?]),
        3 => Some([channel(&h[0..1])? * 17, channel(&h[1..2])? * 17, channel(&h[2..3])? * 17]),
        _ => None,
    });
    rgb.map_or(color.to_owned(), |[r, g, b]| format!("rgb({r}, {g}, {b})"))
}

fn highlight_style(color: &str) -> String {
    format!("background-color: {}; color: inherit;", css_color(color))
}

/// Whether every declaration of `style` is one that `expected` writes back.
fn style_within(style: &str, expected: &str) -> bool {
    let declarations = |s: &str| -> Vec<String> {
        s.split(';').map(|d| d.trim().to_owned()).filter(|d| !d.is_empty()).collect()
    };
    let expected = declarations(expected);
    declarations(style).iter().all(|d| expected.contains(d))
}

/// A stretch of a block's text that is shown with a class of its own: an input method's pending
/// text, a search match, a spelling mistake.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub from: usize,
    pub to: usize,
    pub class: &'static str,
}

/// Runs of equally formatted text. Never holds empty runs or equal neighbours; `\n` is a hard
/// break.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rich(pub Vec<(String, Marks)>);

impl Rich {
    pub fn new(text: &str, marks: Marks) -> Self {
        let mut rich = Self::default();
        rich.push(text, &marks);
        rich
    }

    pub fn text(&self) -> String {
        self.0.iter().map(|(t, _)| t.as_str()).collect()
    }

    pub fn len(&self) -> usize {
        self.0.iter().map(|(t, _)| t.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The last place between two characters that is not after `offset`.
    pub fn floor(&self, offset: usize) -> usize {
        let mut at = 0;
        for (text, _) in &self.0 {
            if offset < at + text.len() {
                return at + text.floor_char_boundary(offset - at);
            }
            at += text.len();
        }
        at
    }

    pub fn push(&mut self, text: &str, marks: &Marks) {
        if text.is_empty() {
            return;
        }
        if marks.chip.is_some() && (marks.link.is_some() || marks.code) {
            return self.push(text, &Marks { link: None, code: false, ..marks.clone() });
        }
        match self.0.last_mut() {
            Some((last, m)) if m == marks => last.push_str(text),
            _ => self.0.push((text.into(), marks.clone())),
        }
    }

    pub fn chip(chip: Chip) -> Self {
        Self::new(CHIP.encode_utf8(&mut [0; 4]), Marks { chip: Some(Arc::new(chip)), ..Marks::default() })
    }

    /// The text without chips, for where there can only be text.
    pub fn plain(&self) -> String {
        self.0.iter().filter(|(_, m)| m.chip.is_none()).map(|(t, _)| t.as_str()).collect()
    }

    /// The text as it is seen, with the names of chips.
    pub fn seen(&self) -> String {
        let mut out = String::new();
        for (text, marks) in &self.0 {
            match &marks.chip {
                Some(chip) => text.chars().for_each(|_| out.extend([if chip.page { "📄" } else { "📎" }, chip.name()])),
                None => out.push_str(text),
            }
        }
        out
    }

    /// The same without formatting.
    pub fn cleared(&self) -> Self {
        let mut result = Self::default();
        for (text, marks) in &self.0 {
            result.push(text, &Marks { chip: marks.chip.clone(), ..Marks::default() });
        }
        result
    }

    /// With the marks of mentions: from every "@" to the next space, line break or chip.
    pub fn mentions(&self) -> std::borrow::Cow<'_, Self> {
        if !self.0.iter().any(|(t, m)| t.contains('@') && !m.code) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut result = Self::default();
        let (mut at, mut token) = (0, None);
        for (text, marks) in &self.0 {
            for ch in text.chars() {
                match ch {
                    '@' => token = Some(at),
                    ' ' | '\n' => token = None,
                    _ if marks.chip.is_some() => token = None,
                    _ => {}
                }
                at += ch.len_utf8();
                let mention = token.filter(|_| !marks.code);
                result.push(ch.encode_utf8(&mut [0; 4]), &Marks { mention, ..marks.clone() });
            }
        }
        std::borrow::Cow::Owned(result)
    }

    pub fn append(&mut self, other: &Rich) {
        for (text, marks) in &other.0 {
            self.push(text, marks);
        }
    }

    pub fn slice(&self, start: usize, end: usize) -> Self {
        let mut result = Self::default();
        let mut at = 0;
        for (text, marks) in &self.0 {
            // Never into a character, whatever the offsets are of.
            let from = text.floor_char_boundary(start.saturating_sub(at));
            let to = text.floor_char_boundary(end.saturating_sub(at));
            if from < to {
                result.push(&text[from..to], marks);
            }
            at += text.len();
        }
        result
    }

    /// Formatting that text typed at `offset` takes: that of the character before it, or of the
    /// first one at the start.
    pub fn marks_at(&self, offset: usize) -> Marks {
        let mut end = 0;
        for (text, marks) in &self.0 {
            end += text.len();
            if offset <= end {
                return Marks { chip: None, ..marks.clone() };
            }
        }
        self.0.last().map(|(_, m)| Marks { chip: None, ..m.clone() }).unwrap_or_default()
    }

    /// Formatting of the character that starts at `offset`.
    pub fn marks_after(&self, offset: usize) -> Marks {
        let first = self.slice(offset, self.len()).0.into_iter().next();
        first.map(|(_, m)| Marks { chip: None, ..m }).unwrap_or_default()
    }

    /// Inline HTML as files hold it.
    pub fn html(&self) -> String {
        self.write_html(&[], false)
    }

    /// Inline HTML in the old editor's DOM shape, to be shown with `notes`.
    pub fn shown_html(&self, notes: &[Note]) -> String {
        self.write_html(notes, true)
    }

    fn write_html(&self, notes: &[Note], shown: bool) -> String {
        let mut out = String::new();
        let mut active: Vec<(String, &str)> = Vec::new();
        let mut at = 0;
        for (text, marks) in &self.mentions().0 {
            let (start, end) = (at, at + text.len());
            at = end;
            let mut cuts = vec![start, end];
            if !notes.is_empty() {
                cuts.extend(notes.iter().flat_map(|n| [n.from.clamp(start, end), n.to.clamp(start, end)]));
                cuts.sort_unstable();
                cuts.dedup();
            }
            for cut in cuts.windows(2) {
                let mut want = marks.tags();
                let over = notes.iter().filter(|n| n.from <= cut[0] && cut[1] <= n.to);
                want.extend(over.map(|n| (format!("<span class=\"{}\">", n.class), "</span>")));
                let keep = active.iter().zip(&want).take_while(|(a, b)| a == b).count();
                for (_, close) in active.drain(keep..).rev() {
                    out.push_str(close);
                }
                for tag in want.drain(keep..) {
                    out.push_str(&tag.0);
                    active.push(tag);
                }
                if let Some(chip) = &marks.chip {
                    for _ in text[cut[0] - start..cut[1] - start].chars() {
                        out.push_str(&chip.html());
                        out.push_str(if shown { AFTER_CHIP } else { "" });
                    }
                    continue;
                }
                for (i, line) in text[cut[0] - start..cut[1] - start].split('\n').enumerate() {
                    if i > 0 {
                        out.push_str("<br>");
                    }
                    escape_text(line, &mut out);
                }
            }
        }
        for (_, close) in active.into_iter().rev() {
            out.push_str(close);
        }
        out
    }

    fn cost(&self) -> usize {
        self.0.capacity() * size_of::<(String, Marks)>()
            + self.0.iter().map(|(t, m)| t.capacity() + m.cost()).sum::<usize>()
    }
}

/// Where a top-level block came from in the file, kept until the block changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// Text between the previous block and this one.
    pub prefix: String,
    pub text: String,
    /// Position among the file's blocks, to tell whether two blocks are still neighbours.
    pub index: usize,
}

/// A block and everything in it. Trees share the parts they have in common.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub id: BlockId,
    pub kind: Kind,
    /// Text blocks only.
    pub text: Rich,
    /// Containers only.
    pub children: Nodes,
    /// Top-level blocks only.
    pub source: Option<Source>,
    /// `Opaque` only: what tiptap_dom shows.
    pub markup: String,
}

pub type Nodes = Vec<Arc<Block>>;

impl Block {
    pub(crate) fn new(kind: Kind, text: Rich, children: Nodes) -> Self {
        Self { id: 0, kind, text, children, source: None, markup: String::new() }
    }

    pub fn editable(&self) -> bool {
        self.kind != Kind::Opaque
    }

    /// Equal but for where it came from.
    pub fn same(&self, other: &Self) -> bool {
        self.id == other.id
            && self.kind == other.kind
            && self.text == other.text
            && self.markup == other.markup
            && self.children.len() == other.children.len()
            && self.children.iter().zip(&other.children).all(|(a, b)| Arc::ptr_eq(a, b) || a.same(b))
    }

    /// Adds text at the end, in the formatting this block can hold.
    pub fn append(&mut self, text: &Rich) {
        if matches!(self.kind, Kind::Code(_)) {
            self.text.push(&text.plain(), &Marks::default());
        } else {
            self.text.append(text);
        }
    }

    /// The content of a text block's element, written from the model as is: collapsing here would
    /// lose spaces the user just typed.
    pub fn inner_html(&self, notes: &[Note]) -> String {
        if let Kind::Code(language) = &self.kind {
            return tiptap_dom::code_text(language.as_deref(), &self.text.text(), notes);
        }
        let mut html = self.text.shown_html(notes);
        if self.text.is_empty() || self.text.0.last().is_some_and(|(t, _)| t.ends_with('\n')) {
            html.push_str(TRAILING_BREAK);
        }
        html
    }

    /// What surrounds the content in the editor's DOM.
    pub fn frame(&self) -> (String, &'static str) {
        let list = |tag: &str, start: u64, tight: bool| {
            let start = if start == 1 { String::new() } else { format!(" start=\"{start}\"") };
            format!("<{tag}{start}{}>", if tight { " class=\"tight\" data-tight=\"true\"" } else { "" })
        };
        match &self.kind {
            Kind::Paragraph => ("<p>".into(), "</p>"),
            Kind::Heading(n) => {
                let close = ["</h1>", "</h2>", "</h3>", "</h4>", "</h5>", "</h6>"][(*n as usize - 1).min(5)];
                (close.replace('/', ""), close)
            }
            Kind::Summary => (
                "<summary><span class=\"toggle-icon\" contenteditable=\"false\"></span><span class=\"toggle-title\">".into(),
                "</span></summary>",
            ),
            Kind::Bullet { tight } => (list("ul", 1, *tight), "</ul>"),
            Kind::Ordered { start, tight } => (list("ol", *start, *tight), "</ol>"),
            Kind::Tasks => ("<ul data-type=\"taskList\">".into(), "</ul>"),
            Kind::Item => ("<li>".into(), "</li>"),
            Kind::Task(checked) => (tiptap_dom::task_open(*checked), "</div></li>"),
            Kind::Quote => ("<blockquote>".into(), "</blockquote>"),
            Kind::Toggle(open) => (
                format!("<details class=\"toggle-list\"{}>", if *open { " open=\"\"" } else { "" }),
                "</details>",
            ),
            Kind::Callout => ("<div data-type=\"callout\">".into(), "</div>"),
            Kind::Columns(count) => (format!("<div data-count=\"{count}\" data-type=\"columns\">"), "</div>"),
            Kind::Column => ("<div data-type=\"column\">".into(), "</div>"),
            Kind::Table { .. } => {
                let (tag, columns) = tables::table_open(self, true);
                (format!("<div class=\"tableWrapper\">{tag}{columns}<tbody>"), "</tbody></table></div>")
            }
            Kind::Row => ("<tr>".into(), "</tr>"),
            Kind::Cell(cell) => (tables::cell_open(cell), if cell.header { "</th>" } else { "</td>" }),
            Kind::Code(_) | Kind::Rule | Kind::Image(_) | Kind::Opaque => (String::new(), ""),
        }
    }

    /// The block's DOM, and how many top-level nodes it has.
    pub fn html(&self) -> (String, usize) {
        if !self.editable() {
            return tiptap_dom::render(&self.markup);
        }
        let mut out = String::new();
        self.write_html(&mut out);
        (out, 1)
    }

    fn write_html(&self, out: &mut String) {
        match &self.kind {
            Kind::Rule => out.push_str("<hr>"),
            Kind::Image(picture) => tiptap_dom::picture(out, picture),
            Kind::Code(language) => tiptap_dom::code(out, language.as_deref(), &self.text.text()),
            _ => {
                let (open, close) = self.frame();
                out.push_str(&open);
                if self.kind.is_text() {
                    out.push_str(&self.inner_html(&[]));
                }
                for child in &self.children {
                    child.write_html(out);
                }
                out.push_str(close);
            }
        }
    }

    fn cost(&self) -> usize {
        size_of::<Self>()
            + self.text.cost()
            + self.markup.capacity()
            + self.source.as_ref().map_or(0, |s| s.prefix.capacity() + s.text.capacity())
            // Children another tree holds as well cost nothing extra here.
            + self.children.iter().filter(|c| Arc::strong_count(c) == 1).map(|c| c.cost()).sum::<usize>()
            + self.children.capacity() * size_of::<Arc<Block>>()
    }
}

/// Where a block is: the index at every level.
pub fn find(blocks: &[Arc<Block>], id: BlockId) -> Option<Vec<usize>> {
    fn search(blocks: &[Arc<Block>], id: BlockId, path: &mut Vec<usize>) -> bool {
        for (i, block) in blocks.iter().enumerate() {
            path.push(i);
            if block.id == id || search(&block.children, id, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    search(blocks, id, &mut path).then_some(path)
}

pub fn at<'a>(blocks: &'a [Arc<Block>], path: &[usize]) -> &'a Block {
    let mut block = &blocks[path[0]];
    for i in &path[1..] {
        block = &block.children[*i];
    }
    block
}

/// The blocks that have no blocks inside, in document order.
pub fn leaves(blocks: &[Arc<Block>]) -> Vec<&Arc<Block>> {
    fn collect<'a>(blocks: &'a [Arc<Block>], out: &mut Vec<&'a Arc<Block>>) {
        for block in blocks {
            if block.kind.container() {
                collect(&block.children, out);
            } else {
                out.push(block);
            }
        }
    }
    let mut out = Vec::new();
    collect(blocks, &mut out);
    out
}

/// The same for a single block, which may itself be one.
pub fn leaves_of(block: &Block) -> Vec<&Block> {
    if !block.kind.container() {
        return vec![block];
    }
    leaves(&block.children).into_iter().map(|b| &**b).collect()
}

/// The leaves the caret can be in: what can be edited and is not inside a closed toggle.
pub fn visible(blocks: &[Arc<Block>]) -> Vec<&Arc<Block>> {
    fn collect<'a>(blocks: &'a [Arc<Block>], out: &mut Vec<&'a Arc<Block>>) {
        for block in blocks {
            if block.kind == Kind::Toggle(false) {
                collect(&block.children[..1], out);
            } else if block.kind.container() {
                collect(&block.children, out);
            } else if block.editable() {
                out.push(block);
            }
        }
    }
    let mut out = Vec::new();
    collect(blocks, &mut out);
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pos {
    /// A text block, or a rule or picture (which is then selected as a whole).
    pub block: BlockId,
    /// UTF-8 bytes into the block's text.
    pub offset: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub focus: Pos,
}

impl Selection {
    pub fn caret(block: BlockId, offset: usize) -> Self {
        let pos = Pos { block, offset };
        Self { anchor: pos, focus: pos }
    }

    pub fn collapsed(&self) -> bool {
        self.anchor == self.focus
    }
}

/// Replaces consecutive top-level blocks.
#[derive(Clone, Debug, PartialEq)]
pub struct Splice {
    pub at: usize,
    pub removed: Nodes,
    pub inserted: Nodes,
}

impl Splice {
    fn inverse(&self) -> Self {
        Self { at: self.at, removed: self.inserted.clone(), inserted: self.removed.clone() }
    }
}

/// One undo step.
#[derive(Clone, Debug)]
pub struct Revision {
    pub splices: Vec<Splice>,
    pub before: Selection,
    pub after: Selection,
}

struct Step {
    revision: Revision,
    when: Instant,
    merge: bool,
    /// Identities of the document's content before and after, for the modified state.
    states: (u64, u64),
}

/// The selection touches a block that cannot be edited yet.
#[derive(Debug, PartialEq, Eq)]
pub struct ReadOnly;

/// A run of the file that stands for one block, before ids are assigned.
#[derive(Debug)]
pub struct Piece {
    pub prefix: String,
    pub text: String,
    pub block: Block,
}

pub struct Document {
    pub blocks: Nodes,
    pub selection: Selection,
    /// The file content the edits are based on; the conflict baseline when saving.
    pub saved: String,
    /// Byte order mark, if any.
    pub head: String,
    pub tail: String,
    /// How many blocks the file had.
    pub count: usize,
    /// The last block runs to the end of the file whatever follows (an unclosed code fence or
    /// comment), so nothing may be added after it.
    pub sealed: bool,
    next_id: Cell<BlockId>,
    /// Tells this document from any other that was or will be open.
    pub stamp: u64,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    state: u64,
    saved_state: u64,
    last_state: u64,
}

pub(crate) fn events(source: &str) -> impl Iterator<Item = (Event<'_>, std::ops::Range<usize>)> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    Parser::new_ext(source, options).into_offset_iter().map(move |(event, range)| {
        // The old parser (markdown-it) only knows `~~`; a single `~` is text there.
        let single = matches!(
            event,
            Event::Start(Tag::Strikethrough) | Event::End(TagEnd::Strikethrough)
        ) && !source[range.clone()].starts_with("~~");
        let event = if single { Event::Text(CowStr::Borrowed("~")) } else { event };
        (event, range)
    })
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr",
];

/// The parts of a paragraph that holds pictures and more: where each ends, and its markup.
fn around_pictures(events: &[Event<'_>], ranges: &[std::ops::Range<usize>]) -> Vec<(usize, String)> {
    let mut parts = Vec::new();
    let picture = |e: &Event<'_>| matches!(e, Event::Start(Tag::Image { .. }));
    if !matches!(events[0], Event::Start(Tag::Paragraph)) || !events.iter().any(picture) {
        return parts;
    }
    let mut add = |end: usize, inside: &[Event<'_>]| {
        if !inside.is_empty() {
            let mut markup = String::from("<p>");
            html::push_html(&mut markup, inside.iter().cloned());
            parts.push((end, markup + "</p>\n"));
        }
    };
    let last = events.len() - 1;
    let (mut depth, mut from) = (0, 1);
    for i in 1..last {
        if depth == 0 && picture(&events[i]) {
            add(ranges[i].start, &events[from..i]);
            from = i;
        }
        match events[i] {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        if depth == 0 && matches!(events[i], Event::End(TagEnd::Image)) {
            add(ranges[i].end, &events[from..=i]);
            from = i + 1;
        }
    }
    add(ranges[last].end, &events[from..last]);
    if parts.len() < 2 {
        parts.clear();
    }
    // A line end after the last picture belongs to it.
    if let Some(last_part) = parts.last_mut() {
        last_part.0 = ranges[last].end;
    }
    parts
}

/// Splits a file into top-level pieces whose `prefix + text`, in order, plus the returned tail
/// are the source again, byte for byte.
pub fn split(source: &str) -> (Vec<Piece>, String) {
    struct Raw {
        start: usize,
        end: usize,
        prefix: usize,
        markup: String,
        html: bool,
        /// A paragraph with pictures in it: what stands between them and they themselves, each a
        /// block. Where each ends, and its markup.
        parts: Vec<(usize, String)>,
    }
    let mut raws: Vec<Raw> = Vec::new();
    let (mut depth, mut start, mut previous) = (0, 0, 0);
    let (mut pending, mut ranges) = (Vec::new(), Vec::new());
    // Elements a raw HTML block left open; the following blocks are their content.
    let mut open: Vec<String> = Vec::new();
    let mut trailing_inline = false;
    for (event, range) in events(source) {
        if depth == 0 {
            // Indentation belongs to the block: an indented code block's range leaves it out.
            let line = source[previous..range.start].rfind('\n').map_or(previous, |i| previous + i + 1);
            let indent = source[line..range.start].chars().all(|c| matches!(c, ' ' | '\t'));
            start = if indent { line } else { range.start };
        }
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        pending.push(event);
        ranges.push(range.clone());
        if depth > 0 {
            continue;
        }
        let is_html = matches!(pending[0], Event::Start(Tag::HtmlBlock) | Event::Html(_));
        let parts = around_pictures(&pending, &ranges);
        ranges.clear();
        let mut markup = String::new();
        html::push_html(&mut markup, pending.drain(..));
        let mut join = !open.is_empty();
        if is_html {
            let (first, last) = tiptap_dom::loose_edges(&markup);
            join |= first && trailing_inline;
            trailing_inline = last;
            let mut emitter = DefaultEmitter::default();
            emitter.naively_switch_states(true);
            for token in Tokenizer::new_with_emitter(markup.as_str(), emitter).flatten() {
                match token {
                    Token::StartTag(tag) => {
                        let name = String::from_utf8_lossy(&tag.name).into_owned();
                        if !VOID.contains(&name.as_str()) {
                            open.push(name);
                        }
                    }
                    Token::EndTag(tag) => {
                        let name = String::from_utf8_lossy(&tag.name);
                        if let Some(i) = open.iter().rposition(|n| *n == name) {
                            open.truncate(i);
                        }
                    }
                    _ => {}
                }
            }
            // The next block closes an open paragraph by itself.
            while open.last().is_some_and(|n| n == "p") {
                open.pop();
            }
        } else {
            trailing_inline = false;
        }
        match raws.last_mut() {
            Some(last) if join => {
                last.markup.push_str(&markup);
                last.end = range.end;
                last.html = true;
                last.parts.clear();
            }
            _ => raws.push(Raw { start, end: range.end, prefix: previous, markup, html: is_html, parts }),
        }
        previous = range.end;
    }
    let tail = &source[previous..];
    // The pieces are shown one by one; if that differs from the page as a whole, keep it whole.
    if raws.len() > 1 && raws.iter().any(|r| r.html) {
        let whole: String = raws.iter().map(|r| r.markup.as_str()).collect();
        let parts: String = raws.iter().map(|r| tiptap_dom::render(&r.markup).0).collect();
        if tiptap_dom::render(&whole).0 != parts {
            raws = vec![Raw {
                start: raws[0].start,
                end: previous,
                prefix: raws[0].prefix,
                markup: whole,
                html: true,
                parts: Vec::new(),
            }];
        }
    }
    let mut pieces = Vec::with_capacity(raws.len());
    let opaque = |markup: String| Block { markup, ..Block::new(Kind::Opaque, Rich::default(), Vec::new()) };
    let hidden = |text: &str| Piece { prefix: String::new(), text: text.into(), block: opaque(String::new()) };
    for raw in raws {
        let mut prefix = &source[raw.prefix..raw.start];
        // Link definitions produce no output; keep them as an invisible block.
        if !prefix.trim().is_empty() {
            pieces.push(hidden(prefix));
            prefix = "";
        }
        let parts: Option<Vec<Block>> = raw.parts.iter().map(|(_, markup)| read(markup)).collect();
        if let Some(blocks) = parts.filter(|p| !p.is_empty()) {
            let mut from = raw.start;
            for (block, (to, _)) in blocks.into_iter().zip(&raw.parts) {
                pieces.push(Piece { prefix: std::mem::take(&mut prefix).into(), text: source[from..*to].into(), block });
                from = *to;
            }
            continue;
        }
        pieces.push(Piece {
            prefix: prefix.into(),
            text: source[raw.start..raw.end].into(),
            block: read(&raw.markup).unwrap_or_else(|| opaque(raw.markup)),
        });
    }
    if tail.trim().is_empty() {
        return (pieces, tail.into());
    }
    pieces.push(hidden(tail));
    (pieces, String::new())
}

/// Reads a block the model represents completely; `None` for everything else.
fn read(markup: &str) -> Option<Block> {
    let raw = Html::parse_fragment(markup);
    if !raw.root_element().children().all(complete) {
        return None;
    }
    // The editor's DOM has one shape for the many ways to write the same thing.
    let (shown, count) = tiptap_dom::render(markup);
    let page = Html::parse_fragment(&shown);
    let mut blocks = read_all(page.root_element())?;
    (count == 1 && blocks.len() == 1).then(|| Arc::unwrap_or_clone(blocks.remove(0)))
}

/// Whether tiptap_dom::render shows everything `node` says, so that nothing would go unnoticed.
fn complete(node: NodeRef<'_, Node>) -> bool {
    let Some(element) = ElementRef::wrap(node) else {
        return matches!(node.value(), Node::Text(_));
    };
    let value = element.value();
    let name = value.name();
    let only = |names: &[&str]| value.attrs().all(|(k, _)| names.contains(&k));
    let elements = || element.children().filter_map(ElementRef::wrap);
    let no_text = || !element.children().any(|n| matches!(n.value(), Node::Text(t) if !t.trim().is_empty()));
    let fine = match name {
        "p" => {
            let marker = value.attr("data-mdnote-empty").is_some();
            let picture = elements().any(|e| e.value().name() == "img");
            (!marker || element.children().next().is_none()) && (!picture || only(&[]))
        }
        "ul" | "ol" => {
            only(&["class", "data-tight", "data-type", "start"]) && no_text() && elements().all(|e| e.value().name() == "li")
        }
        "li" => only(&["class", "data-checked", "data-type"]),
        "label" => {
            only(&[]) && elements().all(|e| match e.value().name() {
                "input" => true,
                "span" => e.children().next().is_none() && e.value().attrs().next().is_none(),
                _ => false,
            })
        }
        "input" => value.attr("type") == Some("checkbox") && only(&["type", "checked", "disabled", "class"]),
        "details" => {
            only(&["open", "class"])
                && value.attr("class").is_none_or(|c| c == "toggle-list")
                && elements().next().is_some_and(|e| e.value().name() == "summary")
                && elements().filter(|e| e.value().name() == "summary").count() == 1
        }
        "summary" => only(&[]) && value.attrs().next().is_none(),
        "pre" => {
            let mut inside = elements();
            only(&[]) && no_text() && inside.next().is_some_and(|c| {
                c.value().name() == "code"
                    && c.value().attrs().all(|(k, v)| k == "class" && v.starts_with("language-") && !v.contains(' '))
                    && c.children().all(|n| matches!(n.value(), Node::Text(_)))
            }) && inside.next().is_none()
        }
        "figure" => {
            value.attr("data-type") == Some("mdnote-image")
                && only(&["data-type", "class", "data-src", "data-centered", "data-width-percent", "data-invalid", "alt"])
                && value.attr("data-src").is_some_and(|s| !s.is_empty())
                && element.descendants().skip(1).filter_map(ElementRef::wrap).all(|e| {
                    matches!(e.value().name(), "span" | "img" | "figcaption")
                })
        }
        "img" => only(&["src", "alt"]),
        "hr" => only(&[]),
        "table" => {
            only(&["style", "data-show-header-row", "data-show-header-column", "data-show-index-column"])
                && no_text()
                && value.attr("style").is_none_or(|s| {
                    let s = s.trim().trim_end_matches(';');
                    s.split_once(':').is_some_and(|(k, _)| matches!(k.trim(), "width" | "min-width")) && !s.contains(';')
                })
                && elements().all(|e| matches!(e.value().name(), "colgroup" | "thead" | "tbody"))
        }
        "colgroup" => only(&[]) && no_text() && elements().all(|e| e.value().name() == "col"),
        "col" => only(&["style"]),
        "thead" | "tbody" => only(&[]) && no_text() && elements().all(|e| e.value().name() == "tr"),
        "tr" => only(&[]) && no_text() && elements().all(|e| matches!(e.value().name(), "td" | "th")),
        "td" | "th" => only(&["colspan", "rowspan", "colwidth", "style", "align"]) && read_cell(element).is_some(),
        _ => true,
    };
    // What a figure and a code block hold has been looked at.
    fine && (matches!(name, "figure" | "pre") || element.children().all(complete))
}

/// Reads the blocks inside an element of the editor's DOM.
fn read_all(parent: ElementRef<'_>) -> Option<Nodes> {
    parent.children().map(|node| read_block(ElementRef::wrap(node)?).map(Arc::new)).collect()
}

fn read_cell(cell: ElementRef<'_>) -> Option<CellAttrs> {
    let attr = |name: &str| cell.value().attr(name);
    let span = |name: &str| attr(name).map_or(Some(1), |s| s.parse().ok().filter(|n| (1..=1000).contains(n)));
    let align = match (attr("style"), attr("align")) {
        (Some(style), _) => {
            let (key, value) = style.trim().trim_end_matches(';').split_once(':')?;
            (key.trim() == "text-align").then(|| Some(value.trim()))?
        }
        (None, align) => align,
    };
    if align.is_some_and(|a| !matches!(a, "left" | "center" | "right")) {
        return None;
    }
    Some(CellAttrs {
        header: cell.value().name() == "th",
        colspan: span("colspan")?,
        rowspan: span("rowspan")?,
        widths: match attr("colwidth") {
            Some(widths) => Some(widths.split(',').map(|w| w.trim().parse().ok()).collect::<Option<_>>()?),
            None => None,
        },
        align: align.map(String::from),
    })
}

fn read_block(element: ElementRef<'_>) -> Option<Block> {
    let value = element.value();
    let attr = |name: &str| value.attr(name);
    let only = |names: &[&str]| value.attrs().all(|(k, _)| names.contains(&k));
    let plain = only(&[]);
    let empty = || Arc::new(Block::new(Kind::Paragraph, Rich::default(), Vec::new()));
    let with = |kind: Kind, mut children: Nodes| {
        if children.is_empty() {
            children.push(empty());
        }
        Some(Block::new(kind, Rich::default(), children))
    };
    let tight = match (attr("class"), attr("data-tight")) {
        (None, None) => Some(false),
        (Some("tight"), Some("true")) => Some(true),
        _ => None,
    };
    let items = |task: bool| -> Option<Nodes> {
        let items: Nodes = element
            .children()
            .map(|node| {
                let item = ElementRef::wrap(node)?;
                let (kind, body) = if task {
                    let body = item.children().filter_map(ElementRef::wrap).nth(1)?;
                    (Kind::Task(item.value().attr("data-checked") == Some("true")), body)
                } else {
                    (item.value().attrs().next().is_none().then_some(Kind::Item)?, item)
                };
                let mut children = read_all(body)?;
                if children.is_empty() {
                    children.push(empty());
                }
                // The old schema wants text first.
                (children[0].kind == Kind::Paragraph).then(|| Arc::new(Block::new(kind, Rich::default(), children)))
            })
            .collect::<Option<_>>()?;
        (!items.is_empty()).then_some(items)
    };
    match value.name() {
        "p" if plain => Some(Block::new(Kind::Paragraph, read_text(element)?, Vec::new())),
        name @ ("h1" | "h2" | "h3" | "h4" | "h5" | "h6") if plain => {
            Some(Block::new(Kind::Heading(name.as_bytes()[1] - b'0'), read_text(element)?, Vec::new()))
        }
        "ul" if attr("data-type") == Some("taskList") => {
            Some(Block::new(Kind::Tasks, Rich::default(), items(true)?))
        }
        "ul" if only(&["class", "data-tight"]) => {
            Some(Block::new(Kind::Bullet { tight: tight? }, Rich::default(), items(false)?))
        }
        "ol" if only(&["class", "data-tight", "start"]) => {
            let start = attr("start").map_or(Some(1), |s| s.parse().ok())?;
            Some(Block::new(Kind::Ordered { start, tight: tight? }, Rich::default(), items(false)?))
        }
        "blockquote" if plain => with(Kind::Quote, read_all(element)?),
        "div" if attr("data-type") == Some("callout") && only(&["data-type"]) => with(Kind::Callout, read_all(element)?),
        "div" if attr("data-type") == Some("columns") && only(&["data-type", "data-count"]) => {
            let columns = read_all(element)?;
            let count = attr("data-count").and_then(|c| c.parse().ok()).filter(|c| *c > 0).unwrap_or(2);
            (!columns.is_empty() && columns.iter().all(|c| c.kind == Kind::Column))
                .then(|| Block::new(Kind::Columns(count), Rich::default(), columns))
        }
        "div" if attr("data-type") == Some("column") && only(&["data-type"]) => with(Kind::Column, read_all(element)?),
        "div" if attr("class") == Some("code-block-shell") => {
            let code = element.descendants().filter_map(ElementRef::wrap).find(|e| e.value().name() == "code")?;
            let language = code.value().attr("class").and_then(|c| c.strip_prefix("language-")).map(String::from);
            let text: String = code.text().collect();
            Some(Block::new(Kind::Code(language), Rich::new(&text, Marks::default()), Vec::new()))
        }
        "details" => {
            let mut parts = element.children().map(ElementRef::wrap);
            let title = parts.next()??.children().filter_map(ElementRef::wrap).nth(1)?;
            let mut children = vec![Arc::new(Block::new(Kind::Summary, read_text(title)?, Vec::new()))];
            for part in parts {
                children.push(Arc::new(read_block(part?)?));
            }
            if children.len() == 1 {
                children.push(empty());
            }
            Some(Block::new(Kind::Toggle(attr("open").is_some()), Rich::default(), children))
        }
        "div" if attr("class") == Some("tableWrapper") => {
            let table = element.children().find_map(ElementRef::wrap)?;
            let set = |name: &str| table.value().attr(name) == Some("true");
            let rows = tiptap_dom::rows(table).into_iter();
            let row = |row: ElementRef<'_>| {
                let cells = row.children().map(|node| {
                    let cell = ElementRef::wrap(node)?;
                    let mut children = read_all(cell)?;
                    if children.is_empty() {
                        children.push(empty());
                    }
                    Some(Arc::new(Block::new(Kind::Cell(read_cell(cell)?), Rich::default(), children)))
                });
                Some(Arc::new(Block::new(Kind::Row, Rich::default(), cells.collect::<Option<_>>()?)))
            };
            let rows: Nodes = rows.map(row).collect::<Option<_>>()?;
            let kind = Kind::Table {
                header_row: set("data-show-header-row"),
                header_column: set("data-show-header-column"),
                index: set("data-show-index-column"),
            };
            rows.iter().any(|r| !r.children.is_empty()).then(|| Block::new(kind, Rich::default(), rows))
        }
        "hr" if plain => Some(Block::new(Kind::Rule, Rich::default(), Vec::new())),
        "figure" => Some(Block::new(Kind::Image(tiptap_dom::read_picture(element)?), Rich::default(), Vec::new())),
        _ => None,
    }
}

fn read_text(element: ElementRef<'_>) -> Option<Rich> {
    let mut rich = Rich::default();
    inline(element, &Marks::default(), &mut rich, &mut Spaces::new())?;
    // ProseMirror drops the space that would end the block.
    if let Some((text, _)) = rich.0.last_mut() {
        if text.ends_with(' ') {
            text.pop();
        }
        if text.is_empty() {
            rich.0.pop();
        }
    }
    Some(rich)
}

fn inline(parent: ElementRef<'_>, marks: &Marks, out: &mut Rich, spaces: &mut Spaces) -> Option<()> {
    for node in parent.children() {
        match node.value() {
            Node::Text(_) => out.push(&spaces.text(node), marks),
            Node::Element(value) => {
                spaces.element(value.name());
                if value.name() == "br" {
                    if value.attr("class") == Some("ProseMirror-trailingBreak") {
                        continue;
                    }
                    if value.attrs().next().is_some() {
                        return None;
                    }
                    out.push("\n", marks);
                    continue;
                }
                let element = ElementRef::wrap(node)?;
                if let Some(chip) = Chip::read(element) {
                    // Which is something, so a space after it stays.
                    spaces.element("img");
                    out.push(&CHIP.to_string(), &Marks { chip: Some(Arc::new(chip)), ..marks.clone() });
                    continue;
                }
                let before = out.len();
                inline(element, &with_element(marks, element)?, out, spaces)?;
                // Formatting belongs to text here: an empty link would be lost.
                if out.len() == before {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(())
}

/// The marks inside `element`, or `None` if they would not hold everything it says.
pub(crate) fn with_element(marks: &Marks, element: ElementRef<'_>) -> Option<Marks> {
    let mut marks = marks.clone();
    let value = element.value();
    let attrs: Vec<(&str, &str)> = value.attrs().collect();
    let attr = |name: &str| value.attr(name);
    let only = |names: &[&str]| attrs.iter().all(|(k, _)| names.contains(k));
    let plain = attrs.is_empty();
    match value.name() {
        "strong" | "b" if plain => marks.bold = true,
        "em" | "i" if plain => marks.italic = true,
        "s" | "del" | "strike" if plain => marks.strike = true,
        "code" if plain => marks.code = true,
        "u" if plain && marks.underline.is_none_or(|u| u == Underline::Solid) => {
            marks.underline = Some(Underline::Solid);
        }
        "a" if marks.link.is_none() && attr("data-type").is_none() && attr("href").is_some() => {
            marks.link = Some(attrs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect());
        }
        "mark" if plain => marks.highlight = Some(String::new()),
        "mark" if only(&["data-color", "style"]) => {
            let color = attr("data-color").filter(|c| !c.is_empty())?;
            if !style_within(attr("style")?, &highlight_style(color)) {
                return None;
            }
            marks.highlight = Some(color.into());
        }
        "span" => {
            // Mentions are found again in the text.
            if attr("data-type") == Some("mention") && only(&["data-type", "data-mention-token"]) {
                return Some(marks);
            }
            if attr("data-wavy") == Some("") && attrs.len() == 1 {
                if marks.underline.is_some_and(|u| u != Underline::Wavy) {
                    return None;
                }
                marks.underline = Some(Underline::Wavy);
            } else if attr("data-dot-underline") == Some("") && only(&["data-dot-underline", "style"]) {
                let known = format!("{DOTS_STYLE} -webkit-text-emphasis: none;");
                if marks.underline.is_some_and(|u| u != Underline::Dots)
                    || !style_within(attr("style").unwrap_or(""), &known)
                {
                    return None;
                }
                marks.underline = Some(Underline::Dots);
            } else if let Some(color) = attr("data-underline-color") {
                if color.is_empty()
                    || !only(&["data-underline-color", "style"])
                    || !style_within(attr("style").unwrap_or(""), &underline_color_style(color))
                {
                    return None;
                }
                marks.underline_color = Some(color.into());
            } else if only(&["style"]) {
                let style = attr("style")?.trim().trim_end_matches(';');
                let (key, color) = style.split_once(':')?;
                if key.trim() != "color" || color.contains(';') || color.trim().is_empty() {
                    return None;
                }
                marks.color = Some(color.trim().into());
            } else {
                return None;
            }
        }
        _ => return None,
    }
    Some(marks)
}

pub fn previous_grapheme(text: &str, at: usize) -> usize {
    text[..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
}

pub fn next_grapheme(text: &str, at: usize) -> usize {
    text[at..].graphemes(true).next().map_or(at, |g| at + g.len())
}

impl Document {
    pub fn parse(source: String) -> Self {
        let head = if source.starts_with('\u{feff}') { "\u{feff}" } else { "" };
        let (mut pieces, mut tail) = split(&source[head.len()..]);
        if pieces.is_empty() {
            // An empty file is one empty paragraph, which is the whole file until it changes.
            pieces.push(Piece {
                prefix: String::new(),
                text: std::mem::take(&mut tail),
                block: Block::new(Kind::Paragraph, Rich::default(), Vec::new()),
            });
        }
        let sealed = pieces.last().is_some_and(|last| {
            matches!(last.block.kind, Kind::Opaque | Kind::Code(_))
                && split(&format!("{}\n\nx", last.text)).0.last().is_none_or(|p| p.text != "x")
        });
        let count = pieces.len();
        let next_id = Cell::new(1);
        let blocks: Nodes = pieces
            .into_iter()
            .enumerate()
            .map(|(index, piece)| {
                let source = Some(Source { prefix: piece.prefix, text: piece.text, index });
                Arc::new(Block { source, ..numbered(piece.block, &next_id) })
            })
            .collect();
        let first = leaves(&blocks).iter().find(|b| b.kind.is_text()).map_or(blocks[0].id, |b| b.id);
        Self {
            blocks,
            selection: Selection::caret(first, 0),
            head: head.into(),
            tail,
            count,
            sealed,
            saved: source,
            next_id,
            stamp: next_stamp(),
            undo: VecDeque::new(),
            redo: Vec::new(),
            state: 0,
            saved_state: 0,
            last_state: 0,
        }
    }

    pub(crate) fn block(&self, kind: Kind, text: Rich, children: Nodes) -> Arc<Block> {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        Arc::new(Block { id, ..Block::new(kind, text, children) })
    }

    /// A copy with ids of its own.
    pub(crate) fn numbered(&self, block: &Block) -> Arc<Block> {
        Arc::new(numbered(Block { source: None, ..block.clone() }, &self.next_id))
    }

    pub fn find(&self, id: BlockId) -> Option<&Block> {
        find(&self.blocks, id).map(|path| at(&self.blocks, &path))
    }

    pub fn select_all(&mut self) {
        let order = leaves(&self.blocks);
        let (first, last) = (order[0], order[order.len() - 1]);
        self.selection = Selection {
            anchor: Pos { block: first.id, offset: 0 },
            focus: Pos { block: last.id, offset: last.text.len() },
        };
    }

    /// The leaves a selection touches with the selected part of their text, in document order.
    /// Unlike `ordered`, it also takes blocks that cannot be edited.
    pub fn span(&self, selection: Selection) -> Vec<(&Arc<Block>, usize, usize)> {
        let order = leaves(&self.blocks);
        let resolve = |pos: Pos| {
            let i = order.iter().position(|b| b.id == pos.block)?;
            Some((i, order[i].text.floor(pos.offset)))
        };
        let Some((a, b)) = resolve(selection.anchor).zip(resolve(selection.focus)) else { return Vec::new() };
        let ((start, from), (end, to)) = if a <= b { (a, b) } else { (b, a) };
        (start..=end)
            .map(|i| (order[i], if i == start { from } else { 0 }, if i == end { to } else { order[i].text.len() }))
            .collect()
    }

    /// This document as it would be after `revision`, to try something on.
    pub fn after(&self, revision: &Revision) -> Self {
        Self {
            blocks: self.preview(revision),
            selection: revision.after,
            head: self.head.clone(),
            tail: self.tail.clone(),
            count: self.count,
            sealed: self.sealed,
            saved: String::new(),
            next_id: Cell::new(self.next_id.get()),
            stamp: next_stamp(),
            undo: VecDeque::new(),
            redo: Vec::new(),
            state: 0,
            saved_state: 0,
            last_state: 0,
        }
    }

    /// The addresses of the pictures that undoing and redoing can bring back.
    pub fn pictures_kept(&self) -> String {
        let mut out = String::new();
        let mut seen = HashSet::new();
        for step in self.undo.iter().chain(&self.redo) {
            for splice in &step.revision.splices {
                pictures(&splice.removed, &mut seen, &mut out);
                pictures(&splice.inserted, &mut seen, &mut out);
            }
        }
        out
    }

    fn apply(blocks: &mut Nodes, splice: &Splice) {
        blocks.splice(splice.at..splice.at + splice.removed.len(), splice.inserted.iter().cloned());
    }

    /// The blocks as they would be after `revision`.
    pub fn preview(&self, revision: &Revision) -> Nodes {
        let mut blocks = self.blocks.clone();
        for splice in &revision.splices {
            Self::apply(&mut blocks, splice);
        }
        blocks
    }

    /// Carries out a revision. With `merge`, it joins the previous one if that was typing at the
    /// same place moments ago.
    pub fn commit(&mut self, revision: Revision, merge: bool) {
        self.selection = revision.after;
        if revision.splices.is_empty() {
            return;
        }
        for splice in &revision.splices {
            Self::apply(&mut self.blocks, splice);
        }
        self.last_state += 1;
        let before = std::mem::replace(&mut self.state, self.last_state);
        self.redo.clear();
        let single = |r: &Revision| match r.splices.as_slice() {
            [s] if s.removed.len() == 1 && s.inserted.len() == 1 => Some((s.at, s.inserted[0].id)),
            _ => None,
        };
        // Never across a save, or undoing could not return to the saved content.
        if let Some(last) = self.undo.back_mut().filter(|last| {
            merge
                && last.merge
                && before != self.saved_state
                && last.when.elapsed() < Duration::from_millis(500)
                && last.revision.after == revision.before
                && last.revision.after.focus.block == revision.after.focus.block
                && single(&last.revision).is_some()
                && single(&last.revision) == single(&revision)
        }) {
            last.revision.splices[0].inserted = revision.splices.into_iter().next().unwrap().inserted;
            last.revision.after = revision.after;
            last.when = Instant::now();
            last.states.1 = self.state;
        } else {
            self.undo.push_back(Step { revision, when: Instant::now(), merge, states: (before, self.state) });
        }
        let cost = |step: &Step| -> usize {
            step.revision.splices.iter().flat_map(|s| s.removed.iter().chain(&s.inserted)).map(|b| b.cost()).sum()
        };
        let mut total: usize = self.undo.iter().map(cost).sum();
        while self.undo.len() > 256 || (total > 8 * 1024 * 1024 && self.undo.len() > 1) {
            total -= self.undo.pop_front().map_or(0, |step| cost(&step)).min(total);
        }
    }

    /// Makes one step of the last two.
    pub fn fuse(&mut self) {
        // Never across a save, as in `commit`.
        if self.undo.len() < 2 || self.undo.back().is_some_and(|s| s.states.0 == self.saved_state) {
            return;
        }
        let last = self.undo.pop_back().unwrap();
        let step = self.undo.back_mut().unwrap();
        step.revision.splices.extend(last.revision.splices);
        step.revision.after = last.revision.after;
        (step.when, step.merge, step.states.1) = (last.when, false, last.states.1);
    }

    /// Returns whether there was anything to undo.
    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop_back() else { return false };
        for splice in step.revision.splices.iter().rev() {
            Self::apply(&mut self.blocks, &splice.inverse());
        }
        self.selection = step.revision.before;
        self.state = step.states.0;
        self.redo.push(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else { return false };
        for splice in &step.revision.splices {
            Self::apply(&mut self.blocks, splice);
        }
        self.selection = step.revision.after;
        self.state = step.states.1;
        self.undo.push_back(step);
        true
    }

    pub fn dirty(&self) -> bool {
        self.state != self.saved_state
    }

    /// Names what the document holds now, for `mark_saved`.
    pub fn state(&self) -> u64 {
        self.state
    }

    /// The file holds `content`, which is what the document was in `state`.
    pub fn mark_saved(&mut self, content: String, state: u64) {
        self.saved = content;
        self.saved_state = state;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

/// Adds the addresses of the pictures in `blocks` to `out`, a line for each. Blocks are shared
/// between steps, so those in `seen` are not looked into again.
pub fn pictures(blocks: &[Arc<Block>], seen: &mut HashSet<*const Block>, out: &mut String) {
    for block in blocks {
        if !seen.insert(Arc::as_ptr(block)) {
            continue;
        }
        match &block.kind {
            Kind::Image(picture) => {
                out.push_str(&picture.src);
                out.push('\n');
            }
            Kind::Opaque => {
                out.push_str(&block.markup);
                out.push('\n');
            }
            _ => pictures(&block.children, seen, out),
        }
    }
}

fn next_stamp() -> u64 {
    static STAMP: AtomicU64 = AtomicU64::new(1);
    STAMP.fetch_add(1, Ordering::Relaxed)
}

/// Gives a block that was just read, and everything in it, ids.
fn numbered(mut block: Block, next: &Cell<BlockId>) -> Block {
    block.id = next.replace(next.get() + 1);
    for child in &mut block.children {
        let taken = std::mem::replace(child, Arc::new(Block::new(Kind::Rule, Rich::default(), Vec::new())));
        *child = Arc::new(numbered(Arc::unwrap_or_clone(taken), next));
    }
    block
}
