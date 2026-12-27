//! Writes the block model back to Markdown.
//!
//! Untouched blocks keep their bytes. A changed block is written the way the old app
//! (tiptap-markdown 0.9) would, read back, and only used if it still says the same; otherwise
//! it falls back to HTML. The whole file is read back once more before it may be written.

use crate::blocks::{Block, Document, Kind, Marks, Nodes, Rich, split};
use crate::tables;
use crate::tiptap_dom::{self, is_space};
use mdnote_core::table::Format;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Markdown syntax where it exists.
    Markdown,
    /// Markdown paragraph, formatting as inline tags: for what delimiters cannot express, such
    /// as bold ending in punctuation right before a CJK character.
    Tags,
    /// An HTML block.
    Html,
}

pub fn serialize(document: &Document) -> Result<String, String> {
    // Blocks can influence each other in ways one alone does not show; as HTML they do not.
    // Nor do untouched ones always survive new neighbours: a list runs into the next one.
    let attempts = [(true, false), (false, true), (true, true)];
    let first = write_all(document, false, false);
    attempts.iter().fold(first, |result, (html, rewrite)| result.or_else(|_| write_all(document, *html, *rewrite)))
}

/// Whether what would be saved is as asked. Checking a text takes far longer than putting it
/// together, so one that is not is not checked.
pub fn writes(document: &Document, same: impl Fn(&str) -> bool) -> bool {
    match put_together(document, false, false) {
        Ok((out, ..)) if !same(&out) => false,
        _ => serialize(document).is_ok_and(|now| same(&now)),
    }
}

fn write_all(document: &Document, html: bool, rewrite: bool) -> Result<String, String> {
    let (out, fresh, sure) = put_together(document, html, rewrite)?;
    if !sure {
        verify(document, &out, &fresh)?;
    }
    Ok(out)
}

/// The text, which blocks of it are written anew, and whether it needs no check.
/// With `rewrite`, blocks that have come to stand next to others are written anew as well.
fn put_together(document: &Document, html: bool, rewrite: bool) -> Result<(String, Vec<bool>, bool), String> {
    let newline = match document.saved.find('\n') {
        Some(i) if document.saved[..i].ends_with('\r') => "\r\n",
        _ => "\n",
    };
    let mut out = document.head.clone();
    let mut previous: Option<(&Block, usize)> = None;
    let mut untouched = true;
    let index = |block: &Block| block.source.as_ref().map(|s| s.index);
    let blocks = &document.blocks;
    let moved = |i: usize| match i {
        0 => index(&blocks[0]) != Some(0),
        _ => index(&blocks[i - 1]).is_none_or(|p| index(&blocks[i]) != Some(p + 1)),
    };
    let fresh: Vec<bool> = (0..blocks.len())
        .map(|i| {
            let block = &blocks[i];
            let apart = || moved(i) || (i + 1 < blocks.len() && moved(i + 1));
            block.source.is_none() || (rewrite && block.editable() && apart())
        })
        .collect();
    for (i, block) in document.blocks.iter().enumerate() {
        let follows = !moved(i) && !fresh[i] && (i == 0 || !fresh[i - 1]);
        untouched &= follows;
        if !follows && i > 0 {
            while !blank_line_end(&out) {
                out.push_str(newline);
            }
        }
        let start = out.len();
        match &block.source {
            Some(source) if !fresh[i] => {
                if follows {
                    out.push_str(&source.prefix);
                }
                out.push_str(&source.text);
            }
            _ => {
                // Two lists in a row are only two if their markers differ.
                let mut taken = Vec::new();
                if let Some((previous, start)) = previous {
                    taken.extend(marker(previous, &out[start..]).filter(|_| family(previous) == family(block)));
                }
                if let Some(next) = blocks.get(i + 1).filter(|n| !fresh[i + 1] && family(n) == family(block)) {
                    taken.extend(next.source.as_ref().and_then(|s| marker(next, &s.text)));
                }
                let text = emit(block, &taken, html).ok_or_else(|| {
                    let text: String = text_of(block).chars().take(20).collect();
                    match mdnote_core::i18n::Lang::current() {
                        mdnote_core::i18n::Lang::Zh => format!("“{text}”无法稳定写成 Markdown，已阻止写入"),
                        mdnote_core::i18n::Lang::En => format!("“{text}” cannot be written as Markdown reliably; nothing was saved"),
                    }
                })?;
                out.push_str(&if newline == "\n" { text } else { text.replace('\n', newline) });
            }
        }
        previous = Some((block, start));
    }
    let last = previous.and_then(|(block, _)| index(block));
    if last.is_some_and(|i| i + 1 == document.count) {
        out.push_str(&document.tail);
        if untouched && !rewrite {
            return Ok((out, fresh, true));
        }
    } else if document.saved.ends_with('\n') && !out.ends_with('\n') {
        out.push_str(newline);
    }
    Ok((out, fresh, false))
}

fn text_of(block: &Block) -> String {
    block.text.text() + &block.children.iter().map(|c| text_of(c)).collect::<String>()
}

/// Whether what follows starts after a blank line.
fn blank_line_end(text: &str) -> bool {
    let mut lines = text.rsplit('\n');
    // A line holding a full-width space is text.
    let mut blank = || lines.next().is_some_and(|l| l.chars().all(is_space));
    blank() && blank()
}

/// Which lists Markdown would run together: bulleted ones with bulleted ones, and so on.
fn family(block: &Block) -> u8 {
    match block.kind {
        Kind::Bullet { .. } | Kind::Tasks => 1,
        Kind::Ordered { .. } => 2,
        _ => 0,
    }
}

fn marker(block: &Block, text: &str) -> Option<char> {
    let text = text.trim_start();
    match family(block) {
        1 => text.chars().next().filter(|c| "-*+".contains(*c)),
        2 => text.trim_start_matches(|c: char| c.is_ascii_digit()).chars().next().filter(|c| ".)".contains(*c)),
        _ => None,
    }
}

/// Reads the result back: same blocks, same content, untouched ones shown exactly as before.
fn verify(document: &Document, out: &str, fresh: &[bool]) -> Result<(), String> {
    let (pieces, _) = split(&out[document.head.len()..]);
    let same = pieces.len() == document.blocks.len()
        && pieces.iter().zip(&document.blocks).zip(fresh).all(|((piece, block), fresh)| match &block.source {
            Some(source) if !fresh => piece.text.trim() == source.text.trim() && alike(&piece.block, block),
            _ => alike(&normalized(&piece.block), &normalized(block)),
        });
    if same { Ok(()) } else { Err(mdnote_core::i18n::Lang::current().pick("保存前校验不一致，已阻止写入", "The check before saving failed; nothing was saved").into()) }
}

/// Equal but for ids and origin.
fn alike(a: &Block, b: &Block) -> bool {
    a.kind == b.kind
        && a.text == b.text
        && a.markup.trim_end() == b.markup.trim_end()
        && a.children.len() == b.children.len()
        && a.children.iter().zip(&b.children).all(|(a, b)| alike(a, b))
}

/// What is left of a block after saving and opening it.
fn normalized(block: &Block) -> Block {
    let mut result = Block { source: None, ..block.clone() };
    if !matches!(block.kind, Kind::Code(_)) {
        result.text = normalize(&block.text);
    }
    result.children = block.children.iter().map(|c| Arc::new(normalized(c))).collect();
    if let Kind::Bullet { tight } | Kind::Ordered { tight, .. } = &mut result.kind {
        // Markdown shows looseness by blank lines between things, where there are such things.
        let blocks = |item: &Arc<Block>| item.children.len();
        if block.children.iter().any(|item| item.children.windows(2).any(|w| !hugs(&w[0], &w[1]))) {
            *tight = false;
        } else if block.children.len() == 1 && block.children.iter().all(|i| blocks(i) == 1) {
            *tight = true;
        }
    }
    result
}

/// Whether `b` can follow `a` without a blank line in a tight list.
fn hugs(a: &Block, b: &Block) -> bool {
    a.kind == Kind::Paragraph && b.kind.is_list()
}

/// One changed block as text that reads back the same, or `None` if there is no such text.
fn emit(block: &Block, taken: &[char], html: bool) -> Option<String> {
    if matches!(block.kind, Kind::Paragraph | Kind::Heading(_)) {
        return leaf(block, if html { &[Mode::Html] } else { &[Mode::Markdown, Mode::Tags, Mode::Html] });
    }
    let reads_back = |text: &String| {
        // Between other paragraphs, so that nothing leaks into or out of it.
        let (pieces, _) = split(&format!("x\n\n{text}\n\nx"));
        matches!(pieces.as_slice(), [before, piece, after]
            if before.text.trim_end() == "x" && after.text == "x"
                && alike(&normalized(&piece.block), &normalized(block)))
    };
    (!html)
        .then(|| markdown(block, taken))
        .flatten()
        .filter(reads_back)
        .or_else(|| [trimmed, normalize].iter().map(|clean| stored(block, true, *clean)).find(reads_back))
}

fn leaf(block: &Block, modes: &[Mode]) -> Option<String> {
    let wanted = normalize(&block.text);
    // The second text is for spaces that are formatted but would be dropped when reading.
    let texts = [trimmed(&block.text), wanted.clone()];
    modes.iter().flat_map(|mode| texts.iter().map(move |text| (*mode, text))).find_map(|(mode, text)| {
        let text = write(block, text, mode)?;
        let (pieces, _) = split(&format!("x\n\n{text}\n\nx"));
        let [before, piece, after] = pieces.as_slice() else { return None };
        (before.text.trim_end() == "x"
            && after.text == "x"
            && piece.block.kind == block.kind
            && normalize(&piece.block.text) == wanted)
            .then_some(text)
    })
}

fn write(block: &Block, rich: &Rich, mode: Mode) -> Option<String> {
    if mode == Mode::Html {
        let (open, close) = block.frame();
        return Some(format!("{open}{}{close}", rich.html()));
    }
    Some(match block.kind {
        Kind::Heading(level) => {
            let mut out = "#".repeat(level as usize);
            if !rich.is_empty() {
                out.push(' ');
                let start = out.len();
                out.push_str(&inline(rich, mode, false)?);
                // A closing run of # would be dropped.
                let text = out.trim_end_matches('#').len();
                if text < out.len() && (text == start || out[..text].ends_with(' ')) {
                    out.insert(text, '\\');
                }
            }
            out
        }
        // Markdown has no empty paragraphs; the old app marks them like this.
        _ if rich.is_empty() => EMPTY.into(),
        _ => inline(rich, mode, true)?,
    })
}

const EMPTY: &str = "<p data-mdnote-empty=\"true\"></p>";

/// A table as Markdown has them, if it is one: a line of text in every cell.
fn gfm(table: &Block) -> Option<String> {
    let grid = tables::grid(table);
    let line = |cell: &Nodes| matches!(cell.as_slice(), [only] if only.kind == Kind::Paragraph);
    let columns: Vec<_> = grid.rows.first()?.iter().map(|c| c.align.clone()).collect();
    let aligned = grid.rows.iter().all(|row| row.iter().map(|c| &c.align).eq(&columns));
    if grid.format(line) == Format::Html || !aligned {
        return None;
    }
    let rows = table.children.iter().map(|row| {
        let cells = row.children.iter().map(|cell| {
            let text = trimmed(&cell.children[0].text);
            let whole = |mode: &Mode| {
                let line = inline(&text, *mode, false)?.replace('|', "\\|");
                (!line.contains('\n')).then_some(line)
            };
            // A line break only exists as a tag here.
            let modes = [Mode::Markdown, Mode::Tags];
            modes.iter().find_map(whole).unwrap_or_else(|| text.html().replace('|', "&#124;"))
        });
        format!("| {} |", cells.collect::<Vec<_>>().join(" | "))
    });
    let mut rows: Vec<String> = rows.collect();
    let line = columns.iter().map(|align| match align.as_deref() {
        Some("left") => ":---",
        Some("center") => ":---:",
        Some("right") => "---:",
        _ => "---",
    });
    rows.insert(1, format!("| {} |", line.collect::<Vec<_>>().join(" | ")));
    Some(rows.join("\n"))
}

/// `taken` are list markers that would join this list with a neighbour.
fn markdown(block: &Block, taken: &[char]) -> Option<String> {
    let choose = |markers: &[char]| markers.iter().copied().find(|m| !taken.contains(m));
    Some(match &block.kind {
        Kind::Paragraph if block.text.is_empty() => String::new(),
        Kind::Paragraph | Kind::Heading(_) => leaf(block, &[Mode::Markdown, Mode::Tags, Mode::Html])?,
        Kind::Rule => "---".into(),
        Kind::Code(language) => {
            let text = block.text.text();
            let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat((longest + 1).max(3));
            let end = if text.is_empty() { "" } else { "\n" };
            format!("{fence}{}\n{text}{end}{fence}", language.as_deref().unwrap_or(""))
        }
        Kind::Quote => children(&block.children, false)?
            .split('\n')
            .map(|line| if line.is_empty() { ">".into() } else { format!("> {line}") })
            .collect::<Vec<_>>()
            .join("\n"),
        Kind::Bullet { .. } | Kind::Ordered { .. } | Kind::Tasks => {
            let mark = if family(block) == 1 { choose(&['-', '*', '+'])? } else { choose(&['.', ')'])? };
            let tight = match block.kind {
                Kind::Bullet { tight } | Kind::Ordered { tight, .. } => tight,
                _ => false,
            };
            let start = if let Kind::Ordered { start, .. } = block.kind { start } else { 1 };
            let width = (start + block.children.len() as u64 - 1).to_string().len();
            let mut items = Vec::with_capacity(block.children.len());
            for (i, item) in block.children.iter().enumerate() {
                let first = match (&block.kind, &item.kind) {
                    (Kind::Ordered { .. }, _) => format!("{:>width$}{mark} ", start + i as u64),
                    (_, Kind::Task(true)) => format!("{mark} [x] "),
                    (_, Kind::Task(false)) => format!("{mark} [ ] "),
                    _ => format!("{mark} "),
                };
                let indent = " ".repeat(if family(block) == 2 { width + 2 } else { 2 });
                let text = children(&item.children, tight)?;
                let mut lines = text.split('\n');
                let mut out = first + lines.next().unwrap_or("");
                for line in lines {
                    out.push('\n');
                    if !line.is_empty() {
                        out.push_str(&indent);
                        out.push_str(line);
                    }
                }
                items.push(out);
            }
            items.join(if tight { "\n" } else { "\n\n" })
        }
        Kind::Table { .. } => gfm(block).unwrap_or_else(|| stored(block, true, trimmed)),
        _ => stored(block, true, trimmed),
    })
}

fn children(blocks: &[Arc<Block>], tight: bool) -> Option<String> {
    let mut out = String::new();
    let mut previous: Option<(&Block, Option<char>)> = None;
    for block in blocks {
        let taken = previous.filter(|(p, _)| family(p) == family(block)).and_then(|(_, m)| m);
        if let Some((previous, _)) = previous {
            out.push_str(if tight && hugs(previous, block) { "\n" } else { "\n\n" });
        }
        let text = markdown(block, taken.as_slice())?;
        previous = Some((block, marker(block, &text)));
        out.push_str(&text);
    }
    Some(out)
}

/// The HTML the old app stores for what Markdown cannot say. It has no blank lines, which would
/// end an HTML block. `clean` takes out the spaces that reading would drop.
pub(crate) fn stored(block: &Block, outermost: bool, clean: fn(&Rich) -> Rich) -> String {
    let text = clean(&block.text);
    let inside = || block.children.iter().map(|c| stored(c, false, clean)).collect::<String>();
    let wrap = |open: &str, close: &str, content: String| {
        let edge = if outermost { "\n" } else { "" };
        format!("{open}{edge}{content}{edge}{close}")
    };
    match &block.kind {
        Kind::Paragraph if outermost && block.text.is_empty() => EMPTY.into(),
        Kind::Rule => "<hr>".into(),
        Kind::Image(picture) => {
            let (open, content, close) = tiptap_dom::stored_picture(picture);
            wrap(&open, close, content)
        }
        Kind::Code(language) => {
            let mut text = String::new();
            tiptap_dom::escape_text(&block.text.text(), &mut text);
            let class = language
                .as_deref()
                .map(|l| format!(" class=\"language-{}\"", tiptap_dom::escape_attr(l)))
                .unwrap_or_default();
            // Reading takes one line break off the end.
            let end = if text.ends_with('\n') { "&#10;" } else { "" };
            format!("<pre><code{class}>{}{end}</code></pre>", text.replace('\n', "&#10;"))
        }
        Kind::Summary => format!("<summary>{}</summary>", text.html()),
        Kind::Table { .. } => {
            let (tag, columns) = tables::table_open(block, false);
            wrap(&tag, "</table>", format!("{columns}<tbody>{}</tbody>", inside()))
        }
        Kind::Toggle(open) => wrap(if *open { "<details open=\"\">" } else { "<details>" }, "</details>", inside()),
        Kind::Callout | Kind::Columns(_) => {
            let (open, close) = block.frame();
            wrap(&open, close, inside())
        }
        Kind::Task(checked) => format!(
            "<li data-checked=\"{checked}\" data-type=\"taskItem\"><label><input type=\"checkbox\"{}><span></span></label><div>{}</div></li>",
            if *checked { " checked=\"checked\"" } else { "" },
            inside()
        ),
        _ => {
            let (open, close) = block.frame();
            format!("{open}{}{}{close}", text.html(), inside())
        }
    }
}

type Chars = Vec<(char, Marks)>;

fn chars(rich: &Rich) -> Chars {
    rich.0.iter().flat_map(|(t, m)| t.chars().map(move |c| (c, m.clone()))).collect()
}

fn rich(chars: Chars) -> Rich {
    let mut rich = Rich::default();
    for (ch, marks) in chars {
        rich.push(ch.encode_utf8(&mut [0; 4]), &marks);
    }
    rich
}

/// Bold, italic and strike cannot begin or end with whitespace in Markdown; the old serializer
/// moves such whitespace out of them, and so does this.
fn expel(chars: &mut Chars) {
    let marks: [fn(&mut Marks) -> &mut bool; 3] =
        [|m| &mut m.bold, |m| &mut m.italic, |m| &mut m.strike];
    for mark in marks {
        let mut i = 0;
        while i < chars.len() {
            let start = i;
            while i < chars.len() && *mark(&mut chars[i].1) {
                i += 1;
            }
            let (mut a, mut b) = (start, i);
            while a < b && chars[a].0.is_whitespace() {
                *mark(&mut chars[a].1) = false;
                a += 1;
            }
            while b > a && chars[b - 1].0.is_whitespace() {
                b -= 1;
                *mark(&mut chars[b].1) = false;
            }
            i = i.max(start + 1);
        }
    }
}

/// What is left of a block after saving and opening it: like when reading a file, runs of
/// ASCII whitespace are one space, and none at the edges or after a line break. The old app
/// loses the same ones, so they are no reason to refuse saving.
fn normalize(text: &Rich) -> Rich {
    let mut out: Chars = Vec::new();
    let mut strip = true;
    for (ch, marks) in chars(text) {
        if ch == '\n' {
            out.push((ch, Marks::default()));
            strip = true;
        } else if !is_space(ch) {
            out.push((ch, marks));
            strip = false;
        } else if !strip {
            out.push((' ', marks));
            strip = true;
        }
    }
    if out.last().is_some_and(|(c, _)| *c == ' ') {
        out.pop();
    }
    expel(&mut out);
    rich(out)
}

/// The text to write: without the whitespace the reader would drop at line starts and at the
/// end (at a line start it could even turn the block into code).
fn trimmed(text: &Rich) -> Rich {
    let mut out: Chars = Vec::new();
    let mut strip = true;
    for (ch, marks) in chars(text) {
        if strip && ch != '\n' && is_space(ch) {
            continue;
        }
        strip = ch == '\n';
        out.push((ch, marks));
    }
    while out.last().is_some_and(|(c, _)| *c != '\n' && is_space(*c)) {
        out.pop();
    }
    rich(out)
}

#[derive(Clone, PartialEq)]
struct Delimiter {
    open: String,
    close: String,
    link: bool,
}

/// Outermost first, as `Marks::tags`, but without code, which is written with its text.
fn delimiters(marks: &Marks, mode: Mode, text: &str) -> Vec<Delimiter> {
    let html = |marks: &Marks| {
        marks.tags().into_iter().map(|(open, close)| Delimiter { open, close: close.into(), link: false })
    };
    if mode == Mode::Tags {
        return html(marks).collect();
    }
    let mut result = Vec::new();
    // What Markdown lacks stays HTML, on the same side of the links and emphasis as in the old
    // app's mark order.
    let outer = Marks {
        underline_color: marks.underline_color.clone(),
        underline: marks.underline.filter(|u| *u == crate::blocks::Underline::Wavy),
        ..Marks::default()
    };
    result.extend(html(&outer));
    if let Some(attrs) = &marks.link {
        let get = |name: &str| attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        let href = get("href").unwrap_or("");
        let title = get("title");
        if attrs.iter().any(|(k, _)| k != "href" && k != "title") {
            result.extend(html(&Marks { link: marks.link.clone(), ..Marks::default() }));
        } else if title.is_none() && text == href && href.contains(':') {
            result.push(Delimiter { open: "<".into(), close: ">".into(), link: true });
        } else {
            let mut close = String::from("](");
            for ch in href.chars() {
                if matches!(ch, '(' | ')' | '"') {
                    close.push('\\');
                }
                close.push(ch);
            }
            if let Some(title) = title {
                close.push_str(&format!(" \"{}\"", title.replace('\\', "\\\\").replace('"', "\\\"")));
            }
            close.push(')');
            result.push(Delimiter { open: "[".into(), close, link: true });
        }
    }
    for (on, mark) in [(marks.bold, "**"), (marks.italic, "*"), (marks.strike, "~~")] {
        if on {
            result.push(Delimiter { open: mark.into(), close: mark.into(), link: false });
        }
    }
    let inner = Marks {
        underline: marks.underline.filter(|u| *u != crate::blocks::Underline::Wavy),
        color: marks.color.clone(),
        highlight: marks.highlight.clone(),
        mention: marks.mention,
        ..Marks::default()
    };
    result.extend(html(&inner));
    result
}

/// `None` if a delimiter would not work where it has to stand.
fn inline(text: &Rich, mode: Mode, block_start: bool) -> Option<String> {
    let mut chars = chars(text);
    expel(&mut chars);
    // Formatting continues across a line break only if both sides have it.
    for i in 0..chars.len() {
        if chars[i].0 == '\n' {
            let next = chars.get(i + 1).map(|c| c.1.clone()).unwrap_or_default();
            let before = if i > 0 { chars[i - 1].1.clone() } else { Marks::default() };
            let mut both = if before == next { next } else { Marks::default() };
            both.code = false;
            chars[i].1 = both;
        }
    }
    let mut out = String::new();
    // Emphasis written so far: start, end, whether it opens.
    let mut emphasis: Vec<(usize, usize, bool)> = Vec::new();
    let mut put = |out: &mut String, text: &str, open: bool| {
        out.push_str(text);
        if text.starts_with(['*', '~']) {
            emphasis.push((out.len() - text.len(), out.len(), open));
        }
    };
    let mut active: Vec<Delimiter> = Vec::new();
    let mut line_start = block_start;
    for (run, marks) in &rich(chars).mentions().0 {
        let mut want = delimiters(marks, mode, run);
        // Keep what is open and still wanted, whatever the order, to avoid closing and
        // reopening formatting in the middle of a word.
        let keep = active.iter().take_while(|d| want.contains(d)).count();
        for delimiter in active.drain(keep..).rev() {
            put(&mut out, &delimiter.close, false);
        }
        want.retain(|d| !active.contains(d));
        for delimiter in want {
            if delimiter.link && delimiter.open == "[" && out.ends_with('!') {
                out.insert(out.len() - 1, '\\');
            }
            put(&mut out, &delimiter.open, true);
            line_start = false;
            active.push(delimiter);
        }
        if marks.chip.is_some() {
            out.push_str(&Rich::new(run, Marks { chip: marks.chip.clone(), ..Marks::default() }).html());
            line_start = false;
            continue;
        }
        let autolink = active.last().is_some_and(|d| d.link && d.open == "<");
        for (i, line) in run.split('\n').enumerate() {
            if i > 0 {
                out.push_str("\\\n");
                line_start = true;
            }
            if line.is_empty() {
                continue;
            }
            if marks.code && mode == Mode::Markdown {
                code(line, &mut out);
            } else if autolink {
                out.push_str(line);
            } else {
                escape(line, line_start, &mut out);
            }
            line_start = false;
        }
    }
    for delimiter in active.into_iter().rev() {
        put(&mut out, &delimiter.close, false);
    }
    emphasis_works(&out, &emphasis).then_some(out)
}

/// CommonMark's rules for what may open and close emphasis, strictly. pulldown-cmark is laxer
/// (`a~~（b）~~`), but the old app and other Markdown programs are not.
fn emphasis_works(text: &str, marks: &[(usize, usize, bool)]) -> bool {
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    // Parsers disagree on symbols and emoji, so those never count in our favour.
    let maybe = |c: Option<char>| c.is_some_and(|c| !c.is_alphanumeric() && !c.is_whitespace());
    let surely = |c: Option<char>| {
        c.is_some_and(|c| {
            c.is_ascii_punctuation()
                || matches!(c, '、'..='〃' | '〈'..='】' | '〔'..='〟' | '‐'..='‧' | '！'..='＃' | '％'..='＊' | '，'..='／' | '：' | '；' | '？' | '＠')
        })
    };
    let mut rest = marks;
    while let Some(&(start, mut end, open)) = rest.first() {
        // Touching delimiters of the same character are read as one.
        let same = |at: usize| text.as_bytes()[at] == text.as_bytes()[start];
        let mut count = 1;
        while let Some(&(_, next_end, next_open)) = rest.get(count).filter(|m| m.0 == end && same(m.0)) {
            if next_open != open {
                return false;
            }
            end = next_end;
            count += 1;
        }
        rest = &rest[count..];
        let (before, after) = (text[..start].chars().next_back(), text[end..].chars().next());
        let (inside, outside) = if open { (after, before) } else { (before, after) };
        if space(inside) || (maybe(inside) && !space(outside) && !surely(outside)) {
            return false;
        }
    }
    true
}

fn code(text: &str, out: &mut String) {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if longest > 0 { " " } else { "" };
    out.push_str(&format!("{fence}{pad}{text}{pad}{fence}"));
}

fn escape(text: &str, line_start: bool, out: &mut String) {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let mut rest = text;
    if line_start {
        let blank = |s: &str| s.chars().next().is_none_or(char::is_whitespace);
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let hashes = text.bytes().take_while(|b| *b == b'#').count();
        let marker = match text.as_bytes()[0] {
            b'-' | b'|' | b'=' => true,
            b'+' => blank(&text[1..]),
            b'#' => hashes <= 6 && blank(&text[hashes..]),
            // A table's delimiter row.
            b':' => text.chars().all(|c| matches!(c, ':' | '-' | '|' | ' ')),
            _ => false,
        };
        if marker {
            out.push('\\');
            out.push_str(&text[..1]);
            rest = &text[1..];
        } else if (1..=9).contains(&digits)
            && text[digits..].starts_with(['.', ')'])
            && blank(&text[digits + 1..])
        {
            out.push_str(&text[..digits]);
            out.push('\\');
            out.push_str(&text[digits..digits + 1]);
            rest = &text[digits + 1..];
        }
    }
    let mut previous = None;
    let mut iter = rest.char_indices().peekable();
    while let Some((i, ch)) = iter.next() {
        let next = iter.peek().map(|(_, c)| *c);
        match ch {
            '`' | '*' | '\\' | '~' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            '_' => {
                if !(word(previous) && word(next)) {
                    out.push('\\');
                }
                out.push(ch);
            }
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            // Only where it would read as an entity.
            '&' if entity(&rest[i + 1..]) => out.push_str("&amp;"),
            _ => out.push(ch),
        }
        previous = Some(ch);
    }
}

fn entity(text: &str) -> bool {
    text.split_once(';').is_some_and(|(name, _)| {
        let name = name.strip_prefix('#').unwrap_or(name);
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}
