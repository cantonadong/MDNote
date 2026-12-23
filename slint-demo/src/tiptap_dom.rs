//! Turns the Markdown/HTML of a note into the DOM shape the old Tiptap editor produced, so the
//! reused editor CSS renders identically in Blitz. Shapes follow frontend/src/lib/editor/nodes/*
//! and a real export from the old app (ProseMirror trailing breaks, taskItem node view, etc.).

use crate::blocks::Picture;
use ego_tree::NodeRef;
use scraper::{ElementRef, Html, Node};

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];
const BLOCK: &[&str] = &[
    "p", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "details", "div", "pre", "table", "hr",
    "blockquote", "figure",
];
pub const TRAILING_BREAK: &str = "<br class=\"ProseMirror-trailingBreak\">";
const CODE_LANGUAGES: &[(&str, &str)] = &[("plaintext", "纯文本"), ("sql", "SQL"), ("java", "Java")];

/// The DOM of one piece of a note, and how many top-level nodes it consists of.
pub fn render(markup: &str) -> (String, usize) {
    let fragment = Html::parse_fragment(markup);
    let mut out = String::with_capacity(markup.len() * 2);
    let count = blocks(&mut out, fragment.root_element());
    (out, count)
}

/// Tiptap 3's StarterKit TrailingNode: a document whose last block is not a paragraph gets an
/// empty paragraph appended, which the old app shows and scrolls. It is not part of the note.
pub fn needs_trailing(last_html: &str) -> bool {
    !last_html.ends_with("</p>")
}

/// Whether the markup starts / ends with a loose inline run. Two such runs meeting would become
/// one paragraph, so the pieces holding them cannot be rendered separately.
pub fn loose_edges(markup: &str) -> (bool, bool) {
    let fragment = Html::parse_fragment(markup);
    let loose: Vec<bool> = fragment
        .root_element()
        .children()
        .filter(|node| match node.value() {
            Node::Text(text) => !text.trim().is_empty(),
            Node::Element(_) => true,
            _ => false,
        })
        .map(|node| {
            !is_block(&node) && ElementRef::wrap(node).is_none_or(|e| name(e) != "img")
        })
        .collect();
    (
        loose.first().copied().unwrap_or(false),
        loose.last().copied().unwrap_or(false),
    )
}

pub fn escape_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

pub fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

fn open_tag(out: &mut String, name: &str, attrs: &[(&str, String)]) {
    out.push('<');
    out.push_str(name);
    for (key, value) in attrs {
        out.push(' ');
        out.push_str(key);
        out.push_str("=\"");
        out.push_str(&escape_attr(value));
        out.push('"');
    }
    out.push('>');
}

fn attrs<'a>(element: ElementRef<'a>, skip: &[&str]) -> Vec<(&'a str, String)> {
    element
        .value()
        .attrs()
        .filter(|(key, _)| !skip.contains(key))
        .map(|(key, value)| (key, value.to_string()))
        .collect()
}

fn name(element: ElementRef<'_>) -> &str {
    element.value().name()
}

fn is_block(node: &NodeRef<'_, Node>) -> bool {
    ElementRef::wrap(*node).is_some_and(|e| BLOCK.contains(&name(e)))
}

pub fn is_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n' | '\u{c}')
}

/// Whitespace of one textblock as the old app reads it. Shared with the block model
/// (blocks.rs), so text offsets mean the same in both.
///
/// ProseMirror's DOMParser collapses ASCII whitespace runs (including soft line breaks) to one
/// space and drops them at the start, after a hard break and after another space; full-width
/// spaces are text. tiptap-markdown removes a newline that directly follows an element.
pub struct Spaces {
    strip: bool,
}

impl Spaces {
    pub fn new() -> Self {
        Self { strip: true }
    }

    pub fn text(&mut self, node: NodeRef<'_, Node>) -> String {
        let Node::Text(text) = node.value() else {
            return String::new();
        };
        let mut text: &str = text;
        if node.prev_sibling().is_some_and(|n| n.value().is_element()) {
            text = text.strip_prefix('\n').unwrap_or(text);
        }
        let mut result = String::with_capacity(text.len());
        for ch in text.chars() {
            if !is_space(ch) {
                result.push(ch);
                self.strip = false;
            } else if !self.strip {
                result.push(' ');
                self.strip = true;
            }
        }
        result
    }

    /// Call for every inline element: only `<br>` makes following whitespace disappear.
    pub fn element(&mut self, tag: &str) {
        if tag == "br" {
            self.strip = true;
        } else if tag == "img" {
            self.strip = false;
        }
    }
}

/// Block container: inline runs between blocks become paragraphs, as ProseMirror's schema does.
/// Returns how many nodes were written.
fn blocks(out: &mut String, parent: ElementRef<'_>) -> usize {
    let mut run: Vec<NodeRef<'_, Node>> = Vec::new();
    let mut count = 0;
    let mut length = out.len();
    let mut counted = |out: &String| {
        count += usize::from(out.len() > length);
        length = out.len();
    };
    let flush = |out: &mut String, run: &mut Vec<NodeRef<'_, Node>>| {
        let has_content = run.iter().any(|node| match node.value() {
            Node::Text(text) => !text.trim().is_empty(),
            Node::Element(_) => true,
            _ => false,
        });
        if has_content {
            paragraph(out, "p", &[], run.iter().copied());
        }
        run.clear();
    };
    for node in parent.children() {
        if is_block(&node) {
            flush(out, &mut run);
            counted(out);
            let element = ElementRef::wrap(node).unwrap();
            let is_img = |n: &NodeRef<'_, Node>| ElementRef::wrap(*n).is_some_and(|e| name(e) == "img");
            let img = element.children().find(is_img).and_then(ElementRef::wrap);
            match img.filter(|img| name(element) == "p" && !textblock_is_empty_except(element, *img)) {
                // The old app takes pictures out of paragraphs, which end and begin again there.
                Some(_) => {
                    let mut part = Vec::new();
                    for child in element.children() {
                        if !is_img(&child) {
                            part.push(child);
                            continue;
                        }
                        if !part.is_empty() {
                            paragraph(out, "p", &attrs(element, &[]), part.drain(..));
                            counted(out);
                        }
                        image(out, ElementRef::wrap(child).unwrap());
                        counted(out);
                    }
                    if !part.is_empty() {
                        paragraph(out, "p", &attrs(element, &[]), part.into_iter());
                    }
                }
                None => block(out, element),
            }
            counted(out);
        } else if ElementRef::wrap(node).is_some_and(|e| name(e) == "img") {
            flush(out, &mut run);
            counted(out);
            image(out, ElementRef::wrap(node).unwrap());
            counted(out);
        } else {
            run.push(node);
        }
    }
    flush(out, &mut run);
    counted(out);
    count
}

fn textblock_is_empty(element: ElementRef<'_>) -> bool {
    element.children().all(|node| match node.value() {
        Node::Text(text) => text.trim().is_empty(),
        Node::Element(_) => false,
        _ => true,
    })
}

fn paragraph<'a>(
    out: &mut String,
    tag: &str,
    attributes: &[(&str, String)],
    children: impl Iterator<Item = NodeRef<'a, Node>>,
) {
    open_tag(out, tag, attributes);
    let start = out.len();
    let mut spaces = Spaces::new();
    for node in children {
        inline_node(out, node, &mut spaces);
    }
    // Trim the collapsed leading/trailing space ProseMirror would not keep.
    let trimmed_end = out[start..].trim_end_matches(' ').len();
    out.truncate(start + trimmed_end);
    if out.len() == start || out.ends_with("<br>") {
        out.push_str(TRAILING_BREAK);
    }
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

fn inline_node(out: &mut String, node: NodeRef<'_, Node>, spaces: &mut Spaces) {
    match node.value() {
        Node::Text(_) => escape_text(&spaces.text(node), out),
        Node::Element(_) => {
            let element = ElementRef::wrap(node).unwrap();
            let tag = name(element);
            spaces.element(tag);
            open_tag(out, tag, &attrs(element, &[]));
            if VOID.contains(&tag) {
                return;
            }
            for child in node.children() {
                inline_node(out, child, spaces);
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
        _ => {}
    }
}

fn block(out: &mut String, element: ElementRef<'_>) {
    match name(element) {
        tag @ ("p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") => {
            // A paragraph holding only an image is the image block itself.
            let mut elements = element.children().filter_map(ElementRef::wrap);
            if let (Some(only), None) = (elements.next(), elements.next()) {
                if name(only) == "img" && textblock_is_empty_except(element, only) {
                    image(out, only);
                    return;
                }
            }
            let attributes = attrs(element, &["data-mdnote-empty"]);
            paragraph(out, tag, &attributes, element.children());
        }
        "ul" | "ol" => list(out, element),
        "details" => details(out, element),
        "pre" => code_block(out, element),
        "table" => table(out, element),
        "hr" => out.push_str("<hr>"),
        "figure" if element.value().attr("data-type") == Some("mdnote-image") => {
            if let Some(img) = element
                .descendants()
                .filter_map(ElementRef::wrap)
                .find(|e| name(*e) == "img")
            {
                image_with(out, element, img);
            }
        }
        tag => {
            // callout / columns / column / blockquote and unknown blocks keep their attributes.
            open_tag(out, tag, &attrs(element, &[]));
            blocks(out, element);
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
    }
}

fn textblock_is_empty_except(element: ElementRef<'_>, keep: ElementRef<'_>) -> bool {
    element.children().all(|node| match node.value() {
        Node::Text(text) => text.trim().is_empty(),
        Node::Element(_) => node.id() == keep.id(),
        _ => true,
    })
}

/// Whether a task item is checked, and the element holding its content. Markdown puts the check
/// box in front of the text; HTML as the old app stores it has a label and a `<div>`.
enum TaskBody<'a> {
    Inline(ElementRef<'a>),
    Div(ElementRef<'a>),
}

fn task(item: ElementRef<'_>) -> Option<(bool, TaskBody<'_>)> {
    fn first(parent: ElementRef<'_>) -> Option<ElementRef<'_>> {
        parent
            .children()
            .find(|n| !matches!(n.value(), Node::Text(t) if t.trim().is_empty()))
            .and_then(ElementRef::wrap)
    }
    let is_checkbox = |e: &ElementRef<'_>| name(*e) == "input" && e.value().attr("type") == Some("checkbox");
    let candidate = first(item)?;
    if name(candidate) == "label" {
        first(candidate).filter(is_checkbox)?;
        let mut rest = item.children().filter_map(ElementRef::wrap).skip(1);
        let body = rest.next().filter(|e| name(*e) == "div" && e.value().attrs().next().is_none())?;
        let checked = matches!(item.value().attr("data-checked"), Some("" | "true"));
        return rest.next().is_none().then_some((checked, TaskBody::Div(body)));
    }
    let candidate = if name(candidate) == "p" { first(candidate)? } else { candidate };
    is_checkbox(&candidate).then(|| (candidate.value().attr("checked").is_some(), TaskBody::Inline(candidate)))
}

/// A task item up to its content. The check box takes the slot of Tiptap's
/// `<input type=checkbox>`; build.rs retargets its CSS.
pub fn task_open(checked: bool) -> String {
    format!(
        "<li data-checked=\"{checked}\" data-type=\"taskItem\"><label><span class=\"mdnote-checkbox\" role=\"checkbox\" data-checked=\"{checked}\"></span><span></span></label><div>"
    )
}
fn list(out: &mut String, element: ElementRef<'_>) {
    let tag = name(element);
    let items: Vec<_> = element
        .children()
        .filter_map(ElementRef::wrap)
        .filter(|e| name(*e) == "li")
        .collect();
    let tasks: Option<Vec<_>> = items.iter().map(|i| task(*i)).collect();
    if let Some(tasks) = tasks.filter(|t| tag == "ul" && !t.is_empty()) {
        out.push_str("<ul data-type=\"taskList\">");
        for (item, (checked, body)) in items.into_iter().zip(tasks) {
            out.push_str(&task_open(checked));
            match body {
                TaskBody::Div(body) => blocks(out, body),
                TaskBody::Inline(checkbox) => {
                    // Same content minus the checkbox marker.
                    let content = item.html().replacen(&checkbox.html(), "", 1);
                    let inner = Html::parse_fragment(&content);
                    let li = inner.root_element().children().filter_map(ElementRef::wrap).next();
                    blocks(out, li.unwrap_or(inner.root_element()))
                }
            };
            out.push_str("</div></li>");
        }
        out.push_str("</ul>");
        return;
    }    let tight = items.iter().all(|item| {
        !item
            .children()
            .filter_map(ElementRef::wrap)
            .any(|c| name(c) == "p")
    });
    let mut attributes = attrs(element, &["start"]);
    if let Some(start) = element.value().attr("start").filter(|s| *s != "1") {
        attributes.push(("start", start.into()));
    }
    if tight {
        attributes.push(("class", "tight".into()));
        attributes.push(("data-tight", "true".into()));
    }
    open_tag(out, tag, &attributes);
    for item in items {
        open_tag(out, "li", &attrs(item, &[]));
        blocks(out, item);
        out.push_str("</li>");
    }
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

fn details(out: &mut String, element: ElementRef<'_>) {
    let mut attributes = vec![("class", "toggle-list".to_string())];
    if element.value().attr("open").is_some() {
        attributes.push(("open", String::new()));
    }
    open_tag(out, "details", &attributes);
    let summary = element
        .children()
        .filter_map(ElementRef::wrap)
        .find(|e| name(*e) == "summary");
    out.push_str("<summary><span class=\"toggle-icon\" contenteditable=\"false\"></span>");
    match summary {
        Some(summary) => paragraph(out, "span", &[("class", "toggle-title".into())], summary.children()),
        None => paragraph(out, "span", &[("class", "toggle-title".into())], std::iter::empty()),
    }
    out.push_str("</summary>");
    let body = element.html();
    let body = summary.map_or(body.clone(), |s| body.replacen(&s.html(), "", 1));
    let inner = Html::parse_fragment(&body);
    if let Some(details) = inner.root_element().children().filter_map(ElementRef::wrap).next() {
        blocks(out, details);
    }
    out.push_str("</details>");
}

fn code_block(out: &mut String, element: ElementRef<'_>) {
    let code = element
        .children()
        .filter_map(ElementRef::wrap)
        .find(|e| name(*e) == "code");
    let language = code
        .and_then(|c| c.value().attr("class"))
        .and_then(|c| c.split_whitespace().find_map(|p| p.strip_prefix("language-")));
    let text: String = element.text().collect();
    self::code(out, language, text.strip_suffix('\n').unwrap_or(&text));
}

/// Same token spans as the old lowlight decorations (one span per classed text leaf).
/// `composing` underlines an input method's pending text.
pub fn code_text(language: Option<&str>, text: &str, notes: &[crate::blocks::Note]) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut at = 0;
    for (token, classes) in crate::highlight::tokens(language.unwrap_or("plaintext"), text) {
        if !classes.is_empty() {
            open_tag(&mut out, "span", &[("class", classes.join(" "))]);
        }
        let end = at + token.len();
        let mut cuts = vec![at, end];
        cuts.extend(notes.iter().flat_map(|n| [n.from.clamp(at, end), n.to.clamp(at, end)]));
        cuts.sort_unstable();
        for cut in cuts.windows(2).filter(|c| c[0] < c[1]) {
            let over: Vec<_> = notes.iter().filter(|n| n.from <= cut[0] && cut[1] <= n.to).collect();
            over.iter().for_each(|n| open_tag(&mut out, "span", &[("class", n.class.into())]));
            escape_text(&token[cut[0] - at..cut[1] - at], &mut out);
            over.iter().for_each(|_| out.push_str("</span>"));
        }
        if !classes.is_empty() {
            out.push_str("</span>");
        }
        at += token.len();
    }
    if text.is_empty() || text.ends_with('\n') {
        out.push_str(TRAILING_BREAK);
    }
    out
}

pub fn code(out: &mut String, language: Option<&str>, text: &str) {
    out.push_str("<div class=\"code-block-shell\"><pre>");
    let class: Vec<_> = language.map(|l| ("class", format!("language-{l}"))).into_iter().collect();
    open_tag(out, "code", &class);
    out.push_str(&code_text(language, text, &[]));
    let language = language.unwrap_or("plaintext");    // Blitz does not paint <select>; a span with the same class shows the closed picker, and the
    // option list is a Slint popup. Like Chromium's menulist, every option is laid out so the
    // widest one sets the width; only the selected one is visible. An unknown language selects
    // nothing (the old `select.value = "..."` left it blank).
    out.push_str("</code></pre>");
    open_tag(
        out,
        "span",
        &[
            ("class", "code-language-select".into()),
            ("data-value", language.to_string()),
            ("aria-label", "Code language".into()),
        ],
    );
    out.push_str("<span class=\"mdnote-select-value\">");
    for (value, label) in CODE_LANGUAGES {
        if *value == language {
            out.push_str("<span class=\"mdnote-selected\">");
        } else {
            out.push_str("<span>");
        }
        escape_text(label, out);
        out.push_str("</span>");
    }
    out.push_str(
        "</span><svg width=\"10\" height=\"6\" viewBox=\"0 0 10 6\"><path \
         d=\"M1 1.17l4 3.67 4-3.67\" fill=\"none\" stroke=\"currentColor\" \
         stroke-width=\"1.3\"/></svg></span></div>",
    );
}

/// The rows of a table, without those of tables in its cells.
pub fn rows(table: ElementRef<'_>) -> Vec<ElementRef<'_>> {
    let parts = table.children().filter_map(ElementRef::wrap);
    let rows = parts.flat_map(|part| if name(part) == "tr" { vec![part] } else { part.children().filter_map(ElementRef::wrap).collect() });
    rows.filter(|e| name(*e) == "tr").collect()
}

fn table(out: &mut String, element: ElementRef<'_>) {
    out.push_str("<div class=\"tableWrapper\">");
    let rows = rows(element);
    let colgroup = element
        .children()
        .filter_map(ElementRef::wrap)
        .find(|e| name(*e) == "colgroup");
    let columns = rows
        .first()
        .map(|row| {
            row.children()
                .filter_map(ElementRef::wrap)
                .filter(|c| matches!(name(*c), "td" | "th"))
                .map(|c| c.value().attr("colspan").and_then(|v| v.parse().ok()).unwrap_or(1usize))
                .sum::<usize>()
        })
        .unwrap_or(0);
    let mut attributes = attrs(element, &[]);
    if colgroup.is_none() && !attributes.iter().any(|(k, _)| *k == "style") {
        // Tiptap's TableView default for tables without stored widths (cellMinWidth 25px).
        attributes.push(("style", format!("min-width: {}px;", columns * 25)));
    }
    // Blitz lays collapsed borders out as gutters *between* tracks (plus one on each outer
    // edge), while Chrome counts them inside the column widths. Shrinking each stored column
    // by the 1px cell border gives the same cell content width as the old app and keeps the
    // table inside the reading column.
    let mut col_widths = Vec::new();
    if let Some(colgroup) = colgroup {
        for col in colgroup.children().filter_map(ElementRef::wrap) {
            let width = col.value().attr("style").and_then(|style| {
                style.split(';').find_map(|d| {
                    let (key, value) = d.split_once(':')?;
                    (key.trim() == "width")
                        .then(|| value.trim().strip_suffix("px")?.trim().parse::<f32>().ok())
                        .flatten()
                })
            });
            col_widths.push(width);
        }
        if col_widths.iter().all(Option::is_some) && !col_widths.is_empty() {
            let total: f32 = col_widths.iter().flatten().map(|w| w - 1.).sum::<f32>()
                + col_widths.len() as f32
                + 1.;
            for (key, value) in attributes.iter_mut() {
                if *key == "style" && value.contains("width") && !value.contains("min-width") {
                    *value = format!("width: {total}px;");
                }
            }
        }
    }
    open_tag(out, "table", &attributes);
    match colgroup {
        Some(colgroup) => {
            out.push_str("<colgroup>");
            for (col, width) in colgroup.children().filter_map(ElementRef::wrap).zip(col_widths) {
                match width {
                    Some(width) => {
                        out.push_str(&format!("<col style=\"width: {}px;\">", width - 1.))
                    }
                    None => out.push_str(&col.html()),
                }
            }
            out.push_str("</colgroup>");
        }
        None => {
            out.push_str("<colgroup>");
            for _ in 0..columns {
                out.push_str("<col style=\"min-width: 25px;\">");
            }
            out.push_str("</colgroup>");
        }
    }
    out.push_str("<tbody>");
    for row in rows {
        open_tag(out, "tr", &attrs(row, &[]));
        for cell in row
            .children()
            .filter_map(ElementRef::wrap)
            .filter(|c| matches!(name(*c), "td" | "th"))
        {
            let mut attributes = attrs(cell, &["align"]);
            for key in ["colspan", "rowspan"] {
                if !attributes.iter().any(|(k, _)| *k == key) {
                    attributes.push((key, "1".into()));
                }
            }
            if let Some(align) = cell.value().attr("align") {
                attributes.push(("style", format!("text-align: {align};")));
            }
            open_tag(out, name(cell), &attributes);
            if cell.children().filter_map(ElementRef::wrap).any(|c| BLOCK.contains(&name(c)) || name(c) == "img") {
                blocks(out, cell);
            } else if textblock_is_empty(cell) {
                out.push_str("<p>");
                out.push_str(TRAILING_BREAK);
                out.push_str("</p>");
            } else {
                paragraph(out, "p", &[], cell.children());
            }
            out.push_str("</");
            out.push_str(name(cell));
            out.push('>');
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table></div>");
}

fn image(out: &mut String, img: ElementRef<'_>) {
    image_with(out, img, img);
}

/// `source` carries the figure-level attributes (centered / width) when the note stored a figure.
fn image_with(out: &mut String, source: ElementRef<'_>, img: ElementRef<'_>) {
    // Figures saved by MDNote carry the raw path in data-src. A Markdown `![](path)` arrives
    // URL-encoded from the Markdown renderer (`\` -> `%5C`), so local paths are decoded back.
    let decoded;
    let raw = match source.value().attr("data-src") {
        Some(raw) => raw,
        None => {
            let src = img.value().attr("src").unwrap_or("");
            let lower = src.to_ascii_lowercase();
            if ["http:", "https:", "data:", "blob:"].iter().any(|p| lower.starts_with(p)) {
                src
            } else {
                decoded = percent_encoding::percent_decode_str(src)
                    .decode_utf8_lossy()
                    .into_owned();
                &decoded
            }
        }
    };
    let attr = |key: &str| source.value().attr(key);
    picture(
        out,
        &Picture {
            src: raw.to_string(),
            alt: attr("alt").or(img.value().attr("alt")).unwrap_or("").to_string(),
            centered: attr("data-centered") == Some("true"),
            width: attr("data-width-percent").and_then(|v| v.parse().ok()).filter(|w| *w > 0.).unwrap_or(100.),
        },
    );
}

pub fn picture(out: &mut String, picture: &Picture) {
    let mut figure = vec![
        ("data-type", "mdnote-image".to_string()),
        ("class", "mdnote-image".to_string()),
        ("data-src", picture.src.clone()),
    ];
    if picture.centered {
        figure.push(("data-centered", "true".into()));
    }
    let mut frame = vec![("class", "mdnote-image-frame".to_string())];
    if picture.width != 100. {
        figure.push(("data-width-percent", picture.width.to_string()));
        frame.push(("style", format!("width: {}%;", picture.width)));
    }
    open_tag(out, "figure", &figure);
    open_tag(out, "span", &frame);

    open_tag(
        out,
        "img",
        &[("src", crate::image_net::image_url(&picture.src)), ("alt", picture.alt.clone())],
    );
    let missing = mdnote_core::i18n::Lang::current().text("image.invalid");
        out.push_str(&format!("<figcaption data-role=\"missing\">{missing}</figcaption>"));

    out.push_str("</span></figure>");
}

/// Reads what `picture` wrote.
pub fn read_picture(figure: ElementRef<'_>) -> Option<Picture> {
    let attr = |key: &str| figure.value().attr(key);
    let img = figure.descendants().filter_map(ElementRef::wrap).find(|e| name(*e) == "img")?;
    Some(Picture {
        src: attr("data-src")?.to_string(),
        alt: img.value().attr("alt").unwrap_or("").to_string(),
        centered: attr("data-centered").is_some(),
        width: attr("data-width-percent").map_or(Some(100.), |w| w.parse().ok())?,
    })
}

/// A picture as the old app writes it to the file (`renderHTML` in nodes/image.ts): the figure's
/// opening tag, its content and the closing tag.
pub fn stored_picture(picture: &Picture) -> (String, String, &'static str) {
    let mut figure = vec![("data-src", picture.src.clone())];
    if !picture.alt.is_empty() {
        figure.push(("alt", picture.alt.clone()));
    }
    if picture.centered {
        figure.push(("data-centered", "true".into()));
    }
    let mut frame = vec![("class", "mdnote-image-frame".to_string())];
    if picture.width != 100. {
        figure.push(("data-width-percent", picture.width.to_string()));
        frame.push(("style", format!("width: {}%;", picture.width)));
    }
    figure.push(("data-type", "mdnote-image".into()));
    figure.push(("class", "mdnote-image".into()));
    let (mut open, mut content) = (String::new(), String::new());
    open_tag(&mut open, "figure", &figure);
    open_tag(&mut content, "span", &frame);
    let lower = picture.src.to_ascii_lowercase();
    let src = if ["http:", "https:", "data:", "blob:"].iter().any(|p| lower.starts_with(p)) || lower.is_empty() {
        picture.src.clone()
    } else {
        // encodeURI
        const KEEP: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
            .add(b' ').add(b'"').add(b'%').add(b'<').add(b'>').add(b'[').add(b'\\').add(b']')
            .add(b'^').add(b'`').add(b'{').add(b'|').add(b'}');
        let path = picture.src.replace('\\', "/");
        let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes().get(2) == Some(&b'/');
        let slash = if drive { "/" } else { "" };
        format!("file://{slash}{}", percent_encoding::utf8_percent_encode(&path, KEEP))
    };
    open_tag(&mut content, "img", &[("src", src), ("alt", picture.alt.clone())]);
    let missing = mdnote_core::i18n::Lang::current().text("image.invalid");
        content.push_str(&format!("<figcaption data-role=\"missing\">{missing}</figcaption></span>"));
    (open, content, "</figure>")
}