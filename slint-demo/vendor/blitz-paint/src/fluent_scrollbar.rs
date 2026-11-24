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
//!   the hovered part alone (one arrow, or the thumb) turns `#636363`; pressing or dragging
//!   shows the normal colour (measured in WebView2).

use std::sync::OnceLock;

use anyrender::PaintScene;
use kurbo::{Affine, BezPath, Rect, RoundedRect};
use peniko::{Color, Fill};

const THICKNESS: f64 = 15.0;
const BUTTON_LENGTH: f64 = 18.0;
const THUMB_THICKNESS: f64 = 9.0;
const MIN_THUMB_LENGTH: f64 = 17.0;
const ARROW_RATIO: f64 = 9.0 / 15.0;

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
    hovered: Option<ScrollbarPart>,
) {
    let rect = Rect::new(rect.0, rect.1, rect.2, rect.3);
    let bar = Bar { vertical: true, rect, visible, extent, offset };
    let colors = PartColors::new(DEFAULT_THUMB, DEFAULT_TRACK, Some(DEFAULT_HOVER), hovered);
    draw_bar(scene, Affine::IDENTITY, scale, &bar, colors);
}

/// Per-part colours for one paint.
#[derive(Clone, Copy)]
pub(crate) struct PartColors {
    pub track: Color,
    pub back: Color,
    pub forward: Color,
    pub thumb: Color,
}

impl PartColors {
    pub(crate) fn new(
        thumb: Color,
        track: Color,
        hover: Option<Color>,
        hovered: Option<ScrollbarPart>,
    ) -> Self {
        let pick = |part| match (hover, hovered) {
            (Some(h), Some(p)) if p == part => h,
            _ => thumb,
        };
        Self {
            track,
            back: pick(ScrollbarPart::BackButton),
            forward: pick(ScrollbarPart::ForwardButton),
            thumb: pick(ScrollbarPart::Thumb),
        }
    }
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
        let side = (thick * ARROW_RATIO).ceil();
        let shift = (thick / THICKNESS).round();
        let along_a = start + (button - side) / 2.0 - shift;
        let along_b = end - button + (button - side) / 2.0 + shift;
        let across = cross0 + (thick - side) / 2.0;
        let (a, b) = if bar.vertical { (Arrow::Up, Arrow::Down) } else { (Arrow::Left, Arrow::Right) };
        for (arrow, along, color) in [(a, along_a, colors.back), (b, along_b, colors.forward)] {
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
