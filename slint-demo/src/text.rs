use crate::document::{RichText, Style};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::rc::Rc;
use windows::{
    Win32::{
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Imaging::*,
        },
        System::Com::*,
    },
    core::{BOOL, w},
};
use windows_numerics::Vector2;

pub struct TextEngine {
    write: IDWriteFactory,
    draw: ID2D1Factory,
    imaging: IWICImagingFactory,
}

#[derive(Clone)]
pub struct TextLayout {
    pub layout: IDWriteTextLayout,
    pub image: Image,
    pub height: f32,
    pub width: f32,
    pub image_y: f32,
    pub image_height: f32,
    pub text: String,
    parts: Vec<(usize, f32, Rc<TextLayout>)>,
    pixels: Option<SharedPixelBuffer<Rgba8Pixel>>,
}

pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

fn brush_color(rgb: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.,
        g: ((rgb >> 8) & 255) as f32 / 255.,
        b: (rgb & 255) as f32 / 255.,
        a: 1.,
    }
}

fn utf16_offset(text: &str, byte: usize) -> u32 {
    text[..byte.min(text.len())].encode_utf16().count() as u32
}
fn byte_offset(text: &str, utf16: u32) -> usize {
    let mut count = 0;
    for (byte, ch) in text.char_indices() {
        if count >= utf16 {
            return byte;
        }
        count += ch.len_utf16() as u32;
    }
    text.len()
}

impl TextLayout {
    pub fn release_pixels(&mut self) {
        self.image = Image::default();
        self.pixels = None;
    }
    pub fn hit(&self, x: f32, y: f32) -> usize {
        if let Some((start, top, part)) = self.parts.iter().min_by(|a, b| {
            let distance = |p: &(usize, f32, Rc<TextLayout>)| {
                if y < p.1 {
                    p.1 - y
                } else {
                    (y - p.1 - p.2.height).max(0.)
                }
            };
            distance(a).total_cmp(&distance(b))
        }) {
            return start + part.hit(x, y - top);
        }
        let mut trailing = BOOL::default();
        let mut inside = BOOL::default();
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        if unsafe {
            self.layout
                .HitTestPoint(x, y, &mut trailing, &mut inside, &mut metrics)
        }
        .is_err()
        {
            return 0;
        }
        byte_offset(
            &self.text,
            metrics.textPosition
                + if trailing.as_bool() {
                    metrics.length
                } else {
                    0
                },
        )
    }
    pub fn caret(&self, offset: usize) -> Rect {
        if let Some((start, top, part)) = self
            .parts
            .iter()
            .rev()
            .find(|(start, _, _)| *start <= offset)
        {
            let mut rect = part.caret((offset - start).min(part.text.len()));
            rect.y += top;
            return rect;
        }
        let mut x = 0.;
        let mut y = 0.;
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        let _ = unsafe {
            self.layout.HitTestTextPosition(
                utf16_offset(&self.text, offset),
                false,
                &mut x,
                &mut y,
                &mut metrics,
            )
        };
        Rect {
            x,
            y,
            width: 1.,
            height: metrics.height.max(16.),
        }
    }
    pub fn selection(&self, start: usize, end: usize) -> Vec<Rect> {
        if !self.parts.is_empty() {
            let mut result = Vec::new();
            for (offset, top, part) in &self.parts {
                let from = start.saturating_sub(*offset).min(part.text.len());
                let to = end.saturating_sub(*offset).min(part.text.len());
                for mut rect in part.selection(from, to) {
                    rect.y += top;
                    result.push(rect);
                }
            }
            return result;
        }
        let start = utf16_offset(&self.text, start);
        let end = utf16_offset(&self.text, end);
        hit_ranges(&self.layout, start, end - start)
            .into_iter()
            .map(|r| Rect {
                x: r.left,
                y: r.top,
                width: r.width,
                height: r.height,
            })
            .collect()
    }
}

fn hit_ranges(layout: &IDWriteTextLayout, start: u32, length: u32) -> Vec<DWRITE_HIT_TEST_METRICS> {
    if length == 0 {
        return Vec::new();
    }
    let mut count = 0;
    let _ = unsafe { layout.HitTestTextRange(start, length, 0., 0., None, &mut count) };
    let mut metrics = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
    if unsafe { layout.HitTestTextRange(start, length, 0., 0., Some(&mut metrics), &mut count) }
        .is_err()
    {
        return Vec::new();
    }
    metrics.truncate(count as usize);
    metrics
}

impl TextEngine {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            Ok(Self {
                write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                draw: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                imaging: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?,
            })
        }
    }
    pub fn layout(
        &self,
        rich: &RichText,
        base: &Style,
        width: f32,
        scale: f32,
        viewport: Option<(f32, f32)>,
    ) -> windows::core::Result<TextLayout> {
        let rasterize = viewport.is_some();
        let text = rich.text();
        if text.contains('\u{2029}') {
            let mut parts = Vec::new();
            let mut height = 0_f32;
            let mut actual_width = width;
            for (start, paragraph) in rich.paragraphs() {
                height = (height * scale).round() / scale;
                let part = self.layout(
                    &paragraph,
                    base,
                    width,
                    scale,
                    viewport.map(|(top, bottom)| (top - height, bottom - height)),
                )?;
                actual_width = actual_width.max(part.width);
                let bottom = height + part.height;
                parts.push((start, height, part));
                height = bottom + 6.4;
            }
            height -= 6.4;
            let pixels_w = (actual_width * scale).ceil().max(1.) as u32;
            let image_y =
                viewport.map_or(0., |v| (v.0.max(0.).min(height) * scale).floor() / scale);
            let image_height = viewport.map_or(0., |v| v.1.min(height).max(image_y) - image_y);
            let pixels_h = (image_height * scale).ceil().max(1.) as u32;
            let mut pixels = (rasterize && image_height > 0.)
                .then(|| SharedPixelBuffer::<Rgba8Pixel>::new(pixels_w, pixels_h));
            let mut layouts = Vec::new();
            for (start, top, mut part) in parts {
                if let (Some(source), Some(pixels)) = (part.pixels.take(), pixels.as_mut()) {
                    let start_y = ((top + part.image_y - image_y) * scale).round() as usize;
                    let source_w = source.width() as usize;
                    for (row, slice) in source.as_slice().chunks_exact(source_w).enumerate() {
                        let index = (start_y + row) * pixels_w as usize;
                        if index + slice.len() <= pixels.make_mut_slice().len() {
                            pixels.make_mut_slice()[index..index + slice.len()]
                                .copy_from_slice(slice);
                        }
                    }
                }
                part.image = Image::default();
                layouts.push((start, top, Rc::new(part)));
            }
            return Ok(TextLayout {
                layout: layouts[0].2.layout.clone(),
                image: pixels
                    .as_ref()
                    .map(|p| Image::from_rgba8_premultiplied(p.clone()))
                    .unwrap_or_default(),
                height,
                width: actual_width,
                image_y,
                image_height,
                text,
                parts: layouts,
                pixels,
            });
        }
        let utf16: Vec<_> = if text.is_empty() {
            vec![32]
        } else {
            text.encode_utf16().collect()
        };
        unsafe {
            let family = if base.mono {
                w!("Consolas")
            } else {
                w!("Segoe UI")
            };
            let format = self.write.CreateTextFormat(
                family,
                None,
                DWRITE_FONT_WEIGHT(base.weight),
                if base.italic {
                    DWRITE_FONT_STYLE_ITALIC
                } else {
                    DWRITE_FONT_STYLE_NORMAL
                },
                DWRITE_FONT_STRETCH_NORMAL,
                base.size,
                w!("zh-CN"),
            )?;
            format.SetLineSpacing(
                DWRITE_LINE_SPACING_METHOD_UNIFORM,
                base.size * 1.6,
                base.size * 1.2,
            )?;
            let layout = self
                .write
                .CreateTextLayout(&utf16, &format, width.max(1.), 1_000_000.)?;
            let mut offset = 0;
            for (text, style) in &rich.0 {
                let length = text.encode_utf16().count() as u32;
                let range = DWRITE_TEXT_RANGE {
                    startPosition: offset,
                    length,
                };
                layout.SetFontWeight(DWRITE_FONT_WEIGHT(style.weight), range)?;
                layout.SetFontStyle(
                    if style.italic {
                        DWRITE_FONT_STYLE_ITALIC
                    } else {
                        DWRITE_FONT_STYLE_NORMAL
                    },
                    range,
                )?;
                layout.SetFontSize(style.size, range)?;
                layout.SetStrikethrough(style.strike, range)?;
                if style.mono {
                    layout.SetFontFamilyName(w!("Consolas"), range)?;
                }
                offset += length;
            }
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let height = metrics.height.max(base.size * 1.6);
            let actual_width = width.max(metrics.widthIncludingTrailingWhitespace);
            let image_y =
                viewport.map_or(0., |v| (v.0.max(0.).min(height) * scale).floor() / scale);
            let image_height = viewport.map_or(0., |v| v.1.min(height).max(image_y) - image_y);
            if !rasterize || image_height <= 0. {
                return Ok(TextLayout {
                    layout,
                    image: Image::default(),
                    height,
                    width: actual_width,
                    image_y: 0.,
                    image_height: 0.,
                    text,
                    parts: Vec::new(),
                    pixels: None,
                });
            }
            let pixels_w = (actual_width * scale).ceil().max(1.) as u32;
            let pixels_h = (image_height * scale).ceil().max(1.) as u32;
            if u64::from(pixels_w) * u64::from(pixels_h) > 16 * 1024 * 1024 {
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(0x8007000eu32 as i32),
                    "当前文字区域过宽，暂时无法显示；原始内容仍保留",
                ));
            }
            let bitmap = self.imaging.CreateBitmap(
                pixels_w,
                pixels_h,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96. * scale,
                dpiY: 96. * scale,
                ..Default::default()
            };
            let target = self
                .draw
                .CreateWicBitmapRenderTarget(&bitmap, &properties)?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.BeginDraw();
            target.Clear(None);
            let mut offset = 0;
            for (text, style) in &rich.0 {
                let length = text.encode_utf16().count() as u32;
                let ink = target.CreateSolidColorBrush(&brush_color(style.ink), None)?;
                layout.SetDrawingEffect(
                    &ink,
                    DWRITE_TEXT_RANGE {
                        startPosition: offset,
                        length,
                    },
                )?;
                if let Some(background) = style.background {
                    let fill = target.CreateSolidColorBrush(&brush_color(background), None)?;
                    for r in hit_ranges(&layout, offset, length) {
                        target.FillRectangle(
                            &D2D_RECT_F {
                                left: r.left,
                                top: r.top + base.size * 0.15 - image_y,
                                right: r.left + r.width,
                                bottom: r.top + base.size * 1.45 - image_y,
                            },
                            &fill,
                        );
                    }
                }
                offset += length;
            }
            let ink = target.CreateSolidColorBrush(&brush_color(base.ink), None)?;
            target.DrawTextLayout(
                Vector2 { X: 0., Y: -image_y },
                &layout,
                &ink,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
            let mut offset = 0;
            for (text, style) in &rich.0 {
                let length = text.encode_utf16().count() as u32;
                if style.decoration > 0 {
                    let ink = target.CreateSolidColorBrush(
                        &brush_color(style.decoration_color.unwrap_or(style.ink)),
                        None,
                    )?;
                    for r in hit_ranges(&layout, offset, length) {
                        let y = r.top + base.size * 1.35 - image_y;
                        match style.decoration {
                            2 => {
                                let mut x = r.left;
                                while x < r.left + r.width {
                                    let end = (x + 2.).min(r.left + r.width);
                                    let dy = if ((x - r.left) / 2.) as i32 % 2 == 0 {
                                        1.
                                    } else {
                                        -1.
                                    };
                                    target.DrawLine(
                                        Vector2 { X: x, Y: y + dy },
                                        Vector2 { X: end, Y: y - dy },
                                        &ink,
                                        1.,
                                        None,
                                    );
                                    x = end;
                                }
                            }
                            3 => {
                                let mut x = r.left + 1.15;
                                while x < r.left + r.width {
                                    target.FillEllipse(
                                        &D2D1_ELLIPSE {
                                            point: Vector2 { X: x, Y: y },
                                            radiusX: 1.15,
                                            radiusY: 1.15,
                                        },
                                        &ink,
                                    );
                                    x += 7.;
                                }
                            }
                            _ => target.DrawLine(
                                Vector2 { X: r.left, Y: y },
                                Vector2 {
                                    X: r.left + r.width,
                                    Y: y,
                                },
                                &ink,
                                1.,
                                None,
                            ),
                        }
                    }
                }
                offset += length;
            }
            target.EndDraw(None, None)?;
            layout.SetDrawingEffect(
                None::<&windows::core::IUnknown>,
                DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: utf16.len() as u32,
                },
            )?;
            let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(pixels_w, pixels_h);
            bitmap.CopyPixels(std::ptr::null(), pixels_w * 4, pixels.make_mut_bytes())?;
            for pixel in pixels.make_mut_slice() {
                std::mem::swap(&mut pixel.r, &mut pixel.b);
            }
            Ok(TextLayout {
                layout,
                image: Image::from_rgba8_premultiplied(pixels.clone()),
                height,
                width: actual_width,
                image_y,
                image_height,
                text,
                parts: Vec::new(),
                pixels: Some(pixels),
            })
        }
    }
}
