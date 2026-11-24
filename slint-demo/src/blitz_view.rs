//! Blitz (Stylo + Taffy + Parley) layout and CPU rasterization of the note, shown in Slint as an image.
//!
//! Blitz owns style, layout, viewport scrolling, hit testing and selection painting. The editing
//! model stays in Rust (document.rs); this view only reflects it.

use anyrender::ImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
pub use blitz_paint::{BarState, ScrollbarPart};

/// A scrollbar the pointer can act on: the editor pane's, or one inside the document
/// (scroll container node, vertical?).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarTarget {
    Pane,
    Node(NodeId, bool),
}

impl BarTarget {
    pub fn vertical(self) -> bool {
        match self {
            BarTarget::Pane => true,
            BarTarget::Node(_, vertical) => vertical,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarHit {
    pub target: BarTarget,
    pub part: ScrollbarPart,
}
use crate::image_net::{ImageLoader, RedrawShell};
use blitz_dom::{DocumentConfig, LocalName, NodeId, Point, QualName, ns};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use parley::{Affinity, Cursor};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

const EDITOR_CSS: &str = include_str!(concat!(env!("OUT_DIR"), "/editor.css"));

/// The old app scrolls `.editor-scroll`; here the Blitz viewport is the scroller.
const HOST_CSS: &str = "
html, body { height: auto; overflow: visible; }
.editor-scroll { overflow: visible; }
.tiptap { outline: none; white-space: pre-wrap; }
.tiptap .code-language-select { display: flex; align-items: center; white-space: nowrap; }
/* Chromium menulist internals (measured from the old app): 4px inner start padding, the widest
   option sets the width, and an inner end area holding the chevron 9px from the outer edge. */
.tiptap .mdnote-select-value { display: grid; padding-left: 4px; padding-right: 15.33px; }
.tiptap .mdnote-select-value > span { grid-area: 1 / 1; visibility: hidden; }
.tiptap .mdnote-select-value > span.mdnote-selected { visibility: visible; }
.tiptap .code-language-select svg { position: absolute; right: 3px; top: 8.67px; }
/* The old app shows no Cascadia Code ligatures in code blocks (checked side by side). */
.tiptap pre { font-variant-ligatures: none; }
/* `30vh` there is 30% of the whole WebView (everything below the window title bar), not of
   the editor pane that is this document's viewport; the host sets the variable. */
.editor-content-col-wrapper { padding-bottom: var(--mdnote-30vh, 30vh); }
";

pub struct Caret {
    pub x: f32,
    pub y: f32,
    pub height: f32,
}

pub struct BlitzView {
    doc: HtmlDocument,
    failed_images: Arc<Mutex<Vec<String>>>,
    delivered_images: Arc<Mutex<Vec<String>>>,
    renderer: Option<(VelloCpuImageRenderer, u32, u32)>,
    buffer: Vec<u8>,
    /// The editor pane (`.editor-scroll`) in logical px; the document gets this minus the
    /// vertical scrollbar while it overflows.
    width: f32,
    height: f32,
    scale: f32,
    /// Whether the pane shows its vertical scrollbar (content taller than the pane).
    bar: bool,
    /// The scrollbar part under the pointer and the one being pressed (painted active).
    bar_hover: Option<BarHit>,
    bar_pressed: Option<BarHit>,
    scroll_y: f32,
    started: Instant,
}

/// `body` must already be in Tiptap DOM shape (see tiptap_dom.rs): no whitespace text between
/// blocks, since `.tiptap` is `white-space: pre-wrap` like ProseMirror.
fn page(body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>{EDITOR_CSS}\n{HOST_CSS}</style></head>\
         <body><div class=\"editor-scroll\"><div class=\"editor-content-col-wrapper\">\
         <div class=\"editor-content-col\" role=\"presentation\"><div role=\"textbox\" class=\"tiptap ProseMirror\" contenteditable=\"true\">{body}</div>\
         </div></div></div></body></html>"
    )
}

impl BlitzView {
    /// `images_dir` is the workspace's managed Images folder (`<RootDir>\MDNote\Images`).
    pub fn new(body: &str, images_dir: Option<std::path::PathBuf>) -> Self {
        let shell = Arc::new(RedrawShell::default());
        let images = ImageLoader::new(images_dir, shell.clone());
        let failed = images.failed.clone();
        let delivered = images.delivered.clone();
        let config = DocumentConfig {
            net_provider: Some(images),
            shell_provider: Some(shell),
            ..DocumentConfig::default()
        };
        Self {
            doc: HtmlDocument::from_html(&page(body), config),
            failed_images: failed,
            delivered_images: delivered,
            renderer: None,
            buffer: Vec::new(),
            width: 0.,
            height: 0.,
            scale: 1.,
            bar: false,
            bar_hover: None,
            bar_pressed: None,
            // Debug aid for checking later sections without driving the mouse wheel.
            scroll_y: std::env::var("MDNOTE_BLITZ_SCROLL")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.),
            started: Instant::now(),
        }
    }

    /// The pane in device pixels (the rendered frame).
    fn physical(&self) -> (u32, u32) {
        (
            (self.width * self.scale).round().max(1.) as u32,
            (self.height * self.scale).round().max(1.) as u32,
        )
    }

    fn bar_px(&self) -> u32 {
        if self.bar { blitz_paint::scrollbar_thickness_px(self.scale as f64) } else { 0 }
    }

    /// The document viewport in device pixels: the pane minus the scrollbar, whose thickness
    /// is whole device pixels as in Chromium (1179 - 23 = 1156 at 150%).
    fn doc_physical(&self) -> (u32, u32) {
        let (w, h) = self.physical();
        (w.saturating_sub(self.bar_px()).max(1), h)
    }

    fn apply_viewport(&mut self) {
        let (w, h) = self.doc_physical();
        self.doc
            .set_viewport(Viewport::new(w, h, self.scale, ColorScheme::Light));
        self.doc.resolve(self.started.elapsed().as_secs_f64());
    }

    /// Shows the scrollbar when the content overflows the pane (Chromium's `overflow-y: auto`:
    /// lay out without it, and again narrower once it is needed).
    fn fit_scrollbar(&mut self) -> bool {
        let wanted = self.content_height() > self.height + 0.01;
        if wanted == self.bar {
            return false;
        }
        self.bar = wanted;
        self.apply_viewport();
        true
    }

    /// The old app's CSS viewport height (logical px): its WebView covered the whole window
    /// below the title bar, so `vh` units resolve against that rather than the editor pane.
    pub fn set_css_viewport_height(&mut self, height: f32) {
        let Some(html) = self.doc.query_selector("html").ok().flatten() else {
            return;
        };
        let value = format!("--mdnote-30vh: {}px", height * 0.3);
        let current = self
            .doc
            .get_node(html)
            .and_then(|n| n.attr(LocalName::from("style")).map(str::to_owned));
        if current.as_deref() == Some(value.as_str()) {
            return;
        }
        self.doc.mutate().set_attribute(
            html,
            QualName::new(None, ns!(), LocalName::from("style")),
            &value,
        );
        self.doc.resolve(self.started.elapsed().as_secs_f64());
        if self.fit_scrollbar() {
            self.scroll_by(0.);
        }
    }

    pub fn set_viewport(&mut self, width: f32, height: f32, scale: f32) {
        if (self.width, self.height, self.scale) == (width, height, scale) {
            return;
        }
        (self.width, self.height, self.scale) = (width, height, scale);
        self.apply_viewport();
        self.fit_scrollbar();
        self.scroll_by(0.);
    }

    /// Debug aid: document-space boxes of the elements matching `selector`, one per line, for
    /// comparing layout against the old app.
    pub fn layout_report(&self, selector: &str) -> String {
        let mut report = String::new();
        for id in self.doc.query_selector_all(selector).unwrap_or_default() {
            let Some(node) = self.doc.get_node(id) else {
                continue;
            };
            let Some(rect) = self.doc.get_client_bounding_rect(id) else {
                continue;
            };
            let element = node.element_data();
            report.push_str(&format!(
                "{} .{} x={:.1} y={:.1} w={:.1} h={:.1}\n",
                element.map_or("?".into(), |e| e.name.local.to_string()),
                element
                    .and_then(|e| e.attr(blitz_dom::local_name!("class")))
                    .unwrap_or(""),
                rect.x,
                rect.y + self.scroll_y as f64,
                rect.width,
                rect.height
            ));
        }
        report
    }

    pub fn content_height(&self) -> f32 {
        self.doc.root_element().final_layout().size.height
    }

    pub fn scroll_y(&self) -> f32 {
        self.scroll_y
    }

    /// Chromium's line step for scrollbar arrows (`kPixelsPerLineStep`), CSS px.
    pub const LINE_STEP: f32 = 40.;

    /// Chromium's page step for track clicks: 87.5% of the scrollport.
    pub fn page_step(&self, target: BarTarget) -> f32 {
        let visible = match target {
            BarTarget::Pane => self.height,
            BarTarget::Node(..) => self.bar_info(target).map_or(0., |(_, (v, _), _)| v as f32),
        };
        (visible * 0.875).max(1.)
    }

    /// Along-axis geometry (device px) of a bar, with (visible, extent) in CSS px.
    fn bar_info(&self, target: BarTarget) -> Option<(blitz_paint::AxisGeometry, (f64, f64), f64)> {
        let scale = self.scale as f64;
        match target {
            BarTarget::Pane => {
                if !self.bar {
                    return None;
                }
                let (_, h) = self.physical();
                let visible = self.height as f64;
                let extent = (self.content_height() - self.height).max(0.) as f64;
                let g = blitz_paint::axis_geometry(scale, 0., h as f64, visible, extent, self.scroll_y as f64);
                Some((g, (visible, extent), h as f64))
            }
            BarTarget::Node(node, vertical) => {
                let d = blitz_paint::document_scrollbar(&self.doc, scale, node, vertical)?;
                Some((d.geometry, (d.visible, d.extent), d.end))
            }
        }
    }

    /// The scrollbar part at view coordinates (logical px): the pane bar, else a bar inside
    /// the document.
    pub fn bar_at(&self, x: f32, y: f32) -> Option<BarHit> {
        let (px, py) = ((x * self.scale) as f64, (y * self.scale) as f64);
        if self.bar {
            let (doc_w, _) = self.doc_physical();
            let (w, h) = self.physical();
            if px >= doc_w as f64 && px < w as f64 {
                let (g, ..) = self.bar_info(BarTarget::Pane)?;
                let part = g.part_at(0., h as f64, py)?;
                return Some(BarHit { target: BarTarget::Pane, part });
            }
        }
        let (d, part) = blitz_paint::document_scrollbar_at(&self.doc, self.scale as f64, px, py)?;
        Some(BarHit { target: BarTarget::Node(d.node, d.vertical), part })
    }

    /// Sets the hovered and pressed parts; returns whether anything changed (needs a repaint).
    pub fn set_bar_state(&mut self, hover: Option<BarHit>, pressed: Option<BarHit>) -> bool {
        if (self.bar_hover, self.bar_pressed) == (hover, pressed) {
            return false;
        }
        (self.bar_hover, self.bar_pressed) = (hover, pressed);
        let node = [pressed, hover].into_iter().flatten().find_map(|h| match h.target {
            BarTarget::Node(n, v) => Some((n, v)),
            BarTarget::Pane => None,
        });
        blitz_paint::set_document_scrollbar_state(
            node.map(|(n, v)| (n, v, self.bar_state(BarTarget::Node(n, v)))),
        );
        true
    }

    fn bar_state(&self, target: BarTarget) -> BarState {
        let part = |h: Option<BarHit>| h.filter(|h| h.target == target).map(|h| h.part);
        BarState { hovered: part(self.bar_hover), pressed: part(self.bar_pressed) }
    }

    /// The scroll offset (CSS px) a bar controls.
    pub fn bar_offset(&self, target: BarTarget) -> f32 {
        match target {
            BarTarget::Pane => self.scroll_y,
            BarTarget::Node(node, vertical) => self.doc.get_node(node).map_or(0., |n| {
                let o = n.scroll_offset();
                (if vertical { o.y } else { o.x }) as f32
            }),
        }
    }

    /// Scrolls what a bar controls by `delta` CSS px; returns whether the offset changed.
    pub fn scroll_bar_by(&mut self, target: BarTarget, delta: f32) -> bool {
        let before = self.bar_offset(target);
        match target {
            BarTarget::Pane => self.scroll_by(delta),
            BarTarget::Node(node, vertical) => {
                let Some(n) = self.doc.get_node_mut(node) else { return false };
                let layout = n.final_layout();
                let max = if vertical { layout.scroll_height() } else { layout.scroll_width() };
                let o = n.scroll_offset_mut();
                let v = if vertical { &mut o.y } else { &mut o.x };
                *v = (*v + delta as f64).clamp(0., max.max(0.) as f64);
            }
        }
        self.bar_offset(target) != before
    }

    /// Content CSS px per logical px of thumb drag (Chromium moves content by the thumb's
    /// travel ratio).
    pub fn drag_ratio(&self, target: BarTarget) -> f32 {
        let Some((g, (_, extent), _)) = self.bar_info(target) else { return 0. };
        let Some((_, len)) = g.thumb else { return 0. };
        let travel = g.track_len - len;
        if travel <= 0. {
            return 0.;
        }
        (extent / travel) as f32 * self.scale
    }

    /// Wheel / touchpad scrolling at view coordinates (logical px): horizontal deltas go to
    /// the innermost horizontally scrollable container under the pointer, vertical ones to
    /// the pane (nothing in the document scrolls vertically yet). Returns whether anything
    /// moved.
    pub fn wheel(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        let mut moved = false;
        if dx != 0. {
            // `hit` takes document (scrolled) coordinates.
            let mut id = self.doc.hit(x, y + self.scroll_y).map(|h| h.node_id);
            while let Some(node) = id.and_then(|i| self.doc.get_node(i)) {
                let next = node.layout_parent.get().or(node.parent);
                if node.final_layout().scrollbar_size.height > 0.
                    && self.scroll_bar_by(BarTarget::Node(node.id, false), dx)
                {
                    moved = true;
                    break;
                }
                id = next;
            }
        }
        if dy != 0. {
            let before = self.scroll_y;
            self.scroll_by(dy);
            moved |= self.scroll_y != before;
        }
        moved
    }

    pub fn scroll_by(&mut self, delta: f32) {
        let max = (self.content_height() - self.height).max(0.);
        self.scroll_y = (self.scroll_y + delta).clamp(0., max);
        self.doc.set_viewport_scroll(Point {
            x: 0.,
            y: self.scroll_y as f64,
        });
    }

    /// Marks figures whose image could not be read or decoded, like the old node view's `error`
    /// handler, so the CSS shows the "图片已失效" caption. Returns whether anything changed.
    fn mark_invalid_images(&mut self) -> bool {
        let failed = std::mem::take(&mut *self.failed_images.lock().unwrap());
        // Delivered bodies have been processed by the preceding resolve; no image = decode error.
        let delivered = std::mem::take(&mut *self.delivered_images.lock().unwrap());
        if failed.is_empty() && delivered.is_empty() {
            return false;
        }
        let images = self
            .doc
            .query_selector_all("figure.mdnote-image img")
            .unwrap_or_default();
        let targets: Vec<NodeId> = images
            .into_iter()
            .filter(|id| {
                let Some(node) = self.doc.get_node(*id) else {
                    return false;
                };
                let Some(url) = node
                    .attr(LocalName::from("src"))
                    .and_then(|src| url::Url::parse(src).ok())
                else {
                    return false;
                };
                failed.iter().any(|f| *f == url.as_str())
                    || (delivered.iter().any(|d| *d == url.as_str())
                        && node.element_data().is_some_and(|e| e.image_data().is_none()))
            })
            .filter_map(|id| {
                // img -> span.mdnote-image-frame -> figure
                let frame = self.doc.get_node(id)?.parent?;
                self.doc.get_node(frame)?.parent
            })
            .collect();
        if targets.is_empty() {
            return false;
        }
        let mut mutator = self.doc.mutate();
        for id in targets {
            mutator.set_attribute(
                id,
                QualName::new(None, ns!(), LocalName::from("data-invalid")),
                "true",
            );
        }
        true
    }

    /// Debug aid: rasterize the whole document (viewport = content height) to raw RGBA, for
    /// pixel comparison against screenshots of the old app.
    pub fn dump_full(&mut self, path: &str) {
        // The document keeps its current width (scrollbar state unchanged); only the viewport
        // grows to the content height.
        let (height, scale, scroll) = (self.height, self.scale, self.scroll_y);
        self.doc.set_viewport_scroll(Point { x: 0., y: 0. });
        self.height = self.content_height().ceil();
        self.apply_viewport();
        let (w, h) = self.doc_physical();
        let mut renderer = VelloCpuImageRenderer::new(w, h);
        let mut buffer = Vec::new();
        let doc = &mut *self.doc;
        renderer.render_to_vec(
            |scene| blitz_paint::paint_scene(scene, doc, scale as f64, w, h, 0, 0),
            &mut buffer,
        );
        let _ = std::fs::write(format!("{path}.{w}x{h}.rgba"), &buffer);
        self.height = height;
        self.apply_viewport();
        self.scroll_y = scroll;
        self.scroll_by(0.);
    }

    pub fn render(&mut self) -> Image {
        self.doc.resolve(self.started.elapsed().as_secs_f64());
        if self.mark_invalid_images() {
            self.doc.resolve(self.started.elapsed().as_secs_f64());
        }
        // Content height can change after loads/edits.
        if self.fit_scrollbar() {
            self.scroll_by(0.);
        }
        let (w, h) = self.physical();
        let (doc_w, _) = self.doc_physical();
        let scale = self.scale as f64;
        let bar = self.bar.then(|| {
            (
                (doc_w as f64, 0., w as f64, h as f64),
                self.height as f64,
                (self.content_height() - self.height).max(0.) as f64,
                self.scroll_y as f64,
            )
        });
        let pane_state = self.bar_state(BarTarget::Pane);
        let renderer = match &mut self.renderer {
            Some((renderer, rw, rh)) if (*rw, *rh) == (w, h) => renderer,
            slot => &mut slot.insert((VelloCpuImageRenderer::new(w, h), w, h)).0,
        };
        let doc = &mut *self.doc;
        renderer.render_to_vec(
            |scene| {
                blitz_paint::paint_scene(scene, doc, scale, doc_w, h, 0, 0);
                if let Some((rect, visible, extent, offset)) = bar {
                    blitz_paint::paint_vertical_scrollbar(
                        scene, scale, rect, visible, extent, offset, pane_state,
                    );
                }
            },
            &mut self.buffer,
        );
        if let Ok(path) = std::env::var("MDNOTE_BLITZ_DUMP") {
            let _ = std::fs::write(format!("{path}.{w}x{h}.rgba"), &self.buffer);
        }
        let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
        pixels.make_mut_bytes().copy_from_slice(&self.buffer);
        Image::from_rgba8(pixels)
    }

    /// Debug aid: writes the last rendered frame as raw RGBA (`<path>.<w>x<h>.rgba`).
    pub fn dump_frame(&self, path: &str) {
        if let Some((_, w, h)) = &self.renderer {
            let _ = std::fs::write(format!("{path}.{w}x{h}.rgba"), &self.buffer);
        }
    }

    /// Viewport coordinates -> (inline root, byte offset in its laid-out text).
    pub fn text_position(&self, x: f32, y: f32) -> Option<(NodeId, usize)> {
        self.doc.find_text_position(x, y)
    }

    pub fn select(&mut self, anchor: (NodeId, usize), focus: (NodeId, usize)) {
        self.doc
            .set_text_selection(anchor.0, anchor.1, focus.0, focus.1);
    }

    /// Caret rectangle in viewport coordinates, from the same Parley layout Blitz paints.
    pub fn caret(&self, node: NodeId, offset: usize) -> Option<Caret> {
        let node = self.doc.get_node(node)?;
        let text = node.element_data()?.inline_layout_data.as_ref()?;
        let layout = &text.layout;
        let scale = layout.scale();
        let offset = offset.min(text.text.len());
        let rect =
            Cursor::from_byte_index(layout, offset, Affinity::Downstream).geometry(layout, scale);
        let position = node.absolute_position(0., 0.);
        let box_ = node.final_layout();
        Some(Caret {
            x: position.x + box_.padding.left + box_.border.left + rect.x0 as f32 / scale,
            y: position.y + box_.padding.top + box_.border.top + text.block_offset
                + rect.y0 as f32 / scale
                - self.scroll_y,
            height: ((rect.y1 - rect.y0) as f32 / scale).max(1.),
        })
    }
}
