//! The text of the note as the old WebView drew it, see the `mdnote-cleartype` crate.
//!
//! Vello CPU only knows grey antialiasing, and its hinting rounds the horizontal strokes of every
//! glyph on its own, which left some characters (喜, 需) visibly thinner than their neighbours.
//! `TextScene` hands everything but text on to Vello and keeps the glyphs; `draw` then puts them
//! on the finished picture. Nothing in a note is painted over text but lines in its own colour,
//! so the order does not show. Colour glyphs, turned text and text in layers that are more than
//! translucent stay with Vello.

use anyrender::{Filter, Glyph, NormalizedCoord, Paint, PaintRef, PaintScene, RenderContext};
use mdnote_cleartype::{Font, Ink, MAX_SIZE, font, glyph, place};
use peniko::{
    BlendMode, Color, Compose, Fill, FontData, Mix, StyleRef,
    kurbo::{Affine, Point, Rect, Shape, Stroke, Vec2},
};
use std::sync::Arc;

struct Run {
    font: Font,
    size: f32,
    /// The slant of a synthetic italic.
    skew: f32,
    color: [u8; 4],
    clip: [i32; 4],
    /// Where its glyphs end in the list of all.
    end: usize,
}

struct Placed {
    glyph: u16,
    step: u8,
    x: i32,
    y: i32,
}

/// The part of the picture to draw in, and how opaque it is; `None` for effects that text
/// cannot be blended through.
#[derive(Clone, Copy)]
struct Layer {
    clip: [i32; 4],
    opacity: Option<f32>,
}

/// Takes the text out of what is painted on `inner`.
pub struct TextScene<'a, S> {
    inner: &'a mut S,
    runs: Vec<Run>,
    glyphs: Vec<Placed>,
    layers: Vec<Layer>,
}

/// Paints a page that is opaque everywhere, with its text on top.
pub fn draw<R: anyrender::ImageRenderer>(
    renderer: &mut R,
    (width, height): (u32, u32),
    pixels: &mut [u8],
    paint: impl FnOnce(&mut TextScene<'_, R::ScenePainter<'_>>),
) {
    let (mut runs, mut glyphs) = (Vec::new(), Vec::new());
    renderer.render(
        |inner| {
            let whole = Layer { clip: [0, 0, width as i32, height as i32], opacity: Some(1.) };
            let mut scene = TextScene { inner, runs: Vec::new(), glyphs: Vec::new(), layers: vec![whole] };
            paint(&mut scene);
            (runs, glyphs) = (scene.runs, scene.glyphs);
        },
        pixels,
    );
    let mut start = 0;
    for run in &runs {
        blend(run, &glyphs[start..run.end], pixels, width as usize);
        start = run.end;
    }
}

fn blend(run: &Run, glyphs: &[Placed], pixels: &mut [u8], width: usize) {
    let [x0, y0, x1, y1] = run.clip;
    let mut ink: Option<(bool, Ink)> = None;
    for placed in glyphs {
        let picture = glyph(run.font, placed.glyph, run.size, run.skew, placed.step);
        let (left, top) = (placed.x + picture.left, placed.y + picture.top);
        let columns = x0.max(left)..x1.min(left + picture.width as i32);
        if columns.is_empty() {
            continue;
        }
        let ink = match ink {
            Some((grey, ink)) if grey == picture.grey => ink,
            _ => ink.insert((picture.grey, Ink::new(run.color, picture.grey))).1,
        };
        for y in y0.max(top)..y1.min(top + picture.height as i32) {
            let from = ((y - top) as usize * picture.width + (columns.start - left) as usize) * 3;
            let to = (y as usize * width + columns.start as usize) * 4;
            let source = picture.coverage[from..][..columns.len() * 3].chunks_exact(3);
            for (px, coverage) in pixels[to..][..columns.len() * 4].chunks_exact_mut(4).zip(source) {
                let coverage = [coverage[0], coverage[1], coverage[2]];
                if coverage != [0; 3] {
                    let new = ink.over([px[0], px[1], px[2]], coverage);
                    px[..3].copy_from_slice(&new);
                }
            }
        }
    }
}

impl<S> TextScene<'_, S> {
    fn push(&mut self, transform: Affine, shape: &impl Shape, opacity: Option<f32>) {
        let outer = *self.layers.last().unwrap();
        let r = transform.transform_rect_bbox(shape.bounding_box());
        let [x0, y0, x1, y1] = [r.x0, r.y0, r.x1, r.y1].map(|v| v.round() as i32);
        let clip = [outer.clip[0].max(x0), outer.clip[1].max(y0), outer.clip[2].min(x1), outer.clip[3].min(y1)];
        self.layers.push(Layer { clip, opacity: outer.opacity.zip(opacity).map(|(a, b)| a * b) });
    }

    /// Keeps the glyphs of a run; `false` if Vello has to draw it.
    fn keep(
        &mut self,
        font_data: &FontData,
        coords: &[NormalizedCoord],
        size: f32,
        color: Color,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph>,
    ) -> bool {
        let Layer { clip, opacity } = *self.layers.last().unwrap();
        let Some(opacity) = opacity else { return false };
        let [a, b, c, d, _, _] = transform.as_coeffs();
        let [ga, gb, skew, gd, gx, gy] = glyph_transform.unwrap_or_default().as_coeffs();
        let size = size * a as f32;
        if (b, c) != (0., 0.) || a != d || (ga, gb, gd, gx, gy) != (1., 0., 1., 0., 0.) || !(size > 0. && size <= MAX_SIZE) {
            return false;
        }
        let Some(font) = font(&font_data.data, font_data.index, coords) else { return false };
        // No letter reaches further than this.
        let reach = size as i32 * 3 + 2;
        for glyph in glyphs {
            let at = transform * Point::new(glyph.x as f64, glyph.y as f64);
            let ((x, step), y) = (place(at.x as f32), at.y.round() as i32);
            if y + reach > clip[1] && y - reach < clip[3] && x + reach > clip[0] && x - reach < clip[2] {
                self.glyphs.push(Placed { glyph: glyph.id as u16, step, x, y });
            }
        }
        if self.glyphs.len() > self.runs.last().map_or(0, |run| run.end) {
            let color = color.multiply_alpha(opacity).to_rgba8().to_u8_array();
            self.runs.push(Run { font, size, skew: skew as f32, color, clip, end: self.glyphs.len() });
        }
        true
    }
}
impl<S: PaintScene> RenderContext for TextScene<'_, S> {}

impl<S: PaintScene> PaintScene for TextScene<'_, S> {
    fn reset(&mut self) {
        self.runs.clear();
        self.glyphs.clear();
        self.layers.truncate(1);
        self.inner.reset();
    }

    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<Arc<Filter>>,
        backdrop_filter: Option<Arc<Filter>>,
    ) {
        let blend = blend.into();
        let plain = blend == BlendMode::new(Mix::Normal, Compose::SrcOver) && filter.is_none() && backdrop_filter.is_none();
        self.push(transform, clip, plain.then_some(alpha));
        self.inner.push_layer(fill, blend, alpha, transform, clip, filter, backdrop_filter);
    }

    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.push(transform, clip, Some(1.));
        self.inner.push_clip_layer(fill, transform, clip);
    }

    fn pop_layer(&mut self) {
        self.layers.pop();
        self.inner.pop_layer();
    }

    fn stroke<'a>(&mut self, style: &Stroke, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape) {
        self.inner.stroke(style, transform, brush, brush_transform, shape);
    }

    fn fill<'a>(&mut self, style: Fill, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape) {
        self.inner.fill(style, transform, brush, brush_transform, shape);
    }

    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        font_size: f32,
        hint: bool,
        normalized_coords: &'a [NormalizedCoord],
        embolden: Vec2,
        style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
    ) {
        let (style, brush) = (style.into(), brush.into());
        if let (StyleRef::Fill(_), Paint::Solid(color)) = (&style, &brush)
            && embolden == Vec2::ZERO
            && self.keep(font, normalized_coords, font_size, *color, transform, glyph_transform, glyphs.clone())
        {
            return;
        }
        self.inner.draw_glyphs(
            font, font_size, hint, normalized_coords, embolden, style, brush, brush_alpha, transform, glyph_transform, glyphs,
        );
    }

    fn draw_box_shadow(&mut self, transform: Affine, rect: Rect, brush: Color, radius: f64, std_dev: f64) {
        self.inner.draw_box_shadow(transform, rect, brush, radius, std_dev);
    }
}
