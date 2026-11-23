use html5gum::{DefaultEmitter, Token, Tokenizer};
use pulldown_cmark::{Event, Options, Parser, html};
use scraper::{ElementRef, Html};
use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub size: f32,
    pub weight: i32,
    pub base_weight: i32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub ink: u32,
    pub base_ink: u32,
    pub background: Option<u32>,
    pub decoration: u8,
    pub decoration_color: Option<u32>,
    pub strike: bool,
    pub base_strike: bool,
    pub marked_strike: bool,
    pub tags: Vec<(String, String)>,
    pub atom: Option<String>,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            size: 16.,
            weight: 400,
            base_weight: 400,
            bold: false,
            italic: false,
            mono: false,
            ink: 0x37352f,
            base_ink: 0x37352f,
            background: None,
            decoration: 0,
            decoration_color: None,
            strike: false,
            base_strike: false,
            marked_strike: false,
            tags: Vec::new(),
            atom: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RichText(pub Vec<(String, Style)>, pub bool);

impl RichText {
    pub fn text(&self) -> String {
        self.0.iter().map(|(t, _)| t.as_str()).collect()
    }
    pub fn len(&self) -> usize {
        self.0.iter().map(|(t, _)| t.len()).sum()
    }
    fn memory_cost(&self) -> usize {
        self.0.capacity() * std::mem::size_of::<(String, Style)>()
            + self
                .0
                .iter()
                .map(|(text, style)| {
                    text.capacity()
                        + style.tags.capacity() * std::mem::size_of::<(String, String)>()
                        + style
                            .tags
                            .iter()
                            .map(|(open, close)| open.capacity() + close.capacity())
                            .sum::<usize>()
                        + style.atom.as_ref().map_or(0, String::capacity)
                })
                .sum::<usize>()
    }
    pub fn slice(&self, range: Range<usize>) -> Self {
        let mut offset = 0;
        let mut result = Self::default();
        for (text, style) in &self.0 {
            let start = range.start.saturating_sub(offset).min(text.len());
            let end = range.end.saturating_sub(offset).min(text.len());
            if start < end {
                result.push(text[start..end].into(), style.clone());
            }
            offset += text.len();
        }
        result
    }
    pub fn push(&mut self, text: String, style: Style) {
        if text.is_empty() {
            return;
        }
        if let Some((previous, previous_style)) = self.0.last_mut() {
            if *previous_style == style {
                previous.push_str(&text);
                return;
            }
        }
        self.0.push((text, style));
    }
    pub fn style_at(&self, offset: usize) -> Style {
        let mut end = 0;
        for (text, style) in &self.0 {
            end += text.len();
            if end >= offset {
                return style.clone();
            }
        }
        self.0.last().map(|r| r.1.clone()).unwrap_or_default()
    }
    pub fn paragraphs(&self) -> Vec<(usize, Self)> {
        let text = self.text();
        let mut result = Vec::new();
        let mut start = 0;
        for (index, ch) in text.char_indices() {
            if ch == '\u{2029}' {
                result.push((start, self.slice(start..index)));
                start = index + ch.len_utf8();
            }
        }
        result.push((start, self.slice(start..text.len())));
        result
    }
    pub fn format(&self, range: Range<usize>, command: &str) -> Self {
        let mut result = self.slice(0..range.start);
        let selected = self.slice(range.clone());
        let active = selected.0.iter().all(|(_, s)| match command {
            "bold" => s.bold,
            "italic" => s.italic,
            "strike" => s.marked_strike,
            "underline" => s.decoration == 1,
            "wavy" => s.decoration == 2,
            "dots" => s.decoration == 3,
            _ => false,
        });
        for (text, mut style) in selected.0 {
            match command {
                "bold" => {
                    style.bold = !active;
                    style.weight = if active { style.base_weight } else { 700 };
                }
                "italic" => style.italic = !active,
                "strike" => {
                    style.marked_strike = !active;
                    style.strike = style.base_strike || style.marked_strike;
                }
                "underline" | "wavy" | "dots" => {
                    style.decoration = if active {
                        0
                    } else {
                        match command {
                            "underline" => 1,
                            "wavy" => 2,
                            _ => 3,
                        }
                    }
                }
                "clear" => {
                    style = Style {
                        size: style.size,
                        mono: style.mono,
                        base_weight: style.base_weight,
                        weight: style.base_weight,
                        base_ink: style.base_ink,
                        ink: style.base_ink,
                        base_strike: style.base_strike,
                        strike: style.base_strike,
                        atom: style.atom.clone(),
                        tags: style
                            .tags
                            .iter()
                            .filter(|(open, _)| {
                                !(open.starts_with("<a ")
                                    || open == "<a>"
                                    || open.starts_with("<code ")
                                    || open == "<code>")
                            })
                            .cloned()
                            .collect(),
                        ..Style::default()
                    }
                }
                _ => {}
            }
            result.push(text, style);
        }
        for (text, style) in self.slice(range.end..self.len()).0 {
            result.push(text, style);
        }
        result
    }
    pub fn html(&self) -> String {
        let mut output = String::new();
        for (text, style) in &self.0 {
            if let Some(atom) = &style.atom {
                output.push_str(atom);
                continue;
            }
            let mut content = escape(text).replace('\n', "<br>");
            if style.bold {
                content = format!("<strong>{content}</strong>");
            }
            if style.italic {
                content = format!("<em>{content}</em>");
            }
            if style.marked_strike {
                content = format!("<s>{content}</s>");
            }
            if style.decoration > 0 {
                content = match style.decoration {
                    1 => format!("<u>{content}</u>"),
                    2 => format!("<span data-wavy=\"\">{content}</span>"),
                    _ => format!("<span data-dot-underline=\"\">{content}</span>"),
                };
                if let Some(c) = style.decoration_color {
                    content = format!("<span data-underline-color=\"#{c:06x}\">{content}</span>");
                }
            }
            if let Some(bg) = style.background {
                content = format!(
                    "<mark data-color=\"#{bg:06x}\" style=\"background-color: #{bg:06x};\">{content}</mark>"
                );
            }
            if style.ink != style.base_ink {
                content = format!(
                    "<span style=\"color: #{:06x};\">{content}</span>",
                    style.ink
                );
            }
            for (open, close) in style.tags.iter().rev() {
                content = format!("{open}{content}{close}");
            }
            output.push_str(&content);
        }
        output
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn previous_grapheme(text: &str, at: usize) -> usize {
    text[..at]
        .grapheme_indices(true)
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0)
}
pub fn next_grapheme(text: &str, at: usize) -> usize {
    text[at..]
        .graphemes(true)
        .next()
        .map(|g| at + g.len())
        .unwrap_or(at)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Position {
    pub key: String,
    pub offset: usize,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    pub anchor: Position,
    pub focus: Position,
}
impl Selection {
    pub fn caret(key: String, offset: usize) -> Self {
        let position = Position { key, offset };
        Self {
            anchor: position.clone(),
            focus: position,
        }
    }
    pub fn collapsed(&self) -> bool {
        self.anchor == self.focus
    }
}

pub struct Section {
    pub html: Html,
    prefix: String,
    original: String,
    markup: String,
    bounds: HashMap<String, (Range<usize>, Range<usize>)>,
}

impl Section {
    pub fn markup(&self) -> &str {
        &self.markup
    }

    fn new(prefix: String, original: String, markup: String) -> Self {
        let html = Html::parse_fragment(&markup);
        let elements: Vec<_> = html
            .root_element()
            .descendants()
            .filter_map(ElementRef::wrap)
            .filter(|e| e.value().name() != "html")
            .collect();
        let mut cursor = 0;
        let mut stack: Vec<(String, String, usize, usize)> = Vec::new();
        let mut bounds = HashMap::new();
        let mut emitter = DefaultEmitter::<usize>::new_with_span();
        emitter.naively_switch_states(true);
        for token in Tokenizer::new_with_emitter(markup.as_str(), emitter).flatten() {
            match token {
                Token::StartTag(tag) => {
                    let name = String::from_utf8_lossy(&tag.name).into_owned();
                    let key = elements[cursor..]
                        .iter()
                        .position(|e| e.value().name() == name)
                        .map(|i| {
                            cursor += i + 1;
                            format!("{:?}", elements[cursor - 1].id())
                        });
                    if let Some(key) = key {
                        if matches!(
                            name.as_str(),
                            "input"
                                | "br"
                                | "hr"
                                | "img"
                                | "col"
                                | "meta"
                                | "link"
                                | "wbr"
                                | "source"
                        ) {
                            bounds.insert(
                                key,
                                (tag.span.start..tag.span.end, tag.span.end..tag.span.end),
                            );
                        } else {
                            stack.push((name, key, tag.span.start, tag.span.end));
                        }
                    }
                }
                Token::EndTag(tag) => {
                    let name = String::from_utf8_lossy(&tag.name);
                    if let Some(index) = stack.iter().rposition(|entry| entry.0 == name) {
                        let (_, key, start, inner) = stack.remove(index);
                        bounds.insert(key, (start..tag.span.end, inner..tag.span.start));
                        stack.truncate(index);
                    }
                }
                _ => {}
            }
        }
        for element in &elements {
            if element.value().name() == "li" {
                if let Some(child) = element
                    .children()
                    .filter_map(ElementRef::wrap)
                    .find(|c| matches!(c.value().name(), "ul" | "ol"))
                {
                    let nested_start = bounds.get(&format!("{:?}", child.id())).map(|b| b.0.start);
                    if let (Some(start), Some((_, inner))) =
                        (nested_start, bounds.get_mut(&format!("{:?}", element.id())))
                    {
                        inner.end = start;
                    }
                }
            }
        }
        Self {
            html,
            prefix,
            original,
            markup,
            bounds,
        }
    }
}

#[derive(Clone)]
struct Change {
    key: String,
    before: Option<RichText>,
    after: RichText,
}
struct Revision {
    changes: Vec<Change>,
    before: Selection,
    after: Selection,
    when: Instant,
    merge: bool,
}

pub struct Document {
    pub sections: Vec<Section>,
    pub edits: HashMap<String, RichText>,
    pub originals: HashMap<String, RichText>,
    pub selection: Selection,
    pub saved: String,
    saved_edits: HashMap<String, RichText>,
    tail: String,
    undo: VecDeque<Revision>,
    redo: Vec<Revision>,
}

impl Document {
    pub fn parse(source: String) -> Self {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
        let mut depth = 0;
        let mut start = 0;
        let mut previous = 0;
        let mut events = Vec::new();
        let mut sections = Vec::new();
        for (event, range) in
            Parser::new_ext(source.trim_start_matches('\u{feff}'), options).into_offset_iter()
        {
            let bom = if source.starts_with('\u{feff}') { 3 } else { 0 };
            if depth == 0 {
                start = range.start + bom;
            }
            match &event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                _ => {}
            }
            events.push(event);
            if depth == 0 {
                let end = range.end + bom;
                let mut markup = String::new();
                html::push_html(&mut markup, events.drain(..));
                sections.push(Section::new(
                    source[previous..start].into(),
                    source[start..end].into(),
                    markup,
                ));
                previous = end;
            }
        }
        let mut tail = source[previous..].into();
        if sections.is_empty() {
            sections.push(Section::new(
                source.clone(),
                String::new(),
                "<p data-mdnote-empty=\"true\"></p>".into(),
            ));
            tail = String::new();
        }
        Self {
            sections,
            edits: HashMap::new(),
            originals: HashMap::new(),
            selection: Selection::default(),
            saved: source,
            saved_edits: HashMap::new(),
            tail,
            undo: VecDeque::new(),
            redo: Vec::new(),
        }
    }
    pub fn key(section: usize, element: ElementRef<'_>) -> String {
        format!("{section}|{:?}", element.id())
    }
    pub fn rich(&self, key: &str) -> Option<&RichText> {
        self.edits.get(key).or_else(|| self.originals.get(key))
    }
    pub fn serialize(&self) -> Result<String, String> {
        let mut output = String::new();
        for (index, section) in self.sections.iter().enumerate() {
            output.push_str(&section.prefix);
            let mut replacements = Vec::new();
            for (key, text) in &self.edits {
                let Some((section_index, node)) = key.split_once('|') else {
                    return Err("文档位置无效".into());
                };
                if section_index.parse::<usize>().ok() != Some(index) {
                    continue;
                }
                let (outer, inner) = section
                    .bounds
                    .get(node)
                    .ok_or("此结构尚不能保真保存，已阻止写入")?;
                if text.1 {
                    let tag = section.markup[outer.start + 1..]
                        .split(|ch: char| ch.is_ascii_whitespace() || ch == '>')
                        .next()
                        .unwrap_or("");
                    let remove_outer = matches!(tag, "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
                    replacements.push((
                        if remove_outer {
                            outer.clone()
                        } else {
                            inner.clone()
                        },
                        String::new(),
                    ));
                    continue;
                }
                let value = if section.markup[outer.clone()].starts_with("<code") {
                    let mut value = escape(&text.text());
                    if section.markup[inner.clone()].ends_with('\n') {
                        value.push('\n');
                    }
                    value
                } else {
                    let tag = section.markup[outer.start + 1..]
                        .split(|ch: char| ch.is_ascii_whitespace() || ch == '>')
                        .next()
                        .unwrap_or("");
                    let separator =
                        format!("</{tag}>{}", &section.markup[outer.start..inner.start]);
                    text.paragraphs()
                        .iter()
                        .map(|(_, part)| part.html())
                        .collect::<Vec<_>>()
                        .join(&separator)
                };
                replacements.push((inner.clone(), value));
            }
            if replacements.is_empty() {
                output.push_str(&section.original);
                continue;
            }
            replacements.sort_by_key(|(range, _)| range.start);
            if replacements
                .windows(2)
                .any(|pair| pair[0].0.end > pair[1].0.start)
            {
                return Err("嵌套编辑区域重叠，已阻止写入".into());
            }
            let mut markup = section.markup.clone();
            for (range, text) in replacements.into_iter().rev() {
                markup.replace_range(range, &text);
            }
            output.push_str(markup.trim_end_matches('\n'));
        }
        output.push_str(&self.tail);
        Ok(output)
    }
    pub fn dirty(&self) -> bool {
        self.edits != self.saved_edits
    }
    pub fn mark_saved(&mut self, content: String) {
        self.saved = content;
        self.saved_edits = self.edits.clone();
    }
    pub fn change_many(&mut self, updates: Vec<(String, RichText)>, after: Selection, merge: bool) {
        let changes: Vec<_> = updates
            .into_iter()
            .filter_map(|(key, text)| {
                let before = self.edits.get(&key).cloned();
                if before.as_ref().or_else(|| self.originals.get(&key)) == Some(&text) {
                    return None;
                }
                Some(Change {
                    key,
                    before,
                    after: text,
                })
            })
            .collect();
        if changes.is_empty() {
            self.selection = after;
            return;
        }
        let now = Instant::now();
        let combine = merge
            && changes.len() == 1
            && self.undo.back().is_some_and(|last| {
                last.merge
                    && last.when.elapsed() < Duration::from_millis(750)
                    && last.after == self.selection
                    && last.changes.len() == 1
                    && last.changes[0].key == changes[0].key
            });
        if combine {
            let last = self.undo.back_mut().unwrap();
            last.changes[0].after = changes[0].after.clone();
            last.after = after.clone();
            last.when = now;
        } else {
            self.undo.push_back(Revision {
                changes: changes.clone(),
                before: self.selection.clone(),
                after: after.clone(),
                when: now,
                merge,
            });
        }
        for change in changes {
            self.set_edit(change.key, change.after);
        }
        self.selection = after;
        self.redo.clear();
        while self.undo.len() > 256
            || self
                .undo
                .iter()
                .flat_map(|r| &r.changes)
                .map(|c| c.after.memory_cost() + c.before.as_ref().map_or(0, RichText::memory_cost))
                .sum::<usize>()
                > 8 * 1024 * 1024
        {
            if self.undo.pop_front().is_none() {
                break;
            }
        }
    }
    pub fn undo(&mut self) {
        if let Some(revision) = self.undo.pop_back() {
            for change in &revision.changes {
                if let Some(before) = &change.before {
                    self.edits.insert(change.key.clone(), before.clone());
                } else {
                    self.edits.remove(&change.key);
                }
            }
            self.selection = revision.before.clone();
            self.redo.push(revision);
        }
    }
    fn set_edit(&mut self, key: String, text: RichText) {
        if self.originals.get(&key) == Some(&text) {
            self.edits.remove(&key);
        } else {
            self.edits.insert(key, text);
        }
    }
    pub fn redo(&mut self) {
        if let Some(revision) = self.redo.pop() {
            for change in &revision.changes {
                self.set_edit(change.key.clone(), change.after.clone());
            }
            self.selection = revision.after.clone();
            self.undo.push_back(revision);
        }
    }
}
