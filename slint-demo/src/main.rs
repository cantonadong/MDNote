#![windows_subsystem = "windows"]

use document::{Document as NoteDocument, RichText, Style};
use scraper::{ElementRef, Node, Selector};
use slint::Color;
use std::collections::{HashMap, HashSet};
use text::{TextEngine, TextLayout};

mod app;
mod blitz_app;
mod blitz_view;
mod blocks;
mod clipboard;
mod convert;
#[allow(dead_code)] // The old entry's model; goes away with it.
mod document;
mod edit;
mod highlight;
mod image_net;
mod markdown_out;
mod storage;
mod tables;
#[cfg(test)]
mod tests;
mod text;
mod tiptap_dom;
mod typing;

slint::include_modules!();

const BORDER: u32 = 0xe9e9e7;
const MUTED: u32 = 0x8a8a86;

fn color(rgb: u32) -> Color {
    Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

fn css_color(value: &str) -> Option<u32> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        return u32::from_str_radix(hex, 16).ok();
    }
    let rgb = value.strip_prefix("rgb(")?.strip_suffix(')')?;
    let parts: Vec<u8> = rgb
        .split(',')
        .map(|p| p.trim().parse())
        .collect::<Result<_, _>>()
        .ok()?;
    (parts.len() == 3).then(|| (parts[0] as u32) << 16 | (parts[1] as u32) << 8 | parts[2] as u32)
}

fn inline(element: ElementRef<'_>, inherited: &Style, out: &mut Vec<(String, Style)>) {
    let mut style = inherited.clone();
    let name = element.value().name();
    if matches!(name, "ul" | "ol") {
        return;
    }
    if matches!(name, "img" | "video" | "audio" | "iframe") {
        style.atom = Some(element.html());
        out.push(("\u{fffc}".into(), style));
        return;
    }
    if matches!(name, "a" | "code")
        || !matches!(
            name,
            "strong"
                | "b"
                | "em"
                | "i"
                | "s"
                | "del"
                | "u"
                | "span"
                | "mark"
                | "br"
                | "p"
                | "li"
                | "td"
                | "th"
                | "summary"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        )
    {
        let mut open = format!("<{name}");
        for (key, value) in element.value().attrs() {
            let escaped = value
                .replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;");
            open.push_str(&format!(" {key}=\"{escaped}\""));
        }
        open.push('>');
        style.tags.push((open, format!("</{name}>")));
    }
    if matches!(
        name,
        "strong" | "b" | "em" | "i" | "s" | "del" | "u" | "span" | "mark"
    ) {
        let mut attributes = Vec::new();
        for (key, value) in element.value().attrs() {
            if key == "style" {
                let unknown: Vec<_> = value
                    .split(';')
                    .filter(|declaration| {
                        declaration.split_once(':').is_some_and(|(key, _)| {
                            !matches!(
                                key.trim(),
                                "color"
                                    | "background-color"
                                    | "--mdnote-underline-color"
                                    | "text-decoration-color"
                                    | "text-underline-offset"
                                    | "text-emphasis"
                                    | "-webkit-text-emphasis"
                                    | "background-image"
                                    | "background-repeat"
                                    | "background-size"
                                    | "background-position"
                                    | "padding-bottom"
                                    | "box-decoration-break"
                                    | "-webkit-box-decoration-break"
                            )
                        })
                    })
                    .collect();
                if !unknown.is_empty() {
                    attributes.push((key.to_string(), unknown.join(";")));
                }
            } else if !matches!(
                key,
                "data-wavy" | "data-dot-underline" | "data-underline-color" | "data-color"
            ) {
                attributes.push((key.into(), value.into()));
            }
        }
        if !attributes.is_empty() {
            let mut open = String::from("<span");
            for (key, value) in attributes {
                open.push_str(&format!(
                    " {key}=\"{}\"",
                    value
                        .replace('&', "&amp;")
                        .replace('"', "&quot;")
                        .replace('<', "&lt;")
                ));
            }
            open.push('>');
            style.tags.push((open, "</span>".into()));
        }
    }
    match element.value().name() {
        "strong" | "b" => {
            style.weight = 700;
            style.bold = true;
        }
        "em" | "i" => style.italic = true,
        "s" | "del" => {
            style.strike = true;
            style.marked_strike = true;
        }
        "u" => style.decoration = 1,
        "code" => style.background = Some(0xfff3c4),
        "a" => {
            style.ink = 0x2383e2;
            style.decoration = 1;
        }
        "br" => {
            out.push(("\n".into(), style));
            return;
        }
        _ => {}
    }
    if element.value().attr("data-wavy").is_some() {
        style.decoration = 2;
    }
    if element.value().attr("data-dot-underline").is_some() {
        style.decoration = 3;
    }
    if let Some(value) = element
        .value()
        .attr("data-underline-color")
        .and_then(css_color)
    {
        style.decoration_color = Some(value);
    }
    if let Some(value) = element.value().attr("data-color").and_then(css_color) {
        style.background = Some(value);
    }
    for declaration in element.value().attr("style").unwrap_or("").split(';') {
        if let Some((key, value)) = declaration.split_once(':') {
            match key.trim() {
                "color" => {
                    if let Some(c) = css_color(value) {
                        style.ink = c;
                    }
                }
                "background-color" => {
                    if let Some(c) = css_color(value) {
                        style.background = Some(c);
                    }
                }
                _ => {}
            }
        }
    }
    for node in element.children() {
        match node.value() {
            Node::Text(text) => {
                if text.trim().is_empty() && text.contains('\n') {
                    continue;
                }
                let mut normalized = String::new();
                let mut space = false;
                for ch in text.chars() {
                    if ch.is_whitespace() {
                        if !space {
                            normalized.push(' ');
                        }
                        space = true;
                    } else {
                        normalized.push(ch);
                        space = false;
                    }
                }
                out.push((normalized, style.clone()));
            }
            Node::Element(_) => inline(ElementRef::wrap(node).unwrap(), &style, out),
            _ => {}
        }
    }
}

struct Layout<'a> {
    ui: &'a Demo,
    paints: Vec<Paint>,
    closed: &'a HashSet<String>,
    actions: Vec<String>,
    max_x: f32,
    section: usize,
    next_key: Option<String>,
    originals: &'a mut HashMap<String, RichText>,
    edits: &'a HashMap<String, RichText>,
    engine: &'a TextEngine,
    cache: &'a mut HashMap<String, CachedText>,
    frames: Vec<TextFrame>,
    scale: f32,
    error: Option<String>,
    visible_top: f32,
    visible_bottom: f32,
    used_keys: HashSet<String>,
}

struct TextFrame {
    key: String,
    rich: RichText,
    layout: TextLayout,
    x: f32,
    y: f32,
}
struct CachedText {
    rich: RichText,
    base: Style,
    width: f32,
    scale: f32,
    layout: TextLayout,
}

impl<'a> Layout<'a> {
    fn paint(&mut self, x: f32, y: f32, w: f32, h: f32) -> usize {
        self.max_x = self.max_x.max(x + w + 30.);
        self.paints.push(Paint {
            x,
            y,
            w,
            h,
            action: -1,
            ..Default::default()
        });
        self.paints.len() - 1
    }

    fn rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: u32,
        border: Option<u32>,
        radius: f32,
    ) {
        let i = self.paint(x, y, w, h);
        self.paints[i].fill = color(fill);
        self.paints[i].border = border.map(color).unwrap_or_default();
        self.paints[i].radius = radius;
    }

    fn measure(&self, text: &str, style: &Style) -> f32 {
        self.ui.invoke_measure(
            text.into(),
            style.size,
            style.weight,
            style.italic,
            style.mono,
        )
    }

    fn text(&mut self, text: &str, style: &Style, x: f32, y: f32, w: f32) {
        let h = style.size * 1.6;
        let i = self.paint(x, y, w, h);
        self.paints[i].text = text.into();
        self.paints[i].size = style.size;
        self.paints[i].weight = style.weight;
        self.paints[i].italic = style.italic;
        self.paints[i].mono = style.mono;
        self.paints[i].ink = color(style.ink);
        if let Some(bg) = style.background {
            self.paints[i].fill = color(bg);
        }
        if style.decoration > 0 {
            let dy = h * 0.8 + 2.;
            let j = self.paint(x, y + dy, w, 4.);
            self.paints[j].ink = color(style.decoration_color.unwrap_or(style.ink));
            let path = match style.decoration {
                2 => {
                    let mut path = String::from("M 0 2");
                    let mut dx = 0.;
                    while dx < w {
                        let end = (dx + 4.).min(w);
                        path.push_str(&format!(
                            " Q {} {} {} 2",
                            (dx + end) / 2.,
                            if (dx as i32 / 4) % 2 == 0 { -1 } else { 5 },
                            end
                        ));
                        dx = end;
                    }
                    path
                }
                3 => {
                    let mut path = String::new();
                    let mut dx = 1.;
                    while dx < w {
                        path.push_str(&format!(
                            " M {dx} 1.35 a 0.65 0.65 0 1 0 0 1.3 a 0.65 0.65 0 1 0 0 -1.3"
                        ));
                        dx += 7.;
                    }
                    path
                }
                _ => format!("M 0 1 L {w} 1"),
            };
            self.paints[j].path = path.into();
        }
        if style.strike {
            self.rect(x, y + h * 0.53, w, 1., style.ink, None, 0.);
        }
    }

    fn paragraph(
        &mut self,
        runs: Vec<(String, Style)>,
        x: f32,
        y: f32,
        width: f32,
        base: &Style,
    ) -> f32 {
        let key = self.next_key.take();
        let mut original = RichText::default();
        for (text, style) in runs {
            original.push(text, style);
        }
        if original.0.is_empty() {
            original.0.push((String::new(), base.clone()));
        }
        let rich = key
            .as_ref()
            .and_then(|k| self.edits.get(k))
            .cloned()
            .unwrap_or_else(|| original.clone());
        if let Some(key) = &key {
            self.originals.entry(key.clone()).or_insert(original);
        }
        if rich.1 {
            return y;
        }
        let cache_key = key
            .clone()
            .unwrap_or_else(|| format!("static:{}:{}:{}", self.section, x, y));
        self.used_keys.insert(cache_key.clone());
        let cached = self
            .cache
            .get(&cache_key)
            .filter(|entry| {
                entry.rich == rich
                    && entry.base == *base
                    && (entry.width - width).abs() < 0.1
                    && entry.scale == self.scale
            })
            .map(|entry| entry.layout.clone());
        let mut layout = match cached
            .map(Ok)
            .unwrap_or_else(|| self.engine.layout(&rich, base, width, self.scale, None))
        {
            Ok(layout) => layout,
            Err(error) => {
                self.error = Some(error.to_string());
                return y + base.size * 1.6;
            }
        };
        let visible = y + layout.height >= self.visible_top && y <= self.visible_bottom;
        let from = ((self.visible_top - y).max(0.) / 256.).floor() * 256.;
        let to = (((self.visible_bottom - y).max(0.) / 256.).ceil() * 256.).min(layout.height);
        if visible
            && (layout.image.size().width == 0
                || layout.image_y > from
                || layout.image_y + layout.image_height < to)
        {
            match self
                .engine
                .layout(&rich, base, width, self.scale, Some((from, to)))
            {
                Ok(rendered) => layout = rendered,
                Err(error) => {
                    self.error = Some(error.to_string());
                }
            }
        } else if !visible {
            layout.release_pixels();
        }
        self.cache.insert(
            cache_key,
            CachedText {
                rich: rich.clone(),
                base: base.clone(),
                width,
                scale: self.scale,
                layout: layout.clone(),
            },
        );
        if visible {
            let paint = self.paint(
                x,
                y + layout.image_y,
                layout.image.size().width as f32 / self.scale,
                layout.image.size().height as f32 / self.scale,
            );
            self.paints[paint].bitmap = layout.image.clone();
            self.paints[paint].has_bitmap = true;
        }
        let bottom = y + layout.height;
        if let Some(key) = key {
            self.frames.push(TextFrame {
                key,
                rich,
                layout,
                x,
                y,
            });
        }
        bottom
    }

    fn rich(&mut self, element: ElementRef<'_>, x: f32, y: f32, width: f32, style: &Style) -> f32 {
        let mut runs = Vec::new();
        inline(element, style, &mut runs);
        self.next_key = Some(NoteDocument::key(self.section, element));
        self.paragraph(runs, x, y, width, style)
    }

    fn children(
        &mut self,
        parent: ElementRef<'_>,
        x: f32,
        mut y: f32,
        width: f32,
        style: &Style,
    ) -> f32 {
        let mut previous_margin = 0_f32;
        let mut first = true;
        for node in parent.children() {
            if let Some(element) = ElementRef::wrap(node) {
                if self
                    .edits
                    .get(&NoteDocument::key(self.section, element))
                    .is_some_and(|r| r.1)
                {
                    continue;
                }
                let (top, bottom) = match element.value().name() {
                    "h1" => (36.48, 9.12),
                    "h2" => (26.4, 7.2),
                    "h3" => (20., 6.),
                    "h4" | "h5" | "h6" => (16.8, 5.04),
                    "p" | "details" | "a" => (6.4, 6.4),
                    "ul" | "ol" => (4.8, 4.8),
                    "pre" | "table" | "div" | "blockquote" => (9.6, 9.6),
                    _ => (0., 0.),
                };
                y -= previous_margin.min(top);
                if first && parent.value().attr("data-type") == Some("column") {
                    y -= top;
                }
                y = self.block(element, x, y, width, style);
                previous_margin = bottom;
                first = false;
            } else if let Node::Text(text) = node.value() {
                if !text.trim().is_empty() {
                    y = self.paragraph(
                        vec![(text.trim().to_string(), style.clone())],
                        x,
                        y + 6.4,
                        width,
                        style,
                    ) + 6.4;
                }
            }
        }
        y
    }

    fn block(&mut self, e: ElementRef<'_>, x: f32, y: f32, width: f32, style: &Style) -> f32 {
        let name = e.value().name();
        let kind = e.value().attr("data-type").unwrap_or("");
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let mut s = style.clone();
                let (scale, margin) = match name {
                    "h1" => (1.9, 1.2),
                    "h2" => (1.5, 1.1),
                    "h3" => (1.25, 1.),
                    _ => (1.05, 1.),
                };
                s.size *= scale;
                s.weight = if name == "h1" || name == "h2" {
                    700
                } else {
                    600
                };
                s.base_weight = s.weight;
                self.rich(e, x, y + s.size * margin, width, &s) + s.size * 0.3
            }
            "p" => {
                let mut children = e.children().filter_map(ElementRef::wrap);
                if let Some(child) = children.next() {
                    if children.next().is_none()
                        && matches!(
                            child.value().attr("data-type"),
                            Some("page-link" | "file-link")
                        )
                        && e.text().collect::<String>() == child.text().collect::<String>()
                    {
                        return self.block(child, x, y, width, style);
                    }
                }
                self.rich(e, x, y + 6.4, width, style) + 6.4
            }
            "ul" | "ol" => {
                let mut bottom = y + 4.8;
                let mut number = e
                    .value()
                    .attr("start")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1);
                for li in e.children().filter_map(ElementRef::wrap) {
                    let checkbox = li
                        .select(&Selector::parse("input[type=checkbox]").unwrap())
                        .next();
                    let mut s = style.clone();
                    if let Some(check) = checkbox {
                        let checked = check.value().attr("checked").is_some();
                        self.rect(
                            x + 3.,
                            bottom + 5.,
                            15.,
                            15.,
                            if checked { 0x2383e2 } else { 0xffffff },
                            Some(if checked { 0x2383e2 } else { BORDER }),
                            4.,
                        );
                        if checked {
                            let i = self.paint(x + 5., bottom + 7., 11., 11.);
                            self.paints[i].path = "M 1 5 L 4 8 L 10 1".into();
                            self.paints[i].ink = color(0xffffff);
                            s.ink = MUTED;
                            s.base_ink = MUTED;
                            s.strike = true;
                            s.base_strike = true;
                        }
                    } else {
                        let marker = if name == "ol" {
                            format!("{number}.")
                        } else {
                            "•".into()
                        };
                        self.text(&marker, style, x + 2., bottom, 20.);
                    }
                    bottom = self.rich(
                        li.children()
                            .filter_map(ElementRef::wrap)
                            .find(|e| e.value().name() == "p")
                            .unwrap_or(li),
                        x + 25.,
                        bottom,
                        width - 25.,
                        &s,
                    ) + 2.4;
                    for nested in li
                        .children()
                        .filter_map(ElementRef::wrap)
                        .filter(|c| matches!(c.value().name(), "ul" | "ol"))
                    {
                        bottom = self.block(nested, x + 25., bottom, width - 25., style);
                    }
                    number += 1;
                }
                bottom + 4.8
            }
            "details" => {
                let key = NoteDocument::key(self.section, e);
                let open = !self.closed.contains(&key);
                let id = self.actions.len() as i32;
                self.actions.push(key);
                let marker = self.paint(x + 6., y + 14., 10., 10.);
                self.paints[marker].path = if open {
                    "M 0 1 L 10 1 L 5 9 Z"
                } else {
                    "M 1 0 L 9 5 L 1 10 Z"
                }
                .into();
                self.paints[marker].solid = true;
                self.paints[marker].ink = color(MUTED);
                let mut bottom = y + 6.4;
                for child in e.children().filter_map(ElementRef::wrap) {
                    if child.value().name() == "summary" {
                        bottom = self.rich(child, x + 24., bottom, width - 24., style);
                        let i = self.paint(x, y, width, bottom - y);
                        self.paints[i].action = id;
                        bottom += 3.2;
                    } else if open {
                        bottom = self.block(child, x + 24., bottom, width - 24., style);
                    }
                }
                bottom + 6.4
            }
            "div" if kind == "callout" => {
                let start = self.paint(x, y + 9.6, width, 1.);
                self.paints[start].fill = color(0xf3f3f2);
                self.paints[start].radius = 6.;
                self.text("💡", style, x + 14., y + 21.6, 22.);
                let mut bottom = y + 21.6;
                for child in e.children().filter_map(ElementRef::wrap) {
                    bottom = if child.value().name() == "p" {
                        self.rich(child, x + 40., bottom, width - 54., style) + 4.8
                    } else {
                        self.block(child, x + 40., bottom, width - 54., style)
                    };
                }
                bottom += 7.2;
                self.paints[start].h = bottom - y - 9.6;
                bottom + 9.6
            }
            "div" if kind == "columns" => {
                let columns: Vec<_> = e.children().filter_map(ElementRef::wrap).collect();
                let count = columns.len().max(1);
                let column_width = (width - (count - 1) as f32 * 24.) / count as f32;
                let mut bottom = y + 9.6;
                for (i, column) in columns.into_iter().enumerate() {
                    let left = x + i as f32 * (column_width + 24.);
                    let padding = if i > 0 { 12. } else { 0. };
                    let end = self.children(
                        column,
                        left + padding,
                        y + 9.6,
                        column_width - padding,
                        style,
                    );
                    if i > 0 {
                        let mut dy = y + 9.6;
                        while dy < end {
                            self.rect(left, dy, 1., 3., BORDER, None, 0.);
                            dy += 6.;
                        }
                    }
                    bottom = bottom.max(end);
                }
                bottom + 9.6
            }
            "pre" => {
                let mut s = style.clone();
                s.size = 14.4;
                s.mono = true;
                let text: String = e.text().collect();
                let text = text.strip_suffix('\n').unwrap_or(&text);
                let code_key = e
                    .children()
                    .filter_map(ElementRef::wrap)
                    .next()
                    .map(|code| NoteDocument::key(self.section, code));
                let edited = code_key
                    .as_ref()
                    .and_then(|key| self.edits.get(key))
                    .map(RichText::text);
                let displayed = edited.as_deref().unwrap_or(text);
                let code_width = displayed
                    .lines()
                    .map(|l| self.measure(l, &s))
                    .fold(width - 28., f32::max);
                let height = displayed.split('\n').count() as f32 * s.size * 1.6 + 52.;
                self.rect(x, y + 9.6, code_width + 28., height, 0xf1f0ef, None, 6.);
                self.next_key = code_key;
                self.paragraph(
                    vec![(text.into(), s.clone())],
                    x + 14.,
                    y + 21.6,
                    code_width + 1.,
                    &s,
                );
                let language = e
                    .children()
                    .filter_map(ElementRef::wrap)
                    .next()
                    .and_then(|c| c.value().attr("class"))
                    .unwrap_or("language-plaintext")
                    .trim_start_matches("language-");
                let label_style = Style {
                    size: 12.,
                    ink: MUTED,
                    ..Default::default()
                };
                let label_width = self.measure(language, &label_style) + 24.;
                self.rect(
                    x + code_width + 20. - label_width,
                    y + height - 24.,
                    label_width,
                    26.,
                    0xffffff,
                    Some(BORDER),
                    5.,
                );
                self.text(
                    language,
                    &label_style,
                    x + code_width + 28. - label_width,
                    y + height - 21.,
                    label_width - 12.,
                );
                y + 19.2 + height
            }
            "table" => {
                // shortcut: cells in this demo have no spans; add a grid layout before supporting merged cells.
                let row_selector = Selector::parse("tr").unwrap();
                let rows: Vec<_> = e.select(&row_selector).collect();
                let mut bottom = y + 9.6;
                for row in rows {
                    let cells: Vec<_> = row
                        .children()
                        .filter_map(ElementRef::wrap)
                        .filter(|c| matches!(c.value().name(), "td" | "th"))
                        .collect();
                    let default_width = width / cells.len().max(1) as f32;
                    let mut left = x;
                    let row_start = bottom;
                    let mut backgrounds = Vec::new();
                    for cell in cells {
                        let cw = cell
                            .value()
                            .attr("colwidth")
                            .and_then(|v| v.parse::<f32>().ok())
                            .unwrap_or(default_width);
                        let i = self.paint(left - 0.5, row_start - 0.5, cw + 1., 47.);
                        self.paints[i].border = color(BORDER);
                        let children: Vec<_> =
                            cell.children().filter_map(ElementRef::wrap).collect();
                        let mut end = row_start + 10.;
                        if children.is_empty() {
                            end = self.rich(cell, left + 10., end, cw - 20., style);
                        }
                        for child in children {
                            if self
                                .edits
                                .get(&NoteDocument::key(self.section, child))
                                .is_some_and(|r| r.1)
                            {
                                continue;
                            }
                            end = if child.value().name() == "p" {
                                self.rich(child, left + 10., end, cw - 20., style)
                            } else {
                                self.block(child, left + 10., end, cw - 20., style)
                            };
                        }
                        end = end.max(row_start + 10. + style.size * 1.6) + 10.;
                        bottom = bottom.max(end);
                        backgrounds.push(i);
                        left += cw;
                    }
                    for i in backgrounds {
                        self.paints[i].h = bottom - row_start + 1.;
                    }
                }
                bottom + 9.6
            }
            "hr" => {
                self.rect(x, y + 16., width, 1., BORDER, None, 0.);
                y + 33.
            }
            "blockquote" => {
                let s = Style {
                    ink: MUTED,
                    base_ink: MUTED,
                    ..style.clone()
                };
                let bottom = self.children(e, x + 19., y + 9.6, width - 19., &s);
                self.rect(x, y + 9.6, 3., bottom - y - 9.6, BORDER, None, 0.);
                bottom + 9.6
            }
            "a" if kind == "page-link" || kind == "file-link" => {
                let s = Style {
                    size: 14.72,
                    ..style.clone()
                };
                let text = e.text().collect::<Vec<_>>().join(" ");
                let cw = self.measure(&text, &s) + 16.;
                self.rect(x, y + 6.4, cw, 27., 0xf3f3f2, Some(BORDER), 4.);
                self.text(&text, &s, x + 5., y + 8., cw - 10.);
                y + 39.8
            }
            "input" | "colgroup" => y,
            "a" | "span" => self.rich(e, x, y + 6.4, width, style) + 6.4,
            _ => self.children(e, x, y, width, style),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if first.as_deref() == Some("--hl-dump") {
        let mut arg = || args.next().unwrap_or_default();
        let (language, input, output) = (arg(), arg(), arg());
        return Ok(highlight::dump(&language, &input, &output)?);
    }
    if first.as_deref() == Some("--blitz") {
        let path = args.next().map(std::path::PathBuf::from).unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../build/slint-workspace/format.md")
        });
        return blitz_app::run(path);
    }
    app::run()
}
