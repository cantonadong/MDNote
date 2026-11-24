//! Blitz (Stylo + Taffy + Parley) layout and CPU rasterization of the note, shown in Slint as an image.
//!
//! Blitz owns style, layout, viewport scrolling, hit testing and selection painting. The editing
//! model stays in Rust (document.rs); this view only reflects it.

use anyrender::ImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
pub use blitz_paint::ScrollbarPart;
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
    /// The scrollbar part under the pointer (painted in the hover colour).
    bar_hover: Option<ScrollbarPart>,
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
    pub fn page_step(&self) -> f32 {
        (self.height * 0.875).max(1.)
    }

    /// The vertical bar's along-axis geometry in device px (spans the whole pane height).
    fn bar_geometry(&self) -> Option<(blitz_paint::AxisGeometry, f64)> {
        if !self.bar {
            return None;
        }
        let (_, h) = self.physical();
        let g = blitz_paint::axis_geometry(
            self.scale as f64,
            0.,
            h as f64,
            self.height as f64,
            (self.content_height() - self.height).max(0.) as f64,
            self.scroll_y as f64,
        );
        Some((g, h as f64))
    }

    /// The scrollbar part at view coordinates (logical px), if the pointer is over the bar.
    pub fn scrollbar_part(&self, x: f32, y: f32) -> Option<ScrollbarPart> {
        let (g, h) = self.bar_geometry()?;
        let (doc_w, _) = self.doc_physical();
        let (w, _) = self.physical();
        let px = (x * self.scale) as f64;
        if px < doc_w as f64 || px >= w as f64 {
            return None;
        }
        g.part_at(0., h, (y * self.scale) as f64)
    }

    /// Sets the hovered part; returns whether it changed (needs a repaint).
    pub fn set_scrollbar_hover(&mut self, part: Option<ScrollbarPart>) -> bool {
        std::mem::replace(&mut self.bar_hover, part) != part
    }

    /// Thumb drag: the scroll offset for a pointer moved `dy` logical px since the drag began
    /// at offset `start` (content moves by the thumb's travel ratio, as in Chromium).
    pub fn drag_thumb(&mut self, start: f32, dy: f32) {
        let Some((g, _)) = self.bar_geometry() else { return };
        let Some((_, len)) = g.thumb else { return };
        let travel = g.track_len - len;
        if travel <= 0. {
            return;
        }
        let extent = (self.content_height() - self.height).max(0.) as f64;
        let target = start as f64 + (dy * self.scale) as f64 * extent / travel;
        self.scroll_by(target as f32 - self.scroll_y);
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
        let hover = self.bar_hover;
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
                        scene, scale, rect, visible, extent, offset, hover,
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
