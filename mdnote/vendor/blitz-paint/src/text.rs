use anyrender::PaintScene;
use blitz_dom::{BaseDocument, NodeId, node::TextBrush, util::ToColorColor};
use kurbo::{Affine, BezPath, Cap, Circle, Rect, Stroke};
use parley::{Affinity, Cursor, Layout, Line, PositionedLayoutItem, Selection};
use peniko::Fill;
use std::collections::HashMap;
use style::properties::generated::longhands::text_decoration_style::computed_value::T as TextDecorationStyle;
use style::values::computed::{
    Length, LengthPercentage, TextDecorationLength, TextDecorationLine, TextUnderlinePosition,
};
use style::values::generics::text::{GenericTextDecorationInset, GenericTextDecorationLength};

use crate::color::{Color, ToColorColor as _};
use crate::FONT_EMBOLDEN_ENABLED;

/// One line-box fragment of a non-atomic inline element, in the inline layout's (scaled)
/// coordinates: the horizontal extent of its glyphs and the content area (font ascent to
/// descent) of its tallest run. `first`/`last` mark the element's first and last fragment,
/// which receive the inline-start/end padding and border under `box-decoration-break: slice`.
///
/// MDNote patch: the upstream painter only filled the innermost element's background colour
/// per glyph run, so `<mark><span>…</span></mark>` lost its highlight and inline
/// `background-image` (e.g. dotted underlines drawn with radial-gradient) was never painted.
pub(crate) struct InlineFragment {
    pub node_id: NodeId,
    pub depth: usize,
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub first: bool,
    pub last: bool,
}

/// Collects fragments for every inline element (between the glyph runs and the inline root)
/// that paints a background or border, ordered outermost first so nested backgrounds stack
/// like they do in browsers.
pub(crate) fn inline_element_fragments(
    layout: &parley::Layout<TextBrush>,
    doc: &BaseDocument,
    inline_root_id: NodeId,
) -> Vec<InlineFragment> {
    let paints = |node_id: NodeId| -> bool {
        let Some(styles) = doc.get_node(node_id).and_then(|n| n.primary_styles()) else {
            return false;
        };
        let current_color = styles.clone_color();
        let background = styles.get_background();
        let border = styles.get_border();
        background
            .background_color
            .resolve_to_absolute(&current_color)
            .as_srgb_color()
            != Color::TRANSPARENT
            || background
                .background_image
                .0
                .iter()
                .any(|image| !matches!(image, style::values::computed::Image::None))
            || (border.border_top_width.0.to_f32_px() > 0.0 && !border.border_top_style.none_or_hidden())
            || (border.border_bottom_width.0.to_f32_px() > 0.0 && !border.border_bottom_style.none_or_hidden())
            || (border.border_left_width.0.to_f32_px() > 0.0 && !border.border_left_style.none_or_hidden())
            || (border.border_right_width.0.to_f32_px() > 0.0 && !border.border_right_style.none_or_hidden())
    };

    // Debug aid (MDNote): dump run font data to compare against Chromium's choices.
    if let Ok(path) = std::env::var("BLITZ_DEBUG_RUNS") {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            for line in layout.lines() {
                for item in line.items() {
                    let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                        continue;
                    };
                    let run = glyph_run.run();
                    let m = run.font_metrics();
                    let font = run.font();
                    let name = skrifa::FontRef::from_index(font.data.as_ref(), font.index)
                        .ok()
                        .and_then(|f| {
                            use skrifa::MetadataProvider as _;
                            f.localized_strings(skrifa::string::StringId::FULL_NAME)
                                .english_or_first()
                                .map(|s| s.to_string())
                        })
                        .unwrap_or_default();
                    let _ = writeln!(
                        file,
                        "node={:?} font={name} size={} ascent={} descent={} attrs={:?} synth={:?} x={} adv={}",
                        glyph_run.style().brush.id,
                        run.font_size(),
                        m.ascent,
                        m.descent,
                        run.font_attrs(),
                        run.synthesis(),
                        glyph_run.offset(),
                        glyph_run.advance()
                    );
                }
            }
        }
    }

    let mut fragments: Vec<InlineFragment> = Vec::new();
    for (line_index, line) in layout.lines().enumerate() {
        let line_start = fragments.len();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                continue;
            };
            let metrics = glyph_run.run().font_metrics();
            let baseline = glyph_run.baseline() as f64;
            let x0 = glyph_run.offset() as f64;
            let x1 = x0 + glyph_run.advance() as f64;
            let y0 = baseline - metrics.ascent as f64;
            let y1 = baseline + metrics.descent as f64;

            // Ancestors of this run up to (excluding) the inline root, innermost first.
            let mut chain = Vec::new();
            let mut id = glyph_run.style().brush.id;
            while id != inline_root_id {
                chain.push(id);
                match doc.get_node(id).and_then(|n| n.parent) {
                    Some(parent) => id = parent,
                    None => break,
                }
            }
            let depth_of = chain.len();
            for (i, node_id) in chain.into_iter().enumerate() {
                if !paints(node_id) {
                    continue;
                }
                let depth = depth_of - i;
                match fragments[line_start..]
                    .iter_mut()
                    .find(|f| f.node_id == node_id)
                {
                    Some(f) => {
                        f.x0 = f.x0.min(x0);
                        f.x1 = f.x1.max(x1);
                        f.y0 = f.y0.min(y0);
                        f.y1 = f.y1.max(y1);
                    }
                    None => fragments.push(InlineFragment {
                        node_id,
                        depth,
                        x0,
                        x1,
                        y0,
                        y1,
                        first: false,
                        last: false,
                    }),
                }
            }
        }
        let _ = line_index;
    }
    // Mark first/last fragment per element.
    for i in 0..fragments.len() {
        let id = fragments[i].node_id;
        fragments[i].first = !fragments[..i].iter().any(|f| f.node_id == id);
        fragments[i].last = !fragments[i + 1..].iter().any(|f| f.node_id == id);
    }
    fragments.sort_by_key(|f| f.depth);
    if let Ok(path) = std::env::var("BLITZ_DEBUG_RUNS") {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            for f in &fragments {
                let tag = doc
                    .get_node(f.node_id)
                    .and_then(|n| n.element_data())
                    .map(|e| e.name.local.to_string())
                    .unwrap_or_default();
                let _ = writeln!(
                    file,
                    "FRAG {tag} node={:?} depth={} x={}..{} y={}..{} first={} last={}",
                    f.node_id, f.depth, f.x0, f.x1, f.y0, f.y1, f.first, f.last
                );
            }
        }
    }
    fragments
}

/// Per-font-face cache of the OS/2 `usWinAscent / unitsPerEm` ratio, keyed by the font
/// blob's unique id and face index. `None` is cached for fonts without a usable OS/2 or
/// head table so they aren't re-parsed either.
type WinAscentCache = HashMap<(u64, u32), Option<f32>>;

/// The font's OS/2 `usWinAscent`, in the same (device) pixels as `font_size`.
///
/// This is the ascent browsers use as the top of the "em box" when positioning overlines. It
/// is typically taller than the hhea ascent Parley exposes via [`parley::layout::run::RunMetrics`].
/// Returns `None` when the font has no OS/2 table.
fn win_ascent(cache: &mut WinAscentCache, font: &parley::FontData, font_size: f32) -> Option<f32> {
    let ratio = *cache
        .entry((font.data.id(), font.index))
        .or_insert_with(|| win_ascent_ratio(font));
    Some(ratio? * font_size)
}

/// The unitless `usWinAscent / unitsPerEm` ratio for a font face, or `None` when the font
/// has no usable head/OS/2 table.
fn win_ascent_ratio(font: &parley::FontData) -> Option<f32> {
    use skrifa::raw::{FontRef, TableProvider as _};
    let font_ref = FontRef::from_index(font.data.as_ref(), font.index).ok()?;
    let units_per_em = font_ref.head().ok()?.units_per_em();
    let win_ascent = font_ref.os2().ok()?.us_win_ascent();
    Some(win_ascent as f32 / units_per_em as f32)
}

/// Mirrors Blink's `SelectBestDashGap`: choose the gap length (as close as possible to
/// `gap_length`) that fits a whole number of `dash_length` dashes across `stroke_length`,
/// so dashes are evenly distributed and a dash lands at each end of the line.
fn select_best_dash_gap(stroke_length: f64, dash_length: f64, gap_length: f64) -> f64 {
    let available_length = stroke_length + gap_length;
    let min_num_dashes = (available_length / (dash_length + gap_length)).floor();
    let max_num_dashes = min_num_dashes + 1.0;
    let min_num_gaps = min_num_dashes - 1.0;
    let max_num_gaps = max_num_dashes - 1.0;
    if min_num_gaps < 1.0 {
        return gap_length;
    }
    let min_gap = (stroke_length - min_num_dashes * dash_length) / min_num_gaps;
    let max_gap = (stroke_length - max_num_dashes * dash_length) / max_num_gaps;
    if max_gap <= 0.0 || (min_gap - gap_length).abs() < (max_gap - gap_length).abs() {
        min_gap
    } else {
        max_gap
    }
}

/// A text decoration resolved from a single "decorating box" (an element that
/// sets `text-decoration-line`), ready to be drawn over a glyph run. Because the
/// `text-decoration-*` properties do not inherit, decorations are propagated from
/// ancestors rather than inherited, so a run may be covered by several of these.
///
/// Only the run-independent (style-derived) values are stored here so an instance
/// can be cached on the ancestor stack and reused across every run within the same
/// decorating box. The `text-decoration-inset` and `text-underline-offset` values
/// depend on the run's advance/font-size and are resolved lazily when drawing.
#[derive(Clone)]
struct ResolvedDecoration {
    line: TextDecorationLine,
    style: TextDecorationStyle,
    color: Color,
    thickness: TextDecorationLength,
    /// `text-underline-offset`; `None` for `auto`. Resolved per run.
    underline_offset: Option<LengthPercentage>,
    /// Whether `text-underline-position: under` is in effect.
    underline_under: bool,
    /// Whether `text-underline-position: from-font` is in effect.
    underline_from_font: bool,
    /// `text-decoration-inset`. Resolved per run.
    inset: GenericTextDecorationInset<LengthPercentage>,
}

/// An element on the current ancestor path (inline root -> run node), caching the
/// values resolved from its computed style so descending into the same node across
/// consecutive runs doesn't re-resolve them.
struct DecorationStackEntry {
    node_id: NodeId,
    /// This node's (inherited) text colour, used for the glyphs of runs whose
    /// innermost node is this one.
    text_color: Color,
    /// The decoration this node introduces as a decorating box, if any.
    decoration: Option<ResolvedDecoration>,
}

/// Resolve the cached style values for a single node into a [`DecorationStackEntry`].
fn resolve_decoration_entry(doc: &BaseDocument, node_id: NodeId) -> DecorationStackEntry {
    let Some(styles) = doc.get_node(node_id).and_then(|node| node.primary_styles()) else {
        return DecorationStackEntry {
            node_id,
            text_color: Color::BLACK,
            decoration: None,
        };
    };

    let itext = styles.get_inherited_text();
    let text = styles.get_text();
    let text_color = itext.color.as_color_color();

    let drawn_lines = TextDecorationLine::UNDERLINE
        | TextDecorationLine::OVERLINE
        | TextDecorationLine::LINE_THROUGH;
    let line = text.text_decoration_line;
    // Decorations propagate through the box tree, and a `display: contents` element
    // generates no box, so its decorations have no effect on descendants.
    let is_contents = styles.clone_display().is_contents();
    let decoration = (!is_contents && line.intersects(drawn_lines)).then(|| {
        // `text-decoration-color: currentColor` (the initial value) resolves against
        // the decorating box's own colour, not the descendant run's.
        let color = text
            .text_decoration_color
            .as_absolute()
            .map(ToColorColor::as_color_color)
            .unwrap_or(text_color);

        ResolvedDecoration {
            line,
            style: text.text_decoration_style,
            color,
            thickness: text.text_decoration_thickness.clone(),
            underline_offset: itext.text_underline_offset.non_auto(),
            underline_under: itext
                .text_underline_position
                .contains(TextUnderlinePosition::UNDER),
            underline_from_font: itext
                .text_underline_position
                .contains(TextUnderlinePosition::FROM_FONT),
            inset: text.text_decoration_inset.clone(),
        }
    });

    DecorationStackEntry {
        node_id,
        text_color,
        decoration,
    }
}

/// The run-dependent geometry used to position and size a decoration, captured from a
/// single glyph run. Firefox draws a decoration once for the whole decorating box using
/// the box's own font, so we prefer the values from a run whose innermost node *is* the
/// decorating box (its own text), falling back to the first run it covers.
#[derive(Clone)]
struct DecorationRunGeometry {
    /// The baseline the decoration is positioned from (the run's own, `vertical-align`
    /// shifted, baseline).
    baseline: f32,
    ascent: f32,
    descent: f32,
    underline_offset: f32,
    underline_size: f32,
    strikethrough_size: f32,
    font: parley::FontData,
    font_size: f32,
    css_font_size: f64,
}

/// A decoration accumulated across the runs of a single line for one decorating box.
///
/// The `text-decoration-*` properties describe the whole box, so we gather the horizontal
/// extent it covers on the line (`min_x`/`max_x`) and the font geometry to draw with, then
/// paint a single line spanning the box rather than one segment per run.
struct LineDecoration {
    node_id: NodeId,
    deco: ResolvedDecoration,
    min_x: f64,
    max_x: f64,
    /// Geometry from a run whose innermost node is the decorating box itself.
    own: Option<DecorationRunGeometry>,
    /// Geometry from the first run the box covers (fallback when it has no own text on
    /// this line, e.g. it only wraps differently-sized descendants).
    first: Option<DecorationRunGeometry>,
}

/// Reusable scratch storage for drawing text across all inline formatting contexts in a
/// document. The vectors are cleared between uses without releasing their allocations.
#[derive(Default)]
pub(crate) struct DrawTextContext {
    stack: Vec<DecorationStackEntry>,
    path_scratch: Vec<NodeId>,
    deco_boxes: Vec<LineDecoration>,
    win_ascent_ratios: WinAscentCache,
}

/// Resolve the CSS `text-decoration-thickness` to a device-pixel size.
///
/// - Percentages are resolved against the font size,
/// - `from-font` uses the metrics from Parley,
/// - `auto` uses a thickness of `font-size / 10` (minimum: 1px).
///
/// The result is floored to a whole number of device pixels (minimum 1), matching
/// browsers, which snap decoration thickness to whole pixels.
fn decoration_size(
    thickness: &TextDecorationLength,
    metric_size: f32,
    css_font_size: f64,
    scale: f64,
) -> f32 {
    (match thickness {
        GenericTextDecorationLength::LengthPercentage(lp) => {
            lp.resolve(Length::new(css_font_size as f32)).px() as f64 * scale
        }
        GenericTextDecorationLength::FromFont => metric_size as f64,
        GenericTextDecorationLength::Auto => (css_font_size / 10.0).max(1.0) * scale,
    })
    .floor()
    .max(1.0) as f32
}

/// Draws a single decoration line of the given `text-decoration-style` spanning
/// `[x0, x0 + width]`. `baseline` is the line's baseline and `offset` positions the line
/// relative to it (`y = baseline - offset + size / 2`, growing downward). Geometry is built
/// explicitly (rather than relying on backend dash support) so it renders consistently
/// across renderers.
///
/// `double_dir` points away from the text (`+1` = down, `-1` = up) and is used to place the
/// second line of a `double` decoration.
#[allow(clippy::too_many_arguments)]
fn draw_decoration_line(
    scene: &mut impl PaintScene,
    transform: Affine,
    scale: f64,
    x0: f64,
    width: f64,
    baseline: f32,
    offset: f32,
    size: f32,
    brush: &anyrender::Paint,
    double_dir: f64,
    wavy_dir: f64,
    deco_style: TextDecorationStyle,
    inset_start: f64,
    inset_end: f64,
) {
    // Inset the line from the box's start/end edges (assumes LTR: start is the left edge).
    // Negative insets extend the line past the text.
    let x = x0 + inset_start;
    let w = width - inset_start - inset_end;
    if w <= 0.0 {
        return;
    }
    let mut y = (baseline - offset + size / 2.0) as f64;
    let size = size as f64;
    // MDNote patch: Chromium snaps straight decoration lines to whole device pixels (the old
    // app's 2px underline covers exactly two rows; unsnapped it smeared over three).
    // The wavy line is offset from the same snapped position. (Chromium leaves it at a
    // fractional position; with Parley's slightly different line baselines, snapping matched
    // the old app on more lines. Exact parity needs Blink's rounded ascent/descent in
    // line layout.)
    if matches!(
        deco_style,
        TextDecorationStyle::Solid
            | TextDecorationStyle::Double
            | TextDecorationStyle::Dashed
            | TextDecorationStyle::Wavy
    ) {
        // Snap in device space (the transform may carry a fractional translation), measuring
        // from the pixel-snapped baseline like Skia/Blink do: the glyphs sit on a rounded
        // baseline and decorations are whole-pixel offsets from it, so the line's position
        // relative to the text no longer depends on the baseline's fractional part.
        let ty = transform.translation().y;
        let snapped_baseline = (ty + baseline as f64).round() - ty;
        let top = snapped_baseline - offset as f64;
        y = (ty + top).round() - ty + size / 2.0;
    }
    let butt_stroke = Stroke::new(size).with_caps(Cap::Butt);

    match deco_style {
        TextDecorationStyle::MozNone => {
            // no line. Equivalent to `text-decoration-line: none`
        }
        // `solid`
        TextDecorationStyle::Solid => {
            let line = kurbo::Line::new((x, y), (x + w, y));
            scene.stroke(&butt_stroke, transform, brush, None, &line);
        }
        // Two lines, each `size` thick, separated by a 1px (CSS) gap. This
        // matches Chrome, where the second line is offset by `thickness + 1px`
        // and sits further from the text (below for underline, above for
        // overline).
        TextDecorationStyle::Double => {
            let one_css_px = scale;
            for cy in [y, y + double_dir * (size + one_css_px)] {
                let line = kurbo::Line::new((x, cy), (x + w, cy));
                scene.stroke(&butt_stroke, transform, brush, None, &line);
            }
        }
        // Round dots (diameter = line thickness) spaced one dot apart.
        TextDecorationStyle::Dotted => {
            let radius = size / 2.0;
            let step = 2.0 * size;
            let mut cx = x + radius;
            while cx <= x + w - radius {
                let dot = Circle::new((cx, y), radius);
                scene.fill(Fill::NonZero, transform, brush, None, &dot);
                cx += step;
            }
        }
        // Dashes as filled rectangles. Dash/gap lengths are relative to the
        // thickness (matching Blink): thinner lines use proportionally longer
        // dashes and gaps so they don't read as dotted or solid.
        TextDecorationStyle::Dashed => {
            let (dash_ratio, gap_ratio) = if size >= 3.0 { (2.0, 1.0) } else { (3.0, 2.0) };
            let dash = size * dash_ratio;
            let nominal_gap = size * gap_ratio;
            // Nudge the gap so a whole number of dashes fits the run evenly.
            let gap = if w > 2.0 * dash {
                select_best_dash_gap(w, dash, nominal_gap)
            } else {
                nominal_gap
            };
            let mut dx = x;
            while dx < x + w {
                let end = (dx + dash).min(x + w);
                let rect = Rect::new(dx, y - size / 2.0, end, y + size / 2.0);
                scene.fill(Fill::NonZero, transform, brush, None, &rect);
                dx += dash + gap;
            }
        }
        // MDNote patch: Blink's wavy geometry, fitted to the old (Chromium) app: one S-shaped
        // cubic per wavelength with both control points at its midpoint, starting at the
        // decoration's start edge heading away from the text, shifted `thickness + 1px` away
        // from the text (none for line-through) and clipped to the decoration box.
        TextDecorationStyle::Wavy => {
            let sizing = size.max(2.0);
            let cpd = WAVY_CONTROL_FACTOR * sizing;
            let step = WAVY_STEP_FACTOR * sizing;
            let axis = y + wavy_dir * (size + scale);
            let dir = if wavy_dir < 0.0 { -1.0 } else { 1.0 };
            let mut path = BezPath::new();
            path.move_to((x, axis));
            let mut px = x;
            while px < x + w {
                let mid = px + step;
                path.curve_to((mid, axis + dir * cpd), (mid, axis - dir * cpd), (px + 2.0 * step, axis));
                px += 2.0 * step;
            }
            let reach = cpd + size;
            let clip = Rect::new(x, axis - reach, x + w, axis + reach);
            scene.push_clip_layer(Fill::NonZero, transform, &clip);
            let width = size * WAVY_WIDTH_FACTOR;
            scene.stroke(&Stroke::new(width), transform, brush, None, &path);
            scene.pop_layer();
        }
    }
}

/// Wavy decoration factors relative to `max(2, thickness)`, fitted pixel-by-pixel to the old
/// app (16px text at 150%: 11px wavelength, ±2.3px centreline amplitude, ~2.5px stroke).
/// Blink's own constants (3.5 / 2.5) did not reproduce those measurements with Blitz's
/// thickness, so these are empirical; re-check at other sizes when comparing more screens.
const WAVY_CONTROL_FACTOR: f64 = 4.5;
const WAVY_STEP_FACTOR: f64 = 2.75;
const WAVY_WIDTH_FACTOR: f64 = 1.25;

/// Paint the decorations accumulated for one line, one line per decorating box.
fn flush_line_decorations(
    scene: &mut impl PaintScene,
    transform: Affine,
    scale: f64,
    deco_boxes: &[LineDecoration],
    win_ascent_ratios: &mut WinAscentCache,
    inline_root_id: NodeId,
    line_baseline: f32,
    color: Option<Color>,
) {
    // Draw innermost boxes first so ancestors' decorations paint on top, matching the
    // per-run drawing order this replaced (`stack.iter().rev()`).
    for acc in deco_boxes.iter().rev() {
        let deco = &acc.deco;
        // Prefer the decorating box's own font; fall back to the first run it covers.
        let geom = match (&acc.own, &acc.first) {
            (Some(own), _) => own.clone(),
            (None, Some(first)) => {
                let mut geom = first.clone();
                // A descendant run's baseline may be shifted by `vertical-align`, but the
                // decoration is positioned from the decorating box's own baseline. For the
                // inline root that is the line's baseline.
                if acc.node_id == inline_root_id {
                    geom.baseline = line_baseline;
                }
                geom
            }
            (None, None) => continue,
        };
        let geom = &geom;
        let width = acc.max_x - acc.min_x;
        if width <= 0.0 {
            continue;
        }
        let brush = anyrender::Paint::from(color.unwrap_or(deco.color));

        // `text-decoration-inset` shortens (or, when negative, extends) the line from the
        // inline-start/end edges. Percentages resolve against the decoration line length
        // (the box's total advance on this line); `auto` is no inset.
        let (inset_start, inset_end) = match &deco.inset {
            GenericTextDecorationInset::LengthPercentage { start, end } => {
                // The extent is in device pixels; convert to CSS pixels so the resolved
                // result can be scaled back.
                let line_length = Length::new((width / scale) as f32);
                (
                    start.resolve(line_length).px() as f64 * scale,
                    end.resolve(line_length).px() as f64 * scale,
                )
            }
            GenericTextDecorationInset::Auto => (0.0, 0.0),
        };

        if deco.line.contains(TextDecorationLine::UNDERLINE) {
            let size = decoration_size(
                &deco.thickness,
                geom.underline_size,
                geom.css_font_size,
                scale,
            );

            // `text-underline-offset` moves the underline away from the text. `auto` keeps
            // the font's suggested position; otherwise it resolves against the font size
            // (percentages relative to 1em).
            let extra_underline_offset = deco
                .underline_offset
                .as_ref()
                .map(|lp| lp.resolve(Length::new(geom.css_font_size as f32)).px() as f64 * scale)
                .unwrap_or(0.0);

            // `text-underline-position: under` places the underline below the glyph box
            // (below descenders) rather than at the font's suggested position near the
            // alphabetic baseline. We anchor the top of the line at the descent so it clears
            // descending glyphs like "gqy".
            // An explicit offset under `auto` is taken from the alphabetic
            // baseline, as CSS and Chrome have it, not from the auto gap.
            let base_offset = if deco.underline_under {
                -geom.descent
            } else if deco.underline_offset.is_some() && !deco.underline_from_font {
                0.0
            } else {
                // MDNote patch: Blink stores the font's underline position in an `int gap`,
                // truncating it (2.086px -> 2px for Segoe UI at 24px); measured 1px off otherwise.
                geom.underline_offset.trunc()
            };
            let offset = base_offset - extra_underline_offset as f32;

            // A `double` underline extends downward, away from the text.
            draw_decoration_line(
                scene,
                transform,
                scale,
                acc.min_x,
                width,
                geom.baseline,
                offset,
                size,
                &brush,
                1.0,
                1.0,
                deco.style,
                inset_start,
                inset_end,
            );
        }
        if deco.line.contains(TextDecorationLine::OVERLINE) {
            // Fonts don't provide a dedicated overline metric, so reuse the underline
            // thickness. The line sits at the top of the "em box": its lower edge rests on
            // the ascent so it clears the glyphs, and it extends upward from there.
            //
            // Browsers use the OS/2 `usWinAscent` for this edge, which is taller than the
            // hhea-based ascent Parley reports; using the smaller value would draw the
            // overline too low. Fall back to Parley's ascent for fonts without a usable
            // OS/2 table.
            let size = decoration_size(
                &deco.thickness,
                geom.underline_size,
                geom.css_font_size,
                scale,
            );
            let ascent =
                win_ascent(win_ascent_ratios, &geom.font, geom.font_size).unwrap_or(geom.ascent);
            let offset = ascent + size;

            // A `double` overline extends upward, away from the text.
            draw_decoration_line(
                scene,
                transform,
                scale,
                acc.min_x,
                width,
                geom.baseline,
                offset,
                size,
                &brush,
                -1.0,
                -1.0,
                deco.style,
                inset_start,
                inset_end,
            );
        }
        if deco.line.contains(TextDecorationLine::LINE_THROUGH) {
            let size = decoration_size(
                &deco.thickness,
                geom.strikethrough_size,
                geom.css_font_size,
                scale,
            );

            // Centre the line-through a third of the ascent above the baseline, matching
            // Chrome (which places it `2/3 * ascent` below the text-top). Parley's
            // `strikethrough_offset` (the font's `yStrikeoutPosition`) sits lower and would
            // draw the line too close to the baseline.
            let ascent =
                win_ascent(win_ascent_ratios, &geom.font, geom.font_size).unwrap_or(geom.ascent);
            let offset = ascent / 3.0 + size / 2.0;

            draw_decoration_line(
                scene,
                transform,
                scale,
                acc.min_x,
                width,
                geom.baseline,
                offset,
                size,
                &brush,
                1.0,
                0.0,
                deco.style,
                inset_start,
                inset_end,
            );
        }
    }
}

pub(crate) fn stroke_text<'a>(
    scene: &mut impl PaintScene,
    lines: impl Iterator<Item = Line<'a, TextBrush>>,
    doc: &BaseDocument,
    transform: Affine,
    scale: f64,
    inline_root_id: NodeId,
    context: &mut DrawTextContext,
    selected: Option<&(Color, Vec<(usize, f64, f64)>)>,
) {
    let DrawTextContext {
        stack,
        path_scratch,
        deco_boxes,
        win_ascent_ratios,
    } = context;
    stack.clear();
    path_scratch.clear();
    deco_boxes.clear();

    // Persistent stack mirroring the ancestor path (inline root -> current run's
    // node) as we walk the runs. The `text-decoration-*` properties are *not*
    // inherited; instead a decoration set on an ancestor is propagated to the
    // descendant text it wraps. Rather than re-resolving styles for the whole
    // ancestor chain on every run, we cache each node's resolved values here and,
    // for each run, only resolve styles for the nodes newly descended into (popping
    // as we ascend). `path_scratch` is a reusable buffer for the run's node path.
    for (line_index, line) in lines.enumerate() {
        // Decorations accumulated for this line, keyed by decorating box, so each box is
        // painted once (spanning all its runs) using its own font — matching Firefox, which
        // draws one decoration per box rather than one stepped segment per differently-sized
        // run. Clearing preserves the allocation for the next line and inline context.
        deco_boxes.clear();

        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(glyph_run) = item {
                let run = glyph_run.run();
                let font = run.font();
                let font_size = run.font_size();
                let metrics = run.font_metrics();
                let style = glyph_run.style();
                let synthesis = run.synthesis();
                // MDNote patch: glyph outlines are drawn Y-down, so a forward-leaning synthetic
                // italic needs a negative x-shear (tops move right). Upstream's positive shear
                // produced a back-slant.
                let glyph_xform = synthesis
                    .skew()
                    .map(|angle| Affine::skew(-(angle.to_radians().tan() as f64), 0.0));

                let css_font_size = font_size as f64 / scale;

                // Reconcile the stack with this run's ancestor path. Build the path
                // (inline root -> run node), keep the shared prefix already on the stack,
                // pop the rest, and resolve styles only for the newly-descended nodes.
                path_scratch.clear();
                let mut walk_id = Some(style.brush.id);
                while let Some(node_id) = walk_id {
                    path_scratch.push(node_id);
                    if node_id == inline_root_id {
                        break;
                    }
                    walk_id = doc.get_node(node_id).and_then(|node| node.parent);
                }
                path_scratch.reverse();

                let shared = stack
                    .iter()
                    .zip(path_scratch.iter())
                    .take_while(|(entry, node_id)| entry.node_id == **node_id)
                    .count();
                stack.truncate(shared);
                for &node_id in &path_scratch[shared..] {
                    stack.push(resolve_decoration_entry(doc, node_id));
                }

                // The glyph colour comes from the run's own node (the stack top): `color`
                // inherits, so the innermost inline element already carries the right value.
                let text_color = stack.last().map(|e| e.text_color).unwrap_or(Color::BLACK);

                let embolden = if FONT_EMBOLDEN_ENABLED {
                    let fs = font_size as f64 / scale;
                    kurbo::Vec2::new((0.015125 * fs).min(0.3), (0.0121 * fs).min(0.3))
                } else {
                    kurbo::Vec2::default()
                };

                let normalized_coords: &[i16] = bytemuck::cast_slice(run.normalized_coords());
                // MDNote patch: selected glyphs have a colour of their own.
                let chosen = |glyph: &parley::Glyph| {
                    let middle = (glyph.x + glyph.advance / 2.) as f64;
                    selected.is_some_and(|(_, boxes)| {
                        boxes.iter().any(|(line, x0, x1)| *line == line_index && (*x0..*x1).contains(&middle))
                    })
                };
                let passes = [(false, text_color), (true, selected.map_or(text_color, |s| s.0))];
                for (wanted, color) in passes.into_iter().take(1 + usize::from(selected.is_some())) {
                scene.draw_glyphs(
                    font,
                    font_size,
                    // MDNote patch: no hinting. It rounds the strokes of every glyph on its own, so
                    // that some Chinese characters are thinner than others.
                    false, // hint
                    normalized_coords,
                    embolden,
                    Fill::NonZero,
                    &anyrender::Paint::from(color),
                    1.0, // alpha
                    transform,
                    glyph_xform,
                    glyph_run.positioned_glyphs().filter(|g| chosen(g) == wanted).map(|glyph| anyrender::Glyph {
                        id: glyph.id as _,
                        x: glyph.x,
                        y: glyph.y,
                    }),
                );
                }

                // Accumulate this run's contribution to each decorating box on its ancestor
                // path. The decoration is drawn once per box after the whole line has been
                // walked (see `flush_line_decorations`), so mixed font sizes within a box
                // produce a single straight line rather than one stepped segment per run.
                let geometry = DecorationRunGeometry {
                    baseline: glyph_run.baseline(),
                    ascent: metrics.ascent,
                    descent: metrics.descent,
                    underline_offset: metrics.underline_offset,
                    underline_size: metrics.underline_size,
                    strikethrough_size: metrics.strikethrough_size,
                    font: font.clone(),
                    font_size,
                    css_font_size,
                };
                let run_node_id = style.brush.id;
                let run_x0 = glyph_run.offset() as f64;
                let run_x1 = run_x0 + glyph_run.advance() as f64;

                for entry in stack.iter() {
                    if entry.decoration.is_none() {
                        continue;
                    }
                    let idx = match deco_boxes.iter().position(|d| d.node_id == entry.node_id) {
                        Some(idx) => idx,
                        None => {
                            deco_boxes.push(LineDecoration {
                                node_id: entry.node_id,
                                deco: entry.decoration.clone().unwrap(),
                                min_x: f64::INFINITY,
                                max_x: f64::NEG_INFINITY,
                                own: None,
                                first: None,
                            });
                            deco_boxes.len() - 1
                        }
                    };
                    let acc = &mut deco_boxes[idx];
                    acc.min_x = acc.min_x.min(run_x0);
                    acc.max_x = acc.max_x.max(run_x1);
                    if acc.first.is_none() {
                        acc.first = Some(geometry.clone());
                    }
                    // A run whose innermost node is the box itself is the box's own text, so
                    // its font is the one Firefox positions and sizes the decoration with.
                    if entry.node_id == run_node_id {
                        acc.own = Some(geometry.clone());
                    }
                }
            }
        }

        flush_line_decorations(
            scene,
            transform,
            scale,
            deco_boxes,
            win_ascent_ratios,
            inline_root_id,
            line.metrics().baseline,
            None,
        );
        // MDNote patch: over the selection they have the colour of its text.
        if let Some((color, boxes)) = selected.filter(|_| !deco_boxes.is_empty()) {
            let baseline = line.metrics().baseline;
            for (_, x0, x1) in boxes.iter().filter(|b| b.0 == line_index) {
                let reach = 400.0 * scale;
                let part = Rect::new(*x0, baseline as f64 - reach, *x1, baseline as f64 + reach);
                scene.push_clip_layer(Fill::NonZero, transform, &part);
                flush_line_decorations(scene, transform, scale, deco_boxes, win_ascent_ratios, inline_root_id, baseline, Some(*color));
                scene.pop_layer();
            }
        }
    }
}

/// Draw selection highlight rectangles for the given byte range in a layout.
/// Uses Parley's Selection type for accurate geometry calculation.
pub(crate) fn draw_text_selection(
    scene: &mut impl PaintScene,
    layout: &Layout<TextBrush>,
    transform: Affine,
    selection_start: usize,
    selection_end: usize,
    color: Color,
    goes_on: bool,
) -> Vec<(usize, f64, f64)> {
    let anchor = Cursor::from_byte_index(layout, selection_start, Affinity::Downstream);
    let focus = Cursor::from_byte_index(layout, selection_end, Affinity::Downstream);
    let selection = Selection::new(anchor, focus);

    // Chromium shows the end of a block that the selection goes beyond as a space.
    let last = layout.len().saturating_sub(1);
    let size = layout.get(last).and_then(|line| line.runs().last().map(|run| run.font_size() as f64));
    let space = if goes_on { size.unwrap_or(0.0) * 0.274 } else { 0.0 };
    let mut boxes = Vec::new();
    selection.geometry_with(layout, |rect, line_idx| {
        let more = if line_idx == last { space } else { 0.0 };
        let rect = kurbo::Rect::new(rect.x0, rect.y0, rect.x1 + more, rect.y1);
        scene.fill(Fill::NonZero, transform, color, None, &rect);
        boxes.push((line_idx, rect.x0, rect.x1));
    });
    boxes
}
