//! A note on paper and as a web page: PDF and HTML files, and the printer.
//!
//! The pages are laid out by the view the editor uses, so they look like the window. In the PDF
//! the glyphs keep the text they stand for, which makes it searchable; a printer gets pictures.

use crate::{
    blitz_view::{self, BlitzView},
    blocks::Block,
    image_net::{self, SCHEME},
    tiptap_dom,
};
use anyrender::{Glyph, Paint, PaintRef, PaintScene};
use blitz_dom::{
    BaseDocument, DocumentConfig, LocalName, NodeId,
    node::{ListItemLayoutPosition, Marker, TextBrush},
};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use krilla::{
    Document,
    action::{Action, LinkAction},
    annotation::{Annotation, LinkAnnotation, Target},
    destination::XyzDestination,
    geom::{self, Point, Size, Transform},
    num::NormalizedF32,
    outline::{Outline, OutlineNode},
    page::PageSettings,
    paint,
    surface::Surface,
    text::{Font, GlyphId, KrillaGlyph},
};
use mdnote_core::i18n::Lang;
use parley::{FontData, PositionedLayoutItem};
use peniko::{
    Color, Fill, StyleRef,
    kurbo::{Affine, Cap, Join, PathEl, Rect, Shape, Stroke, Vec2},
};
use std::{
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const MM: f32 = 96. / 25.4;
const PT: f32 = 72. / 96.;
/// The margins of the old `@page` rule.
const LEFT: f32 = 12. * MM;
const TOP: f32 = 18. * MM;
const BOTTOM: f32 = 16. * MM;
/// What is wider than the page shrinks everything up to this much, where Chromium cut it off.
const SHRINK: f32 = 2.;
const PRINT: &str = "
html, body { display: block; height: auto !important; margin: 0; overflow: visible !important; }
.editor-content-col-wrapper { padding: 0; min-height: 0; max-width: none; }
/* The width this is taken from is unknown outside the window. */
.editor-content-col .tiptap table { min-width: 0; }
.editor-content-col .tiptap pre { white-space: pre-wrap; overflow-wrap: anywhere; overflow: visible; }
.editor-content-col .tiptap .tableWrapper { overflow: visible; }
.editor-content-col .tiptap .code-block-shell { position: relative; top: auto; }
";
const HTML: &str = "
html, body { margin: 0 !important; width: 100% !important; height: auto !important; min-height: 100% !important;
  overflow-x: hidden !important; overflow-y: auto !important; background: var(--content-bg) !important; }
body { display: block !important; }
html, body, .pdf-export-page, .pdf-export-page [contenteditable] { user-select: text !important;
  -webkit-user-select: text !important; cursor: auto; }
.pdf-export-page { width: 100%; max-width: 1000px; min-height: 100vh; margin: 0 auto; padding: 56px 64px 30vh;
  overflow: visible !important; }
.editor-content-col, .editor-content-col .tiptap { height: auto !important; max-height: none !important;
  overflow: visible !important; }
.editor-content-col .tiptap { outline: none !important; }
";

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Span = Range<f32>;

/// What is put out, apart from the editor.
#[derive(Clone)]
pub struct Note {
    pub blocks: Vec<Arc<Block>>,
    pub title: String,
    pub images: Option<PathBuf>,
    pub lang: Lang,
}

/// A sheet of paper in CSS px.
#[derive(Clone, Copy, PartialEq)]
pub struct Paper {
    pub width: f32,
    pub height: f32,
}

/// What the old app's PDFs were made for, which named no size.
pub const LETTER: Paper = Paper { width: 816., height: 1056. };

fn stamp(lang: Lang) -> String {
    chrono::Local::now().format(lang.pick("%Y/%m/%d %H:%M:%S", "%d/%m/%Y, %H:%M:%S")).to_string()
}

/// The note as one HTML file with its pictures inside.
pub fn html(note: &Note) -> String {
    let mut body = String::new();
    for block in &note.blocks {
        body.push_str(&block.html().0);
    }
    let marker = format!("src=\"{SCHEME}:");
    let mut parts = body.split(marker.as_str());
    let mut page = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (url, rest) = part.split_once('"').unwrap_or((part, ""));
        let raw = percent_encoding::percent_decode_str(url).decode_utf8_lossy();
        let path = image_net::resolve(&raw, note.images.as_deref());
        let kind = path.as_ref().and_then(|p| match &*p.extension()?.to_str()?.to_ascii_lowercase() {
            "jpg" | "jpeg" => Some("jpeg"),
            "svg" => Some("svg+xml"),
            kind @ ("apng" | "avif" | "bmp" | "gif" | "png" | "webp") => Some(match kind {
                "apng" => "apng",
                "avif" => "avif",
                "bmp" => "bmp",
                "gif" => "gif",
                "png" => "png",
                _ => "webp",
            }),
            _ => None,
        });
        match kind.and_then(|kind| Some((kind, std::fs::read(path?).ok()?))) {
            Some((kind, bytes)) => {
                use base64::Engine;
                page.push_str(&format!("src=\"data:image/{kind};base64,"));
                base64::engine::general_purpose::STANDARD.encode_string(bytes, &mut page);
                page.push('"');
            }
            None => {
                if let Some(figure) = page.rfind("<figure") {
                    page.insert_str(figure + "<figure".len(), " data-invalid=\"true\"");
                }
            }
        }
        page.push_str(rest);
    }
    let mut title = String::new();
    tiptap_dom::escape_text(&note.title, &mut title);
    // A string of CSS: what could end it, or the style element, is escaped.
    let quote = |text: &str| {
        let mut out = String::from("\"");
        for c in text.chars() {
            match c {
                '"' | '\\' | '<' | '\n' | '\r' => out.push_str(&format!("\\{:x} ", c as u32)),
                c => out.push(c),
            }
        }
        out + "\""
    };
    let font = "color: #777; font: 10px/1.2 -apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif;";
    format!(
        "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>\n{}\n\
         @page {{ margin: 18mm 12mm 16mm;\n@top-center {{ content: {}; {font} }}\n\
         @bottom-center {{ content: counter(page) \"/\" counter(pages); {font} }}\n\
         @bottom-right {{ content: {}; {font} }} }}\n{HTML}</style>\n</head>\n<body>\n<div class=\"pdf-export-page\">\
         <div class=\"editor-content-col\"><div class=\"tiptap ProseMirror\">{page}</div></div></div>\n</body>\n</html>",
        blitz_view::styles(),
        quote(&note.title),
        quote(&stamp(note.lang)),
    )
}

/// A note laid out for paper.
struct Pages {
    view: BlitzView,
    breaks: Breaks,
    sheets: Vec<Sheet>,
    /// How much smaller than usual everything is, for the widest to fit.
    shrink: f32,
    /// The room inside the margins, in px of the document.
    width: f32,
}

impl Pages {
    /// `scale` is that of the text, which has to be the one it is painted at.
    fn new(note: &Note, paper: Paper, scale: f32) -> Self {
        let room = (paper.width - 2. * LEFT).floor();
        let mut view = BlitzView::for_paper(&note.blocks, note.images.clone(), PRINT);
        view.set_zoomed_viewport(room, paper.height, scale, 1.);
        view.await_pictures(Duration::from_secs(20));
        let widest = view.widest_table();
        let width = widest.ceil().clamp(room, room * SHRINK);
        if width > room {
            view.set_zoomed_viewport(width, paper.height, scale, 1.);
        }
        let shrink = room / width;
        let doc = view.document();
        let mut breaks = Breaks { height: (paper.height - TOP - BOTTOM) / shrink, ..Breaks::default() };
        breaks.lines(doc, scale);
        breaks.collect(doc);
        let last = doc
            .query_selector_all(".tiptap > *")
            .unwrap()
            .into_iter()
            .filter_map(|id| doc.get_client_bounding_rect(id))
            .map(|r| (r.y + r.height) as f32)
            .fold(0., f32::max);
        let sheets = breaks.pages(breaks.keep.iter().map(|r| r.end).fold(last, f32::max));
        Self { view, breaks, sheets, shrink, width }
    }
}
struct Sheet {
    header: Option<Span>,
    body: Span,
}

impl Sheet {
    fn offset(&self) -> f32 {
        self.header.as_ref().map_or(0., |h| h.end - h.start)
    }
}

#[derive(Default)]
struct Breaks {
    /// The room of a page.
    height: f32,
    keep: Vec<Span>,
    headings: Vec<(Span, String)>,
    tables: Vec<(Span, f32)>,
}

impl Breaks {
    /// Lines of text stay whole.
    fn lines(&mut self, doc: &BaseDocument, scale: f32) {
        for (_, node) in doc.tree().iter() {
            let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_ref()) else { continue };
            let l = node.final_layout();
            let y = node.absolute_position(0., 0.).y + l.border.top + l.padding.top + text.block_offset;
            for line in text.layout.lines() {
                let m = line.metrics();
                self.keep.push(y + m.block_min_coord / scale..y + m.block_max_coord / scale);
            }
        }
    }

    fn collect(&mut self, doc: &BaseDocument) {
        let bounds = |id: NodeId| {
            let n = doc.get_node(id).unwrap();
            let y = n.absolute_position(0., 0.).y;
            y..y + n.final_layout().size.height
        };
        for id in doc.query_selector_all("figure, img, pre, h1, h2, h3, h4, h5, h6").unwrap() {
            let r = bounds(id);
            if r.is_empty() {
                continue;
            }
            let n = doc.get_node(id).unwrap();
            if n.element_data().unwrap().name.local.starts_with('h') {
                self.headings.push((r.clone(), n.text_content()));
            }
            self.keep.push(r);
        }
        for id in doc.query_selector_all("table").unwrap() {
            // Blitz positions table cells directly and gives tr boxes zero height.
            let mut rows = Vec::new();
            for tr in doc.query_selector_all_in(id, "tr").unwrap() {
                let cells = doc.get_node(tr).unwrap().children.iter().filter_map(|cell| {
                    let n = doc.get_node(*cell)?;
                    matches!(&*n.element_data()?.name.local, "td" | "th").then(|| bounds(*cell))
                });
                if let Some(r) = cells.reduce(|a, b| a.start.min(b.start)..a.end.max(b.end)) {
                    self.keep.push(r.clone());
                    rows.push((tr, r));
                }
            }
            if rows.len() < 2 {
                continue;
            }
            let flag = doc.get_node(id).unwrap().attr(LocalName::from("data-show-header-row"));
            if flag.is_some_and(|v| v != "false") || doc.query_selector_in(rows[0].0, "th").unwrap().is_some() {
                let header = &rows[0].1;
                let next = &rows[1].1;
                if !header.is_empty() && next.end - header.start <= self.height {
                    self.keep.push(header.start..next.end);
                    self.tables.push((header.start - 1.0..next.start, rows.last().unwrap().1.end));
                }
            }
        }
        self.keep.sort_by(|a, b| a.start.total_cmp(&b.start));
        for (title, _) in &self.headings {
            if let Some(next) = self
                .keep
                .iter()
                .find(|r| r.start >= title.end - 0.5 && r.end > title.end && r.end - title.start <= self.height)
            {
                self.keep.push(title.start..next.end);
            }
        }
    }

    fn pages(&self, height: f32) -> Vec<Sheet> {
        let mut pages = Vec::new();
        let mut start = 0.;
        loop {
            let mut header =
                self.tables.iter().find(|(h, end)| start >= h.end && start < *end).map(|(h, _)| h.clone());
            if header.as_ref().is_some_and(|h| {
                self.keep
                    .iter()
                    .any(|r| r.start <= start && start < r.end && r.end - start + h.end - h.start > self.height)
            }) {
                header = None;
            }
            let capacity = self.height - header.as_ref().map_or(0., |h| h.end - h.start);
            let mut end = (start + capacity).min(height);
            // Moving before a row can put a heading or another keep-together block at the bottom.
            while end < height {
                let earlier = self
                    .keep
                    .iter()
                    .filter(|r| r.start > start && r.start < end && end < r.end && r.end - r.start <= self.height)
                    .map(|r| r.start)
                    .fold(end, f32::min);
                if earlier == end {
                    break;
                }
                end = earlier;
            }
            pages.push(Sheet { header, body: start..end });
            if end >= height {
                break;
            }
            start = end;
        }
        pages
    }
}

fn links(doc: &BaseDocument, sheet: &Sheet, shrink: f32, page: &mut krilla::page::Page<'_>) {
    for id in doc.query_selector_all("a[href]").unwrap() {
        let url = doc.get_node(id).unwrap().attr(LocalName::from("href")).unwrap();
        if !url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "mailto")) {
            continue;
        }
        for r in doc.node_client_rects(id) {
            for (span, offset) in [(Some(&sheet.body), sheet.offset()), (sheet.header.as_ref(), 0.)] {
                let Some(span) = span else { continue };
                let y = r.y as f32;
                if !span.contains(&(y + r.height as f32 / 2.)) {
                    continue;
                }
                let Some(rect) = geom::Rect::from_xywh(
                    (LEFT + r.x as f32 * shrink) * PT,
                    (TOP + (offset + y - span.start) * shrink) * PT,
                    r.width as f32 * shrink * PT,
                    r.height as f32 * shrink * PT,
                ) else {
                    continue;
                };
                let target = Target::Action(Action::Link(LinkAction::new(url.into())));
                page.add_annotation(Annotation::new_link(LinkAnnotation::new(rect, target), None));
            }
        }
    }
}

#[derive(Default)]
struct Fonts(HashMap<(u64, u32, Vec<([u8; 4], u32)>), Font>);

impl Fonts {
    fn get(&mut self, data: &FontData, synth: parley::fontique::Synthesis) -> Result<Font> {
        let vars = synth.variation_settings();
        let key = (data.data.id(), data.index, vars.iter().map(|(t, v)| (t.to_be_bytes(), v.to_bits())).collect());
        if let Some(font) = self.0.get(&key) {
            return Ok(font.clone());
        }
        let coords: Vec<_> =
            vars.iter().map(|(tag, v)| (krilla::text::Tag::new(&tag.to_be_bytes()), *v)).collect();
        let font = Font::new_variable(data.data.clone().into_raw_parts().0.into(), data.index, &coords)
            .ok_or("cannot embed Parley font")?;
        self.0.insert(key, font.clone());
        Ok(font)
    }
}

struct TextRun {
    text: Arc<str>,
    glyphs: Vec<KrillaGlyph>,
    font: Font,
    bold: bool,
    baseline: f32,
}

// Each layout owns its FontData. Blitz passes that same reference to draw_glyphs.
type RunKey = (*const FontData, u32, u32, u32);
type Runs = HashMap<RunKey, TextRun>;

fn collect_text(doc: &BaseDocument, fonts: &mut Fonts) -> Result<Runs> {
    let mut runs = Runs::new();
    for (_, node) in doc.tree().iter() {
        let Some(el) = node.element_data() else { continue };
        if let Some(text) = &el.inline_layout_data {
            index_layout(&mut runs, fonts, &text.layout, &text.text)?;
        }
        if let Some(item) = &el.list_item_data
            && let ListItemLayoutPosition::Outside(layout) = &item.position
        {
            let text = match &item.marker {
                Marker::Char(c) => c.to_string(),
                Marker::String(s) => s.clone(),
            };
            index_layout(&mut runs, fonts, layout, &text)?;
        }
    }
    Ok(runs)
}

fn index_layout(runs: &mut Runs, fonts: &mut Fonts, layout: &parley::Layout<TextBrush>, text: &str) -> Result<()> {
    let text: Arc<str> = text.into();
    for line in layout.lines() {
        let mut ranges = Vec::new();
        for run in line.runs() {
            let mut atoms: Vec<(Range<usize>, usize)> = Vec::new();
            for c in run.clusters() {
                if c.is_ligature_continuation() {
                    atoms.last_mut().ok_or("orphan ligature")?.0.end = c.text_range().end;
                } else {
                    atoms.push((c.text_range(), c.glyphs().count()));
                }
            }
            if run.is_rtl() {
                atoms.reverse();
            }
            for (range, n) in atoms {
                if text.get(range.clone()).is_none() {
                    return Err("invalid cluster text range".into());
                }
                ranges.extend(std::iter::repeat_n(range, n));
            }
        }
        // Syntax highlighting can split a single shaped run across several paint calls.
        let mut ranges = ranges.into_iter();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let size = run.font_size();
            if size <= 0. {
                ranges.by_ref().take(gr.glyphs().count()).for_each(drop);
                continue;
            }
            let first = gr.positioned_glyphs().next().ok_or("empty glyph run")?;
            let mut glyphs = Vec::new();
            for g in gr.glyphs() {
                glyphs.push(KrillaGlyph::new(
                    GlyphId::new(g.id as u32),
                    g.advance / size,
                    g.x / size,
                    -g.y / size,
                    0.,
                    ranges.next().ok_or("missing glyph text")?,
                    None,
                ));
            }
            let key = (run.font() as *const _, first.id as u32, first.x.to_bits(), first.y.to_bits());
            runs.insert(
                key,
                TextRun {
                    text: text.clone(),
                    glyphs,
                    font: fonts.get(run.font(), run.synthesis())?,
                    bold: run.synthesis().embolden(),
                    baseline: gr.baseline(),
                },
            );
        }
        if ranges.next().is_some() {
            return Err("unpainted glyph text".into());
        }
    }
    Ok(())
}

fn transform(t: Affine) -> Transform {
    let [a, b, c, d, e, f] = t.as_coeffs().map(|v| v as f32);
    Transform::from_row(a, b, c, d, e, f)
}

fn path(shape: &impl Shape) -> Option<geom::Path> {
    let mut p = geom::PathBuilder::new();
    for el in shape.path_elements(0.1) {
        match el {
            PathEl::MoveTo(a) => p.move_to(a.x as f32, a.y as f32),
            PathEl::LineTo(a) => p.line_to(a.x as f32, a.y as f32),
            PathEl::QuadTo(a, b) => p.quad_to(a.x as f32, a.y as f32, b.x as f32, b.y as f32),
            PathEl::CurveTo(a, b, c) => {
                p.cubic_to(a.x as f32, a.y as f32, b.x as f32, b.y as f32, c.x as f32, c.y as f32)
            }
            PathEl::ClosePath => p.close(),
        }
    }
    p.finish()
}

fn rule(fill: Fill) -> paint::FillRule {
    match fill {
        Fill::EvenOdd => paint::FillRule::EvenOdd,
        Fill::NonZero => paint::FillRule::NonZero,
    }
}

fn unit(x: f32) -> NormalizedF32 {
    NormalizedF32::new(x.clamp(0., 1.)).unwrap_or(NormalizedF32::ZERO)
}

fn rgb(c: Color) -> krilla::color::rgb::Color {
    let c = c.to_rgba8();
    krilla::color::rgb::Color::new(c.r, c.g, c.b)
}

fn brush(value: PaintRef<'_>, matrix: Option<Affine>) -> Option<(paint::Paint, f32)> {
    let g = match value {
        Paint::Solid(c) => return Some((rgb(c).into(), c.components[3])),
        Paint::Gradient(g) => g,
        _ => return None,
    };
    let transform = transform(matrix.unwrap_or_default());
    let spread_method = match g.extend {
        peniko::Extend::Pad => paint::SpreadMethod::Pad,
        peniko::Extend::Repeat => paint::SpreadMethod::Repeat,
        peniko::Extend::Reflect => paint::SpreadMethod::Reflect,
    };
    let stops: Vec<_> = g
        .stops
        .iter()
        .map(|s| {
            let c: Color = s.color.to_alpha_color();
            paint::Stop { offset: unit(s.offset), color: rgb(c).into(), opacity: unit(c.components[3]) }
        })
        .collect();
    if stops.len() < 2 {
        return stops.first().map(|s| (s.color.clone().into(), s.opacity.get()));
    }
    let p = match g.kind {
        peniko::GradientKind::Linear(l) => paint::LinearGradient {
            x1: l.start.x as f32,
            y1: l.start.y as f32,
            x2: l.end.x as f32,
            y2: l.end.y as f32,
            transform,
            spread_method,
            stops,
            anti_alias: true,
        }
        .into(),
        peniko::GradientKind::Radial(r) => paint::RadialGradient {
            fx: r.start_center.x as f32,
            fy: r.start_center.y as f32,
            fr: r.start_radius,
            cx: r.end_center.x as f32,
            cy: r.end_center.y as f32,
            cr: r.end_radius,
            transform,
            spread_method,
            stops,
            anti_alias: true,
        }
        .into(),
        peniko::GradientKind::Sweep(s) => paint::SweepGradient {
            cx: s.center.x as f32,
            cy: s.center.y as f32,
            start_angle: s.start_angle.to_degrees(),
            end_angle: s.end_angle.to_degrees(),
            transform,
            spread_method,
            stops,
            anti_alias: true,
        }
        .into(),
    };
    Some((p, 1.))
}

fn stroke(s: &Stroke, paint: paint::Paint, alpha: f32) -> paint::Stroke {
    paint::Stroke {
        paint,
        width: s.width as f32,
        miter_limit: s.miter_limit as f32,
        opacity: unit(alpha),
        line_cap: match s.start_cap {
            Cap::Round => paint::LineCap::Round,
            Cap::Square => paint::LineCap::Square,
            Cap::Butt => paint::LineCap::Butt,
        },
        line_join: match s.join {
            Join::Round => paint::LineJoin::Round,
            Join::Bevel => paint::LineJoin::Bevel,
            Join::Miter => paint::LineJoin::Miter,
        },
        dash: (!s.dash_pattern.is_empty()).then(|| paint::StrokeDash {
            array: s.dash_pattern.iter().map(|v| *v as f32).collect(),
            offset: s.dash_offset as f32,
        }),
    }
}

struct PdfScene<'a, 'b> {
    surface: &'a mut Surface<'b>,
    runs: &'a Runs,
    height: f32,
    layers: Vec<usize>,
    missing: bool,
}

impl PdfScene<'_, '_> {
    fn visible(&self, t: Affine, shape: &impl Shape) -> bool {
        let r = t.transform_rect_bbox(shape.bounding_box());
        r.y1 >= 0. && r.y0 <= self.height as f64
    }

    fn image(&mut self, img: peniko::ImageBrushRef<'_>, matrix: Option<Affine>) {
        let i = img.image;
        let Some(size) = Size::from_wh(i.width as f32, i.height as f32) else { return };
        let mut bytes = i.data.data().to_vec();
        if i.format == peniko::ImageFormat::Bgra8 || i.alpha_type == peniko::ImageAlphaType::AlphaPremultiplied {
            for px in bytes.chunks_exact_mut(4) {
                if i.format == peniko::ImageFormat::Bgra8 {
                    px.swap(0, 2);
                }
                let a = px[3] as u32;
                if a > 0 && i.alpha_type == peniko::ImageAlphaType::AlphaPremultiplied {
                    for c in &mut px[..3] {
                        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
        }
        self.surface.push_transform(&transform(matrix.unwrap_or_default()));
        self.surface.push_opacity(unit(img.sampler.alpha));
        self.surface.draw_image(krilla::image::Image::from_rgba8(bytes, i.width, i.height), size);
        self.surface.pop();
        self.surface.pop();
    }
}

impl anyrender::RenderContext for PdfScene<'_, '_> {}

impl PaintScene for PdfScene<'_, '_> {
    fn reset(&mut self) {
        while !self.layers.is_empty() {
            self.pop_layer();
        }
    }

    fn push_layer(
        &mut self,
        fill: Fill,
        _: impl Into<peniko::BlendMode>,
        alpha: f32,
        t: Affine,
        clip: &impl Shape,
        _: Option<Arc<anyrender::Filter>>,
        _: Option<Arc<anyrender::Filter>>,
    ) {
        self.push_clip_layer(fill, t, clip);
        if alpha < 1. {
            self.surface.push_opacity(unit(alpha));
            *self.layers.last_mut().unwrap() += 1;
        }
    }

    fn push_clip_layer(&mut self, fill: Fill, t: Affine, clip: &impl Shape) {
        if let Some(p) = path(clip).and_then(|p| p.transform(transform(t))) {
            self.surface.push_clip_path(&p, &rule(fill));
        } else {
            self.surface.push_opacity(NormalizedF32::ZERO);
        }
        self.layers.push(1);
    }

    fn pop_layer(&mut self) {
        for _ in 0..self.layers.pop().unwrap() {
            self.surface.pop();
        }
    }

    fn stroke<'a>(
        &mut self,
        s: &Stroke,
        t: Affine,
        b: impl Into<PaintRef<'a>>,
        m: Option<Affine>,
        shape: &impl Shape,
    ) {
        if !self.visible(t, shape) {
            return;
        }
        let Some(p) = path(shape) else { return };
        let Some((paint, alpha)) = brush(b.into(), m) else { return };
        self.surface.push_transform(&transform(t));
        self.surface.set_fill(None);
        self.surface.set_stroke(Some(stroke(s, paint, alpha)));
        self.surface.draw_path(&p);
        self.surface.pop();
    }

    fn fill<'a>(&mut self, f: Fill, t: Affine, b: impl Into<PaintRef<'a>>, m: Option<Affine>, shape: &impl Shape) {
        if !self.visible(t, shape) {
            return;
        }
        let Some(p) = path(shape) else { return };
        let b = b.into();
        self.surface.push_transform(&transform(t));
        if let Paint::Image(img) = b {
            self.surface.push_clip_path(&p, &rule(f));
            self.image(img, m);
            self.surface.pop();
        } else if let Some((paint, a)) = brush(b, m)
            && a > 0.
        {
            self.surface.set_stroke(None);
            self.surface.set_fill(Some(paint::Fill { paint, opacity: unit(a), rule: rule(f) }));
            self.surface.draw_path(&p);
        }
        self.surface.pop();
    }

    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        size: f32,
        _: bool,
        _: &'a [i16],
        embolden: Vec2,
        style: impl Into<StyleRef<'a>>,
        b: impl Into<PaintRef<'a>>,
        alpha: f32,
        t: Affine,
        skew: Option<Affine>,
        mut glyphs: impl Iterator<Item = Glyph> + Clone,
    ) {
        let Some(first) = glyphs.next() else { return };
        if size <= 0. {
            return;
        }
        let key = (font as *const _, first.id, first.x.to_bits(), first.y.to_bits());
        let Some(run) = self.runs.get(&key) else {
            self.missing = true;
            return;
        };
        let x = first.x - run.glyphs[0].x_offset * size;
        let pos = (x as f64, run.baseline as f64);
        // PDF clipping alone leaves invisible, searchable duplicates on every page.
        if !(0.0..self.height).contains(&((t * peniko::kurbo::Point::from(pos)).y as f32)) {
            return;
        }
        if glyphs.map(|g| g.id).ne(run.glyphs[1..].iter().map(|g| g.glyph_id.to_u32())) {
            self.missing = true;
            return;
        }
        let Some((paint, a)) = brush(b.into(), None) else {
            self.missing = true;
            return;
        };
        let opacity = unit(a * alpha);
        let s = &mut self.surface;
        s.set_stroke(None);
        s.set_fill(None);
        match style.into() {
            StyleRef::Fill(f) => {
                let width = if run.bold { size * 0.035 } else { embolden.x as f32 };
                if width > 0. {
                    s.set_stroke(Some(paint::Stroke {
                        paint: paint.clone(),
                        width,
                        opacity,
                        line_join: paint::LineJoin::Round,
                        ..Default::default()
                    }));
                }
                s.set_fill(Some(paint::Fill { paint, opacity, rule: rule(f) }));
            }
            StyleRef::Stroke(st) => s.set_stroke(Some(stroke(st, paint, a * alpha))),
        }
        s.push_transform(&transform(t * Affine::translate(pos) * skew.unwrap_or_default()));
        s.draw_glyphs(Point::from_xy(0., 0.), &run.glyphs, run.font.clone(), &run.text, size, false);
        s.pop();
    }

    fn draw_box_shadow(&mut self, t: Affine, r: Rect, c: Color, radius: f64, blur: f64) {
        // shortcut: soften blurred shadows with opacity until a raster filter pass is needed.
        let color = if blur > 0. { c.multiply_alpha(0.5) } else { c };
        self.fill(Fill::NonZero, t, color, None, &r.to_rounded_rect(radius));
    }
}

fn band(
    surface: &mut Surface<'_>,
    doc: &mut BaseDocument,
    runs: &Runs,
    span: &Span,
    (y, width, shrink): (f32, f32, f32),
) -> Result<()> {
    let height = span.end - span.start;
    if height <= 0. {
        return Ok(());
    }
    surface.push_transform(&Transform::from_row(shrink, 0., 0., shrink, LEFT, y));
    let clip = Rect::new(0., 0., width as f64, height as f64);
    surface.push_clip_path(&path(&clip).unwrap(), &paint::FillRule::NonZero);
    doc.set_viewport_scroll(blitz_dom::Point { x: 0., y: span.start as f64 });
    let mut scene = PdfScene { surface, runs, height, layers: Vec::new(), missing: false };
    blitz_paint::paint_scene(&mut scene, doc, 1., width.ceil() as u32, height.ceil() as u32, 0, 0);
    let missing = scene.missing;
    doc.set_viewport_scroll(blitz_dom::Point { x: 0., y: 0. });
    surface.pop();
    surface.pop();
    if missing {
        return Err("unmatched Blitz text run".into());
    }
    Ok(())
}

/// The title, and below it the line at the foot of each page, 16 px each.
fn chrome(note: &Note, width: f32, count: usize, scale: f32) -> HtmlDocument {
    let stamp = stamp(note.lang);
    let mut html = String::from("<!doctype html><style>body{margin:0;font:10px/16px 'Segoe UI',sans-serif;color:#777;text-align:center}
        div{position:relative;height:16px;white-space:nowrap;overflow:hidden}span{position:absolute;right:0;top:0}</style><div>");
    tiptap_dom::escape_text(&note.title, &mut html);
    html.push_str("</div>");
    for i in 1..=count {
        html.push_str(&format!("<div>{i}/{count}<span>{stamp}</span></div>"));
    }
    let height = (count as f32 + 1.) * 16.;
    let viewport = Viewport::new((width * scale).round() as u32, (height * scale).round() as u32, scale, ColorScheme::Light);
    let mut doc = HtmlDocument::from_html(&html, DocumentConfig { viewport: Some(viewport), ..Default::default() });
    doc.resolve(0.);
    doc
}

/// The note as the bytes of a PDF file; `None` if that was no longer wanted.
pub fn pdf(note: &Note, paper: Paper, cancel: &AtomicBool) -> Result<Option<Vec<u8>>> {
    let mut pages = Pages::new(note, paper, 1.);
    let (shrink, width) = (pages.shrink, pages.width);
    let mut fonts = Fonts::default();
    let doc = pages.view.document();
    let runs = collect_text(doc, &mut fonts)?;
    let room = width * shrink;
    let mut chrome = chrome(note, room, pages.sheets.len(), 1.);
    let margin_runs = collect_text(&chrome, &mut fonts)?;
    let mut pdf = Document::new();
    let mut outline = Outline::new();
    for (i, sheet) in pages.sheets.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let settings = PageSettings::from_wh(paper.width * PT, paper.height * PT).ok_or("no such paper")?;
        let mut page = pdf.start_page_with(settings);
        links(doc, sheet, shrink, &mut page);
        let y = TOP + sheet.offset() * shrink;
        for (r, text) in &pages.breaks.headings {
            if sheet.body.contains(&r.start) {
                let at = Point::from_xy(LEFT * PT, (y + (r.start - sheet.body.start) * shrink) * PT);
                outline.push_child(OutlineNode::new(text.clone(), XyzDestination::new(i, at)));
            }
        }
        let mut s = page.surface();
        s.push_transform(&Transform::from_scale(PT, PT));
        band(&mut s, &mut chrome, &margin_runs, &(0.0..16.), (TOP / 2. - 8., room, 1.))?;
        if let Some(header) = &sheet.header {
            band(&mut s, doc, &runs, header, (TOP, width, shrink))?;
        }
        band(&mut s, doc, &runs, &sheet.body, (y, width, shrink))?;
        let f = (i + 1) as f32 * 16.;
        band(&mut s, &mut chrome, &margin_runs, &(f..f + 16.), (paper.height - BOTTOM / 2. - 8., room, 1.))?;
        s.pop();
    }
    if !pages.breaks.headings.is_empty() {
        pdf.set_outline(outline);
    }
    Ok(Some(pdf.finish()?))
}

use windows::{
    Win32::{
        Graphics::Gdi::*,
        Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage},
        UI::Controls::Dialogs::*,
    },
    core::{HSTRING, PCWSTR, w},
};

/// A printer that was chosen, and the pages wanted of it.
pub struct Printer {
    dc: HDC,
    pages: Option<(usize, usize)>,
    /// Where a driver that writes files puts this one, instead of asking.
    pub file: Option<PathBuf>,
}

// It goes from the thread of the dialog to the one that prints.
unsafe impl Send for Printer {}

impl Drop for Printer {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
        }
    }
}

impl Printer {
    /// Asks for one with the dialog of the system.
    pub fn choose() -> std::result::Result<Option<Self>, String> {
        let mut dialog = PRINTDLGW {
            lStructSize: size_of::<PRINTDLGW>() as u32,
            Flags: PD_RETURNDC | PD_NOSELECTION | PD_USEDEVMODECOPIESANDCOLLATE,
            nFromPage: 1,
            nToPage: 1,
            nMinPage: 1,
            nMaxPage: u16::MAX,
            nCopies: 1,
            ..Default::default()
        };
        unsafe {
            let chosen = PrintDlgW(&mut dialog).as_bool();
            for memory in [dialog.hDevMode, dialog.hDevNames] {
                if !memory.is_invalid() {
                    let _ = windows::Win32::Foundation::GlobalFree(Some(memory));
                }
            }
            if !chosen {
                let error = CommDlgExtendedError();
                return if error.0 == 0 { Ok(None) } else { Err(format!("0x{:x}", error.0)) };
            }
        }
        let pages = dialog.Flags.contains(PD_PAGENUMS).then_some((dialog.nFromPage as usize, dialog.nToPage as usize));
        Ok(Some(Self { dc: dialog.hDC, pages, file: None }))
    }

    /// The one set as the default, for its paper; asks nothing.
    fn standard() -> Option<Self> {
        let mut dialog = PRINTDLGW { lStructSize: size_of::<PRINTDLGW>() as u32, Flags: PD_RETURNDC | PD_RETURNDEFAULT, ..Default::default() };
        unsafe {
            let found = PrintDlgW(&mut dialog).as_bool();
            for memory in [dialog.hDevMode, dialog.hDevNames] {
                if !memory.is_invalid() {
                    let _ = windows::Win32::Foundation::GlobalFree(Some(memory));
                }
            }
            (found && !dialog.hDC.is_invalid()).then_some(Self { dc: dialog.hDC, pages: None, file: None })
        }
    }

    fn caps(&self, index: GET_DEVICE_CAPS_INDEX) -> f32 {
        unsafe { GetDeviceCaps(Some(self.dc), index) as f32 }
    }

    pub fn paper(&self) -> Option<Paper> {
        self.sizes().map(|s| s.1)
    }

    /// Dots per inch, the paper, and how large what goes on it is drawn.
    fn sizes(&self) -> Option<((f32, f32), Paper, f32)> {
        let (dpi_x, dpi_y) = (self.caps(LOGPIXELSX).max(1.), self.caps(LOGPIXELSY).max(1.));
        let paper = Paper { width: self.caps(PHYSICALWIDTH) / dpi_x * 96., height: self.caps(PHYSICALHEIGHT) / dpi_y * 96. };
        // Finer than this is not to be seen, but takes long.
        (paper.width >= 4. * LEFT && paper.height >= 2. * (TOP + BOTTOM)).then_some(((dpi_x, dpi_y), paper, dpi_x.min(300.) / 96.))
    }

    /// Debug aid: a printer by name, printing to a file.
    pub fn named(name: &str, file: PathBuf) -> Option<Self> {
        let dc = unsafe { CreateDCW(w!("WINSPOOL"), &HSTRING::from(name), PCWSTR::null(), None) };
        (!dc.is_invalid()).then_some(Self { dc, pages: None, file: Some(file) })
    }

    /// Prints the note.
    pub fn print(&self, note: &Note) -> Result<()> {
        let (dpi, paper, scale) = self.sizes().ok_or("the paper is too small")?;
        let mut pages = Pages::new(note, paper, scale);
        let count = pages.sheets.len();
        let mut chrome = chrome(note, pages.width * pages.shrink, count, scale);
        let (name, file) = (HSTRING::from(note.title.as_str()), self.file.as_ref().map(|f| HSTRING::from(f.as_path())));
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: PCWSTR(name.as_ptr()),
            lpszOutput: file.as_ref().map_or(PCWSTR::null(), |f| PCWSTR(f.as_ptr())),
            ..Default::default()
        };
        let (from, to) = self.pages.unwrap_or((1, count));
        if from > count {
            return Err("no such page".into());
        }
        unsafe {
            if StartDocW(self.dc, &info) <= 0 {
                return Err(windows::core::Error::from_thread().into());
            }
        }
        let offset = (self.caps(PHYSICALOFFSETX), self.caps(PHYSICALOFFSETY));
        let mut print = || -> Result<()> {
            for i in from.max(1) - 1..to.min(count) {
                if unsafe { StartPage(self.dc) } <= 0 {
                    return Err(windows::core::Error::from_thread().into());
                }
                page(&mut pages, &mut chrome, paper, i, scale, |picture, y, shrink| self.put(picture, y, shrink, scale, dpi, offset))?;
                if unsafe { EndPage(self.dc) } <= 0 {
                    return Err(windows::core::Error::from_thread().into());
                }
            }
            Ok(())
        };
        let result = print();
        unsafe {
            match result {
                Ok(()) if EndDoc(self.dc) <= 0 => Err(windows::core::Error::from_thread().into()),
                Ok(()) => Ok(()),
                Err(error) => {
                    AbortDoc(self.dc);
                    Err(error)
                }
            }
        }
    }

    fn put(&self, (w, h, pixels): (u32, u32, Vec<u8>), y: f32, shrink: f32, scale: f32, dpi: (f32, f32), offset: (f32, f32)) -> Result<()> {
        let mut pixels = pixels;
        pixels.chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let device = |at: f32, dpi: f32, offset: f32| (at / 96. * dpi - offset).round() as i32;
        let (x0, y0) = (device(LEFT, dpi.0, offset.0), device(y, dpi.1, offset.1));
        let right = device(LEFT + w as f32 / scale * shrink, dpi.0, offset.0);
        let bottom = device(y + h as f32 / scale * shrink, dpi.1, offset.1);
        unsafe {
            SetStretchBltMode(self.dc, HALFTONE);
            let lines = StretchDIBits(
                self.dc, x0, y0, right - x0, bottom - y0, 0, 0, w as i32, h as i32,
                Some(pixels.as_ptr().cast()), &info, DIB_RGB_COLORS, SRCCOPY,
            );
            if lines <= 0 {
                return Err(windows::core::Error::from_thread().into());
            }
        }
        Ok(())
    }
}

/// Hands on the parts of a page: each as pixels on white, where it starts, and how much smaller
/// than drawn it goes there.
fn page(
    pages: &mut Pages,
    chrome: &mut BaseDocument,
    paper: Paper,
    i: usize,
    scale: f32,
    mut put: impl FnMut((u32, u32, Vec<u8>), f32, f32) -> Result<()>,
) -> Result<()> {
    let (shrink, width, sheet) = (pages.shrink, pages.width, &pages.sheets[i]);
    let (header, body, at) = (sheet.header.clone(), sheet.body.clone(), sheet.offset());
    let foot = (i + 1) as f32 * 16.;
    for (span, y) in [(0.0..16., TOP / 2. - 8.), (foot..foot + 16., paper.height - BOTTOM / 2. - 8.)] {
        put(drawn(chrome, span, width * shrink, scale), y, 1.)?;
    }
    let doc = pages.view.document();
    for (span, y) in [(header, TOP), (Some(body), TOP + at * shrink)] {
        if let Some(span) = span.filter(|s| s.end > s.start) {
            put(drawn(doc, span, width, scale), y, shrink)?;
        }
    }
    Ok(())
}

/// A stretch of a document on white, RGBA.
fn drawn(doc: &mut BaseDocument, span: Span, width: f32, scale: f32) -> (u32, u32, Vec<u8>) {
    use anyrender::ImageRenderer;
    let (w, h) = ((width * scale).ceil() as u32, ((span.end - span.start) * scale).ceil() as u32);
    doc.set_viewport_scroll(blitz_dom::Point { x: 0., y: span.start as f64 });
    let mut pixels = Vec::new();
    anyrender_vello_cpu::VelloCpuImageRenderer::new(w, h)
        .render_to_vec(|scene| blitz_paint::paint_scene(scene, doc, scale as f64, w, h, 0, 0), &mut pixels);
    doc.set_viewport_scroll(blitz_dom::Point { x: 0., y: 0. });
    for px in pixels.chunks_exact_mut(4) {
        let rest = 255 - px[3];
        px[..3].iter_mut().for_each(|c| *c = c.saturating_add(rest));
        px[3] = 255;
    }
    (w, h, pixels)
}

pub type Pixels = slint::SharedPixelBuffer<slint::Rgba8Pixel>;

pub enum Shown {
    /// How many pages there are, and what they are laid out for.
    Pages(usize, Paper),
    Page(usize, Pixels),
}

/// Runs what lays out pages, one after the other on one thread: what the style engine keeps for
/// each thread is never given back.
pub fn on_paper(job: impl FnOnce() + Send + 'static) {
    use std::sync::{Mutex, OnceLock, mpsc};
    type Job = Box<dyn FnOnce() + Send>;
    static JOBS: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    let jobs = JOBS.get_or_init(|| {
        let (jobs, todo) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in todo {
                // One that fails must not take the later ones along.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
        Mutex::new(jobs)
    });
    let _ = jobs.lock().unwrap().send(Box::new(job));
}

/// The pages as the printer, or the standard one, would get them, `wide` pixels wide, each drawn
/// when its number is sent, if it is still among `wanted` then. Ends with the sender.
pub fn preview(
    note: Note,
    printer: Option<&Printer>,
    wide: u32,
    wanted: Arc<std::sync::Mutex<std::collections::HashSet<usize>>>,
    show: impl Fn(Shown) + Send + 'static,
) -> std::sync::mpsc::Sender<usize> {
    let (ask, asked) = std::sync::mpsc::channel();
    let chosen = printer.and_then(Printer::sizes);
    on_paper(move || {
        let sizes = chosen.or_else(|| Printer::standard()?.sizes());
        let (_, paper, scale) = sizes.unwrap_or(((300., 300.), LETTER, 300. / 96.));
        let mut pages = Pages::new(&note, paper, scale);
        let count = pages.sheets.len();
        let mut chrome = chrome(&note, pages.width * pages.shrink, count, scale);
        show(Shown::Pages(count, paper));
        let k = wide as f32 / paper.width;
        for i in asked {
            if i >= count || !wanted.lock().unwrap().contains(&i) {
                continue;
            }
            let high = (paper.height * k).round() as u32;
            let mut sheet = Pixels::new(wide, high);
            sheet.make_mut_bytes().fill(255);
            let _ = page(&mut pages, &mut chrome, paper, i, scale, |(w, h, pixels), y, shrink| {
                let small = k / scale * shrink;
                let part = crate::blitz_app::averaged(&pixels, (w, h), small.min(1.));
                drop(pixels);
                let (left, top) = ((LEFT * k).round() as usize, (y * k).round() as usize);
                let room = (wide as usize).saturating_sub(left).min(part.width() as usize);
                let to = sheet.make_mut_slice();
                for (row, from) in part.as_slice().chunks_exact(part.width() as usize).enumerate().take((high as usize).saturating_sub(top)) {
                    let at = (top + row) * wide as usize + left;
                    to[at..at + room].copy_from_slice(&from[..room]);
                }
                Ok(())
            });
            show(Shown::Page(i, sheet));
        }
    });
    ask
}
