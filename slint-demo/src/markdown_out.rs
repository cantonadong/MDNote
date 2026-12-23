//! Writes the block model back to Markdown.
//!
//! Untouched blocks keep their bytes. A changed block is written the way the old app
//! (tiptap-markdown 0.9) would, read back, and only used if it still says the same; otherwise
//! it falls back to HTML. The whole file is read back once more before it may be written.

use crate::blocks::{Block, Document, Kind, Marks, Rich, split};
use crate::tiptap_dom::is_space;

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
    let newline = match document.saved.find('\n') {
        Some(i) if document.saved[..i].ends_with('\r') => "\r\n",
        _ => "\n",
    };
    let mut out = document.head.clone();
    let mut previous: Option<&Block> = None;
    let mut untouched = true;
    let index = |block: &Block| block.source.as_ref().map(|s| s.index);
    for (i, block) in document.blocks.iter().enumerate() {
        let follows = match previous {
            None => index(block) == Some(0),
            Some(previous) => index(previous).is_some_and(|p| index(block) == Some(p + 1)),
        };
        untouched &= follows;
        if !follows && i > 0 {
            while !blank_line_end(&out) {
                out.push_str(newline);
            }
        }
        match &block.source {
            Some(source) => {
                if follows {
                    out.push_str(&source.prefix);
                }
                out.push_str(&source.text);
            }
            None => out.push_str(&emit(block, newline).ok_or_else(|| {
                let text: String = block.text.text().chars().take(20).collect();
                format!("“{text}”无法稳定写成 Markdown，已阻止写入")
            })?),
        }
        previous = Some(block);
    }
    let last = previous.and_then(index);
    if last.is_some_and(|i| i + 1 == document.count) {
        out.push_str(&document.tail);
        if untouched {
            return Ok(out);
        }
    } else if document.saved.ends_with('\n') && !out.ends_with('\n') {
        out.push_str(newline);
    }
    verify(document, &out)?;
    Ok(out)
}

/// Whether what follows starts after a blank line.
fn blank_line_end(text: &str) -> bool {
    let mut lines = text.rsplit('\n');
    // A line holding a full-width space is text.
    let mut blank = || lines.next().is_some_and(|l| l.chars().all(is_space));
    blank() && blank()
}

/// Reads the result back: same blocks, same content, untouched ones shown exactly as before.
fn verify(document: &Document, out: &str) -> Result<(), String> {
    let (pieces, _) = split(&out[document.head.len()..]);
    let same = pieces.len() == document.blocks.len()
        && pieces.iter().zip(&document.blocks).all(|(piece, block)| {
            piece.kind == block.kind
                && match &block.source {
                    Some(source) => {
                        piece.text.trim() == source.text.trim()
                            && piece.rich == block.text
                            && piece.markup.trim_end() == block.markup.trim_end()
                    }
                    None => normalize(&piece.rich) == normalize(&block.text),
                }
        });
    if same { Ok(()) } else { Err("保存前校验不一致，已阻止写入".into()) }
}

/// One changed block as text that reads back the same, or `None` if there is no such text.
fn emit(block: &Block, newline: &str) -> Option<String> {
    let wanted = normalize(&block.text);
    // The second text is for spaces that are formatted but would be dropped when reading.
    let texts = [trimmed(&block.text), wanted.clone()];
    let modes = [Mode::Markdown, Mode::Tags, Mode::Html];
    modes.iter().flat_map(|mode| texts.iter().map(move |text| (*mode, text))).find_map(|(mode, text)| {
        let text = write(block, text, mode, newline)?;
        // Between other paragraphs, so that nothing leaks into or out of it.
        let context = format!("x{newline}{newline}{text}{newline}{newline}x");
        let (pieces, _) = split(&context);
        let [before, piece, after] = pieces.as_slice() else { return None };
        (before.text.trim_end() == "x"
            && after.text == "x"
            && piece.kind == block.kind
            && normalize(&piece.rich) == wanted)
            .then_some(text)
    })
}

fn write(block: &Block, rich: &Rich, mode: Mode, newline: &str) -> Option<String> {
    if mode == Mode::Html {
        let tag = block.tag();
        return Some(format!("<{tag}>{}</{tag}>", rich.html(None)));
    }
    Some(match block.kind {
        Kind::Heading(level) => {
            let mut out = "#".repeat(level as usize);
            if !rich.is_empty() {
                out.push(' ');
                let start = out.len();
                out.push_str(&inline(rich, mode, newline, false)?);
                // A closing run of # would be dropped.
                let text = out.trim_end_matches('#').len();
                if text < out.len() && (text == start || out[..text].ends_with(' ')) {
                    out.insert(text, '\\');
                }
            }
            out
        }
        // Markdown has no empty paragraphs; the old app marks them like this.
        _ if rich.is_empty() => "<p data-mdnote-empty=\"true\"></p>".into(),
        _ => inline(rich, mode, newline, true)?,
    })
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
        ..Marks::default()
    };
    result.extend(html(&inner));
    result
}

/// `None` if a delimiter would not work where it has to stand.
fn inline(text: &Rich, mode: Mode, newline: &str, block_start: bool) -> Option<String> {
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
    for (run, marks) in &rich(chars).0 {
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
        let autolink = active.last().is_some_and(|d| d.link && d.open == "<");
        for (i, line) in run.split('\n').enumerate() {
            if i > 0 {
                out.push('\\');
                out.push_str(newline);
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
