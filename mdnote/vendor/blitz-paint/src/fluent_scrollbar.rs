//! MDNote patch: Chromium's classic (non-overlay) Fluent scrollbars as WebView2 draws them on
//! Windows 11, for scroll containers whose scrollbar takes layout space (see the
//! `stylo_taffy` / `blitz-dom` patches that reserve the gutter).
//!
//! Geometry, measured against the old app at 150% and matching Chromium's
//! `NativeThemeFluent` (all in device pixels):
//! - bar thickness `round(15 * scale)`, buttons `round(18 * scale)` long;
//! - thumb `9 * scale` thick, centred (inset rounded to whole pixels), fully rounded ends,
//!   length `round(track * visible / total)` (minimum 17 DIP), position rounded;
//! - arrows are the Segoe Fluent Icons caret glyphs (U+EDD9..U+EDDC) at font size
//!   `ceil(thickness * 9 / 15)`, centred in the button and pushed `round(thickness / 15)`
//!   towards the outer end; x is subpixel, the baseline is rounded to a whole pixel (Skia);
//! - colours: thumb and arrows `#8B8B8B` on a `#FCFCFC` track, or the `scrollbar-color` pair;
//! - the active part (the pressed one, else the hovered one; one arrow, or the thumb) turns
//!   `#636363`. With author colours the thumb never changes and an active arrow takes the
//!   thumb colour made opaque and blended 48/255 towards white (dark thumb) or black;
//! - a pressed arrow is drawn at font size `round(thickness * 8 / 15)`, same centre;
//! - track presses change nothing (all measured in WebView2, hovering before pressing).

use std::cell::Cell;
use std::sync::OnceLock;

use crate::color::ToColorColor;
use anyrender::PaintScene;
use blitz_dom::node::ScrollbarColor;
use blitz_dom::{BaseDocument, Node, NodeId};
use kurbo::{Affine, BezPath, Rect, RoundedRect};
use peniko::{Color, Fill};

const THICKNESS: f64 = 15.0;
const BUTTON_LENGTH: f64 = 18.0;
const THUMB_THICKNESS: f64 = 9.0;
const MIN_THUMB_LENGTH: f64 = 17.0;
const ARROW_RATIO: f64 = 9.0 / 15.0;
const PRESSED_ARROW_RATIO: f64 = 8.0 / 15.0;

pub(crate) const DEFAULT_THUMB: Color = Color::from_rgb8(0x8b, 0x8b, 0x8b);
pub(crate) const DEFAULT_TRACK: Color = Color::from_rgb8(0xfc, 0xfc, 0xfc);
pub(crate) const DEFAULT_HOVER: Color = Color::from_rgb8(0x63, 0x63, 0x63);

/// A hit-testable part of a scrollbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollbarPart {
    /// Up / left arrow button.
    BackButton,
    /// Down / right arrow button.
    ForwardButton,
    /// Track before the thumb.
    BackTrack,
    /// Track after the thumb.
    ForwardTrack,
    Thumb,
}

impl AxisGeometry {
    /// The part at `along` (device px on the bar's axis), if inside `start..end`.
    pub fn part_at(&self, start: f64, end: f64, along: f64) -> Option<ScrollbarPart> {
        if along < start || along >= end {
            return None;
        }
        if along < self.track_start {
            return Some(ScrollbarPart::BackButton);
        }
        if along >= self.track_start + self.track_len {
            return Some(ScrollbarPart::ForwardButton);
        }
        match self.thumb {
            Some((pos, _)) if along < pos => Some(ScrollbarPart::BackTrack),
            Some((pos, len)) if along < pos + len => Some(ScrollbarPart::Thumb),
            Some(_) => Some(ScrollbarPart::ForwardTrack),
            None => Some(ScrollbarPart::ForwardTrack),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arrow {
    Left,
    Right,
    Up,
    Down,
}

/// Arrow glyph outlines in em units (x right, y down, baseline at y = 0, glyph above it).
struct Arrows {
    paths: [BezPath; 4],
}

fn arrows() -> &'static Arrows {
    static ARROWS: OnceLock<Arrows> = OnceLock::new();
    ARROWS.get_or_init(|| {
        let from_font = load_glyphs();
        let paths = from_font.unwrap_or_else(|| {
            // No Segoe Fluent Icons (Windows 10): plain triangles in the same em boxes.
            let tri = |pts: [(f64, f64); 3]| {
                let mut p = BezPath::new();
                p.move_to(pts[0]);
                p.line_to(pts[1]);
                p.line_to(pts[2]);
                p.close_path();
                p
            };
            [
                tri([(0.875, -1.0), (0.875, 0.0), (0.125, -0.5)]),
                tri([(0.125, -1.0), (0.125, 0.0), (0.875, -0.5)]),
                tri([(0.0, -0.125), (1.0, -0.125), (0.5, -0.875)]),
                tri([(0.0, -0.875), (1.0, -0.875), (0.5, -0.125)]),
            ]
        });
        Arrows { paths }
    })
}

/// Reads the four caret outlines, then drops the font file (only the paths stay in memory).
fn load_glyphs() -> Option<[BezPath; 4]> {
    use skrifa::instance::{LocationRef, Size};
    use skrifa::outline::DrawSettings;
    use skrifa::{FontRef, MetadataProvider};

    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let path = std::path::Path::new(&windir).join("Fonts").join("SegoeIcons.ttf");
    let data = std::fs::read(path).ok()?;
    let font = FontRef::new(&data).ok()?;
    let upem = font.metrics(Size::unscaled(), LocationRef::default()).units_per_em as f64;
    if upem <= 0.0 {
        return None;
    }
    let charmap = font.charmap();
    let outlines = font.outline_glyphs();
    let mut out: [BezPath; 4] = Default::default();
    for (slot, cp) in out.iter_mut().zip([0xEDD9u32, 0xEDDA, 0xEDDB, 0xEDDC]) {
        let glyph = outlines.get(charmap.map(cp)?)?;
        let mut pen = Pen { path: BezPath::new(), k: 1.0 / upem };
        glyph
            .draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen)
            .ok()?;
        *slot = pen.path;
    }
    Some(out)
}

struct Pen {
    path: BezPath,
    k: f64,
}

impl Pen {
    fn p(&self, x: f32, y: f32) -> (f64, f64) {
        (x as f64 * self.k, -(y as f64) * self.k)
    }
}

impl skrifa::outline::OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.path.move_to(p);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.path.line_to(p);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (c, p) = (self.p(cx0, cy0), self.p(x, y));
        self.path.quad_to(c, p);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (c0, c1, p) = (self.p(cx0, cy0), self.p(cx1, cy1), self.p(x, y));
        self.path.curve_to(c0, c1, p);
    }
    fn close(&mut self) {
        self.path.close_path();
    }
}

/// One scrollbar to paint, in absolute device pixels (already snapped to whole pixels).
pub(crate) struct Bar {
    pub vertical: bool,
    /// The bar's full rect (buttons + track).
    pub rect: Rect,
    /// Scrollport length and scrollable overflow beyond it, in CSS px.
    pub visible: f64,
    pub extent: f64,
    pub offset: f64,
}

pub(crate) fn thickness_px(scale: f64) -> f64 {
    (THICKNESS * scale).round()
}

/// Interaction state of one bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BarState {
    pub hovered: Option<ScrollbarPart>,
    pub pressed: Option<ScrollbarPart>,
}

impl BarState {
    /// While a part is pressed, only it is active (others show no hover).
    fn active(&self, part: ScrollbarPart) -> bool {
        match self.pressed {
            Some(p) => p == part,
            None => self.hovered == Some(part),
        }
    }
}

/// A viewport-level vertical scrollbar (the old app's `.editor-scroll` bar) for hosts that
/// scroll the document themselves. `rect` (x0, y0, x1, y1) is in device pixels; lengths are
/// CSS px.
pub fn paint_vertical_scrollbar(
    scene: &mut impl PaintScene,
    scale: f64,
    rect: (f64, f64, f64, f64),
    visible: f64,
    extent: f64,
    offset: f64,
    state: BarState,
) {
    let rect = Rect::new(rect.0, rect.1, rect.2, rect.3);
    let bar = Bar { vertical: true, rect, visible, extent, offset };
    let colors = PartColors::new(&ScrollbarColor::Auto, state);
    draw_bar(scene, Affine::IDENTITY, scale, &bar, colors);
}

/// Chromium's hovered/pressed arrow colour for an author thumb colour: opaque, then blended
/// 48/255 towards white (dark colours) or black (measured: rgba(55,53,47,.28) -> #5D5B56).
fn contrasting(thumb: Color) -> Color {
    let [r, g, b, _] = thumb.to_rgba8().to_u8_array();
    let luma = 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
    let target = if luma < 128.0 { 255.0 } else { 0.0 };
    let k = 48.0 / 255.0;
    let mix = |c: u8| (c as f64 + (target - c as f64) * k).round() as u8;
    Color::from_rgb8(mix(r), mix(g), mix(b))
}

/// Per-part colours for one paint.
#[derive(Clone, Copy)]
pub(crate) struct PartColors {
    pub track: Color,
    pub back: Color,
    pub forward: Color,
    pub thumb: Color,
    pub back_pressed: bool,
    pub forward_pressed: bool,
}

impl PartColors {
    pub(crate) fn new(palette: &ScrollbarColor, state: BarState) -> Self {
        let (thumb, track, arrow_active, thumb_active) = match palette {
            ScrollbarColor::Auto => (DEFAULT_THUMB, DEFAULT_TRACK, DEFAULT_HOVER, DEFAULT_HOVER),
            ScrollbarColor::Colors { thumb, track } => {
                let thumb = thumb.as_srgb_color();
                (thumb, track.as_srgb_color(), contrasting(thumb), thumb)
            }
        };
        let arrow = |part| if state.active(part) { arrow_active } else { thumb };
        Self {
            track,
            back: arrow(ScrollbarPart::BackButton),
            forward: arrow(ScrollbarPart::ForwardButton),
            thumb: if state.active(ScrollbarPart::Thumb) { thumb_active } else { thumb },
            back_pressed: state.pressed == Some(ScrollbarPart::BackButton),
            forward_pressed: state.pressed == Some(ScrollbarPart::ForwardButton),
        }
    }
}

thread_local! {
    /// The in-document bar the host is interacting with (node, vertical, state).
    static DOCUMENT_BAR: Cell<Option<(NodeId, bool, BarState)>> = const { Cell::new(None) };
}

/// Sets the hovered/pressed state of one in-document scrollbar (others paint at rest).
pub fn set_document_scrollbar_state(state: Option<(NodeId, bool, BarState)>) {
    DOCUMENT_BAR.with(|c| c.set(state));
}

fn document_bar_state(node: NodeId, vertical: bool) -> BarState {
    match DOCUMENT_BAR.with(Cell::get) {
        Some((n, v, s)) if n == node && v == vertical => s,
        _ => BarState::default(),
    }
}

/// The bars of one scroll container, in absolute device pixels.
pub(crate) struct NodeBars {
    pub horizontal: Option<Bar>,
    pub vertical: Option<Bar>,
    pub corner: Option<Rect>,
}

/// Bar rects for `node`, whose border box starts at device translation `t`: the padding box
/// edges snapped to device pixels, gutters from layout (`Layout::scrollbar_size`).
pub(crate) fn node_bars(node: &Node, t: (f64, f64), s: f64) -> NodeBars {
    let mut out = NodeBars { horizontal: None, vertical: None, corner: None };
    let layout = node.final_layout();
    let gutter = layout.scrollbar_size;
    if gutter.width <= 0.0 && gutter.height <= 0.0 {
        return out;
    }
    let snap_x = |v: f64| (t.0 + v * s).round();
    let snap_y = |v: f64| (t.1 + v * s).round();
    let b = layout.border;
    let (w, h) = (layout.size.width as f64, layout.size.height as f64);
    let thick = thickness_px(s);
    let pad_x0 = snap_x(b.left as f64);
    let pad_y0 = snap_y(b.top as f64);
    let pad_x1 = snap_x(w - b.right as f64);
    let pad_y1 = snap_y(h - b.bottom as f64);
    let has_v = gutter.width > 0.0;
    let has_h = gutter.height > 0.0;
    let offset = node.scroll_offset();
    if has_h {
        let x1 = if has_v { pad_x1 - thick } else { pad_x1 };
        out.horizontal = Some(Bar {
            vertical: false,
            rect: Rect::new(pad_x0, pad_y1 - thick, x1, pad_y1),
            visible: (w - (b.left + b.right) as f64 - gutter.width as f64).max(0.0),
            extent: layout.scroll_width() as f64,
            offset: offset.x,
        });
    }
    if has_v {
        let y1 = if has_h { pad_y1 - thick } else { pad_y1 };
        out.vertical = Some(Bar {
            vertical: true,
            rect: Rect::new(pad_x1 - thick, pad_y0, pad_x1, y1),
            visible: (h - (b.top + b.bottom) as f64 - gutter.height as f64).max(0.0),
            extent: layout.scroll_height() as f64,
            offset: offset.y,
        });
    }
    if has_h && has_v {
        out.corner = Some(Rect::new(pad_x1 - thick, pad_y1 - thick, pad_x1, pad_y1));
    }
    out
}

/// Paints the bars of `node` (border box at device translation `t`).
pub(crate) fn draw_node_bars(
    scene: &mut impl PaintScene,
    to_scene: Affine,
    node: &Node,
    t: (f64, f64),
    s: f64,
) {
    let bars = node_bars(node, t, s);
    let palette = node.scrollbar_color();
    let mut track = DEFAULT_TRACK;
    for bar in [&bars.horizontal, &bars.vertical].into_iter().flatten() {
        let colors = PartColors::new(&palette, document_bar_state(node.id, bar.vertical));
        track = colors.track;
        draw_bar(scene, to_scene, s, bar, colors);
    }
    if let Some(corner) = bars.corner
        && track.components[3] > 0.0
    {
        scene.fill(Fill::NonZero, to_scene, track, None, &corner);
    }
}

/// One in-document scrollbar as the host sees it (device px, CSS px lengths).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DocumentScrollbar {
    pub node: NodeId,
    pub vertical: bool,
    /// The bar's along-axis span and cross-axis span, device px.
    pub start: f64,
    pub end: f64,
    pub cross0: f64,
    pub cross1: f64,
    pub visible: f64,
    pub extent: f64,
    pub offset: f64,
    pub geometry: AxisGeometry,
}

/// The device translation of `node`'s border box as painted: layout locations, minus the
/// scroll offsets of its scrolling ancestors and the viewport.
fn device_origin(doc: &BaseDocument, node: &Node, s: f64) -> (f64, f64) {
    let (mut x, mut y) = (0.0, 0.0);
    let mut cur = node;
    loop {
        let l = cur.final_layout().location;
        x += l.x as f64 * s;
        y += l.y as f64 * s;
        let Some(parent) = cur.layout_parent.get().and_then(|p| doc.get_node(p)) else {
            break;
        };
        x -= parent.scroll_offset().x * s;
        y -= parent.scroll_offset().y * s;
        cur = parent;
    }
    let v = doc.viewport_scroll();
    (x - v.x * s, y - v.y * s)
}

fn describe(scale: f64, node: NodeId, bar: &Bar) -> DocumentScrollbar {
    let r = bar.rect;
    let (start, end, cross0, cross1) =
        if bar.vertical { (r.y0, r.y1, r.x0, r.x1) } else { (r.x0, r.x1, r.y0, r.y1) };
    DocumentScrollbar {
        node,
        vertical: bar.vertical,
        start,
        end,
        cross0,
        cross1,
        visible: bar.visible,
        extent: bar.extent,
        offset: bar.offset,
        geometry: axis_geometry(scale, start, end, bar.visible, bar.extent, bar.offset),
    }
}

/// The current geometry of one in-document scrollbar.
pub fn document_scrollbar(
    doc: &BaseDocument,
    scale: f64,
    node: NodeId,
    vertical: bool,
) -> Option<DocumentScrollbar> {
    let n = doc.get_node(node)?;
    let bars = node_bars(n, device_origin(doc, n, scale), scale);
    let bar = if vertical { bars.vertical } else { bars.horizontal }?;
    Some(describe(scale, node, &bar))
}

/// The in-document scrollbar part at device coordinates (`x`, `y`) of the viewport.
pub fn document_scrollbar_at(
    doc: &BaseDocument,
    scale: f64,
    x: f64,
    y: f64,
) -> Option<(DocumentScrollbar, ScrollbarPart)> {
    // `hit` takes document (scrolled) coordinates.
    let v = doc.viewport_scroll();
    let hit = doc.hit((x / scale + v.x) as f32, (y / scale + v.y) as f32)?;
    let mut id = Some(hit.node_id);
    while let Some(node) = id.and_then(|i| doc.get_node(i)) {
        let bars = node_bars(node, device_origin(doc, node, scale), scale);
        for bar in [bars.horizontal, bars.vertical].into_iter().flatten() {
            if bar.rect.contains(kurbo::Point::new(x, y)) {
                let d = describe(scale, node.id, &bar);
                let along = if bar.vertical { y } else { x };
                return d.geometry.part_at(d.start, d.end, along).map(|p| (d, p));
            }
        }
        id = node.layout_parent.get().or(node.parent);
    }
    None
}

/// Device-pixel thickness of a classic scrollbar at `scale`.
pub fn scrollbar_thickness_px(scale: f64) -> u32 {
    thickness_px(scale) as u32
}

/// Along-axis layout of a scrollbar in device pixels, shared by painting and hit testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisGeometry {
    /// Length of each arrow button (0 when the bar is too short for buttons).
    pub button: f64,
    pub track_start: f64,
    pub track_len: f64,
    /// Thumb start and length, if there is anything to scroll.
    pub thumb: Option<(f64, f64)>,
}

/// Geometry of a bar spanning `start..end` (device px) for a scrollport of `visible` CSS px
/// with `extent` CSS px of overflow scrolled by `offset`.
pub fn axis_geometry(
    scale: f64,
    start: f64,
    end: f64,
    visible: f64,
    extent: f64,
    offset: f64,
) -> AxisGeometry {
    let mut button = (BUTTON_LENGTH * scale).round();
    if end - start < 2.0 * button {
        button = 0.0;
    }
    let track_start = start + button;
    let track_len = end - start - 2.0 * button;
    let total = visible + extent;
    let thumb = (extent > 0.0 && total > 0.0 && track_len > 0.0).then(|| {
        let min_len = (MIN_THUMB_LENGTH * scale).round().min(track_len);
        let len = (track_len * visible / total).round().max(min_len);
        let progress = (offset / extent).clamp(0.0, 1.0);
        (track_start + ((track_len - len) * progress).round(), len)
    });
    AxisGeometry { button, track_start, track_len, thumb }
}

/// Paints `bar` with `transform` mapping absolute device pixels to the scene.
pub(crate) fn draw_bar(
    scene: &mut impl PaintScene,
    transform: Affine,
    scale: f64,
    bar: &Bar,
    colors: PartColors,
) {
    let r = bar.rect;
    if colors.track.components[3] > 0.0 {
        scene.fill(Fill::NonZero, transform, colors.track, None, &r);
    }
    let (start, end, cross0, cross1) = if bar.vertical {
        (r.y0, r.y1, r.x0, r.x1)
    } else {
        (r.x0, r.x1, r.y0, r.y1)
    };
    let thick = cross1 - cross0;
    let g = axis_geometry(scale, start, end, bar.visible, bar.extent, bar.offset);
    let button = g.button;

    if button > 0.0 {
        let shift = (thick / THICKNESS).round();
        let (a, b) = if bar.vertical { (Arrow::Up, Arrow::Down) } else { (Arrow::Left, Arrow::Right) };
        let arrows = [
            (a, start - shift, colors.back, colors.back_pressed),
            (b, end - button + shift, colors.forward, colors.forward_pressed),
        ];
        for (arrow, button_start, color, pressed) in arrows {
            let side = if pressed {
                (thick * PRESSED_ARROW_RATIO).round()
            } else {
                (thick * ARROW_RATIO).ceil()
            };
            let along = button_start + (button - side) / 2.0;
            let across = cross0 + (thick - side) / 2.0;
            let (x, y) = if bar.vertical { (across, along) } else { (along, across) };
            draw_arrow(scene, transform, arrow, x, y, side, color);
        }
    }

    // Thumb.
    let Some((pos, len)) = g.thumb else {
        return;
    };
    let inset = ((thick - THUMB_THICKNESS * scale) / 2.0).round();
    let (t0, t1) = (cross0 + inset, cross1 - inset);
    let rect = if bar.vertical {
        Rect::new(t0, pos, t1, pos + len)
    } else {
        Rect::new(pos, t0, pos + len, t1)
    };
    let radius = (t1 - t0) / 2.0;
    scene.fill(Fill::NonZero, transform, colors.thumb, None, &RoundedRect::from_rect(rect, radius));
}

/// The caret glyph with its em box at (`x`, `y`) .. +`side`.
fn draw_arrow(
    scene: &mut impl PaintScene,
    transform: Affine,
    arrow: Arrow,
    x: f64,
    y: f64,
    side: f64,
    color: Color,
) {
    let index = match arrow {
        Arrow::Left => 0,
        Arrow::Right => 1,
        Arrow::Up => 2,
        Arrow::Down => 3,
    };
    let baseline = (y + side).round();
    let glyph = Affine::translate((x, baseline)) * Affine::scale(side);
    scene.fill(Fill::NonZero, transform * glyph, color, None, &arrows().paths[index]);
}
