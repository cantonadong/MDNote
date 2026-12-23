//! The note as a list of blocks: the content the editor owns, its edit operations and history.
//!
//! Every change is a `Splice` (replace a run of sibling blocks), so undo, the Blitz view and the
//! modified state only have to understand that one operation. Whatever the editor does not
//! understand becomes an `Opaque` block: shown, copied and saved verbatim, never edited.

use crate::tiptap_dom::{self, Spaces, TRAILING_BREAK, escape_attr, escape_text};
use html5gum::{DefaultEmitter, Token, Tokenizer};
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use scraper::{ElementRef, Html, Node};
use std::{
    cell::Cell,
    collections::VecDeque,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

/// Unique for the session, never reused.
pub type BlockId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Paragraph,
    Heading(u8),
    /// Read-only: anything the editor cannot represent without losing something.
    Opaque,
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
        text(&self.underline_color)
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

    pub fn push(&mut self, text: &str, marks: &Marks) {
        if text.is_empty() {
            return;
        }
        match self.0.last_mut() {
            Some((last, m)) if m == marks => last.push_str(text),
            _ => self.0.push((text.into(), marks.clone())),
        }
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
            let from = start.saturating_sub(at).min(text.len());
            let to = end.saturating_sub(at).min(text.len());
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
                return marks.clone();
            }
        }
        self.0.last().map(|(_, m)| m.clone()).unwrap_or_default()
    }

    /// Formatting of the character that starts at `offset`.
    fn marks_after(&self, offset: usize) -> Marks {
        self.slice(offset, self.len()).0.into_iter().next().map(|(_, m)| m).unwrap_or_default()
    }

    /// Inline HTML in the old editor's DOM shape. `composing` underlines an input method's
    /// pending text.
    pub fn html(&self, composing: Option<(usize, usize)>) -> String {
        const COMPOSING: &str = "<span class=\"mdnote-composing\">";
        let mut out = String::new();
        let mut active: Vec<(String, &str)> = Vec::new();
        let mut at = 0;
        for (text, marks) in &self.0 {
            let (start, end) = (at, at + text.len());
            at = end;
            let mut cuts = vec![start, end];
            if let Some((from, to)) = composing {
                cuts.extend([from.clamp(start, end), to.clamp(start, end)]);
                cuts.sort_unstable();
                cuts.dedup();
            }
            for cut in cuts.windows(2) {
                let mut want = marks.tags();
                if composing.is_some_and(|(from, to)| from <= cut[0] && cut[1] <= to && from < to) {
                    want.push((COMPOSING.into(), "</span>"));
                }
                let keep = active.iter().zip(&want).take_while(|(a, b)| a == b).count();
                for (_, close) in active.drain(keep..).rev() {
                    out.push_str(close);
                }
                for tag in want.drain(keep..) {
                    out.push_str(&tag.0);
                    active.push(tag);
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

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub id: BlockId,
    pub kind: Kind,
    /// Text blocks only.
    pub text: Rich,
    /// Container blocks only (stage 2).
    pub children: Vec<Block>,
    pub source: Option<Source>,
    /// `Opaque` only: what tiptap_dom shows.
    pub markup: String,
}

impl Block {
    pub fn editable(&self) -> bool {
        self.kind != Kind::Opaque
    }

    pub fn tag(&self) -> &'static str {
        match self.kind {
            Kind::Heading(n) => ["h1", "h2", "h3", "h4", "h5", "h6"][(n as usize - 1).min(5)],
            _ => "p",
        }
    }

    /// The content of an editable block's element, written from the model as is: collapsing
    /// here would lose spaces the user just typed.
    pub fn inner_html(&self, composing: Option<(usize, usize)>) -> String {
        let mut html = self.text.html(composing);
        if self.text.is_empty() || self.text.0.last().is_some_and(|(t, _)| t.ends_with('\n')) {
            html.push_str(TRAILING_BREAK);
        }
        html
    }

    /// The block's DOM, and how many top-level nodes it has.
    pub fn html(&self) -> (String, usize) {
        if !self.editable() {
            return tiptap_dom::render(&self.markup);
        }
        let tag = self.tag();
        (format!("<{tag}>{}</{tag}>", self.inner_html(None)), 1)
    }

    fn cost(&self) -> usize {
        size_of::<Self>()
            + self.text.cost()
            + self.markup.capacity()
            + self.source.as_ref().map_or(0, |s| s.prefix.capacity() + s.text.capacity())
            + self.children.iter().map(Block::cost).sum::<usize>()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pos {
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

/// Replaces consecutive children of `parent` (`None`: the document itself).
#[derive(Clone, Debug, PartialEq)]
pub struct Splice {
    pub parent: Option<BlockId>,
    pub at: usize,
    pub removed: Vec<Block>,
    pub inserted: Vec<Block>,
}

impl Splice {
    fn inverse(&self) -> Self {
        Self {
            parent: self.parent,
            at: self.at,
            removed: self.inserted.clone(),
            inserted: self.removed.clone(),
        }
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
    pub markup: String,
    pub kind: Kind,
    pub rich: Rich,
}

pub struct Document {
    pub blocks: Vec<Block>,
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
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    state: u64,
    saved_state: u64,
    last_state: u64,
}

fn events(source: &str) -> impl Iterator<Item = (Event<'_>, std::ops::Range<usize>)> {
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

/// Splits a file into top-level pieces whose `prefix + text`, in order, plus the returned tail
/// are the source again, byte for byte.
pub fn split(source: &str) -> (Vec<Piece>, String) {
    struct Raw {
        start: usize,
        end: usize,
        prefix: usize,
        markup: String,
        html: bool,
    }
    let mut raws: Vec<Raw> = Vec::new();
    let (mut depth, mut start, mut previous) = (0, 0, 0);
    let mut pending = Vec::new();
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
        if depth > 0 {
            continue;
        }
        let is_html = matches!(pending[0], Event::Start(Tag::HtmlBlock) | Event::Html(_));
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
            }
            _ => raws.push(Raw { start, end: range.end, prefix: previous, markup, html: is_html }),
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
            }];
        }
    }
    let mut pieces = Vec::with_capacity(raws.len());
    let hidden = |text: &str| Piece {
        prefix: String::new(),
        text: text.into(),
        markup: String::new(),
        kind: Kind::Opaque,
        rich: Rich::default(),
    };
    for raw in raws {
        let mut prefix = &source[raw.prefix..raw.start];
        // Link definitions produce no output; keep them as an invisible block.
        if !prefix.trim().is_empty() {
            pieces.push(hidden(prefix));
            prefix = "";
        }
        let parsed = editable(&raw.markup);
        pieces.push(Piece {
            prefix: prefix.into(),
            text: source[raw.start..raw.end].into(),
            markup: if parsed.is_some() { String::new() } else { raw.markup },
            kind: parsed.as_ref().map_or(Kind::Opaque, |p| p.0),
            rich: parsed.map(|p| p.1).unwrap_or_default(),
        });
    }
    if tail.trim().is_empty() {
        return (pieces, tail.into());
    }
    pieces.push(hidden(tail));
    (pieces, String::new())
}

/// Reads a paragraph or heading the model represents completely; `None` for everything else.
fn editable(markup: &str) -> Option<(Kind, Rich)> {
    let fragment = Html::parse_fragment(markup);
    let mut only = None;
    for node in fragment.root_element().children() {
        match node.value() {
            Node::Text(text) if text.trim().is_empty() => {}
            Node::Element(_) if only.is_none() => only = ElementRef::wrap(node),
            _ => return None,
        }
    }
    let element = only?;
    let kind = match element.value().name() {
        "p" => Kind::Paragraph,
        name @ ("h1" | "h2" | "h3" | "h4" | "h5" | "h6") => Kind::Heading(name.as_bytes()[1] - b'0'),
        _ => return None,
    };
    let marker = kind == Kind::Paragraph && element.children().next().is_none();
    if element.value().attrs().any(|(key, _)| !(marker && key == "data-mdnote-empty")) {
        return None;
    }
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
    Some((kind, rich))
}

fn inline(parent: ElementRef<'_>, marks: &Marks, out: &mut Rich, spaces: &mut Spaces) -> Option<()> {
    for node in parent.children() {
        match node.value() {
            Node::Text(_) => out.push(&spaces.text(node), marks),
            Node::Element(value) => {
                spaces.element(value.name());
                if value.name() == "br" {
                    if value.attrs().next().is_some() {
                        return None;
                    }
                    out.push("\n", marks);
                    continue;
                }
                let element = ElementRef::wrap(node)?;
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
fn with_element(marks: &Marks, element: ElementRef<'_>) -> Option<Marks> {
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

/// Plain text from outside as paragraphs: blank lines separate them, single line breaks stay.
pub fn paragraphs(text: &str, marks: &Marks) -> Vec<Rich> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut parts = vec![String::new()];
    for line in text.trim_matches('\n').split('\n') {
        let line: String = line.chars().filter(|c| *c == '\t' || !c.is_control()).collect();
        let last = parts.last_mut().unwrap();
        if line.trim().is_empty() {
            if !last.is_empty() {
                parts.push(String::new());
            }
        } else {
            if !last.is_empty() {
                last.push('\n');
            }
            last.push_str(&line);
        }
    }
    if parts.len() == 1 && parts[0].is_empty() {
        // Nothing but blanks: a line break, or the spaces.
        parts[0] = if text.contains('\n') {
            "\n".into()
        } else {
            text.chars().filter(|c| matches!(c, ' ' | '\t' | '\u{3000}')).collect()
        };
    }
    parts.iter().map(|p| Rich::new(p, marks.clone())).collect()
}

/// The blocks a selection spans, in document order.
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub start: usize,
    pub from: usize,
    pub end: usize,
    pub to: usize,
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
                markup: String::new(),
                kind: Kind::Paragraph,
                rich: Rich::default(),
            });
        }
        let sealed = pieces.last().is_some_and(|last| {
            last.kind == Kind::Opaque && split(&format!("{}\n\nx", last.text)).0.last().is_none_or(|p| p.text != "x")
        });
        let count = pieces.len();
        let blocks: Vec<Block> = pieces
            .into_iter()
            .enumerate()
            .map(|(index, piece)| Block {
                id: index as BlockId + 1,
                kind: piece.kind,
                text: piece.rich,
                children: Vec::new(),
                source: Some(Source { prefix: piece.prefix, text: piece.text, index }),
                markup: piece.markup,
            })
            .collect();
        let first = blocks.iter().find(|b| b.editable()).map_or(blocks[0].id, |b| b.id);
        Self {
            blocks,
            selection: Selection::caret(first, 0),
            head: head.into(),
            tail,
            count,
            sealed,
            saved: source,
            next_id: Cell::new(count as BlockId + 1),
            undo: VecDeque::new(),
            redo: Vec::new(),
            state: 0,
            saved_state: 0,
            last_state: 0,
        }
    }

    fn block(&self, kind: Kind, text: Rich) -> Block {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        Block { id, kind, text, children: Vec::new(), source: None, markup: String::new() }
    }

    /// `block` with this content; it keeps its bytes in the file if that is what it had.
    fn with(block: &Block, kind: Kind, text: Rich) -> Block {
        if block.kind == kind && block.text == text {
            return block.clone();
        }
        Block { kind, text, source: None, ..block.clone() }
    }

    pub fn index(&self, id: BlockId) -> Option<usize> {
        self.blocks.iter().position(|b| b.id == id)
    }

    /// The selection in document order, offsets kept inside the text.
    pub fn span(&self, selection: Selection) -> Option<Span> {
        let resolve = |pos: Pos| {
            let index = self.index(pos.block)?;
            Some((index, pos.offset.min(self.blocks[index].text.len())))
        };
        let (a, b) = (resolve(selection.anchor)?, resolve(selection.focus)?);
        let ((start, from), (end, to)) = if a <= b { (a, b) } else { (b, a) };
        Some(Span { start, from, end, to })
    }

    /// Like `span`, but only if every block in it can be edited.
    fn editable_span(&self, selection: Selection) -> Result<Span, ReadOnly> {
        let span = self.span(selection).ok_or(ReadOnly)?;
        if self.blocks[span.start..=span.end].iter().all(Block::editable) {
            Ok(span)
        } else {
            Err(ReadOnly)
        }
    }

    fn revision(&self, at: usize, count: usize, inserted: Vec<Block>, after: Selection) -> Revision {
        let removed = &self.blocks[at..at + count];
        let same = removed.len() == inserted.len()
            && removed.iter().zip(&inserted).all(|(a, b)| a.id == b.id && a.kind == b.kind && a.text == b.text);
        let splices = if same {
            Vec::new()
        } else {
            vec![Splice { parent: None, at, removed: removed.to_vec(), inserted }]
        };
        Revision { splices, before: self.selection, after }
    }

    /// Text typed over `selection` takes these marks.
    pub fn marks_for(&self, selection: Selection) -> Marks {
        let Some(span) = self.span(selection) else { return Marks::default() };
        let text = &self.blocks[span.start].text;
        if (span.start, span.from) == (span.end, span.to) {
            text.marks_at(span.from)
        } else {
            text.marks_after(span.from)
        }
    }

    pub fn replace(&self, selection: Selection, text: &str, marks: &Marks) -> Result<Revision, ReadOnly> {
        self.replace_rich(selection, &[Rich::new(text, marks.clone())])
    }

    /// Replaces the selection with `parts`, one per paragraph (at least one; an empty one
    /// deletes).
    pub fn replace_rich(&self, selection: Selection, parts: &[Rich]) -> Result<Revision, ReadOnly> {
        let span = self.editable_span(selection)?;
        let (first, last) = (&self.blocks[span.start], &self.blocks[span.end]);
        let mut head = first.text.slice(0, span.from);
        let rest = last.text.slice(span.to, last.text.len());
        let count = span.end - span.start + 1;
        let [middle @ .., end] = parts else { return Err(ReadOnly) };
        if let [start, middle @ ..] = middle {
            head.append(start);
            let mut blocks = vec![Self::with(first, first.kind, head)];
            blocks.extend(middle.iter().map(|p| self.block(Kind::Paragraph, p.clone())));
            let mut text = end.clone();
            let caret = text.len();
            text.append(&rest);
            blocks.push(self.block(Kind::Paragraph, text));
            let after = Selection::caret(blocks.last().unwrap().id, caret);
            return Ok(self.revision(span.start, count, blocks, after));
        }
        // Deleting from the very start of a block into another one leaves the other block.
        let keep = if end.is_empty() && count > 1 && span.from == 0 && !rest.is_empty() { last } else { first };
        head.append(end);
        let caret = head.len();
        head.append(&rest);
        let block = Self::with(keep, keep.kind, head);
        let after = Selection::caret(block.id, caret);
        Ok(self.revision(span.start, count, vec![block], after))
    }

    /// Enter.
    pub fn split(&self, selection: Selection) -> Result<Revision, ReadOnly> {
        let span = self.editable_span(selection)?;
        let (first, last) = (&self.blocks[span.start], &self.blocks[span.end]);
        let left = first.text.slice(0, span.from);
        let right = last.text.slice(span.to, last.text.len());
        // After the end of a heading comes a paragraph; before its start, too.
        let after_end = right.is_empty();
        let left_kind = if left.is_empty() && !after_end { Kind::Paragraph } else { first.kind };
        let right_kind = if after_end { Kind::Paragraph } else { first.kind };
        // The side that got all of the old block is the old block.
        let right = if !after_end && last.kind == right_kind && last.text == right {
            last.clone()
        } else {
            self.block(right_kind, right)
        };
        let left = if right.id == first.id {
            self.block(left_kind, left)
        } else {
            Self::with(first, left_kind, left)
        };
        let after = Selection::caret(right.id, 0);
        Ok(self.revision(span.start, span.end - span.start + 1, vec![left, right], after))
    }

    pub fn delete_backward(&self, selection: Selection) -> Result<Revision, ReadOnly> {
        let span = self.editable_span(selection)?;
        if !selection.collapsed() {
            return self.replace(selection, "", &Marks::default());
        }
        let block = &self.blocks[span.start];
        if span.from > 0 {
            let start = previous_grapheme(&block.text.text(), span.from);
            let anchor = Pos { block: block.id, offset: start };
            let focus = Pos { block: block.id, offset: span.from };
            return self.replace(Selection { anchor, focus }, "", &Marks::default());
        }
        if span.start == 0 {
            // An empty heading at the top of the note becomes a paragraph.
            if block.text.is_empty() {
                let block = Block { kind: Kind::Paragraph, source: None, ..block.clone() };
                let after = Selection::caret(block.id, 0);
                return Ok(self.revision(0, 1, vec![block], after));
            }
            return Ok(self.revision(0, 0, Vec::new(), selection));
        }
        self.join(span.start - 1, selection)
    }

    pub fn delete_forward(&self, selection: Selection) -> Result<Revision, ReadOnly> {
        let span = self.editable_span(selection)?;
        if !selection.collapsed() {
            return self.replace(selection, "", &Marks::default());
        }
        let block = &self.blocks[span.start];
        if span.from < block.text.len() {
            let end = next_grapheme(&block.text.text(), span.from);
            let anchor = Pos { block: block.id, offset: span.from };
            let focus = Pos { block: block.id, offset: end };
            return self.replace(Selection { anchor, focus }, "", &Marks::default());
        }
        if span.start + 1 == self.blocks.len() {
            return Ok(self.revision(0, 0, Vec::new(), selection));
        }
        self.join(span.start, selection)
    }

    /// Joins block `at` with the next one. An empty first block just disappears, so the second
    /// keeps its kind.
    fn join(&self, at: usize, selection: Selection) -> Result<Revision, ReadOnly> {
        let (first, second) = (&self.blocks[at], &self.blocks[at + 1]);
        if !first.editable() || !second.editable() {
            return Ok(self.revision(0, 0, Vec::new(), selection));
        }
        if first.text.is_empty() {
            let after = Selection::caret(second.id, 0);
            return Ok(self.revision(at, 2, vec![second.clone()], after));
        }
        let mut text = first.text.clone();
        text.append(&second.text);
        let after = Selection::caret(first.id, first.text.len());
        let block = Block { text, source: None, ..first.clone() };
        Ok(self.revision(at, 2, vec![block], after))
    }

    /// Switches `mark` for the selected text: off if all of it has the mark, on otherwise.
    pub fn toggle_mark(&self, selection: Selection, mark: Mark) -> Result<Revision, ReadOnly> {
        let span = self.editable_span(selection)?;
        let range = |i: usize| {
            let start = if i == span.start { span.from } else { 0 };
            let end = if i == span.end { span.to } else { self.blocks[i].text.len() };
            (start, end)
        };
        // Inline code takes no other formatting, as in the old schema.
        let selected = |i: usize| self.blocks[i].text.slice(range(i).0, range(i).1);
        let on = !(span.start..=span.end)
            .flat_map(|i| selected(i).0)
            .filter(|(text, marks)| !marks.code && text != "\n")
            .all(|(_, marks)| marks.has(mark));
        let mut splices = Vec::new();
        for i in span.start..=span.end {
            let block = &self.blocks[i];
            let mut text = block.text.slice(0, range(i).0);
            for (run, mut marks) in selected(i).0 {
                if !marks.code && (on || marks.has(mark)) {
                    marks.set(mark, on);
                }
                text.push(&run, &marks);
            }
            text.append(&block.text.slice(range(i).1, block.text.len()));
            if text != block.text {
                splices.push(Splice {
                    parent: None,
                    at: i,
                    removed: vec![block.clone()],
                    inserted: vec![Block { text, source: None, ..block.clone() }],
                });
            }
        }
        Ok(Revision { splices, before: self.selection, after: selection })
    }

    /// Adds an empty paragraph at the end (a click on the empty line shown below the note).
    pub fn append_paragraph(&self) -> Result<Revision, ReadOnly> {
        if self.sealed && self.blocks.last().is_some_and(|b| b.source.is_some()) {
            return Err(ReadOnly);
        }
        let block = self.block(Kind::Paragraph, Rich::default());
        let after = Selection::caret(block.id, 0);
        Ok(self.revision(self.blocks.len(), 0, vec![block], after))
    }

    pub fn select_all(&mut self) {
        let (first, last) = (&self.blocks[0], &self.blocks[self.blocks.len() - 1]);
        self.selection = Selection {
            anchor: Pos { block: first.id, offset: 0 },
            focus: Pos { block: last.id, offset: last.text.len() },
        };
    }

    fn siblings(&mut self, parent: Option<BlockId>) -> Option<&mut Vec<Block>> {
        fn find(blocks: &mut Vec<Block>, id: BlockId) -> Option<&mut Vec<Block>> {
            for block in blocks {
                if block.id == id {
                    return Some(&mut block.children);
                }
                if let Some(found) = find(&mut block.children, id) {
                    return Some(found);
                }
            }
            None
        }
        match parent {
            None => Some(&mut self.blocks),
            Some(id) => find(&mut self.blocks, id),
        }
    }

    fn apply(&mut self, splice: &Splice) {
        if let Some(blocks) = self.siblings(splice.parent) {
            blocks.splice(
                splice.at..splice.at + splice.removed.len(),
                splice.inserted.iter().cloned(),
            );
        }
    }

    /// Carries out a revision. With `merge`, it joins the previous one if that was typing at the
    /// same place moments ago.
    pub fn commit(&mut self, revision: Revision, merge: bool) {
        self.selection = revision.after;
        if revision.splices.is_empty() {
            return;
        }
        for splice in &revision.splices {
            self.apply(splice);
        }
        self.last_state += 1;
        let before = std::mem::replace(&mut self.state, self.last_state);
        self.redo.clear();
        let single = |r: &Revision| match r.splices.as_slice() {
            [s] if s.removed.len() == 1 && s.inserted.len() == 1 => Some((s.parent, s.at, s.inserted[0].id)),
            _ => None,
        };
        // Never across a save, or undoing could not return to the saved content.
        if let Some(last) = self.undo.back_mut().filter(|last| {
            merge
                && last.merge
                && before != self.saved_state
                && last.when.elapsed() < Duration::from_millis(750)
                && last.revision.after == revision.before
                && single(&last.revision).is_some()
                && single(&last.revision) == single(&revision)
        }) {
            last.revision.splices[0].inserted = revision.splices.into_iter().next().unwrap().inserted;
            last.revision.after = revision.after;
            last.when = Instant::now();
            last.states.1 = self.state;
        } else {
            self.undo.push_back(Step {
                revision,
                when: Instant::now(),
                merge,
                states: (before, self.state),
            });
        }
        let cost = |step: &Step| -> usize {
            step.revision.splices.iter().flat_map(|s| s.removed.iter().chain(&s.inserted)).map(Block::cost).sum()
        };
        let mut total: usize = self.undo.iter().map(cost).sum();
        while self.undo.len() > 256 || (total > 8 * 1024 * 1024 && self.undo.len() > 1) {
            total -= self.undo.pop_front().map_or(0, |step| cost(&step));
        }
    }

    /// Returns what changed, for the view.
    pub fn undo(&mut self) -> Vec<Splice> {
        let Some(step) = self.undo.pop_back() else { return Vec::new() };
        let splices: Vec<Splice> = step.revision.splices.iter().rev().map(Splice::inverse).collect();
        for splice in &splices {
            self.apply(splice);
        }
        self.selection = step.revision.before;
        self.state = step.states.0;
        self.redo.push(step);
        splices
    }

    pub fn redo(&mut self) -> Vec<Splice> {
        let Some(step) = self.redo.pop() else { return Vec::new() };
        let splices = step.revision.splices.clone();
        for splice in &splices {
            self.apply(splice);
        }
        self.selection = step.revision.after;
        self.state = step.states.1;
        self.undo.push_back(step);
        splices
    }

    pub fn dirty(&self) -> bool {
        self.state != self.saved_state
    }

    pub fn mark_saved(&mut self, content: String) {
        self.saved = content;
        self.saved_state = self.state;
    }
}
