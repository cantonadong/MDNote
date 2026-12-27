//! Blitz (Stylo + Taffy + Parley) layout and CPU rasterization of the note, shown in Slint as an image.
//!
//! Blitz owns style, layout, viewport scrolling, hit testing and selection painting. The editing
//! model stays in Rust (blocks.rs); this view only follows it, rebuilding what differs.

use anyrender::{ImageRenderer, PaintScene};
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
use crate::blocks::{Block, BlockId, CHIP, Kind, Nodes, Note, at, find, leaves, leaves_of, visible};
use crate::image_net::{ImageLoader, RedrawShell};
use crate::tiptap_dom;
use mdnote_core::table::Map;
use blitz_dom::{DocumentConfig, LocalName, NodeId, Point, QualName, local_name, node::TextLayout, ns};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use parley::{Affinity, Cursor};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};

const EDITOR_CSS: &str = include_str!(concat!(env!("OUT_DIR"), "/editor.css"));

/// The old app scrolls `.editor-scroll`; here the Blitz viewport is the scroller.
const HOST_CSS: &str = "
html, body { height: auto; overflow: visible; }
.editor-scroll { overflow: visible; }

/* The white is painted by `paint`, below the marks of chosen blocks. */
html, body, .editor-scroll { background: transparent !important; }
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
.tiptap .mdnote-composing { text-decoration: underline; }
/* While a cell is measured the notice has no baseline, and room would be left below it. */
.editor-content-col .tiptap figure.mdnote-image figcaption[data-role=missing] { vertical-align: top; }
/* Blitz hands decorations on to inline elements only, not to the blocks inside. */
.editor-content-col .tiptap ul[data-type=taskList] li[data-checked=true] > div :is(p, h1, h2, h3, h4, h5, h6) { text-decoration: line-through; }

/* A mark stands around a chip here, not on it. */
.tiptap .link-chip-invalid a.link-chip { background: rgba(224, 62, 62, 0.12); border-color: rgba(224, 62, 62, 0.35); }
.tiptap .link-chip-invalid a.link-chip:hover { background: rgba(224, 62, 62, 0.2); }
";

pub struct Caret {
    pub x: f32,
    pub y: f32,
    pub height: f32,
}

thread_local! {
    /// The fonts every page of a thread starts from. Its copies share what is found and loaded;
    /// asking Windows for all fonts again took most of the time it takes to open a note.
    static FONTS: parley::FontContext = {
        use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
        let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: true });
        // Blitz does this itself only when it makes the context.
        collection.register_fonts(Blob::new(Arc::new(blitz_dom::BULLET_FONT)), None);
        parley::FontContext { collection, source_cache: SourceCache::new_shared() }
    };
}

/// A rectangle in view coordinates.
/// The page on white, with marked areas (in the document, how dark, how far that is scrolled)
/// between the two.
fn paint(scene: &mut impl PaintScene, doc: &mut blitz_dom::BaseDocument, scale: f64, (w, h): (u32, u32), marks: (&[Area], f32, f32)) {
    use peniko::{Color, Fill, kurbo::{Affine, Rect, RoundedRect}};
    let whole = Rect::new(0., 0., w as f64, h as f64);
    scene.fill(Fill::NonZero, Affine::IDENTITY, Color::WHITE, None, &whole);
    let (areas, strength, scroll) = marks;
    for area in areas {
        let (x, y) = (area.x as f64, (area.y - scroll) as f64);
        let edges = [x, y, x + area.width as f64, y + area.height as f64].map(|v| (v * scale).round());
        let shape = RoundedRect::new(edges[0], edges[1], edges[2], edges[3], 4. * scale);
        scene.fill(Fill::NonZero, Affine::IDENTITY, Color::new([35. / 255., 131. / 255., 226. / 255., strength]), None, &shape);
    }
    blitz_paint::paint_scene(scene, doc, scale, w, h, 0, 0);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// A table's grid in view coordinates.
#[derive(Clone, Debug)]
pub struct TableShape {
    /// The lines between columns, the generated one included, and between rows.
    pub xs: Vec<f32>,
    pub ys: Vec<f32>,
    /// Between these it is seen; the rest is scrolled away.
    pub left: f32,
    pub right: f32,
    pub outer: Area,
    pub scroll: f32,
    pub max_scroll: f32,
}

/// The least width of a cell.
const CELL: f32 = 50.;

/// What a link in the text leads to.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Chip { page: bool, path: String, id: Option<String> },
    Web(String),
}

/// Colour pictures of `emojis`, `size` device pixels each: Slint's software renderer has no
/// colour fonts. All of one call share a page, as building one takes longest.
pub fn emoji_images(emojis: &[&str], size: u32) -> Vec<Image> {
    const COLUMNS: u32 = 16;
    if emojis.is_empty() {
        return Vec::new();
    }
    let (w, h) = (COLUMNS * size, (emojis.len() as u32).div_ceil(COLUMNS) * size);
    let mut cells = String::new();
    for emoji in emojis {
        cells.push_str("<span>");
        tiptap_dom::escape_text(emoji, &mut cells);
        cells.push_str("</span>");
    }
    let html = format!(
        "<!doctype html><html><head><style>html,body{{margin:0}}div{{display:flex;flex-wrap:wrap;width:{w}px}}\
         span{{display:block;width:{size}px;height:{size}px;overflow:hidden;text-align:center;\
         font:{}px/{size}px 'Segoe UI Emoji'}}</style></head><body><div>{cells}</div></body></html>",
        size * 3 / 4
    );
    let mut doc = HtmlDocument::from_html(&html, DocumentConfig::default());
    doc.set_viewport(Viewport::new(w, h, 1., ColorScheme::Light));
    doc.resolve(0.);
    let mut pixels = Vec::new();
    let doc = &mut *doc;
    VelloCpuImageRenderer::new(w, h).render_to_vec(|scene| blitz_paint::paint_scene(scene, doc, 1., w, h, 0, 0), &mut pixels);
    let line = size as usize * 4;
    (0..emojis.len() as u32)
        .map(|i| {
            let start = ((i / COLUMNS * size * w + i % COLUMNS * size) * 4) as usize;
            let mut cell = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
            for (y, row) in cell.make_mut_bytes().chunks_exact_mut(line).enumerate() {
                let from = start + y * w as usize * 4;
                row.copy_from_slice(&pixels[from..from + line]);
            }
            Image::from_rgba8(cell)
        })
        .collect()
}

/// The DOM nodes standing for one top-level block of the note.
struct Top {
    /// One for an editable block; a read-only one can have several, or none.
    nodes: Vec<NodeId>,
    /// Whether the old editor would add an empty line if this were the last block.
    needs_trailing: bool,
}

/// What a point of the view belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Text(Place),
    /// (inline root, byte offset) inside a read-only block.
    ReadOnly(NodeId, usize),
    /// The empty line shown below the note, which is not part of it.
    Trailing,
}

/// Something inside a block that reacts to a click.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    CheckBox,
    ToggleIcon,
    Language,
}

/// A caret position: byte offset in a block's text, and whether it belongs to the end of the
/// line before a soft wrap rather than to the start of the one after. A rule or picture is one
/// position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub block: BlockId,
    pub offset: usize,
    pub upstream: bool,
}

/// What is marked in the text of which block.
pub type Notes = HashMap<BlockId, Vec<Note>>;

pub struct BlitzView {
    doc: HtmlDocument,
    /// The `.tiptap` element.
    root: NodeId,
    /// The blocks as shown, and their nodes.
    shown: Nodes,
    tops: Vec<Top>,
    notes: Notes,
    /// The element of every editable block, at any depth.
    elements: HashMap<BlockId, NodeId>,
    /// The rule or picture shown as selected.
    marked: Option<BlockId>,
    /// How wide the cells of tables have to be and would like to be.
    natural: HashMap<BlockId, (Arc<Block>, Option<(f32, f32)>)>,
    /// Other widths for the columns of a table, while one is dragged.
    sized: Option<(BlockId, Vec<u32>)>,

    /// The element under the pointer that looks different there.
    hovered: Option<NodeId>,
    trailing: Option<NodeId>,
    /// Style and layout are behind the DOM.
    stale: bool,

    failed_images: Arc<Mutex<Vec<String>>>,
    delivered_images: Arc<Mutex<Vec<String>>>,
    /// Every image that could not be shown; Blitz does not ask for one twice.
    bad_images: HashSet<String>,
    /// Pictures were added since the page was last looked through for bad ones.
    new_pictures: bool,
    renderer: Option<(VelloCpuImageRenderer, u32, u32)>,
    /// Marked areas behind the text, in the document, and how dark they are.
    marks: (Vec<Area>, f32),
    /// The last frame, shared with Slint.
    frame: Option<SharedPixelBuffer<Rgba8Pixel>>,
    /// The editor pane (`.editor-scroll`) in logical px; the document gets this minus the
    /// vertical scrollbar while it overflows.
    width: f32,
    height: f32,
    scale: f32,
    /// The window's scale, which the pane's scrollbar keeps when the note is zoomed.
    bar_scale: f32,
    css_height: f32,
    /// Whether the pane shows its vertical scrollbar (content taller than the pane).
    bar: bool,
    /// Whether there is no pane at all.
    paper: bool,
    /// The scrollbar part under the pointer and the one being pressed (painted active).
    bar_hover: Option<BarHit>,
    bar_pressed: Option<BarHit>,
    scroll_y: f32,
    started: Instant,
}

/// What notes look like.
pub fn styles() -> String {
    format!("{EDITOR_CSS}\n{HOST_CSS}")
}

/// `body` must already be in Tiptap DOM shape (see tiptap_dom.rs): no whitespace text between
/// blocks, since `.tiptap` is `white-space: pre-wrap` like ProseMirror.
fn page(body: &str, css: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>{EDITOR_CSS}\n{HOST_CSS}\n{css}</style></head>\
         <body><div class=\"editor-scroll\"><div class=\"editor-content-col-wrapper\">\
         <div class=\"editor-content-col\" role=\"presentation\"><div role=\"textbox\" class=\"tiptap ProseMirror\" contenteditable=\"true\">{body}</div>\
         </div></div></div></body></html>"
    )
}

impl BlitzView {
    /// `images_dir` is the workspace's managed Images folder (`<RootDir>\MDNote\Images`).
    pub fn new(blocks: &[Arc<Block>], images_dir: Option<std::path::PathBuf>) -> Self {
        Self::with(blocks, images_dir, None)
    }

    /// A view that is as long as the note and never scrolls, with further rules for its looks.
    pub fn for_paper(blocks: &[Arc<Block>], images_dir: Option<std::path::PathBuf>, css: &str) -> Self {
        Self::with(blocks, images_dir, Some(css))
    }

    pub fn document(&mut self) -> &mut blitz_dom::BaseDocument {
        &mut self.doc
    }

    /// Waits until the pictures are there, or known not to be.
    pub fn await_pictures(&mut self, limit: std::time::Duration) {
        let end = Instant::now() + limit;
        loop {
            self.stale = true;
            self.layout();
            let waiting = self.doc.query_selector_all("img").unwrap_or_default().into_iter().any(|id| {
                let Some(node) = self.doc.get_node(id) else { return false };
                let url = node.attr(LocalName::from("src")).and_then(|src| url::Url::parse(src).ok());
                url.is_some_and(|url| !self.bad_images.contains(url.as_str()))
                    && node
                        .element_data()
                        .is_some_and(|e| matches!(e.image_data(), None | Some(blitz_dom::node::ImageData::None)))
            });
            if !waiting || Instant::now() > end {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// How far to the right the tables reach.
    pub fn widest_table(&self) -> f32 {
        let tables = self.doc.query_selector_all("table").unwrap_or_default();
        tables.into_iter().map(|id| self.extent(id, false).1).fold(0., f32::max)
    }

    fn with(blocks: &[Arc<Block>], images_dir: Option<std::path::PathBuf>, paper: Option<&str>) -> Self {
        let parts: Vec<(String, usize)> = blocks.iter().map(|b| b.html()).collect();
        let body: String = parts.iter().map(|p| p.0.as_str()).collect();
        let shell = Arc::new(RedrawShell::default());
        let images = ImageLoader::new(images_dir, shell.clone());
        let failed = images.failed.clone();
        let delivered = images.delivered.clone();
        let config = DocumentConfig {
            net_provider: Some(images),
            shell_provider: Some(shell),
            // Without it `set_inner_html` silently empties the element.
            html_parser_provider: Some(Arc::new(blitz_html::HtmlProvider)),
            media_type: paper.map(|_| blitz_dom::MediaType::print()),
            font_ctx: Some(FONTS.with(Clone::clone)),
            ..DocumentConfig::default()
        };
        let doc = HtmlDocument::from_html(&page(&body, paper.unwrap_or_default()), config);
        let root = doc.query_selector(".tiptap").ok().flatten().expect("the page has .tiptap");
        let mut view = Self {
            doc,
            root,
            shown: Vec::new(),
            tops: Vec::new(),
            notes: Notes::new(),
            elements: HashMap::new(),
            marked: None,
            sized: None,
            natural: HashMap::new(),

            hovered: None,
            trailing: None,
            stale: true,

            failed_images: failed,
            delivered_images: delivered,
            bad_images: HashSet::new(),
            new_pictures: false,
            renderer: None,
            marks: Default::default(),
            frame: None,
            width: 0.,
            height: 0.,
            scale: 1.,
            bar_scale: 1.,
            paper: paper.is_some(),
            css_height: 0.,
            bar: false,
            bar_hover: None,
            bar_pressed: None,
            // Debug aid for checking later sections without driving the mouse wheel.
            scroll_y: std::env::var("MDNOTE_BLITZ_SCROLL")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.),
            started: Instant::now(),
        };
        let children = view.children(root);
        if children.len() == parts.iter().map(|p| p.1).sum::<usize>() {
            let mut children = children.into_iter();
            for (block, (html, count)) in blocks.iter().zip(&parts) {
                let nodes = children.by_ref().take(*count).collect();
                let top = view.adopt(block, html, nodes);
                view.tops.push(top);
            }
            view.shown = blocks.to_vec();
            view.fit_trailing();
        } else {
            // The parser rearranged something: build block by block and see what each makes.
            view.doc.mutate().remove_and_drop_all_children(root);
            view.show(blocks, Notes::new());
        }
        view
    }

    fn children(&self, node: NodeId) -> Vec<NodeId> {
        self.doc.get_node(node).map(|n| n.children.to_vec()).unwrap_or_default()
    }

    /// The element that holds the blocks inside `block`.
    fn holder(&self, block: &Block, node: NodeId) -> NodeId {
        if matches!(block.kind, Kind::Task(_)) {
            // <li><label/><div>
            return self.children(node).get(1).copied().unwrap_or(node);
        }
        if matches!(block.kind, Kind::Table { .. }) {
            // <div><table><colgroup/><tbody>
            let table = self.children(node).first().copied().unwrap_or(node);
            return self.children(table).get(1).copied().unwrap_or(node);
        }
        node
    }

    /// The element whose content is `Block::inner_html`.
    fn text_element(&self, block: &Block, node: NodeId) -> NodeId {
        let child = |node, i: usize| self.children(node).get(i).copied().unwrap_or(node);
        match block.kind {
            Kind::Summary => child(node, 1),
            // <div><pre><code>
            Kind::Code(_) => child(child(node, 0), 0),
            _ => node,
        }
    }

    fn register(&mut self, block: &Block, node: NodeId) {
        self.elements.insert(block.id, node);
        if !block.children.is_empty() {
            let nodes = self.children(self.holder(block, node));
            debug_assert_eq!(nodes.len(), block.children.len());
            for (child, node) in block.children.iter().zip(nodes) {
                self.register(child, node);
            }
        }
    }

    fn unregister(&mut self, block: &Block, node: NodeId) {
        // Unless the block has already been built again somewhere else.
        if self.elements.get(&block.id) == Some(&node) {
            self.elements.remove(&block.id);
        }
        if !block.children.is_empty() {
            let nodes = self.children(self.holder(block, node));
            for (child, node) in block.children.iter().zip(nodes) {
                self.unregister(child, node);
            }
        }
    }

    fn adopt(&mut self, block: &Block, html: &str, nodes: Vec<NodeId>) -> Top {
        if let (true, Some(node)) = (block.editable(), nodes.first()) {
            self.register(block, *node);
        }
        Top { nodes, needs_trailing: tiptap_dom::needs_trailing(html) }
    }

    /// Creates the nodes of `block` in `parent`, in front of `before`.
    fn build(&mut self, parent: NodeId, block: &Block, before: Option<NodeId>) -> Top {
        let (html, _) = block.html();
        let nodes = self.create(&html);
        let mut mutator = self.doc.mutate();
        match before {
            Some(anchor) => mutator.insert_nodes_before(anchor, &nodes),
            None => mutator.append_children(parent, &nodes),
        }
        drop(mutator);
        let top = self.adopt(block, &html, nodes);
        if !self.notes.is_empty() {
            for leaf in leaves_of(block).into_iter().filter(|b| b.kind.is_text()) {
                self.annotate(leaf);
            }
        }
        self.new_pictures |= html.contains("<figure");

        if self.marked.is_some_and(|id| leaves_of(block).iter().any(|b| b.id == id)) {
            self.marked = None;
        }
        top
    }

    /// Shows the notes of a text block that is shown without.
    fn annotate(&mut self, leaf: &Block) {
        if let Some((notes, node)) = self.notes.get(&leaf.id).zip(self.elements.get(&leaf.id)) {
            let (target, html) = (self.text_element(leaf, *node), leaf.inner_html(notes));
            self.doc.mutate().set_inner_html(target, &html);
        }
    }

    fn discard(&mut self, block: &Block, top: Top) {
        if let (true, Some(node)) = (block.editable(), top.nodes.first()) {
            self.unregister(block, *node);
        }
        let mut mutator = self.doc.mutate();
        for node in top.nodes {
            mutator.remove_and_drop_node(node);
        }
    }

    /// Parses `html` into detached nodes.
    fn create(&mut self, html: &str) -> Vec<NodeId> {
        let mut mutator = self.doc.mutate();
        let holder = mutator.create_element(QualName::new(None, ns!(html), local_name!("div")), Vec::new());
        mutator.set_inner_html(holder, html);
        let nodes = mutator.child_ids(holder).to_vec();
        for node in &nodes {
            mutator.remove_node(*node);
        }
        mutator.remove_and_drop_node(holder);
        nodes
    }

    /// Shows `blocks`, changing only what differs from what is shown now. The selection has to
    /// be set again afterwards.
    pub fn show(&mut self, blocks: &[Arc<Block>], notes: Notes) {
        let old = std::mem::replace(&mut self.shown, blocks.to_vec());
        let same = old.len() == blocks.len() && old.iter().zip(blocks).all(|(a, b)| Arc::ptr_eq(a, b));
        if same && self.notes == notes {
            return;
        }
        self.stale = true;
        let before = std::mem::replace(&mut self.notes, notes);
        if !same {
            let tops = std::mem::take(&mut self.tops);
            self.tops = self.sync(self.root, &old, tops, blocks, self.trailing);
            self.fit_trailing();
        }
        // Blocks that did not change themselves.
        let gone = before.keys().filter(|id| !self.notes.contains_key(id)).copied().collect::<Vec<_>>();
        let new = self.notes.iter().filter(|(id, n)| before.get(id) != Some(n)).map(|(id, _)| *id).collect::<Vec<_>>();
        for id in gone.into_iter().chain(new) {
            let Some(leaf) = find(blocks, id).map(|path| at(blocks, &path).clone()) else { continue };
            let Some(node) = self.elements.get(&id).copied().filter(|_| leaf.kind.is_text()) else { continue };
            let html = leaf.inner_html(self.notes.get(&id).map_or(&[], Vec::as_slice));
            let target = self.text_element(&leaf, node);
            self.doc.mutate().set_inner_html(target, &html);
        }
    }

    /// Shows `notes` on the blocks that are shown now.
    pub fn show_notes(&mut self, notes: Notes) {
        let blocks = self.shown.clone();
        self.show(&blocks, notes);
    }

    /// Turns the nodes of `old` into those of `new`; `after` is the node that follows them all.
    fn sync(
        &mut self,
        parent: NodeId,
        old: &[Arc<Block>],
        tops: Vec<Top>,
        new: &[Arc<Block>],
        after: Option<NodeId>,
    ) -> Vec<Top> {
        let start = old.iter().zip(new).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
        let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
        let mut result = tops;
        let tail = result.split_off(old.len() - end);
        let after = tail.iter().find_map(|t| t.nodes.first()).copied().or(after);
        let changed = result.split_off(start);
        let mut middle: VecDeque<(&Arc<Block>, Top)> = old[start..old.len() - end].iter().zip(changed).collect();
        for block in &new[start..new.len() - end] {
            if let Some(i) = middle.iter().position(|(b, _)| b.id == block.id) {
                for (block, top) in middle.drain(..i).collect::<Vec<_>>() {
                    self.discard(block, top);
                }
                let (was, top) = middle.pop_front().unwrap();
                result.push(self.update(parent, was, top, block));
            } else {
                let before = middle.iter().find_map(|(_, t)| t.nodes.first()).copied().or(after);
                result.push(self.build(parent, block, before));
            }
        }
        for (block, top) in middle {
            self.discard(block, top);
        }
        result.extend(tail);
        result
    }

    /// Turns the nodes of `old` into those of `new`, a later state of the same block.
    fn update(&mut self, parent: NodeId, old: &Block, top: Top, new: &Block) -> Top {
        let Some(node) = top.nodes.first().copied().filter(|_| new.editable() && old.editable()) else {
            return top;
        };
        if let (Kind::Image(old), Kind::Image(new)) = (&old.kind, &new.kind)
            && (&old.src, &old.alt) == (&new.src, &new.alt) {
                self.resize_picture(node, new.centered, new.width);
                return top;
            }
        // The column widths of a table are written in front of its rows.
        let table = matches!(new.kind, Kind::Table { .. });
        let columns = table && old.frame().0 != new.frame().0;
        // Blitz puts a table's cells on their grid when it first sees the table.
        fn same_grid(a: &Block, b: &Block) -> bool {
            let mut both = a.children.iter().zip(&b.children);
            a.children.len() == b.children.len()
                && both.all(|(a, b)| Arc::ptr_eq(a, b) || (a.id == b.id && (a.kind == b.kind) && same_cells(a, b)))
        }
        fn same_cells(a: &Block, b: &Block) -> bool {
            let mut both = a.children.iter().zip(&b.children);
            a.children.len() == b.children.len() && both.all(|(a, b)| a.id == b.id && a.kind == b.kind)
        }
        if old.kind != new.kind || columns || (table && !same_grid(old, new)) {
            let built = self.build(parent, new, Some(node));
            let scroll = self.doc.get_node(node).map(|n| *n.scroll_offset());
            if let Some((scroll, new)) = scroll.zip(built.nodes.first()).filter(|_| table)
                && let Some(new) = self.doc.get_node_mut(*new)
            {
                *new.scroll_offset_mut() = scroll;
            }
            self.discard(old, top);
            return built;
        }
        self.elements.insert(new.id, node);
        if new.kind.is_text() {
            let target = self.text_element(new, node);
            let html = new.inner_html(self.notes.get(&new.id).map_or(&[], Vec::as_slice));
            self.doc.mutate().set_inner_html(target, &html);
        } else if new.kind.container() {
            let holder = self.holder(old, node);
            let tops = self.children(holder).into_iter().map(|n| Top { nodes: vec![n], needs_trailing: false }).collect();
            self.sync(holder, &old.children, tops, &new.children, None);
        }
        top
    }

    /// Changes how a picture is placed without loading it again.
    pub fn resize_picture(&mut self, figure: NodeId, centered: bool, width: f64) {
        let Some(frame) = self.children(figure).first().copied() else { return };
        let name = |name: &str| QualName::new(None, ns!(), LocalName::from(name));
        let scaled = width != 100.;
        let mut mutator = self.doc.mutate();
        for (node, key, value) in [
            (figure, "data-centered", centered.then(|| "true".to_owned())),
            (figure, "data-width-percent", scaled.then(|| width.to_string())),
            (frame, "style", scaled.then(|| format!("width: {width}%;"))),
        ] {
            match value {
                Some(value) => mutator.set_attribute(node, name(key), &value),
                None => mutator.clear_attribute(node, name(key)),
            }
        }
        drop(mutator);
        self.stale = true;
    }

    /// Shows a rule or picture as selected, or none.
    pub fn mark(&mut self, block: Option<BlockId>) {
        if self.marked == block {
            return;
        }
        let old = std::mem::replace(&mut self.marked, block);
        for (id, class) in [(old, ""), (block, " ProseMirror-selectednode")] {
            let Some((id, node)) = id.and_then(|id| Some((id, *self.elements.get(&id)?))) else { continue };
            let picture = self.block(id).is_some_and(|b| matches!(b.kind, Kind::Image(_)));
            let class = format!("{}{class}", if picture { "mdnote-image" } else { "" });
            let name = QualName::new(None, ns!(), LocalName::from("class"));
            self.doc.mutate().set_attribute(node, name, class.trim());
            self.stale = true;
        }
    }

    /// Size and weight of a block's text.
    pub fn font(&mut self, id: BlockId) -> Option<(f32, f32)> {
        self.layout();
        let styles = self.doc.get_node(*self.elements.get(&id)?)?.primary_styles()?;
        Some((styles.clone_font_size().used_size().px(), styles.clone_font_weight().value()))
    }

    /// Follows the pointer (`None`: it left) for what looks different under it. Returns whether
    /// that changed.
    pub fn hover(&mut self, at: Option<(f32, f32)>) -> bool {
        self.layout();
        let mut id = at.and_then(|(x, y)| self.doc.hit(x, y + self.scroll_y)).map(|h| h.node_id);
        while let Some(node) = id.and_then(|id| self.doc.get_node(id)) {
            let class = node.attr(local_name!("class")).unwrap_or("");
            if class.split(' ').any(|c| ["link-chip", "toggle-icon", "mdnote-image"].contains(&c)) {
                break;
            }
            id = node.parent;
        }
        if id == self.hovered {
            return false;
        }
        self.hovered = id;
        match at.filter(|_| id.is_some()) {
            Some((x, y)) => self.doc.set_hover_to(x, y + self.scroll_y),
            None => self.doc.clear_hover(),
        };
        self.stale = true;
        true
    }

    fn block(&self, id: BlockId) -> Option<&Block> {
        find(&self.shown, id).map(|path| at(&self.shown, &path))
    }

    /// Shows or removes the empty line the old editor keeps below a non-paragraph.
    fn fit_trailing(&mut self) {
        let wanted = self.tops.iter().rev().find(|e| !e.nodes.is_empty()).is_none_or(|e| e.needs_trailing);
        match self.trailing {
            Some(node) if !wanted => {
                self.doc.mutate().remove_and_drop_node(node);
                self.trailing = None;
            }
            None if wanted => {
                let nodes = self.create(&format!("<p>{}</p>", tiptap_dom::TRAILING_BREAK));
                self.doc.mutate().append_children(self.root, &nodes);
                self.trailing = nodes.first().copied();
            }
            _ => {}
        }
    }

    /// Whether something in the page is still on its way (the fades of 0.12 s), so that another
    /// frame has to follow.
    pub fn moving(&mut self) -> bool {
        self.stale |= self.doc.is_animating();
        self.stale
    }

    /// Brings style, layout and the scroll range up to date with the DOM.
    pub fn layout(&mut self) {
        if !std::mem::take(&mut self.stale) || self.width == 0. {
            return;
        }
        // Only what has come by now is certain to be in the page afterwards.
        let delivered = std::mem::take(&mut *self.delivered_images.lock().unwrap());
        self.doc.resolve(self.started.elapsed().as_secs_f64());
        // Both, not only the first that applies.
        if self.mark_invalid_images(delivered) | self.widen_tables() {
            self.doc.resolve(self.started.elapsed().as_secs_f64());
        }
        if self.fit_scrollbar() && self.widen_tables() {
            self.doc.resolve(self.started.elapsed().as_secs_f64());
        }
        self.scroll_by(0.);
    }

    /// How wide a cell with its padding and one line has to be and would like to be; `None` if
    /// there is more in it than text.
    fn cell_width(&self, cell: &Block) -> Option<(f32, f32)> {
        let node = *self.elements.get(&cell.id)?;
        let padding = self.doc.get_node(node)?.final_layout().padding.right;
        let left = self.extent(node, false).0;
        let mut widest = (0f32, 0f32);
        for leaf in leaves(&cell.children).into_iter().filter(|l| l.kind != Kind::Rule) {
            let (text, x, _) = self.text_of(leaf).filter(|_| !matches!(leaf.kind, Kind::Code(_)))?;
            let (wanted, scale) = (text.layout.calculate_content_widths(), text.layout.scale());
            widest.0 = widest.0.max(x - left + wanted.min.ceil() / scale);
            widest.1 = widest.1.max(x - left + wanted.max.ceil() / scale);
        }
        let whole = |width: f32| ((width + padding + 1.) * self.scale).ceil() / self.scale;
        Some((whole(widest.0).max(CELL), whole(widest.1).max(CELL)))
    }

    /// The columns of a table as wide as set, or else as what is in them.
    fn natural_columns(&mut self, table: &Block, set: &[Option<u32>]) -> Option<Vec<f32>> {
        let map = Map::new(&crate::tables::grid(table));
        let index = matches!(table.kind, Kind::Table { index: true, .. });
        let mut widths: Vec<f32> = set.iter().map(|w| w.map_or(0., |w| w as f32)).collect();
        let mut spans = Vec::new();
        for (y, row) in table.children.iter().enumerate() {
            for (i, cell) in row.children.iter().enumerate() {
                let known = self.natural.get(&cell.id).filter(|(of, _)| Arc::ptr_eq(of, cell)).map(|k| k.1);
                let width = known.unwrap_or_else(|| {
                    let width = self.cell_width(cell);
                    self.natural.insert(cell.id, (cell.clone(), width));
                    width
                })?;
                let rect = map.find_cell((y, i))?;
                let (at, span) = (rect.left, rect.right - rect.left);
                match span {
                    // The generated one has its own rule.
                    1 if index && at == 0 => widths[0] = widths[0].max(40.),
                    1 if set.get(at)?.is_none() => widths[at] = widths[at].max(width.1),
                    1 => widths[at] = widths[at].max(width.0),
                    _ => spans.push((at..rect.right, width.1)),
                }
            }
        }
        // What a cell over several columns still lacks, they share.
        for (span, width) in spans {
            let free: Vec<usize> = span.clone().filter(|x| set.get(*x) == Some(&None)).collect();
            let lacks = width - widths.get(span)?.iter().sum::<f32>();
            for x in free.iter().filter(|_| lacks > 0.) {
                widths[*x] += (lacks / free.len() as f32 * self.scale).ceil() / self.scale;
            }
        }
        Some(widths)
    }

    /// Tables wider than the text column use the whole pane, ones with set columns at least that
    /// column, and others what is in them; returns whether one changed. The old rules
    /// (.wide-table-wrapper and the tables' min-width) mix percentages with the width of the
    /// pane, which Blitz keeps dangling pointers for, and it would squeeze the others into the
    /// text column, so the numbers are put in here.
    fn widen_tables(&mut self) -> bool {
        fn collect(blocks: &[Arc<Block>], out: &mut Vec<Arc<Block>>) {
            for block in blocks {
                match block.kind {
                    Kind::Table { .. } => out.push(block.clone()),
                    _ => collect(&block.children, out),
                }
            }
        }
        let mut tables = Vec::new();
        collect(&self.shown, &mut tables);
        let pane = self.width();
        let mut styles: Vec<(NodeId, String)> = Vec::new();
        for block in tables {
            let id = block.id;
            let Some(wrapper) = self.elements.get(&id).copied() else { continue };
            let Some(table) = self.children(wrapper).first().copied() else { continue };
            let Some(holder) = self.doc.get_node(wrapper).and_then(|n| self.doc.get_node(n.parent?)) else { continue };
            let (layout, (from, to)) = (holder.final_layout(), self.extent(holder.id, false));
            let from = from + layout.padding.left + layout.border.left;
            let room = to - layout.padding.right - layout.border.right - from;
            let live = self.sized.as_ref().filter(|s| s.0 == id).map(|s| s.1.iter().map(|w| Some(*w)).collect());
            let set: Vec<Option<u32>> = live.unwrap_or_else(|| crate::tables::columns(&block));
            let mut width = self.extent(table, false);
            let known: Option<Vec<f32>> = set.iter().map(|w| w.map(|w| w as f32)).collect();
            let full = known.is_some();
            let columns = self.natural_columns(&block, &set).or(known);
            if let Some(mut widths) = columns.filter(|w| !w.is_empty()) {
                let stretch = (room - 1.) / widths.iter().sum::<f32>();
                if full && stretch > 1. {
                    widths.iter_mut().for_each(|w| *w *= stretch);
                }
                width = (0., widths.iter().sum::<f32>() + 1.);
                styles.push((table, format!("width: {}px;", width.1)));
                let columns = self.children(table).first().map(|group| self.children(*group)).unwrap_or_default();
                // The lines are counted apart from the columns, as in `table_open`.
                styles.extend(columns.into_iter().zip(widths.iter().map(|w| format!("width: {}px;", w - 1.))));
            }
            let wide = width.1 - width.0 > 1000.;
            // The old width counted the pane's scrollbar in: half of that stands out at each side.
            let bar = blitz_paint::scrollbar_thickness_px(self.bar_scale as f64) as f32 / self.scale;
            let out = if self.bar { bar / 2. } else { 0. };
            let (broad, inset) = (pane + 2. * out, from + out);
            let style = format!(
                "width: {broad}px; max-width: {broad}px; margin-left: {}px; margin-right: 0px; \
                 padding-left: {inset}px; padding-right: 36px; box-sizing: border-box;",
                -inset
            );
            styles.push((wrapper, if wide { style } else { String::new() }));
        }
        let now = |node| self.doc.get_node(node).and_then(|n| n.attr(local_name!("style"))).unwrap_or("");
        styles.retain(|(node, style)| now(*node) != style);
        let name = QualName::new(None, ns!(), LocalName::from("style"));
        let mut mutator = self.doc.mutate();
        for (node, style) in &styles {
            mutator.set_attribute(*node, name.clone(), style);
        }
        !styles.is_empty()
    }

    /// The picture at view coordinates, and whether the point is on what is shown of it.
    pub fn picture_at(&mut self, x: f32, y: f32) -> Option<(BlockId, bool)> {
        self.layout();
        let mut id = self.doc.hit(x, y + self.scroll_y)?.node_id;
        let mut on = false;
        loop {
            let node = self.doc.get_node(id)?;
            on |= node.data.is_element_with_tag_name(&local_name!("img")) || node.attr(LocalName::from("data-role")) == Some("missing");
            if node.attr(local_name!("class")).is_some_and(|c| c.split(' ').any(|c| c == "mdnote-image")) {
                let (block, _) = self.elements.iter().find(|(_, n)| **n == id)?;
                return Some((*block, on));
            }
            id = node.parent?;
        }
    }

    /// The frame of a picture.
    pub fn picture_area(&mut self, id: BlockId) -> Option<Area> {
        self.layout();
        self.block(id).filter(|b| matches!(b.kind, Kind::Image(_)))?;
        let frame = self.children(*self.elements.get(&id)?).first().copied()?;
        Some(self.element_area(frame))
    }

    pub fn size_picture(&mut self, id: BlockId, centered: bool, width: f64) {
        if let Some(figure) = self.elements.get(&id).copied() {
            self.resize_picture(figure, centered, width);
        }
    }

    /// Something was loaded for the page.
    pub fn invalidate(&mut self) {
        self.stale = true;
    }

    /// Document-space (x, y, width, height) of every block, at any depth.
    pub fn boxes(&mut self) -> Vec<[f64; 4]> {
        self.layout();
        fn collect(view: &BlitzView, blocks: &[Arc<Block>], out: &mut Vec<NodeId>) {
            for block in blocks {
                out.extend(view.elements.get(&block.id));
                collect(view, &block.children, out);
            }
        }
        let mut nodes: Vec<NodeId> = self.tops.iter().flat_map(|t| &t.nodes).chain(&self.trailing).copied().collect();
        collect(self, &self.shown, &mut nodes);
        nodes
            .iter()
            .filter_map(|id| self.doc.get_client_bounding_rect(*id))
            .map(|r| [r.x, r.y + self.scroll_y as f64, r.width, r.height])
            .collect()
    }

    /// The pane in device pixels (the rendered frame).
    fn physical(&self) -> (u32, u32) {
        (
            (self.width * self.scale).round().max(1.) as u32,
            (self.height * self.scale).round().max(1.) as u32,
        )
    }

    fn bar_px(&self) -> u32 {
        if self.bar { blitz_paint::scrollbar_thickness_px(self.bar_scale as f64) } else { 0 }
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
        let wanted = !self.paper && self.content_height() > self.height + 0.01;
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
        self.css_height = height;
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

    #[cfg(test)]
    pub fn set_viewport(&mut self, width: f32, height: f32, scale: f32) {
        self.set_zoomed_viewport(width, height, scale, 1.);
    }

    /// A pane of `width` x `height` logical px. All other coordinates of this view are those
    /// divided by `zoom`.
    pub fn set_zoomed_viewport(&mut self, width: f32, height: f32, scale: f32, zoom: f32) {
        let (width, height, bar_scale, scale) = (width / zoom, height / zoom, scale, scale * zoom);
        if (self.width, self.height, self.scale, self.bar_scale) == (width, height, scale, bar_scale) {
            return;
        }
        (self.width, self.height, self.scale, self.bar_scale) = (width, height, scale, bar_scale);
        self.apply_viewport();
        // Tables may be as wide as the pane.
        self.stale = true;
        self.layout();
    }

    /// Takes over the size and scroll position of the view this one replaces.
    pub fn replaces(&mut self, old: &BlitzView) {
        self.set_zoomed_viewport(old.width * old.scale / old.bar_scale, old.height * old.scale / old.bar_scale, old.bar_scale, old.scale / old.bar_scale);
        self.set_css_viewport_height(old.css_height);
        self.scroll_by(old.scroll_y);
    }

    /// Whether some pictures could not be shown.
    pub fn misses_images(&self) -> bool {
        !self.bad_images.is_empty()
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
                let scale = self.bar_scale as f64;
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
    fn mark_invalid_images(&mut self, delivered: Vec<String>) -> bool {
        let failed = std::mem::take(&mut *self.failed_images.lock().unwrap());
        // Delivered bodies have been processed by the preceding resolve; no image = decode error.
        if failed.is_empty() && delivered.is_empty() && !std::mem::take(&mut self.new_pictures) {
            return false;
        }
        self.bad_images.extend(failed);
        let images = self
            .doc
            .query_selector_all("figure.mdnote-image img")
            .unwrap_or_default();
        let mut targets: Vec<NodeId> = Vec::new();
        for id in images {
            let Some(node) = self.doc.get_node(id) else { continue };
            let Some(url) = node.attr(LocalName::from("src")).and_then(|src| url::Url::parse(src).ok()) else {
                continue;
            };
            if delivered.iter().any(|d| *d == url.as_str())
                && node.element_data().is_some_and(|e| e.image_data().is_none())
            {
                self.bad_images.insert(url.as_str().to_owned());
            }
            // img -> span.mdnote-image-frame -> figure
            let figure = node.parent.and_then(|f| self.doc.get_node(f)?.parent).and_then(|f| self.doc.get_node(f));
            if let Some(figure) = figure.filter(|_| self.bad_images.contains(url.as_str()))
                && figure.attr(LocalName::from("data-invalid")).is_none() {
                    targets.push(figure.id);
                }
        }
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
        let mut buffer = vec![0; w as usize * h as usize * 4];
        let doc = &mut *self.doc;
        crate::cleartype::draw(&mut renderer, (w, h), &mut buffer, |scene| {
            paint(scene, doc, scale as f64, (w, h), (&[], 0., 0.))
        });
        let _ = std::fs::write(format!("{path}.{w}x{h}.rgba"), &buffer);
        self.height = height;
        self.apply_viewport();
        self.scroll_y = scroll;
        self.scroll_by(0.);
    }

    /// Marks areas (view coordinates) behind the text; returns whether that is a change.
    pub fn set_marks(&mut self, mut areas: Vec<Area>, strength: f32) -> bool {
        areas.iter_mut().for_each(|a| a.y += self.scroll_y);
        let near = |a: &Area, b: &Area| {
            [(a.x, b.x), (a.y, b.y), (a.width, b.width), (a.height, b.height)].iter().all(|(a, b)| (a - b).abs() < 0.05)
        };
        let old = &self.marks.0;
        if areas.len() == old.len() && (areas.is_empty() || strength == self.marks.1) && areas.iter().zip(old).all(|(a, b)| near(a, b)) {
            return false;
        }
        self.marks = (areas, strength);
        true
    }

    pub fn render(&mut self) -> Image {
        self.layout();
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
        let bar_scale = self.bar_scale as f64;
        let renderer = match &mut self.renderer {
            Some((renderer, rw, rh)) if (*rw, *rh) == (w, h) => renderer,
            slot => &mut slot.insert((VelloCpuImageRenderer::new(w, h), w, h)).0,
        };
        // `render` adds to what is already recorded; without this every frame repaints all
        // earlier ones underneath.
        renderer.reset();
        let marks = (self.marks.0.as_slice(), self.marks.1, self.scroll_y);
        let doc = &mut *self.doc;
        let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
        crate::cleartype::draw(
            renderer,
            (w, h),
            pixels.make_mut_bytes(),
            |scene| {
                paint(scene, doc, scale, (doc_w, h), marks);
                if let Some((rect, visible, extent, offset)) = bar {
                    blitz_paint::paint_vertical_scrollbar(
                        scene, bar_scale, rect, visible, extent, offset, pane_state,
                    );
                }
            },
        );
        self.frame = Some(pixels.clone());
        if let Ok(path) = std::env::var("MDNOTE_BLITZ_DUMP") {
            self.dump_frame(&path);
        }
        Image::from_rgba8(pixels)
    }

    #[cfg(test)]
    pub fn pixels(&mut self) -> Vec<u8> {
        self.render();
        self.frame.as_ref().map(|f| f.as_bytes().to_vec()).unwrap_or_default()
    }

    /// Debug aid: writes the last rendered frame as raw RGBA (`<path>.<w>x<h>.rgba`).
    pub fn dump_frame(&self, path: &str) {
        if let Some(frame) = &self.frame {
            let (w, h) = (frame.width(), frame.height());
            let _ = std::fs::write(format!("{path}.{w}x{h}.rgba"), frame.as_bytes());
        }
    }

    /// The laid-out text of a block and the document position of its first line.
    fn text_of(&self, block: &Block) -> Option<(&TextLayout, f32, f32)> {
        if !block.kind.is_text() {
            return None;
        }
        let outer = *self.elements.get(&block.id)?;
        let mut id = self.text_element(block, outer);
        loop {
            let node = self.doc.get_node(id)?;
            if let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_ref()) {
                let position = node.absolute_position(0., 0.);
                let layout = node.final_layout();
                return Some((
                    text,
                    position.x + layout.padding.left + layout.border.left,
                    position.y + layout.padding.top + layout.border.top + text.block_offset,
                ));
            }
            // The content of <code> is laid out by <pre>.
            if id == outer {
                return None;
            }
            id = node.parent?;
        }
    }

    fn cursor(&self, text: &TextLayout, place: Place) -> Cursor {
        let affinity = if place.upstream { Affinity::Upstream } else { Affinity::Downstream };
        Cursor::from_byte_index(&text.layout, place.offset.min(text.text.len()), affinity)
    }

    /// The chips in a text block: where they are in the text, and their elements.
    fn chips(&self, block: &Block) -> Vec<(usize, NodeId)> {
        let mut at = 0;
        let mut offsets = Vec::new();
        for (text, marks) in &block.text.0 {
            if marks.chip.is_some() {
                offsets.extend((0..text.len()).step_by(CHIP.len_utf8()).map(|i| at + i));
            }
            at += text.len();
        }
        if offsets.is_empty() {
            return Vec::new();
        }
        let mut nodes = Vec::new();
        let mut open: Vec<NodeId> = self.elements.get(&block.id).copied().into_iter().collect();
        while let Some(id) = open.pop() {
            let Some(node) = self.doc.get_node(id) else { continue };
            if node.attr(local_name!("class")).is_some_and(|c| c.split(' ').any(|c| c == "link-chip")) {
                nodes.push(id);
            } else {
                open.extend(node.children.iter().rev());
            }
        }
        offsets.into_iter().zip(nodes).collect()
    }

    /// The caret position in a text block nearest to a point relative to its text.
    fn place_at(&self, block: &Block, x: f32, y: f32) -> Option<Place> {
        let (text, left, top) = self.text_of(block)?;
        // The layout knows a chip only as a gap in the text.
        for (offset, node) in self.chips(block) {
            let ((x0, x1), (y0, y1)) = (self.extent(node, false), self.extent(node, true));
            if (x0..x1).contains(&(x + left)) && (y0..y1).contains(&(y + top)) {
                let after = x + left > (x0 + x1) / 2.;
                let offset = offset + if after { CHIP.len_utf8() } else { 0 };
                return Some(Place { block: block.id, offset, upstream: false });
            }
        }
        let scale = text.layout.scale();
        let cursor = Cursor::from_point(&text.layout, x * scale, y * scale);
        // The layout may hold one more line break than the text.
        let len = block.text.len();
        let mut offset = cursor.index().min(len);
        // Next to a chip, the side it is on tells.
        for (at, node) in self.chips(block) {
            let (y0, y1) = self.extent(node, true);
            if (at..=at + CHIP.len_utf8()).contains(&offset) && (y0..y1).contains(&(y + top)) {
                let before = x + left <= self.extent(node, false).0;
                offset = if before { offset.min(at) } else { offset.max(at + CHIP.len_utf8()) };
            }
        }
        let upstream = cursor.affinity() == Affinity::Upstream && offset < len && offset == cursor.index();
        Some(Place { block: block.id, offset, upstream })
    }

    /// The link at view coordinates: its element and the text block it is in.
    pub fn link_at(&mut self, x: f32, y: f32) -> Option<(NodeId, BlockId)> {
        self.layout();
        let mut id = self.doc.hit(x, y + self.scroll_y)?.node_id;
        let mut link = None;
        loop {
            let node = self.doc.get_node(id)?;
            if node.data.is_element_with_tag_name(&local_name!("a")) {
                link = link.or(Some(id));
            }
            if link.is_some()
                && let Some((block, _)) = self.elements.iter().find(|(_, n)| **n == id)
            {
                return link.map(|l| (l, *block));
            }
            id = node.parent?;
        }
    }

    /// What a link's element leads to.
    pub fn target(&self, link: NodeId) -> Option<Target> {
        let node = self.doc.get_node(link)?;
        let get = |name: &str| node.attr(LocalName::from(name)).map(str::to_owned);
        if node.attr(local_name!("class")).is_some_and(|c| c.split(' ').any(|c| c == "link-chip")) {
            let page = get("data-type").as_deref() == Some("page-link");
            return Some(Target::Chip { page, path: get("data-path")?, id: get("data-id") });
        }
        get("href").filter(|h| !h.is_empty() && h != "#").map(Target::Web)
    }

    /// Where an element is, as far as its first line goes for one that wraps.
    pub fn element_area(&self, node: NodeId) -> Area {
        let ((left, right), (top, bottom)) = (self.extent(node, false), self.extent(node, true));
        Area { x: left, y: top - self.scroll_y, width: right - left, height: bottom - top }
    }

    /// The text column.
    pub fn column_area(&mut self) -> Area {
        self.layout();
        self.element_area(self.root)
    }

    /// The whole of a block; a table with the space its scrollbar has.
    pub fn area(&mut self, id: BlockId) -> Option<Area> {
        self.layout();
        if let Some(node) = self.elements.get(&id) {
            return Some(self.element_area(*node));
        }
        let top = &self.tops[self.shown.iter().position(|b| b.id == id)?];
        let areas = top.nodes.iter().map(|n| self.element_area(*n));
        areas.reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            let (right, bottom) = ((a.x + a.width).max(b.x + b.width), (a.y + a.height).max(b.y + b.height));
            Area { x, y, width: right - x, height: bottom - y }
        })
    }

    #[cfg(test)]
    /// The lines of every text block.
    pub fn lines(&mut self) -> Vec<(String, usize)> {
        self.layout();
        let lines = |b: &&Block| Some((b.text.text(), self.text_of(b)?.0.layout.len()));
        self.shown.iter().flat_map(|b| leaves_of(b)).filter_map(|b| lines(&b)).collect()
    }

    /// The table itself, without what is around it.
    pub fn table_area(&mut self, id: BlockId) -> Option<Area> {
        self.layout();
        let table = self.children(*self.elements.get(&id)?).first().copied()?;
        Some(self.element_area(table))
    }

    /// Where the lines of a table are.
    pub fn table_shape(&mut self, id: BlockId) -> Option<TableShape> {
        self.layout();
        let table = self.block(id).filter(|b| matches!(b.kind, Kind::Table { .. }))?;
        let map = Map::new(&crate::tables::grid(table));
        let (mut xs, mut ys) = (vec![f32::NAN; map.width + 1], vec![f32::NAN; map.height + 1]);
        for (y, row) in table.children.iter().enumerate() {
            for (i, cell) in row.children.iter().enumerate() {
                let (Some(rect), Some(node)) = (map.find_cell((y, i)), self.elements.get(&cell.id)) else { continue };
                let area = self.element_area(*node);
                // The line before a cell is not part of it here.
                xs[rect.left] = area.x - 1.;
                ys[rect.top] = area.y - 1.;
                for (edges, at, end) in [(&mut xs, rect.right, area.x + area.width), (&mut ys, rect.bottom, area.y + area.height)] {
                    if edges[at].is_nan() {
                        edges[at] = end;
                    }
                }
            }
        }
        // Lines that are inside merged cells everywhere.
        for edges in [&mut xs, &mut ys] {
            if edges.len() < 2 || edges[0].is_nan() || edges[edges.len() - 1].is_nan() {
                return None;
            }
            for i in 1..edges.len() {
                if edges[i].is_nan() {
                    let next = (i + 1..edges.len()).find(|n| !edges[*n].is_nan())?;
                    edges[i] = edges[i - 1] + (edges[next] - edges[i - 1]) / (next - i + 1) as f32;
                }
            }
        }
        let node = self.doc.get_node(*self.elements.get(&id)?)?;
        let (outer, layout) = (self.element_area(node.id), node.final_layout());
        Some(TableShape {
            xs,
            ys,
            left: outer.x,
            right: outer.x + outer.width - layout.padding.right,
            outer,
            scroll: self.table_scroll(id),
            max_scroll: layout.scroll_width().max(0.),
        })
    }

    /// How wide every cell of a table would like to be, by its place on the grid.
    pub fn cell_widths(&mut self, id: BlockId) -> HashMap<(usize, usize), f64> {
        self.layout();
        let Some(table) = self.block(id) else { return HashMap::new() };
        let map = Map::new(&crate::tables::grid(table));
        let mut widths = HashMap::new();
        for (y, row) in table.children.iter().enumerate() {
            for (i, cell) in row.children.iter().enumerate() {
                let (Some(rect), Some(node)) = (map.find_cell((y, i)), self.elements.get(&cell.id)) else { continue };
                // Pictures and the like stay as they are.
                let width = self.cell_width(cell).map_or_else(|| self.element_area(*node).width, |w| w.1);
                widths.insert((rect.top, rect.left), width.ceil() as f64);
            }
        }
        widths
    }

    /// Shows other widths for the columns of a table, or those it has.
    pub fn size_columns(&mut self, sized: Option<(BlockId, Vec<u32>)>) {
        self.sized = sized;
        self.stale = true;
    }

    pub fn scroll_table(&mut self, id: BlockId, offset: f32) {
        if let Some(node) = self.elements.get(&id).copied() {
            self.scroll_bar_by(BarTarget::Node(node, false), offset - self.table_scroll(id));
        }
    }

    pub fn width(&self) -> f32 {
        self.doc_physical().0 as f32 / self.scale
    }

    /// How far a table is scrolled sideways.
    pub fn table_scroll(&self, id: BlockId) -> f32 {
        let node = self.elements.get(&id).and_then(|n| self.doc.get_node(*n));
        node.map_or(0., |n| n.scroll_offset().x as f32)
    }

    /// The language selector of a code block.
    pub fn language_area(&mut self, id: BlockId) -> Option<Area> {
        self.layout();
        let shell = *self.elements.get(&id)?;
        let select = self.children(shell).into_iter().find(|n| {
            self.doc.get_node(*n).and_then(|n| n.attr(local_name!("class"))) == Some("code-language-select")
        });
        select.map(|node| self.element_area(node))
    }

    /// The line of the row `id` that the handle stands beside: text between hard breaks counts
    /// as one line. `y` chooses it, or else it is the first. (top, height)
    pub fn handle_line(&mut self, id: BlockId, y: Option<f32>) -> Option<(f32, f32)> {
        self.layout();
        let block = self.block(id)?;
        let shown = if block.kind == Kind::Toggle(false) { &block.children[..1] } else { &block.children[..] };
        let leaves: Vec<&Block> = if block.kind.container() {
            visible(shown).into_iter().map(|b| &**b).collect()
        } else {
            vec![block]
        };
        // (top of its first line, height of that, bottom) of every piece; a new line starts one.
        let mut lines: Vec<Vec<(f32, f32, f32)>> = vec![Vec::new()];
        for leaf in &leaves {
            let mut from = 0;
            for (i, part) in leaf.text.text().split('\n').enumerate() {
                if i > 0 {
                    lines.push(Vec::new());
                }
                let to = from + part.len();
                let place = |offset, upstream| Place { block: leaf.id, offset, upstream };
                if leaf.kind.is_text()
                    && let Some((first, last)) = self.bounds(place(from, false)).zip(self.bounds(place(to, to > from)))
                {
                    lines.last_mut().unwrap().push((first.y, first.height, last.y + last.height));
                }
                from = to + 1;
            }
        }
        lines.retain(|l| !l.is_empty());
        let under = |line: &&Vec<(f32, f32, f32)>| line.iter().any(|(top, _, end)| y.is_some_and(|y| (*top..=*end).contains(&y)));
        let below = matches!(block.kind, Kind::Code(_)) && y.zip(lines.last()).is_some_and(|(y, l)| y > l[0].2);
        let line = lines.iter().find(under).or(if below { lines.last() } else { lines.first() });
        if let Some((top, height, _)) = line.map(|l| l[0]) {
            return Some((top, height));
        }
        let area = self.area(id)?;
        let height = area.height.min(24.);
        Some((area.y + (area.height - height) / 2., height))
    }

    /// Left and right end of the text in `span`.
    pub fn text_extent(&mut self, span: &[(BlockId, usize, usize)]) -> Option<(f32, f32)> {
        self.layout();
        let mut ends: Option<(f32, f32)> = None;
        for (id, from, to) in span.iter().filter(|(_, from, to)| from < to) {
            let Some((text, left, _)) = self.block(*id).and_then(|b| self.text_of(b)) else { continue };
            let cursor = |offset: usize| self.cursor(text, Place { block: *id, offset, upstream: false });
            let scale = text.layout.scale();
            for (rect, _) in parley::Selection::new(cursor(*from), cursor(*to)).geometry(&text.layout) {
                let (a, b) = (left + rect.x0 as f32 / scale, left + rect.x1 as f32 / scale);
                ends = Some(ends.map_or((a, b), |(x, y)| (x.min(a), y.max(b))));
            }
        }
        ends
    }

    /// The top-level block or leaf that `hit` would find; `None` inside for the empty line below
    /// the note.
    pub fn leaf_at(&mut self, x: f32, y: f32) -> Option<Option<BlockId>> {
        self.layout();
        self.nearest_leaf(x, y + self.scroll_y).map(|leaf| leaf.map(|b| b.id))
    }

    /// Where an element is along one axis, in document coordinates.
    fn extent(&self, id: NodeId, vertical: bool) -> (f32, f32) {
        self.doc.get_node(id).map_or((0., 0.), |n| {
            // Which leaves out what is scrolled inside the element itself.
            let (position, size, scroll) = (n.absolute_position(0., 0.), n.final_layout().size, n.scroll_offset());
            let (from, size) = if vertical {
                (position.y + scroll.y as f32, size.height)
            } else {
                (position.x + scroll.x as f32, size.width)
            };
            (from, from + size)
        })
    }

    /// Which of `nodes` (in order) is nearest to `at`: the first that ends behind it, unless the
    /// one before is closer.
    fn nearest(&self, nodes: &[NodeId], at: f32, vertical: bool) -> Option<usize> {
        let i = nodes.partition_point(|n| self.extent(*n, vertical).1 <= at).min(nodes.len().checked_sub(1)?);
        let closer = i > 0 && self.extent(nodes[i], vertical).0 - at > at - self.extent(nodes[i - 1], vertical).1;
        Some(if closer { i - 1 } else { i })
    }

    /// The leaf nearest to a point of the document; `None` inside for the line below the note.
    fn nearest_leaf(&self, x: f32, y: f32) -> Option<Option<&Arc<Block>>> {
        let nodes: Vec<(usize, NodeId)> = self
            .tops
            .iter()
            .enumerate()
            .flat_map(|(i, t)| t.nodes.iter().map(move |n| (i, *n)))
            .chain(self.trailing.map(|n| (usize::MAX, n)))
            .collect();
        let at = self.nearest(&nodes.iter().map(|n| n.1).collect::<Vec<_>>(), y, true)?;
        let Some(mut block) = self.shown.get(nodes[at].0) else { return Some(None) };
        while block.kind.container() {
            if let Kind::Table { .. } = block.kind {
                // Cells can span rows, so the row alone does not tell.
                let away = |cell: &&Arc<Block>| {
                    let Some(node) = self.elements.get(&cell.id) else { return f32::MAX };
                    let off = |(from, to): (f32, f32), at: f32| (from - at).max(at - to).max(0.);
                    off(self.extent(*node, false), x).hypot(off(self.extent(*node, true), y))
                };
                let cells = block.children.iter().flat_map(|row| &row.children);
                block = cells.min_by(|a, b| away(a).total_cmp(&away(b)))?;
                continue;
            }
            let shown = if block.kind == Kind::Toggle(false) { 1 } else { block.children.len() };
            let nodes: Vec<NodeId> = block.children[..shown].iter().filter_map(|b| self.elements.get(&b.id)).copied().collect();
            let columns = matches!(block.kind, Kind::Columns(_));
            block = &block.children[self.nearest(&nodes, if columns { x } else { y }, !columns)?];
        }
        Some(Some(block))
    }

    /// What is at view coordinates (logical px), or nearest to them.
    pub fn hit(&mut self, x: f32, y: f32) -> Option<Hit> {
        self.layout();
        let y = y + self.scroll_y;
        let Some(block) = self.nearest_leaf(x, y)? else { return Some(Hit::Trailing) };
        if let Some((_, left, top)) = self.text_of(block) {
            return self.place_at(block, x - left, y - top).map(Hit::Text);
        }
        if block.kind.atom() {
            return Some(Hit::Text(Place { block: block.id, offset: 0, upstream: false }));
        }
        self.doc.find_text_position(x, y).map(|(node, offset)| Hit::ReadOnly(node, offset))
    }

    /// The control at view coordinates, and the block it belongs to.
    pub fn control_at(&mut self, x: f32, y: f32) -> Option<(Control, BlockId)> {
        self.layout();
        let mut id = self.doc.hit(x, y + self.scroll_y)?.node_id;
        let mut control = None;
        loop {
            let node = self.doc.get_node(id)?;
            let class = node.attr(local_name!("class")).unwrap_or("");
            control = control.or(match class {
                "mdnote-checkbox" => Some(Control::CheckBox),
                "toggle-icon" => Some(Control::ToggleIcon),
                "code-language-select" => Some(Control::Language),
                _ => None,
            });
            if let Some(control) = control
                && let Some((block, _)) = self.elements.iter().find(|(_, n)| **n == id) {
                    let kind = &self.block(*block)?.kind;
                    // The icon is inside the title, which belongs to the toggle.
                    if *kind != Kind::Summary {
                        return Some((control, *block));
                    }
                }
            id = node.parent?;
        }
    }

    /// Where a position is, in view coordinates: the caret in a text, or the whole of a rule or
    /// picture.
    fn bounds(&self, place: Place) -> Option<Caret> {
        let block = self.block(place.block)?;
        if let Some((text, left, top)) = self.text_of(block) {
            let scale = text.layout.scale();
            let chip = self.chips(block).into_iter().find(|c| c.0 == place.offset);
            let place = Place { upstream: place.upstream && chip.is_none(), ..place };
            let rect = self.cursor(text, place).geometry(&text.layout, scale);
            return Some(Caret {
                x: chip.map_or(left + rect.x0 as f32 / scale, |(_, node)| self.extent(node, false).0),
                y: top + rect.y0 as f32 / scale - self.scroll_y,
                height: ((rect.y1 - rect.y0) as f32 / scale).max(1.),
            });
        }
        let node = *self.elements.get(&block.id).filter(|_| block.kind.atom())?;
        let (top, bottom) = self.extent(node, true);
        Some(Caret { x: self.extent(node, false).0, y: top - self.scroll_y, height: bottom - top })
    }

    /// Caret rectangle in view coordinates, from the same Parley layout Blitz paints.
    pub fn caret(&mut self, place: Place) -> Option<Caret> {
        self.layout();
        self.block(place.block).filter(|b| b.kind.is_text())?;
        self.bounds(place)
    }

    /// The view x that moving up or down from here aims for.
    pub fn column(&mut self, place: Place) -> Option<f32> {
        self.layout();
        self.bounds(place).map(|c| c.x)
    }

    /// One visual line up or down, aiming at view coordinate `x`; skips read-only blocks.
    pub fn line_move(&mut self, place: Place, up: bool, x: f32) -> Option<Place> {
        self.layout();
        let from = self.bounds(place)?;
        let y = from.y + self.scroll_y;
        let block = self.block(place.block)?;
        let (mut top, mut bottom) = (y, y + from.height);
        if let Some((text, left, start)) = self.text_of(block) {
            let height = text.layout.height() / text.layout.scale();
            let target = y - start + from.height * if up { -0.5 } else { 1.5 };
            if target >= 0. && target < height {
                return self.place_at(block, x - left, target);
            }
            (top, bottom) = (start, start + height);
        }
        // Up and down stay within a column until it ends.
        let mut aside_ids = Vec::new();
        let mut level = &self.shown;
        for i in find(&self.shown, block.id)? {
            let inner = &level[i];
            for (_, other) in level.iter().enumerate().filter(|(j, b)| *j != i && matches!(b.kind, Kind::Column | Kind::Cell(_))) {
                aside_ids.extend(leaves_of(other).iter().map(|b| b.id));
            }
            level = &inner.children;
        }
        // Everything beyond this block, by where it is on the page: columns stand side by side.
        let others = visible(&self.shown).into_iter().filter(|b| b.id != block.id && !aside_ids.contains(&b.id));
        let beyond = others.filter_map(|b| {
            let node = *self.elements.get(&b.id)?;
            let (from, to) = match self.text_of(b) {
                Some((text, _, start)) => (start, start + text.layout.height() / text.layout.scale()),
                None => self.extent(node, true),
            };
            let distance = if up { top - to } else { from - bottom };
            (distance > -2.).then(|| (b, distance, to - from, self.extent(node, false)))
        });
        let all: Vec<_> = beyond.collect();
        let nearest = all.iter().min_by(|a, b| a.1.total_cmp(&b.1))?;
        // Of those side by side with the nearest, the one under the wanted column.
        let limit = nearest.1 + nearest.2.max(1.);
        let aside = |(left, right): (f32, f32)| (left - x).max(x - right).max(0.);
        let (block, ..) = all
            .iter()
            .filter(|(_, distance, ..)| *distance < limit)
            .min_by(|a, b| aside(a.3).total_cmp(&aside(b.3)).then(a.1.total_cmp(&b.1)))?;
        let Some((text, left, _)) = self.text_of(block) else {
            return Some(Place { block: block.id, offset: 0, upstream: false });
        };
        let y = if up { text.layout.height() / text.layout.scale() - 1. } else { 1. };
        self.place_at(block, x - left, y)
    }

    /// Start or end of the visual line the caret is in.
    pub fn line_edge(&mut self, place: Place, end: bool) -> Option<Place> {
        let caret = self.caret(place)?;
        let block = self.block(place.block)?;
        let (_, _, top) = self.text_of(block)?;
        let y = caret.y + self.scroll_y - top + caret.height / 2.;
        self.place_at(block, if end { 1e6 } else { -1e6 }, y)
    }

    /// Scrolls just enough to show the caret (ProseMirror keeps 5px around it). Returns
    /// whether it scrolled.
    pub fn reveal(&mut self, place: Place) -> bool {
        const MARGIN: f32 = 5.;
        self.layout();
        let Some(caret) = self.bounds(place) else { return false };
        let below = caret.y + caret.height + MARGIN - self.height;
        let above = caret.y - MARGIN;
        let before = self.scroll_y;
        if above < 0. {
            self.scroll_by(above);
        } else if below > 0. {
            // The top of something taller than the view matters more than its end.
            self.scroll_by(below.min(above));
        }
        self.scroll_y != before
    }

    /// Debug aid: compares every block's box with that on a page built from `blocks` anew.
    pub fn compare(&mut self, blocks: &[Arc<Block>]) -> Option<String> {
        let mut fresh = Self::new(blocks, None);
        fresh.set_zoomed_viewport(self.width, self.height, self.scale, 1.);
        fresh.set_css_viewport_height(self.css_height);
        let (mine, wanted) = (self.boxes(), fresh.boxes());
        if mine.len() != wanted.len() {
            return Some(format!("{} nodes instead of {}", mine.len(), wanted.len()));
        }
        mine.iter()
            .zip(&wanted)
            .position(|(a, b)| a.iter().zip(b).any(|(a, b)| (a - b).abs() > 0.01))
            .map(|i| format!("node {i}: {:?} instead of {:?}", mine[i], wanted[i]))
    }

    pub fn page_height(&self) -> f32 {
        self.height * 0.875
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    /// The position Blitz uses for one in a block: the given offset in a text, the start or end
    /// of the text in a read-only block.
    pub fn text_point(&mut self, id: BlockId, offset: usize, end: bool) -> Option<(NodeId, usize)> {
        self.layout();
        let block = self.block(id)?;
        if block.editable() {
            self.text_of(block)?;
            let mut node = self.text_element(block, *self.elements.get(&id)?);
            while self.doc.get_node(node)?.element_data().is_none_or(|e| e.inline_layout_data.is_none()) {
                node = self.doc.get_node(node)?.parent?;
            }
            return Some((node, offset));
        }
        let top = &self.tops[self.shown.iter().position(|b| b.id == id)?];
        let mut found = None;
        let mut stack: Vec<NodeId> = top.nodes.iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.doc.get_node(id) else { continue };
            if let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_ref()) {
                found = Some((id, if end { text.text.len() } else { 0 }));
                if !end {
                    break;
                }
            }
            stack.extend(node.layout_children.borrow().iter().flatten().rev());
        }
        found
    }

    /// Paints a selection between two text positions, or none.
    pub fn select(&mut self, range: Option<((NodeId, usize), (NodeId, usize))>) {
        self.layout();
        match range {
            Some((a, b)) if a != b => self.doc.set_text_selection(a.0, a.1, b.0, b.1),
            _ => self.doc.clear_text_selection(),
        }
    }

    /// The painted selection as text, one line per paragraph.
    pub fn selected_text(&self) -> String {
        const CHROME: &[&str] = &["code-language-select", "toggle-icon", "mdnote-checkbox"];
        let mut lines = Vec::new();
        for (id, start, end) in self.doc.get_text_selection_ranges() {
            let mut node = self.doc.get_node(id);
            let Some(text) = node
                .and_then(|n| n.element_data())
                .and_then(|e| e.inline_layout_data.as_ref())
                .and_then(|l| l.text.get(start..end))
            else {
                continue;
            };
            let mut skip = false;
            while let Some(n) = node {
                let class = n.attr(local_name!("class")).unwrap_or("");
                skip |= class.split_whitespace().any(|c| CHROME.contains(&c))
                    || n.element_data().is_some_and(|e| e.name.local == local_name!("figcaption"));
                node = n.layout_parent.get().or(n.parent).and_then(|p| self.doc.get_node(p));
            }
            if !skip {
                lines.push(text.strip_suffix('\n').unwrap_or(text));
            }
        }
        lines.join("\n")
    }
}
