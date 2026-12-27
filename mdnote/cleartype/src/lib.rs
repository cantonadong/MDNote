//! Glyphs as the old WebView showed them: rasterized by DirectWrite with ClearType and blended
//! the way Skia, Chromium's rasterizer, does. Used for the note (Blitz) and for the rest of the
//! window (Slint), which share one cache per thread.

use linebender_resource_handle::Blob;
use skrifa::{FontRef, MetadataProvider};
use std::{cell::RefCell, collections::HashMap, mem::ManuallyDrop, rc::Rc, sync::OnceLock};
use windows::{
    Win32::Graphics::DirectWrite::*,
    core::{BOOL, Interface},
};

/// Larger glyphs are plain shapes, as in Skia.
pub const MAX_SIZE: f32 = 256.;
/// Larger ones are smoothed in grey, as in Skia (`too_big_for_lcd`).
const MAX_COLOURED: f32 = 48.;
/// Glyphs are placed at quarters of a pixel, as in Skia.
const STEPS: f32 = 4.;
/// Bytes of glyph pictures to keep.
const CACHE: usize = 4 << 20;

/// A font this can draw, on the thread it was asked for and as long as its data is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Font(u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    font: Font,
    glyph: u16,
    step: u8,
    size: u32,
    skew: u32,
}

/// Coverage for red, green and blue, `width * 3` bytes a row; empty for a space. Its corner is
/// `left`, `top` from the whole pixel the glyph stands on.
#[derive(Clone)]
pub struct Picture {
    pub left: i32,
    pub top: i32,
    pub width: usize,
    pub height: usize,
    /// Smoothed in grey: the three are the same.
    pub grey: bool,
    pub coverage: Rc<[u8]>,
}

struct Face {
    face: IDWriteFontFace,
    /// Up to which size (pixels per em) the font wants which smoothing (its `gasp` table).
    symmetric: Vec<(u16, bool)>,
    /// DirectWrite reads the font from this memory.
    data: Blob<u8>,
}

struct Engine {
    factory: IDWriteFactory5,
    basic: IDWriteFactory,
    loader: IDWriteInMemoryFontFileLoader,
    faces: HashMap<Font, Face>,
    /// Fonts there were so far.
    count: u32,
    fonts: HashMap<(u64, u32, Vec<i16>), Option<Font>>,
    /// The one asked for last; text comes in runs.
    last: Option<((u64, u32, Vec<i16>), Option<Font>)>,
    pictures: HashMap<Key, Picture>,
    bytes: usize,
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = RefCell::new(Engine::new().ok());
}

/// Whether ClearType is on, and then whether the screen's stripes are blue first.
fn stripes() -> Option<bool> {
    static STRIPES: OnceLock<Option<bool>> = OnceLock::new();
    *STRIPES.get_or_init(|| {
        let read = || unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let params = factory.CreateRenderingParams()?;
            let geometry = params.GetPixelGeometry();
            let on = params.GetClearTypeLevel() > 0. && geometry != DWRITE_PIXEL_GEOMETRY_FLAT;
            windows::core::Result::Ok(on.then_some(geometry == DWRITE_PIXEL_GEOMETRY_BGR))
        };
        read().unwrap_or(Some(false))
    })
}

/// The font, if this can draw it: not one with colours. `coords` are its normalized variations.
pub fn font(data: &Blob<u8>, index: u32, coords: &[i16]) -> Option<Font> {
    ENGINE.with_borrow_mut(|engine| engine.as_mut()?.font(data, index, coords))
}

/// Where a glyph at `x` stands: the whole pixel, and which `step` of it.
pub fn place(x: f32) -> (i32, u8) {
    let steps = (x * STEPS).round() as i32;
    (steps.div_euclid(STEPS as i32), steps.rem_euclid(STEPS as i32) as u8)
}

/// A glyph `size` pixels per em; `skew` slants it (synthetic italic).
pub fn glyph(font: Font, glyph: u16, size: f32, skew: f32, step: u8) -> Picture {
    ENGINE.with_borrow_mut(|engine| {
        let engine = engine.as_mut().expect("there is a font only with an engine");
        engine.picture(Key { font, glyph, step, size: size.to_bits(), skew: skew.to_bits() })
    })
}

impl Engine {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let loader = factory.CreateInMemoryFontFileLoader()?;
            factory.RegisterFontFileLoader(&loader)?;
            Ok(Self {
                basic: factory.cast()?,
                factory,
                loader,
                faces: HashMap::new(),
                count: 0,
                fonts: HashMap::new(),
                last: None,
                pictures: HashMap::new(),
                bytes: 0,
            })
        }
    }

    fn font(&mut self, data: &Blob<u8>, index: u32, coords: &[i16]) -> Option<Font> {
        if let Some(((id, i, c), font)) = &self.last
            && (*id, *i, c.as_slice()) == (data.id(), index, coords)
        {
            return *font;
        }
        let key = (data.id(), index, coords.to_vec());
        let font = match self.fonts.get(&key) {
            Some(font) => *font,
            None => {
                let face = unsafe { self.open(data, index, coords) }.ok().flatten();
                let font = face.map(|face| {
                    self.forget_unused();
                    self.count += 1;
                    let font = Font(self.count);
                    let symmetric = unsafe { smoothing(&face) };
                    self.faces.insert(font, Face { face, symmetric, data: data.clone() });
                    font
                });
                self.fonts.insert(key.clone(), font);
                font
            }
        };
        self.last = Some((key, font));
        font
    }

    /// Lets go of fonts that nobody else holds any more. Whoever draws with one holds it.
    fn forget_unused(&mut self) {
        let mut ours: HashMap<u64, usize> = HashMap::new();
        self.faces.values().for_each(|face| *ours.entry(face.data.id()).or_default() += 1);
        self.faces.retain(|_, face| face.data.strong_count() > ours[&face.data.id()]);
        self.fonts.retain(|_, font| font.is_none_or(|font| self.faces.contains_key(&font)));
        self.last = None;
    }

    unsafe fn open(&self, data: &Blob<u8>, index: u32, coords: &[i16]) -> windows::core::Result<Option<IDWriteFontFace>> {
        let bytes = data.as_ref();
        unsafe {
            // With an owner the font is read where it is instead of being copied.
            let file = self.loader.CreateInMemoryFontFileReference(&self.factory, bytes.as_ptr().cast(), bytes.len() as u32, &self.factory)?;
            let face = if coords.iter().all(|c| *c == 0) {
                let (mut supported, mut file_type, mut face_type, mut count) =
                    (BOOL::default(), DWRITE_FONT_FILE_TYPE::default(), DWRITE_FONT_FACE_TYPE::default(), 0);
                file.Analyze(&mut supported, &mut file_type, Some(&mut face_type), &mut count)?;
                if !supported.as_bool() {
                    return Ok(None);
                }
                self.factory.CreateFontFace(face_type, &[Some(file)], index, DWRITE_FONT_SIMULATIONS_NONE)?
            } else {
                let Ok(font) = FontRef::from_index(bytes, index) else { return Ok(None) };
                let values = variations(&font, coords);
                let factory: IDWriteFactory6 = self.factory.cast()?;
                let reference = factory.CreateFontFaceReference(&file, index, DWRITE_FONT_SIMULATIONS_NONE, &values)?;
                reference.CreateFontFace()?.cast()?
            };
            let colour = face.cast::<IDWriteFontFace2>()?.IsColorFont().as_bool();
            Ok((!colour).then_some(face))
        }
    }

    fn picture(&mut self, key: Key) -> Picture {
        if let Some(picture) = self.pictures.get(&key) {
            return picture.clone();
        }
        // One that fails is left out, like a space.
        let picture =
            unsafe { self.rasterize(key) }.unwrap_or_else(|_| Picture { left: 0, top: 0, width: 0, height: 0, grey: true, coverage: Rc::new([]) });
        if self.bytes > CACHE {
            self.pictures.clear();
            self.bytes = 0;
        }
        self.bytes += picture.coverage.len() + size_of::<(Key, Picture)>();
        self.pictures.insert(key, picture.clone());
        picture
    }

    unsafe fn rasterize(&self, key: Key) -> windows::core::Result<Picture> {
        let font = &self.faces[&key.font];
        let size = f32::from_bits(key.size);
        // As Skia chooses: what the font asks for, otherwise smooth in both directions.
        let symmetric = font.symmetric.iter().find(|(up_to, _)| size.round() <= *up_to as f32).is_none_or(|(_, s)| *s);
        let mode = if symmetric { DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC } else { DWRITE_RENDERING_MODE_NATURAL };
        let transform = DWRITE_MATRIX { m11: 1., m12: 0., m21: f32::from_bits(key.skew), m22: 1., dx: key.step as f32 / STEPS, dy: 0. };
        let mut run = DWRITE_GLYPH_RUN {
            fontFace: ManuallyDrop::new(Some(font.face.clone())),
            fontEmSize: size,
            glyphCount: 1,
            glyphIndices: &key.glyph,
            ..Default::default()
        };
        unsafe {
            let analysis = self.basic.CreateGlyphRunAnalysis(&run, 1., Some(&transform), mode, DWRITE_MEASURING_MODE_NATURAL, 0., 0.);
            ManuallyDrop::drop(&mut run.fontFace);
            let analysis = analysis?;
            let bounds = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_CLEARTYPE_3x1)?;
            let (width, height) = ((bounds.right - bounds.left).max(0) as usize, (bounds.bottom - bounds.top).max(0) as usize);
            let mut coverage = vec![0; width * height * 3];
            if !coverage.is_empty() {
                analysis.CreateAlphaTexture(DWRITE_TEXTURE_CLEARTYPE_3x1, &bounds, &mut coverage)?;
            }
            let stripes = stripes().filter(|_| size <= MAX_COLOURED);
            match stripes {
                Some(false) => {}
                Some(true) => coverage.chunks_exact_mut(3).for_each(|px| px.swap(0, 2)),
                None => coverage.chunks_exact_mut(3).for_each(|px| px.fill((px.iter().map(|c| *c as u32).sum::<u32>() / 3) as u8)),
            }
            Ok(Picture { left: bounds.left, top: bounds.top, width, height, grey: stripes.is_none(), coverage: coverage.into() })
        }
    }
}

/// The values of a variable font's axes that `coords` stand for.
fn variations(font: &FontRef, coords: &[i16]) -> Vec<DWRITE_FONT_AXIS_VALUE> {
    let axes = font.axes();
    axes.iter()
        .zip(coords)
        .map(|(axis, wanted)| {
            let (mut low, mut high) = (axis.min_value(), axis.max_value());
            let at = |value: f32| axes.location([(axis.tag(), value)]).coords()[axis.index()].to_bits();
            // The way there is bent (`avar`) but never turns.
            for _ in 0..24 {
                let middle = (low + high) / 2.;
                if at(middle) < *wanted { low = middle } else { high = middle }
            }
            let value = if at(high.round()) == *wanted { high.round() } else { high };
            DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG(u32::from_le_bytes(axis.tag().to_be_bytes())), value }
        })
        .collect()
}

/// The ranges of the font's `gasp` table; only its version 1 knows of symmetric smoothing.
unsafe fn smoothing(face: &IDWriteFontFace) -> Vec<(u16, bool)> {
    let (mut data, mut size, mut context, mut exists) = (std::ptr::null_mut(), 0, std::ptr::null_mut(), BOOL::default());
    unsafe {
        if face.TryGetFontTable(u32::from_le_bytes(*b"gasp"), &mut data, &mut size, &mut context, &mut exists).is_err() || !exists.as_bool() {
            return Vec::new();
        }
        let words: Vec<u16> =
            std::slice::from_raw_parts(data as *const u8, size as usize).chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
        face.ReleaseFontTable(context);
        match words.as_slice() {
            [1, count, ranges @ ..] => ranges.chunks_exact(2).take(*count as usize).map(|r| (r[0], r[1] & 8 != 0)).collect(),
            // Without that, hinted text up to 20 px is only smoothed sideways.
            [0, ..] => vec![(20, false)],
            _ => Vec::new(),
        }
    }
}

fn linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn encoded(c: f32) -> f32 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1. / 2.4) - 0.055 }
}

/// What Skia makes of coverage for one of its eight levels of a colour channel
/// (`SkTMaskGamma_build_correcting_lut`), kept in as few bits as it keeps (5, or 6 for green;
/// all 8 for grey).
fn correction(level: u8, bits: u32) -> [u8; 256] {
    // Chromium takes neither the contrast (1) nor the gamma (sRGB's curve) from the system; both
    // were read off its screenshots.
    let source = (level << 5 | level << 2 | level >> 1) as f32 / 255.;
    let target = 1. - source;
    let (linear_source, linear_target) = (linear(source), linear(target));
    let contrast = linear_target;
    std::array::from_fn(|i| {
        let raw = i as f32 / 255.;
        let alpha = raw + (1. - raw) * contrast * raw;
        let result = if (target - source).abs() < 1. / 256. {
            alpha
        } else {
            let out = encoded(linear_source * alpha + linear_target * (1. - alpha));
            (out - target) / (source - target)
        };
        let kept = (result * 255. + 0.5).clamp(0., 255.) as u32 >> (8 - bits);
        let most = (1 << bits) - 1;
        ((kept * 255 + most / 2) / most) as u8
    })
}

/// A colour to draw glyphs in: those with stripes, or the grey ones.
#[derive(Clone, Copy)]
pub struct Ink {
    color: [i32; 3],
    alpha: i32,
    tables: [&'static [u8; 256]; 3],
}

impl Ink {
    pub fn new([r, g, b, alpha]: [u8; 4], grey: bool) -> Self {
        static TABLES: OnceLock<[[[u8; 256]; 3]; 8]> = OnceLock::new();
        let tables = TABLES.get_or_init(|| std::array::from_fn(|level| [5, 6, 8].map(|bits| correction(level as u8, bits))));
        // Skia corrects by the three highest bits of a colour, and grey glyphs by its luminance.
        let table = |c: u8, bits: usize| &tables[(c >> 5) as usize][bits];
        let tables = if grey {
            let [lr, lg, lb] = [r, g, b].map(|c| linear(c as f32 / 255.));
            let luminance = encoded(lr * 0.2126 + lg * 0.7152 + lb * 0.0722);
            [table((luminance * 255. + 0.5) as u8, 2); 3]
        } else {
            [table(r, 0), table(g, 1), table(b, 0)]
        };
        Self { color: [r as i32, g as i32, b as i32], alpha: alpha as i32, tables }
    }

    /// The pixel with the ink on it.
    #[inline(always)]
    pub fn over(&self, old: [u8; 3], coverage: [u8; 3]) -> [u8; 3] {
        std::array::from_fn(|c| {
            let alpha = self.tables[c][coverage[c] as usize] as i32 * self.alpha;
            let old = old[c] as i32;
            // Rounded, for either sign: the sum is never negative.
            ((old * 65025 + (self.color[c] - old) * alpha + 32512) as u32 / 65025) as u8
        })
    }
}
