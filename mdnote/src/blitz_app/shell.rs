//! What surrounds the note: tabs, saving, the file tree, settings, sync. Behaves like the old
//! frontend's appState.svelte.ts and the components that use it.

use super::*;
use super::overlay::Placing;
use crate::export;
use crate::{EmojiCategory, EmojiItem, OutlineItem, TabItem, TreeRow, blocks::leaves};
use mdnote_core::{
    config::{self, Settings},
    emoji::{EMOJI_CATALOGUE, supported_recent_emojis},
    history::History,
    i18n::Lang,
    icons, images, links, notes, outline, sync, wordcount,
    workspace::{self, FileEntry},
};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
    time::Duration,
};

type Job = Box<dyn FnOnce() + Send>;

thread_local! {
    static APP: RefCell<Option<(slint::Weak<BlitzWindow>, Rc<RefCell<State>>)>> = const { RefCell::new(None) };
}

/// Runs `then` on the UI thread, with the window brought up to date afterwards.
pub(super) fn on_ui(then: impl FnOnce(&BlitzWindow, &mut State) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(then));
}

pub(super) fn with_app(then: impl FnOnce(&BlitzWindow, &mut State)) {
    let app = APP.with(|app| app.borrow().clone());
    if let Some((ui, state)) = app.and_then(|(ui, state)| Some((ui.upgrade()?, state))) {
        let mut state = state.borrow_mut();
        then(&ui, &mut state);
        state.show_shell(&ui);
    }
}

/// Runs `job` on a thread of its own, for what may take long.
pub(super) fn aside<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&BlitzWindow, &mut State, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let result = job();
        on_ui(move |ui, state| then(ui, state, result));
    });
}

pub(super) struct Tab {
    pub id: u64,
    pub path: Option<PathBuf>,
    pub title: String,
    pub missing: bool,
    /// Of a tab in the background: its document if that has unsaved changes, else its text. The
    /// active tab's document is the editor's.
    parked: Option<Document>,
    text: String,
    saving: Option<Saving>,
    save_again: bool,
    /// How many saves there were: what was read before one is not the file any more.
    saves: u64,
    /// Pictures being stored for it; its document stays until they are in.
    pub waiting: usize,
    autosave: slint::Timer,
}

/// A save on its way: what is written, and in the end where it went.
struct Saving {
    result: Arc<Mutex<Option<std::io::Result<PathBuf>>>>,
    content: String,
    state: u64,
    path: PathBuf,
}

#[derive(Default)]
struct Tree {
    children: HashMap<PathBuf, Vec<FileEntry>>,
    expanded: HashSet<PathBuf>,
    selected: Option<(PathBuf, bool)>,
    renaming: Option<PathBuf>,
    /// The folder a new entry is being named in, and whether that is a folder.
    new_entry: Option<(PathBuf, bool)>,
    dragging: Option<(PathBuf, String, bool)>,
    /// 1 before, 2 after, 3 inside.
    over: Option<(PathBuf, i32)>,
}

enum Asking {
    Close { tab: u64, missing: bool, queue: Vec<u64> },
    Delete { path: PathBuf, dir: bool },
}

/// What the link dialog's answer is for.
pub(super) enum LinkUse {
    Insert(Placing),
    Edit(BlockId, usize, usize),
}

/// The most minutes between two syncs, as in `config::interval`.
const LONGEST: i64 = 10_000_000;

struct Find {
    open: bool,
    query: String,
    matches: Vec<(BlockId, usize, usize)>,
    active: Option<usize>,
}

#[derive(Default)]
struct SyncState {
    running: bool,
    /// Changes made here, and how many of them the last sync has seen.
    local: u64,
    synced: u64,
    started: u64,
    pending: bool,
    /// The notes folder is being changed; no sync may begin.
    held: bool,
    /// Stops the one that is running, and hears of its end.
    cancel: Arc<AtomicBool>,
    done: Option<mpsc::Receiver<()>>,
}

pub(super) struct Shell {
    config: PathBuf,
    data: PathBuf,
    pub settings: Settings,
    pub lang: Lang,
    pub tabs: Vec<Tab>,
    pub active: u64,
    next_tab: u64,
    renaming_tab: Option<u64>,
    /// The settings or the notes folder could not be read: what was open last time stays noted.
    keep_session: bool,
    /// The window closes once every note without a file has been asked about.
    leaving: bool,
    settings_open: bool,
    pub settings_active: bool,
    tree: Tree,
    asking: Option<Asking>,
    /// With what the document was when it was asked.
    pub link: Option<(LinkUse, (u64, u64))>,
    /// Notes of the last session that could not be read; they stay in the session.
    unopened: Vec<String>,
    find: Find,
    sync: SyncState,
    /// Notes with unsaved changes, which a sync must not replace.
    unsaved: Arc<Mutex<HashSet<PathBuf>>>,
    /// Pictures being stored that no note mentions yet; until then none is cleaned up.
    pub storing: usize,
    /// Everything that touches notes goes through one thread, in order.
    jobs: mpsc::Sender<Job>,
    toast: String,
    toast_timer: slint::Timer,
    pub zoom: i32,
    derived: slint::Timer,
    save_sync: slint::Timer,
    sync_timer: slint::Timer,
    scroll_timer: slint::Timer,
    /// Where it scrolls to while the timer runs.
    scroll_target: f32,
    feedback: slint::Timer,
    pub spelling: Spelling,
    pub update: Option<mdnote_core::update::ReadyUpdate>,
    preview: Option<Preview>,
    /// Set to stop the export that is under way.
    unwanted: Arc<std::sync::atomic::AtomicBool>,
    /// Where the pointer is on the page, if it is.
    pub pointed: Option<(f32, f32)>,
    /// What the window shows, so that only changes are set.
    shown_tabs: Rc<VecModel<TabItem>>,
    shown_rows: Rc<VecModel<TreeRow>>,
    shown_outline: Rc<VecModel<OutlineItem>>,
    pub shown_bits: Rc<VecModel<crate::TableBit>>,
    shown: Option<(u64, bool, bool, bool, usize)>,
    emoji_target: Option<PathBuf>,
    emoji_images: HashMap<String, slint::Image>,
}

/// What goes to the printer, looked at before.
struct Preview {
    /// As it was when it was asked for: this is what gets printed.
    note: export::Note,
    /// Chosen already, but for other paper than was shown.
    printer: Option<export::Printer>,
    paper: Option<export::Paper>,
    ask: mpsc::Sender<usize>,
    pages: Rc<VecModel<slint::Image>>,
    asked: Arc<Mutex<HashSet<usize>>>,
    /// Goes with it, so that late pages know.
    _own: Arc<()>,
}

fn strip_md(name: &str) -> &str {
    match name.get(name.len().wrapping_sub(3)..) {
        Some(end) if end.eq_ignore_ascii_case(".md") => &name[..name.len() - 3],
        _ => name,
    }
}

fn with_md(name: &str) -> String {
    if strip_md(name).len() < name.len() { name.into() } else { format!("{name}.md") }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn parent(path: &Path) -> PathBuf {
    path.parent().unwrap_or(path).into()
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    norm(a) == norm(b)
}

/// `path` after `from` became `to`, if it is that or inside it.
fn moved(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() { to.into() } else { to.join(rest) })
}

fn system_language() -> String {
    let mut name = [0u16; 85];
    let len = unsafe { windows::Win32::Globalization::GetUserDefaultLocaleName(&mut name) };
    String::from_utf16_lossy(&name[..(len.max(1) - 1) as usize])
}

/// Turns the rows of `model` into `now`, leaving those that stay alone: a row that is built
/// again loses the pointer and the text being entered in it.
pub(super) fn set<T: Clone + PartialEq + 'static>(model: &VecModel<T>, now: Vec<T>) {
    let count = model.row_count().min(now.len());
    for (i, row) in now.iter().take(count).enumerate() {
        if model.row_data(i).as_ref() != Some(row) {
            model.set_row_data(i, row.clone());
        }
    }
    while model.row_count() > now.len() {
        model.remove(model.row_count() - 1);
    }
    now.into_iter().skip(count).for_each(|row| model.push(row));
}

/// Where the settings, the history and the sync state are: beside the program, like the old
/// one's, or in MDNOTE_DATA_DIR.
pub(super) fn data_dir() -> std::io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("MDNOTE_DATA_DIR") {
        std::fs::create_dir_all(&dir)?;
        return Ok(dir.into());
    }
    Ok(parent(&std::env::current_exe()?))
}

fn sync_time(iso: &str, lang: Lang) -> Option<String> {
    let time = chrono::DateTime::parse_from_rfc3339(iso).ok()?.with_timezone(&chrono::Local);
    Some(time.format(lang.pick("%-m月%-d日 %H:%M", "%b %-d, %H:%M")).to_string())
}

impl Shell {
    pub fn new(data: PathBuf) -> Self {
        let (jobs, queue) = mpsc::channel::<Job>();
        std::thread::spawn(move || queue.into_iter().for_each(|job| job()));
        let config = data.join("config.ini");
        let system = system_language();
        let read = config::load_settings(&config);
        let mut trouble = read.as_ref().err().map(ToString::to_string);
        let read = read.unwrap_or_default();
        let wanted = read.root_dir.clone();
        let settings = allowed(read);
        if settings.root_dir != wanted {
            // Its drive may only be away: what was open must not be forgotten.
            let lang = Lang::resolve(&settings.language, &system);
            let why = if guarded() { READ_ONLY_COPY } else { lang.pick("找不到笔记根目录", "Notes root folder not found") };
            trouble = Some(format!("{wanted}: {why}"));
        }
        if !settings.root_dir.is_empty() {
            // Moves the pictures of old versions.
            if let Err(error) = config::get_settings(&config, Lang::resolve("system", &system)) {
                trouble = Some(error.to_string());
            }
            let root = Path::new(&settings.root_dir).join("MDNote");
            let _ = sync::claim(&data.join("syncstate.json"), &root, &settings.sync_url, &settings.sync_username);
        }
        let mut shell = Self {
            lang: Lang::resolve(&settings.language, &system).make_current(),
            settings,
            keep_session: trouble.is_some(),
            leaving: false,
            config,
            data,
            tabs: Vec::new(),
            active: 0,
            next_tab: 1,
            renaming_tab: None,
            settings_open: false,
            settings_active: false,
            tree: Tree::default(),
            asking: None,
            link: None,
            unopened: Vec::new(),
            find: Find { open: false, query: String::new(), matches: Vec::new(), active: None },
            sync: SyncState::default(),
            unsaved: Arc::default(),
            storing: 0,
            jobs,
            toast: String::new(),
            toast_timer: slint::Timer::default(),
            zoom: 100,
            derived: slint::Timer::default(),
            save_sync: slint::Timer::default(),
            sync_timer: slint::Timer::default(),
            scroll_timer: slint::Timer::default(),
            scroll_target: 0.,
            feedback: slint::Timer::default(),
            spelling: Spelling::default(),
            update: None,
            preview: None,
            unwanted: Arc::default(),
            pointed: None,
            shown_tabs: Rc::default(),
            shown_rows: Rc::default(),
            shown_outline: Rc::default(),
            shown_bits: Rc::default(),
            shown: None,
            emoji_target: None,
            emoji_images: HashMap::new(),
        };
        if let Some(error) = trouble {
            shell.fail("toast.readRootFailed", error);
        }
        shell
    }

    /// The MDNote folder with the notes; `None` until one is chosen.
    pub fn root(&self) -> Option<PathBuf> {
        (!self.settings.root_dir.is_empty()).then(|| Path::new(&self.settings.root_dir).join("MDNote"))
    }

    pub fn config_path(&self) -> PathBuf {
        self.config.clone()
    }

    pub fn images_dir(&self) -> Option<PathBuf> {
        self.root().map(|root| root.join("Images"))
    }

    fn history(&self) -> History {
        History { dir: self.data.join("history"), root: self.root().unwrap_or_default(), log: self.data.join("sync.log") }
    }

    pub fn tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == self.active)
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// The tab a file is open in.
    fn tab_of(&self, path: &Path) -> Option<u64> {
        self.tabs.iter().find(|t| t.path.as_deref().is_some_and(|p| same_path(p, path))).map(|t| t.id)
    }

    pub fn path(&self) -> Option<&Path> {
        self.tab()?.path.as_deref()
    }

    pub fn say(&mut self, message: impl Into<String>) {
        self.toast = message.into();
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(3), || {
            with_app(|_, state| state.shell.toast.clear());
        });
    }

    pub fn fail(&mut self, key: &str, error: impl std::fmt::Display) {
        let message = format!("{}: {error}", self.lang.text(key));
        self.say(message);
    }

    /// Where new entries go and dialogs open.
    fn target_dir(&self) -> Option<PathBuf> {
        match &self.tree.selected {
            Some((path, true)) => Some(path.clone()),
            Some((path, false)) => Some(parent(path)),
            None => self.root(),
        }
    }

    fn new_tab(&mut self, path: Option<PathBuf>, title: String, text: String) -> Tab {
        self.next_tab += 1;
        Tab {
            id: self.next_tab,
            path,
            title,
            missing: false,
            parked: None,
            text,
            saving: None,
            save_again: false,
            saves: 0,
            waiting: 0,
            autosave: slint::Timer::default(),
        }
    }

    fn remember_tabs(&self) {
        if self.keep_session {
            return;
        }
        let mut paths: Vec<String> = self.tabs.iter().filter_map(|t| t.path.as_deref()).map(text).collect();
        let more: Vec<String> = self.unopened.iter().filter(|p| !paths.contains(p)).cloned().collect();
        paths.extend(more);
        let active = self.path().map(text).unwrap_or_default();
        let config = self.config.clone();
        let _ = self.jobs.send(Box::new(move || {
            let _ = config::save_open_tabs(&config, paths, active);
        }));
    }

    fn work<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&BlitzWindow, &mut State, T) + Send + 'static,
    ) {
        let _ = self.jobs.send(Box::new(move || {
            let result = job();
            on_ui(move |ui, state| then(ui, state, result));
        }));
    }

    /// Reads a folder again.
    fn list(&self, dir: PathBuf, quiet: bool) {
        let Some(root) = self.root() else { return };
        self.work(
            {
                let dir = dir.clone();
                move || workspace::list_dir(&root, &dir)
            },
            move |_, state, result| {
                let entries = result.unwrap_or_else(|error| {
                    if !quiet {
                        let key = if state.shell.root().as_deref() == Some(&*dir) { "toast.readRootFailed" } else { "tree.readDirFailed" };
                        state.shell.fail(key, error);
                    }
                    Vec::new()
                });
                state.shell.tree.children.insert(dir, entries);
            },
        );
    }

    fn refresh_tree(&mut self) {
        let Some(root) = self.root() else { return };
        self.tree.expanded.retain(|dir| dir.is_dir());
        self.tree.children.retain(|dir, _| *dir == root || self.tree.expanded.contains(dir));
        self.list(root, false);
        self.tree.expanded.iter().for_each(|dir| self.list(dir.clone(), true));
    }

    fn expand(&mut self, dir: &Path) {
        if self.root().as_deref() != Some(dir) && self.tree.expanded.insert(dir.into()) {
            self.list(dir.into(), false);
        }
    }

    /// Selects an entry and opens the folders above it.
    fn select(&mut self, path: PathBuf, dir: bool) {
        if let Some(root) = self.root() {
            let above: Vec<PathBuf> = path.ancestors().skip(1).take_while(|p| p.starts_with(&root) && *p != root).map(PathBuf::from).collect();
            above.iter().rev().for_each(|dir| self.expand(dir));
        }
        self.tree.selected = Some((path, dir));
    }

    fn rows(&mut self) -> Vec<TreeRow> {
        let Some(root) = self.root() else { return Vec::new() };
        let mut out = Vec::new();
        let used: HashSet<String> = self.tree.children.values().flatten().map(|e| e.emoji.clone()).filter(|e| !e.is_empty()).collect();
        let missing: Vec<&str> = used.iter().filter(|e| !self.emoji_images.contains_key(*e)).map(String::as_str).collect();
        let images = crate::blitz_view::emoji_images(&missing, EMOJI_SIZE);
        self.emoji_images.extend(missing.iter().map(|e| e.to_string()).zip(images));
        self.emoji_images.retain(|e, _| used.contains(e));
        self.rows_in(&root, 1, &mut out);
        out
    }

    fn rows_in(&mut self, dir: &Path, depth: i32, out: &mut Vec<TreeRow>) {
        let hint = |name: &str, loading: bool| TreeRow {
            name: name.into(),
            depth,
            is_loading: loading,
            is_empty_hint: !loading,
            ..TreeRow::default()
        };
        let root = depth == 1;
        let Some(entries) = self.tree.children.get(dir).cloned() else {
            out.push(hint(self.lang.text("sidebar.loading"), true));
            return;
        };
        let naming = self.tree.new_entry.clone();
        if let Some((_, folder)) = naming.as_ref().filter(|(parent, _)| parent == dir) {
            out.push(TreeRow { depth, is_dir: *folder, is_new_entry: true, ..TreeRow::default() });
        }
        // An empty root has a longer hint of its own.
        if entries.is_empty() && naming.is_none() && !root {
            out.push(hint(self.lang.text("tree.emptyFolder"), false));
        }
        for entry in entries {
            let expanded = entry.is_dir && self.tree.expanded.contains(&entry.path);
            let name = if entry.is_dir { &entry.name } else { strip_md(&entry.name) };
            let glyph = self.emoji_images.get(&entry.emoji).cloned();
            out.push(TreeRow {
                path: text(&entry.path).into(),
                name: name.into(),
                depth,
                is_dir: entry.is_dir,
                is_expanded: expanded,
                is_selected: self.tree.selected.as_ref().is_some_and(|s| s.0 == entry.path),
                is_renaming: self.tree.renaming.as_ref() == Some(&entry.path),
                emoji: entry.emoji.as_str().into(),
                has_emoji_image: glyph.is_some(),
                emoji_image: glyph.unwrap_or_default(),
                is_dragging: self.tree.dragging.as_ref().is_some_and(|d| d.0 == entry.path),
                drop_position: self.tree.over.as_ref().filter(|o| o.0 == entry.path).map_or(0, |o| o.1),
                ..TreeRow::default()
            });
            if expanded {
                self.rows_in(&entry.path, depth + 1, out);
            }
        }
    }


    fn configured(&self) -> bool {
        let s = &self.settings;
        !s.sync_url.is_empty() && !s.sync_username.is_empty() && !s.sync_password.is_empty()
    }
}

impl State {
    fn dirty(&self, id: u64) -> bool {
        if id == self.shell.active {
            self.document.dirty()
        } else {
            self.shell.tabs.iter().any(|t| t.id == id && t.parked.as_ref().is_some_and(Document::dirty))
        }
    }

    /// Opens what the last session had open, then `initial`.
    pub fn restore(&mut self, initial: Option<PathBuf>) {
        let (paths, active) = (self.shell.settings.open_tab_paths.clone(), self.shell.settings.active_tab_path.clone());
        // Only the one that is seen is laid out; the others are when they are switched to.
        for path in paths.iter().map(PathBuf::from).filter(|p| p.is_file()) {
            if self.shell.tab_of(&path).is_some() {
                continue;
            }
            match self.load(&path, false) {
                Some(tab) => self.shell.tabs.push(tab),
                None => self.shell.unopened.push(text(&path)),
            }
        }
        if !initial.is_some_and(|path| self.open(&path, false, false, true)) {
            let active = self.shell.tabs.iter().find(|t| t.path.as_deref() == Some(Path::new(&active)));
            if let Some(id) = active.or(self.shell.tabs.last()).map(|t| t.id) {
                self.activate(id);
            }
        }
        if self.shell.tabs.is_empty() {
            self.new_note();
        }
        self.shell.remember_tabs();
        if let Some(path) = self.shell.path().map(parent) {
            self.shell.select(path, true);
        }
        self.shell.refresh_tree();
        self.plan_sync(true);
    }

    pub fn new_note(&mut self) {
        let title = self.shell.lang.text("tabs.untitled").into();
        let tab = self.shell.new_tab(None, title, String::new());
        let id = tab.id;
        self.shell.tabs.push(tab);
        self.activate(id);
        self.shell.settings_active = false;
        self.shell.remember_tabs();
    }

    /// Whether the active tab is an untouched new one, which opening a note replaces.
    fn pristine(&self) -> bool {
        self.shell.tab().is_some_and(|t| t.path.is_none() && ["未命名.md", "Untitled.md"].contains(&t.title.as_str()))
            && !self.document.dirty()
    }

    /// A tab for a note that is not open yet; says so if it cannot be read.
    fn load(&mut self, path: &Path, quiet: bool) -> Option<Tab> {
        match notes::read(&self.shell.history(), path) {
            Ok(content) => Some(self.shell.new_tab(Some(path.into()), file_name(path), content)),
            Err(error) => {
                if !quiet {
                    let encoding = self.shell.lang.pick("文件不是 UTF-8 编码", "the file is not UTF-8 text");
                    let reason = if error.kind() == std::io::ErrorKind::InvalidData { encoding.into() } else { error.to_string() };
                    self.shell.fail("toast.openFailed", format!("{}: {reason}", file_name(path)));
                }
                None
            }
        }
    }

    pub fn open(&mut self, path: &Path, quiet: bool, beside: bool, remember: bool) -> bool {
        self.shell.settings_active = false;
        if let Some(id) = self.shell.tab_of(path) {
            self.activate(id);
        } else {
            let Some(tab) = self.load(path, quiet) else { return false };
            let stale = self.pristine().then_some(self.shell.active);
            let id = tab.id;
            let after = self.shell.tabs.iter().position(|t| t.id == self.shell.active).filter(|_| beside);
            self.shell.tabs.insert(after.map_or(self.shell.tabs.len(), |i| i + 1), tab);
            self.activate(id);
            if let Some(stale) = stale {
                self.shell.tabs.retain(|t| t.id != stale);
            }
        }
        if remember {
            self.shell.remember_tabs();
        }
        true
    }

    /// Shows a tab's note from the start.
    pub fn activate(&mut self, id: u64) {
        if id == self.shell.active || !self.shell.tabs.iter().any(|t| t.id == id) {
            return;
        }
        self.compare();
        let Some(tab) = self.shell.tab_mut(id) else { return };
        let next = tab.parked.take().unwrap_or_else(|| Document::parse(std::mem::take(&mut tab.text)));
        let document = std::mem::replace(&mut self.document, next);
        let left = std::mem::replace(&mut self.shell.active, id);
        if let Some(tab) = self.shell.tab_mut(left) {
            // A save under way names a state of this document, which another one would have too.
            if document.dirty() || tab.saving.is_some() || tab.waiting > 0 {
                tab.parked = Some(document);
            } else {
                tab.text = document.saved;
            }
        }
        self.show_document();
    }

    /// The document was replaced as a whole.
    fn show_document(&mut self) {
        self.composition = None;
        self.foreign = None;
        self.over.reset();
        self.stop_scrolling();
        // The matches, an open menu and the link dialog are about the last document.
        self.find_again();
        let asked = self.shell.link.take().is_some();
        with_window(|ui| {
            if asked {
                ui.set_link_open(false);
            }
            if !["", "tab", "tree", "emoji"].contains(&ui.get_popup().as_str()) {
                ui.set_popup(SharedString::new());
            }
        });
        // A new page also lets go of the pictures of the last one.
        self.new_view();
        self.view.scroll_by(f32::MIN);
        let first = blocks::visible(&self.document.blocks).first().map(|b| b.id);
        if let Some(id) = first {
            self.document.selection = Selection::caret(id, 0);
        }
        self.follow();
        self.reveal = false;
        self.derive();
    }

    /// A turn of the wheel by whole notches, if Windows shows animations.
    pub fn slide_by(&mut self, delta: f32) {
        let limit = (self.view.content_height() - self.view.height()).max(0.);
        let from = if self.shell.scroll_timer.running() { self.shell.scroll_target } else { self.view.scroll_y() };
        self.slide((from + delta).clamp(0., limit), 0.15);
    }

    pub fn stop_scrolling(&mut self) {
        self.shell.scroll_timer.stop();
    }

    /// After every change of the active document.
    pub fn changed(&mut self) {
        let id = self.shell.active;
        self.find_again();
        self.shell.derived.start(slint::TimerMode::SingleShot, Duration::from_millis(200), || {
            with_app(|_, state| state.derive());
        });
        let dirty = self.document.dirty();
        if let Some(tab) = self.shell.tab_mut(id).filter(|t| dirty && t.path.is_some()) {
            tab.autosave.start(slint::TimerMode::SingleShot, Duration::from_millis(1500), move || {
                with_app(|_, state| {
                    if state.shell.tabs.iter().any(|t| t.id == id && !t.missing) && state.dirty(id) {
                        state.save(id);
                    }
                });
            });
        }
    }

    /// Whether the active document is again what was saved.
    fn compare(&mut self) {
        if self.document.dirty() {
            let blank = self.shell.path().is_none() && self.document.saved.is_empty();
            if markdown_out::writes(&self.document, |now| now == self.document.saved || (blank && now.trim().is_empty())) {
                let (saved, state) = (self.document.saved.clone(), self.document.state());
                self.document.mark_saved(saved, state);
            }
        }
    }

    /// Outline and word count, and whether the document is again what was saved.
    fn derive(&mut self) {
        self.compare();
        with_window(|ui| {
            let leaves = leaves(&self.document.blocks);
            let whole: Vec<String> = leaves.iter().map(|l| l.text.plain()).collect();
            ui.set_word_count(wordcount::count_words(&whole.join("\n\n")) as i32);
            let headings: Vec<(u8, &str, BlockId)> = leaves
                .iter()
                .zip(&whole)
                .filter_map(|(l, text)| match l.kind {
                    Kind::Heading(level) => Some((level, text.as_str(), l.id)),
                    _ => None,
                })
                .collect();
            let numbers = if self.shell.settings.outline_auto_number {
                outline::number_outline(&headings.iter().map(|h| (h.0, h.1)).collect::<Vec<_>>())
            } else {
                Vec::new()
            };
            let empty = self.shell.lang.text("outline.emptyHeading");
            let items = headings.iter().enumerate().map(|(i, (level, text, id))| OutlineItem {
                level: *level as i32,
                text: if text.is_empty() { empty.into() } else { (*text).into() },
                pos: *id as i32,
                number: numbers.get(i).map(SharedString::from).unwrap_or_default(),
            });
            set(&self.shell.shown_outline, items.collect());
        });
    }

    /// The content of a tab as it would be saved, with the document's state then.
    fn content(&self, id: u64) -> Result<(String, String, u64), String> {
        if id != self.shell.active {
            let tab = self.shell.tabs.iter().find(|t| t.id == id).ok_or("")?;
            if tab.parked.is_none() {
                return Ok((tab.text.clone(), tab.text.clone(), 0));
            }
        }
        let parked = self.shell.tabs.iter().find(|t| t.id == id).and_then(|t| t.parked.as_ref());
        let document = if id == self.shell.active { &self.document } else { parked.ok_or("")? };
        if !document.dirty() {
            return Ok((document.saved.clone(), document.saved.clone(), document.state()));
        }
        Ok((markdown_out::serialize(document)?, document.saved.clone(), document.state()))
    }

    /// What the active document is now, for `unchanged_since`.
    pub fn ticket(&self) -> (u64, u64) {
        (self.document.stamp, self.document.state())
    }

    /// Whether what was asked about then still is what it was; says so if not.
    pub fn unchanged_since(&mut self, ticket: (u64, u64)) -> bool {
        let same = ticket == self.ticket();
        if !same {
            let message = self.shell.lang.pick("笔记已变化，没有执行刚才的操作。", "The note has changed, so nothing was done.");
            self.shell.say(message);
        }
        same
    }

    /// Everything that is open, for finding out which pictures are still used: also those that
    /// undoing or pasting would bring back.
    fn contents(&self) -> Vec<String> {
        let documents = std::iter::once(&self.document).chain(self.shell.tabs.iter().filter_map(|t| t.parked.as_ref()));
        let mut kept: Vec<String> = documents.map(Document::pictures_kept).collect();
        if let Some(copied) = self.copied_blocks() {
            let mut pictures = String::new();
            blocks::pictures(copied, &mut HashSet::new(), &mut pictures);
            kept.push(pictures);
        }
        kept.retain(|k| !k.is_empty());
        self.shell
            .tabs
            .iter()
            .flat_map(|t| match self.content(t.id) {
                Ok((now, saved, _)) => vec![now, saved],
                // Cannot be written, but its pictures are in the document.
                Err(_) => {
                    let document = if t.id == self.shell.active { Some(&self.document) } else { t.parked.as_ref() };
                    document.into_iter().flat_map(|d| [d.saved.clone(), d.blocks.iter().map(|b| b.html().0).collect()]).collect()
                }
            })
            .chain(kept)
            .collect()
    }

    fn copied_blocks(&self) -> Option<&[Arc<blocks::Block>]> {
        self.copied.as_ref().map(|(_, slice)| &slice.blocks[..])
    }

    /// Puts pictures that have been stored into the note they are for, which may be in the
    /// background by now.
    pub fn insert_into(&mut self, id: u64, slice: &Slice) {
        let active = id == self.shell.active;
        let Some(tab) = self.shell.tab_mut(id) else {
            if !slice.blocks.is_empty() {
                let reason = self.shell.lang.pick("笔记已关闭", "the note was closed");
                self.shell.fail("toast.insertImageFailed", reason);
            }
            return;
        };
        tab.waiting = tab.waiting.saturating_sub(1);
        if active {
            if !slice.blocks.is_empty() {
                self.cancel_composition();
                let revision = self.document.paste(self.document.selection, slice);
                self.edit(revision, false);
            }
            return;
        }
        let known = tab.parked.is_some();
        let mut document = tab.parked.take().unwrap_or_else(|| Document::parse(std::mem::take(&mut tab.text)));
        if !known && let Some(last) = leaves(&document.blocks).last().map(|l| (l.id, l.text.len())) {
            // It was loaded anew; where the caret was is not known any more.
            document.selection = Selection::caret(last.0, last.1);
        }
        let mut refused = false;
        if !slice.blocks.is_empty() {
            match document.paste(document.selection, slice) {
                Ok(revision) => document.commit(revision, false),
                Err(ReadOnly) => refused = true,
            }
        }
        let named = tab.path.is_some();
        let dirty = document.dirty();
        if dirty || tab.saving.is_some() || tab.waiting > 0 {
            tab.parked = Some(document);
        } else {
            tab.text = document.saved;
        }
        if refused {
            self.shell.fail("toast.insertImageFailed", READ_ONLY);
        } else if dirty && named {
            self.save(id);
        }
    }

    fn clean_images(&self) {
        if self.shell.storing > 0 {
            return;
        }
        // File times lag a little behind the clock.
        let taken = std::time::SystemTime::now() - Duration::from_secs(1);
        let (config, contents) = (self.shell.config.clone(), self.contents());
        if let Some(root) = self.shell.root() {
            let _ = self.shell.jobs.send(Box::new(move || {
                let _ = images::cleanup_unused_images(&config, &root, &contents, taken);
            }));
        }
    }

    /// `path` now holds `content`, which was the tab's when its document was in `state`.
    fn saved(&mut self, id: u64, content: String, state: u64, path: PathBuf) {
        let active = id == self.shell.active;
        let Some(tab) = self.shell.tab_mut(id) else { return };
        if tab.path.as_ref() != Some(&path) {
            tab.title = file_name(&path);
            tab.path = Some(path);
        }
        tab.missing = false;
        tab.saves += 1;
        if active {
            self.document.mark_saved(content, state);
        } else if let Some(document) = &mut tab.parked {
            document.mark_saved(content, state);
            if !document.dirty() && tab.waiting == 0 {
                tab.text = tab.parked.take().unwrap().saved;
            }
        } else {
            tab.text = content;
        }
        self.local_change(true);
        self.clean_images();
    }

    pub fn save(&mut self, id: u64) {
        let Some(tab) = self.shell.tabs.iter().find(|t| t.id == id) else { return };
        let Some(path) = tab.path.clone() else { return self.save_as(id, None) };
        if tab.saving.is_some() {
            if let Some(tab) = self.shell.tab_mut(id) {
                tab.save_again = true;
            }
            return;
        }
        let (content, expected, state) = match self.content(id) {
            Ok(content) => content,
            Err(error) => return self.shell.fail("toast.saveFailed", error),
        };
        if !may_write(&path) {
            return self.shell.fail("toast.saveFailed", READ_ONLY_COPY);
        }
        let history = self.shell.history();
        let result = Arc::new(Mutex::new(None));
        let Some(tab) = self.shell.tab_mut(id) else { return };
        tab.saving = Some(Saving { result: result.clone(), content: content.clone(), state, path: path.clone() });
        self.shell.work(
            move || {
                let written = notes::write_checked(&history, &path, &content, &expected);
                *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(written);
            },
            move |_, app, ()| app.settle(id),
        );
    }

    /// Takes note of a save that has come to an end; without one, does nothing.
    fn settle(&mut self, id: u64) {
        let Some(tab) = self.shell.tab_mut(id) else { return };
        let Some(result) = tab.saving.as_ref().and_then(|s| s.result.lock().ok()?.take()) else { return };
        let Some(Saving { content, state, path, .. }) = tab.saving.take() else { return };
        let again = std::mem::take(&mut tab.save_again);
        // Saved elsewhere or moved in the meantime: this says nothing about the file it has now.
        if tab.path.as_ref() != Some(&path) {
            if self.dirty(id) {
                self.save(id);
            }
            return;
        }
        match result {
            Ok(to) => {
                let conflict = to != path;
                self.saved(id, content, state, to);
                if conflict {
                    self.tell_conflict();
                }
                if again && self.dirty(id) {
                    self.save(id);
                }
            }
            Err(error) => {
                self.shell.fail("toast.saveFailed", error);
                // Something was asked to be saved since.
                if again && self.dirty(id) {
                    self.save(id);
                }
            }
        }
    }

    fn tell_conflict(&mut self) {
        self.shell.remember_tabs();
        self.shell.refresh_tree();
        let message = self.shell.lang.pick(
            "原文已更新；你的内容已保存为冲突副本，原文未被覆盖。",
            "The original changed. Your content was saved as a conflict copy.",
        );
        self.shell.say(message);
    }

    /// Asks where to save a tab; afterwards the tabs in `then` are closed.
    pub fn save_as(&mut self, id: u64, then: Option<Vec<u64>>) {
        let Some(tab) = self.shell.tabs.iter().find(|t| t.id == id) else { return };
        let name = strip_md(&tab.title).to_owned();
        let (dir, lang) = (self.shell.target_dir(), self.shell.lang);
        dialog(
            move || workspace::file_dialog(workspace::Dialog::Save(&name), dir.as_deref(), lang),
            move |_, app, picked| {
                let path = match picked {
                    Ok(Some(path)) => path,
                    Ok(None) => return app.shell.leaving = false,
                    Err(error) => {
                        app.shell.leaving = false;
                        return app.shell.fail("toast.saveAsFailed", error);
                    }
                };
                let written = app.content(id).and_then(|(content, _, state)| {
                    if !may_write(&path) {
                        return Err(READ_ONLY_COPY.into());
                    }
                    notes::write(&app.shell.history(), &path, &content).map_err(|e| e.to_string())?;
                    Ok((content, state))
                });
                match written {
                    Ok((content, state)) => {
                        app.saved(id, content, state, path);
                        app.shell.remember_tabs();
                        app.shell.refresh_tree();
                        if let Some(queue) = then {
                            // When leaving it is there again next time.
                            if !app.shell.leaving {
                                app.close_now(id);
                            }
                            app.close(queue);
                        }
                    }
                    Err(error) => {
                        app.shell.leaving = false;
                        app.shell.fail("toast.saveAsFailed", error);
                    }
                }
            },
        );
    }

    /// Closes tabs, asking about each that has something to lose.
    pub fn close(&mut self, mut ids: Vec<u64>) {
        // How a save ends decides what there is to lose; one can begin another.
        for _ in 0..2 {
            if self.shell.tabs.iter().any(|t| ids.contains(&t.id) && t.saving.is_some()) && !self.wait() {
                self.shell.leaving = false;
                return;
            }
        }
        self.compare();
        while !ids.is_empty() {
            let id = ids.remove(0);
            let Some(tab) = self.shell.tab_mut(id) else { continue };
            tab.missing = tab.path.as_ref().is_some_and(|p| !p.is_file());
            let missing = tab.missing;
            if missing || self.dirty(id) {
                self.shell.asking = Some(Asking::Close { tab: id, missing, queue: ids });
                return;
            }
            self.close_now(id);
        }
        if std::mem::take(&mut self.shell.leaving) {
            // Nothing is left to ask.
            on_ui(|ui, app| {
                if app.quit() {
                    app.before_exit(ui);
                    let _ = slint::quit_event_loop();
                }
            });
        }
    }

    fn close_now(&mut self, id: u64) {
        let Some(index) = self.shell.tabs.iter().position(|t| t.id == id) else { return };
        if self.shell.tabs.len() == 1 {
            self.new_note();
        } else if id == self.shell.active {
            let next = self.shell.tabs.get(index + 1).or(self.shell.tabs.get(index.wrapping_sub(1))).map(|t| t.id);
            next.into_iter().for_each(|next| self.activate(next));
        }
        self.shell.tabs.retain(|t| t.id != id);
        self.shell.remember_tabs();
        self.clean_images();
    }

    fn answer(&mut self, choice: i32) {
        self.shell.leaving &= choice != 0;
        match self.shell.asking.take() {
            Some(Asking::Close { tab, missing, queue }) if choice == 1 => {
                if missing || self.shell.tabs.iter().any(|t| t.id == tab && t.path.is_none()) {
                    return self.save_as(tab, Some(queue));
                }
                if self.save_now(tab) {
                    self.close_now(tab);
                    self.close(queue);
                }
            }
            Some(Asking::Close { tab, queue, .. }) if choice == 2 => {
                self.close_now(tab);
                self.close(queue);
            }
            Some(Asking::Delete { path, dir }) if choice == 3 => self.delete(&path, dir),
            _ => {}
        }
    }

    /// Saves before going on, once whatever is being saved already is.
    fn save_now(&mut self, id: u64) -> bool {
        if !self.wait() {
            return false;
        }
        let Some(path) = self.shell.tabs.iter().find(|t| t.id == id).and_then(|t| t.path.clone()) else { return false };
        let result = self.content(id).and_then(|(content, expected, state)| {
            if !may_write(&path) {
                return Err(READ_ONLY_COPY.into());
            }
            let to = notes::write_checked(&self.shell.history(), &path, &content, &expected).map_err(|e| e.to_string())?;
            Ok((to, content, state))
        });
        match result {
            Ok((to, content, state)) => {
                let conflict = to != path;
                self.saved(id, content, state, to);
                if conflict {
                    self.tell_conflict();
                }
                true
            }
            Err(error) => {
                self.shell.fail("toast.saveFailed", error);
                false
            }
        }
    }

    /// Until all work with notes that was begun is done, saves included.
    /// False, and said so, if that takes too long: nothing is known about those saves then.
    fn wait(&mut self) -> bool {
        let (done, wait) = mpsc::channel();
        let _ = self.shell.jobs.send(Box::new(move || {
            let _ = done.send(());
        }));
        let done = wait.recv_timeout(Duration::from_secs(20)).is_ok();
        let ids: Vec<u64> = self.shell.tabs.iter().map(|t| t.id).collect();
        ids.into_iter().for_each(|id| self.settle(id));
        if !done {
            let message = self.shell.lang.pick("保存还没有完成，请稍后再试。", "Saving is not done yet. Try again in a moment.");
            self.shell.say(message);
        }
        done
    }

    /// Saves everything that has a file and asks about what has none; whether the window may close.
    pub fn quit(&mut self) -> bool {
        if self.shell.asking.is_some() {
            return false;
        }
        if !self.wait() {
            return false;
        }
        self.compare();
        let dirty: Vec<u64> = self.shell.tabs.iter().filter(|t| t.path.is_some()).map(|t| t.id).filter(|id| self.dirty(*id)).collect();
        let mut all = true;
        for id in dirty {
            // One whose file has only just gone is saved as a conflict copy.
            let missing = self.shell.tabs.iter().any(|t| t.id == id && t.missing);
            if missing || !self.save_now(id) {
                all = false;
            }
        }
        if !all {
            let message = self.shell.lang.pick("有内容未能保存，窗口没有关闭。", "Some changes could not be saved, so the window stayed open.");
            self.shell.say(message);
            return false;
        }
        let unnamed: Vec<u64> = self.shell.tabs.iter().filter(|t| t.path.is_none()).map(|t| t.id).filter(|id| self.dirty(*id)).collect();
        if !unnamed.is_empty() {
            self.shell.leaving = true;
            self.close(unnamed);
            return false;
        }
        // Whatever the last round began or failed to save keeps the window open.
        let ids: Vec<u64> = self.shell.tabs.iter().filter(|t| t.path.is_some()).map(|t| t.id).collect();
        self.wait() && self.shell.tabs.iter().all(|t| t.saving.is_none()) && !ids.into_iter().any(|id| self.dirty(id))
    }

    pub fn before_exit(&self, ui: &BlitzWindow) {
        let foreground = ui.get_foreground() && window_handle(ui).is_some_and(mdnote_core::platform::restore_maximized);
        let _ = config::on_before_close(&self.shell.config, ui.window().is_maximized(), foreground);
        // A sync notes what it has done before it stops.
        self.shell.sync.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(done) = self.shell.sync.done.as_ref().filter(|_| self.shell.sync.running) {
            let _ = done.recv_timeout(Duration::from_secs(3));
        }
    }

    pub fn any_dirty(&self) -> bool {
        self.shell.tabs.iter().any(|t| self.dirty(t.id))
    }

    // The tree.

    fn create(&mut self, name: &str) {
        let Some(((dir, folder), root)) = self.shell.tree.new_entry.take().zip(self.shell.root()) else { return };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let name = if folder { name.into() } else { with_md(name) };
        match workspace::create_entry(&root, &dir, &name, folder) {
            Ok(entry) => {
                self.local_change(false);
                self.shell.refresh_tree();
                if !folder {
                    self.open(&entry.path, false, false, true);
                }
            }
            Err(error) => self.shell.fail("toast.createFailed", error),
        }
    }

    /// A new page next to the current note, for a link to it.
    pub fn create_page(&mut self) -> Option<blocks::Chip> {
        let Some(root) = self.shell.root() else {
            let message = self.shell.lang.text("toast.selectRootFirst");
            self.shell.say(message);
            return None;
        };
        let dir = self.shell.path().map(parent).or(self.shell.target_dir()).unwrap_or_else(|| root.clone());
        let base = strip_md(self.shell.lang.text("tabs.untitled"));
        let mut result = Err(std::io::Error::other(""));
        for n in 1..=999 {
            let name = if n == 1 { format!("{base}.md") } else { format!("{base} {n}.md") };
            result = workspace::create_entry(&root, &dir, &name, false);
            if result.is_ok() {
                break;
            }
        }
        match result {
            Ok(entry) => {
                self.local_change(false);
                self.shell.refresh_tree();
                let id = links::ensure_link_id(&root, &entry.path).ok();
                Some(blocks::Chip { page: true, path: text(&entry.path), id })
            }
            Err(error) => {
                self.shell.fail("toast.newPageFailed", error);
                None
            }
        }
    }

    fn rename(&mut self, path: &Path, name: &str, folder: bool) {
        let name = name.trim();
        let Some(root) = self.shell.root().filter(|_| !name.is_empty()) else { return };
        let name = if folder { name.into() } else { with_md(name) };
        if name == file_name(path) {
            return;
        }
        if !self.wait() {
            return;
        }
        match workspace::rename_entry(&root, path, &name) {
            Ok(to) => self.relocated(path, &to),
            Err(error) => self.shell.fail("toast.renameFailed", error),
        }
    }

    fn relocate(&mut self, path: &Path, dir: &Path) {
        let Some(root) = self.shell.root() else { return };
        if !self.wait() {
            return;
        }
        match workspace::move_entry(&root, path, dir) {
            Ok(to) => {
                self.relocated(path, &to);
                self.shell.expand(dir);
            }
            Err(error) if error.to_string().contains("already in target directory") => {}
            Err(error) => self.shell.fail("toast.moveFailed", error),
        }
    }

    /// Tabs, the selection and links follow a file or folder that got another path.
    fn relocated(&mut self, from: &Path, to: &Path) {
        self.local_change(false);
        for tab in &mut self.shell.tabs {
            if let Some(path) = tab.path.as_deref().and_then(|p| moved(p, from, to)) {
                tab.title = file_name(&path);
                tab.path = Some(path);
            }
        }
        if let Some((path, _)) = &mut self.shell.tree.selected
            && let Some(new) = moved(path, from, to) {
                *path = new;
            }
        let expanded = std::mem::take(&mut self.shell.tree.expanded);
        self.shell.tree.expanded = expanded.into_iter().map(|p| moved(&p, from, to).unwrap_or(p)).collect();
        let change = |chip: &blocks::Chip| {
            let path = moved(Path::new(&chip.path), from, to)?;
            Some(blocks::Chip { path: text(&path), ..chip.clone() })
        };
        if let Some(revision) = self.document.change_chips(change) {
            self.edit(Ok(revision), false);
        }
        for i in 0..self.shell.tabs.len() {
            let tab = &mut self.shell.tabs[i];
            if tab.id == self.shell.active {
                continue;
            }
            if tab.parked.is_none() && !tab.text.contains(&*from.to_string_lossy()) {
                continue;
            }
            let mut document = tab.parked.take().unwrap_or_else(|| Document::parse(std::mem::take(&mut tab.text)));
            let revision = document.change_chips(change);
            let id = tab.id;
            let changed = revision.is_some();
            revision.into_iter().for_each(|r| document.commit(r, false));
            if document.dirty() || tab.saving.is_some() || tab.waiting > 0 {
                tab.parked = Some(document);
            } else {
                tab.text = document.saved;
            }
            if changed && tab.path.is_some() {
                self.save(id);
            }
        }
        self.shell.refresh_tree();
        self.shell.remember_tabs();
    }

    fn delete(&mut self, path: &Path, folder: bool) {
        let Some(root) = self.shell.root() else { return };
        if !self.wait() {
            return;
        }
        let gone = |p: &Path| p == path || (folder && p.starts_with(path));
        let ids: Vec<u64> = self.shell.tabs.iter().filter(|t| t.path.as_deref().is_some_and(gone)).map(|t| t.id).collect();
        // What was not saved yet goes where the deleted file goes, too.
        self.compare();
        for id in ids.iter().copied().filter(|id| self.dirty(*id)) {
            let Some(path) = self.shell.tabs.iter().find(|t| t.id == id).and_then(|t| t.path.clone()) else { continue };
            let kept = self.content(id).and_then(|(content, ..)| notes::keep(&self.shell.history(), &path, &content).map_err(|e| e.to_string()));
            if let Err(error) = kept {
                return self.shell.fail("toast.deleteFailed", error);
            }
        }
        if let Err(error) = workspace::delete_entry(&root, path) {
            return self.shell.fail("toast.deleteFailed", error);
        }
        self.local_change(false);
        ids.into_iter().for_each(|id| self.close_now(id));
        self.shell.tree.selected.take_if(|s| gone(&s.0));
        self.shell.refresh_tree();
    }

    pub fn tree_clicked(&mut self, path: &str, folder: bool) {
        let path = PathBuf::from(path);
        self.shell.select(path.clone(), folder);
        if folder {
            self.toggle_folder(&path);
        } else {
            self.open(&path, false, false, true);
        }
    }

    fn toggle_folder(&mut self, path: &Path) {
        if !self.shell.tree.expanded.remove(path) {
            self.shell.expand(path);
        }
    }

    fn name_entry(&mut self, target: &str, folder: bool) {
        let dir = if target.is_empty() { self.shell.target_dir() } else { Some(target.into()) };
        if let Some(dir) = dir {
            self.shell.expand(&dir);
            self.shell.tree.new_entry = Some((dir, folder));
        }
    }

    pub fn tree_command(&mut self, ui: &BlitzWindow, command: &str, target: &str) {
        let path = PathBuf::from(target);
        match command {
            "select-root" => {
                if let Some(root) = self.shell.root() {
                    self.shell.select(root, true);
                }
            }
            "choose-root" | "migrate" => self.choose_root(command == "migrate"),
            "new-file" | "new-folder" => {
                ui.set_new_entry_text("".into());
                self.name_entry(target, command == "new-folder");
            }
            // The sidebar was opened: it shows where the current note is.
            "shown" => {
                let dir = self.shell.path().map(parent).or(self.shell.root());
                dir.into_iter().for_each(|dir| self.shell.select(dir, true));
            }
            "cancel-new" => self.shell.tree.new_entry = None,
            "refresh" => self.shell.refresh_tree(),
            "toggle" => {
                self.shell.select(path.clone(), true);
                self.toggle_folder(&path);
            }
            "rename" => {
                let name = file_name(&path);
                ui.set_tree_rename_text(if path.is_dir() { name.as_str() } else { strip_md(&name) }.into());
                self.shell.tree.renaming = Some(path);
            }
            "cancel-rename" => self.shell.tree.renaming = None,
            "reveal" => {
                if let Err(error) = workspace::reveal_in_explorer(&path) {
                    self.shell.fail("toast.openFailed", error);
                }
            }
            "delete" => self.shell.asking = Some(Asking::Delete { dir: path.is_dir(), path }),
            _ => {}
        }
    }

    pub fn tree_renamed(&mut self, target: &str, name: &str) {
        // Leaving the field reports a second time.
        if let Some(path) = self.shell.tree.renaming.take_if(|p| *p == Path::new(target)) {
            let folder = path.is_dir();
            self.rename(&path, name, folder);
        }
    }

    pub fn tree_new_entry(&mut self, name: &str) {
        self.create(name);
    }

    /// Steps: 0 start, 1 move, 2 drop, 3 cancel. `over` is the row under the pointer.
    pub fn tree_drag(&mut self, over: Option<(String, bool, bool)>, start: Option<(String, String, bool)>, step: i32) {
        if let Some((path, label, folder)) = start {
            self.shell.tree.dragging = Some((path.into(), label, folder));
        }
        let Some((dragged, ..)) = self.shell.tree.dragging.clone() else { return };
        self.shell.tree.over = over.map(|(path, folder, lower)| {
            let path = if path.is_empty() { self.shell.root().unwrap_or_default() } else { path.into() };
            (path, if folder { 3 } else { 1 + i32::from(lower) })
        });
        self.shell.tree.over.take_if(|o| o.0 == dragged);
        if step < 2 {
            return;
        }
        self.shell.tree.dragging = None;
        let Some((path, position)) = self.shell.tree.over.take().filter(|_| step == 2) else { return };
        let dir = if position == 3 { path } else { parent(&path) };
        if !same_path(&dir, &parent(&dragged)) {
            self.relocate(&dragged, &dir);
        }
    }

    fn choose_root(&mut self, migrate: bool) {
        let (config, lang) = (self.shell.config.clone(), self.shell.lang);
        if self.shell.sync.running {
            let message = lang.pick("正在同步，请在同步完成后再试。", "A sync is running. Try again when it is done.");
            return self.shell.say(message);
        }
        if !self.wait() {
            return;
        }
        self.shell.sync.held = true;
        let old = self.shell.root();
        let (from, manifest) = (old.clone(), self.shell.data.join("syncstate.json"));
        dialog(
            move || {
                let kind = if migrate { workspace::Dialog::Migration } else { workspace::Dialog::Root };
                let Some(dir) = workspace::file_dialog(kind, None, lang)? else { return Ok(None) };
                if !may_write(&dir) {
                    return Err(std::io::Error::other(READ_ONLY_COPY));
                }
                let settings = if migrate {
                    workspace::migrate_root_dir(&config, &dir, lang).inspect(|s| {
                        if let Some(from) = from {
                            let to = Path::new(&s.root_dir).join("MDNote");
                            let _ = sync::root_moved(&manifest, &from, &to, &s.sync_url, &s.sync_username);
                        }
                    })
                } else {
                    workspace::select_root_dir(&config, &dir, lang)
                };
                settings.map(Some)
            },
            move |_, app, result: std::io::Result<Option<Settings>>| {
                app.shell.sync.held = false;
                match result {
                    Ok(Some(settings)) => {
                        app.shell.settings = settings;
                        app.shell.keep_session = false;
                        if let Some((old, new)) = old.zip(app.shell.root()).filter(|(old, new)| migrate && old != new) {
                            for tab in &mut app.shell.tabs {
                                if let Some(path) = tab.path.as_deref().and_then(|p| moved(p, &old, &new)) {
                                    tab.path = Some(path);
                                }
                            }
                            // What was to be saved to the old folder in the meantime.
                            for id in app.shell.tabs.iter().filter(|t| t.path.is_some()).map(|t| t.id).collect::<Vec<_>>() {
                                if app.dirty(id) {
                                    app.save(id);
                                }
                            }
                            if old.exists() {
                                let message = lang.pick("已迁移，但旧目录未能完全删除：", "Moved, but the old folder could not be removed completely: ");
                                app.shell.say(format!("{message}{}", old.display()));
                            }
                        }
                        app.shell.tree = Tree::default();
                        app.new_view();
                        app.shell.refresh_tree();
                        app.shell.remember_tabs();
                    }
                    Ok(None) => {}
                    Err(error) => app.shell.fail("toast.migrateFailed", error),
                }
                app.plan_sync(false);
                app.pending_sync();
            },
        );
    }

    /// Pictures are looked up in another folder from now on.
    fn new_view(&mut self) {
        let mut view = BlitzView::new(&self.document.blocks, self.shell.images_dir());
        view.replaces(&self.view);
        self.view = view;
        self.follow();
    }

    pub fn open_dialog(&mut self) {
        let (dir, lang) = (self.shell.target_dir(), self.shell.lang);
        dialog(
            move || workspace::file_dialog(workspace::Dialog::Open, dir.as_deref(), lang),
            |_, app, picked| match picked {
                Ok(Some(path)) => {
                    app.open(&path, false, false, true);
                }
                Ok(None) => {}
                Err(error) => app.shell.fail("toast.openFailed", error),
            },
        );
    }

    /// Asks for a file to link to.
    pub fn pick_file(&mut self, then: impl FnOnce(&mut State, blocks::Chip) + Send + 'static) {
        let (lang, root, ticket) = (self.shell.lang, self.shell.root(), self.ticket());
        dialog(
            move || {
                let path = workspace::file_dialog(workspace::Dialog::Any, None, lang)?;
                Ok(path.map(|path| {
                    let id = root.and_then(|root| links::ensure_link_id(&root, &path).ok());
                    blocks::Chip { page: false, path: text(&path), id }
                }))
            },
            move |_, app, picked: std::io::Result<Option<blocks::Chip>>| match picked {
                Ok(Some(chip)) => {
                    if app.unchanged_since(ticket) {
                        then(app, chip);
                    }
                }
                Ok(None) => {}
                Err(error) => app.shell.fail("toast.pickFailed", error),
            },
        );
    }

    // Tabs.

    pub fn tab_command(&mut self, ui: &BlitzWindow, command: &str, id: &str) {
        let id: u64 = id.parse().unwrap_or(0);
        let index = self.shell.tabs.iter().position(|t| t.id == id);
        let ids = |range: &[Tab]| range.iter().map(|t| t.id).collect::<Vec<_>>();
        match (command, index) {
            ("select", Some(i)) => {
                self.activate(id);
                self.shell.settings_active = false;
                let tab = &mut self.shell.tabs[i];
                tab.missing = tab.path.as_ref().is_some_and(|p| !p.is_file());
                self.shell.remember_tabs();
            }
            ("close", Some(_)) => self.close(vec![id]),
            ("close-others", Some(_)) => {
                let others = self.shell.tabs.iter().map(|t| t.id).filter(|t| *t != id).collect();
                self.close(others);
            }
            ("close-left", Some(i)) => self.close(ids(&self.shell.tabs[..i])),
            ("close-right", Some(i)) => self.close(ids(&self.shell.tabs[i + 1..])),
            ("reveal", Some(i)) => {
                let shown = self.shell.tabs[i].path.as_deref().map(workspace::reveal_in_explorer);
                if let Some(Err(error)) = shown {
                    self.shell.fail("toast.openFailed", error);
                }
            }
            ("rename", Some(i)) => {
                let tab = &self.shell.tabs[i];
                let unnamed = tab.path.is_none() && ["未命名.md", "Untitled.md"].contains(&tab.title.as_str());
                ui.set_tab_rename_text(if unnamed { "" } else { strip_md(&tab.title) }.into());
                self.shell.renaming_tab = Some(id);
            }
            ("cancel-rename", _) => self.shell.renaming_tab = None,
            _ => {}
        }
    }

    pub fn tab_renamed(&mut self, id: &str, name: &str) {
        let Some(id) = self.shell.renaming_tab.take_if(|t| Some(*t) == id.parse().ok()) else { return };
        let name = name.trim();
        let Some(tab) = self.shell.tab_mut(id).filter(|_| !name.is_empty()) else { return };
        match tab.path.clone() {
            Some(path) => self.rename(&path, name, false),
            None => tab.title = with_md(name),
        }
    }

    pub fn tab_moved(&mut self, from: &str, to: &str) {
        let find = |id: &str| self.shell.tabs.iter().position(|t| Some(t.id) == id.parse().ok());
        let (Some(from), to) = (find(from), find(to)) else { return };
        let to = to.unwrap_or(self.shell.tabs.len());
        let tab = self.shell.tabs.remove(from);
        self.shell.tabs.insert(if from < to { to - 1 } else { to }, tab);
        self.shell.remember_tabs();
    }

    // Find and replace.

    pub fn find_open(&mut self, ui: &BlitzWindow, replacement: bool) {
        self.shell.settings_active = false;
        let open = std::mem::replace(&mut self.shell.find.open, true);
        ui.set_find_open(true);
        ui.invoke_focus_find(replacement);
        if !open {
            self.find_for(&ui.get_find_query(), Some(0));
        }
    }

    pub fn find_for(&mut self, query: &str, active: Option<usize>) {
        self.shell.find.query = query.into();
        self.shell.find.active = active;
        self.find_again();
        self.show_notes();
        self.reveal = false;
        self.find_reveal();
    }

    /// Finds the matches in what the document holds now.
    pub fn find_again(&mut self) {
        let find = &mut self.shell.find;
        find.matches.clear();
        if !find.query.is_empty() {
            for leaf in leaves(&self.document.blocks).into_iter().filter(|l| l.kind.is_text()) {
                // Like the old editor, not across changes of formatting.
                let mut at = 0;
                for (text, _) in &leaf.text.mentions().0 {
                    let found = mdnote_core::search::find_matches(&[text], &find.query, Default::default());
                    find.matches.extend(found.iter().map(|m| (leaf.id, at + m.start, at + m.end)));
                    at += text.len();
                }
            }
        }
        find.active = find.active.map(|i| i.min(find.matches.len().saturating_sub(1))).filter(|_| !find.matches.is_empty());
        if find.active.is_none() && !find.matches.is_empty() {
            find.active = Some(0);
        }
    }

    fn find_reveal(&mut self) {
        if let Some((block, from, _)) = self.shell.find.active.and_then(|i| self.shell.find.matches.get(i)).copied() {
            self.slide_to(Place { block, offset: from, upstream: false });
        }
    }

    pub fn find_step(&mut self, by: isize) {
        let count = self.shell.find.matches.len() as isize;
        if count > 0 {
            let at = self.shell.find.active.unwrap_or(0) as isize;
            self.shell.find.active = Some((at + by).rem_euclid(count) as usize);
            self.show_notes();
            self.find_reveal();
        }
    }

    pub fn replace_found(&mut self, with: &str, all: bool) {
        let find = &self.shell.find;
        let ranges = if all {
            find.matches.clone()
        } else {
            find.active.and_then(|i| find.matches.get(i)).copied().into_iter().collect()
        };
        if !ranges.is_empty() {
            if all {
                self.shell.find.active = Some(0);
            }
            let revision = self.document.replace_ranges(&ranges, with);
            self.edit(revision, false);
            self.find_reveal();
        }
    }

    pub fn find_close(&mut self, ui: &BlitzWindow) {
        self.shell.find.open = false;
        ui.set_find_open(false);
        ui.set_find_query("".into());
        ui.set_find_replacement("".into());
        self.find_for("", None);
        ui.invoke_focus_editor();
    }

    /// What is marked in the text, apart from what is being composed.
    pub fn notes(&self) -> crate::blitz_view::Notes {
        let mut notes = crate::blitz_view::Notes::new();
        for (i, (block, from, to)) in self.shell.find.matches.iter().enumerate() {
            let active = self.shell.find.active == Some(i);
            let class = if active { "search-match search-match-active" } else { "search-match" };
            notes.entry(*block).or_default().push(blocks::Note { from: *from, to: *to, class });
        }
        self.invalid_links(&mut notes);
        self.misspelled(&mut notes);
        notes
    }

    pub fn show_notes(&mut self) {
        let notes = self.notes();
        self.view.show_notes(notes);
        self.show_selection();
        self.repaint = true;
    }

    /// Slides a place to just below the top edge; from far away, only the last half screen.
    pub fn slide_to(&mut self, place: Place) {
        let Some(caret) = self.view.caret(place) else { return };
        let limit = (self.view.content_height() - self.view.height()).max(0.);
        let start = self.view.scroll_y();
        let target = (caret.y + start - 48.).clamp(0., limit);
        let half = self.view.height() / 2.;
        let distance = target - start;
        let start = if distance.abs() > half { (target - distance.signum() * half).clamp(0., limit) } else { start };
        self.view.scroll_by(start - self.view.scroll_y());
        self.slide(target, 0.32);
    }

    /// Scrolls to `target` in so many seconds, slower towards the end.
    fn slide(&mut self, target: f32, seconds: f32) {
        let start = self.view.scroll_y();
        self.shell.scroll_target = target;
        self.repaint = true;
        let began = Instant::now();
        self.shell.scroll_timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            with_app(|_, state| {
                let t = (began.elapsed().as_secs_f32() / seconds).min(1.);
                let y = start + (target - start) * (1. - (1. - t).powi(3));
                state.view.scroll_by(y - state.view.scroll_y());
                state.repaint = true;
                if t >= 1. {
                    state.shell.scroll_timer.stop();
                }
            });
        });
    }

    pub fn outline_jump(&mut self, id: i32) {
        let place = Place { block: id as BlockId, offset: 0, upstream: false };
        if self.document.find(place.block).is_some() {
            self.go(place, false);
            self.reveal = false;
            self.slide_to(place);
        }
    }

    // Settings and sync.

    pub fn command(&mut self, ui: &BlitzWindow, command: &str) {
        match command {
            "open" => self.open_dialog(),
            "new" => self.new_note(),
            "save" => self.save(self.shell.active),
            "save-as" => self.save_as(self.shell.active, None),
            "find" => self.find_open(ui, false),
            "replace" => self.find_open(ui, true),
            // The buttons, unlike the keys, also close it; what was looked for stays.
            "toggle-find" | "toggle-replace" if self.shell.find.open => {
                self.shell.find.open = false;
                ui.set_find_open(false);
                ui.invoke_focus_editor();
            }
            "toggle-find" | "toggle-replace" => self.find_open(ui, command == "toggle-replace"),
            "find-next" => self.find_step(1),
            "find-prev" => self.find_step(-1),
            "replace-one" | "replace-all" => self.replace_found(&ui.get_find_replacement(), command == "replace-all"),
            "close-find" => self.find_close(ui),
            "undo" | "redo" => {
                self.undo(command == "redo");
                ui.invoke_focus_editor();
            }
            "reset-zoom" => self.set_zoom(ui, 100),
            "settings" => {
                // What is being entered stays.
                if !self.shell.settings_active {
                    self.show_settings(ui);
                }
                self.shell.settings_open = true;
                self.shell.settings_active = true;
            }
            "close-settings" => {
                self.shell.settings_open = false;
                self.shell.settings_active = false;
            }
            "save-settings" => self.save_settings(ui),
            "test-sync" => self.test_sync(ui),
            "save-sync" => {
                let s = &self.shell.settings;
                let url = ui.get_set_url();
                let same = url.trim().trim_end_matches('/') == s.sync_url
                    && ui.get_set_user() == s.sync_username.as_str()
                    && ui.get_set_password() == s.sync_password.as_str();
                // A test that succeeded has saved what it was about.
                let verified = same && s.sync_verified;
                self.save_sync(ui, verified, true);
            }
            "toggle-sync" => self.command(ui, "save-sync"),
            "sync" => {
                let missing = if !self.shell.configured() {
                    Some(("尚未配置云同步", "Cloud sync is not configured"))
                } else if self.shell.root().is_none() {
                    Some(("尚未设置笔记根目录", "Notes root folder is not set"))
                } else {
                    None
                };
                match missing {
                    Some((zh, en)) => {
                        let message = self.shell.lang.pick(zh, en);
                        self.shell.fail("settings.sync.syncFailed", message);
                    }
                    None => self.sync_now(),
                }
            }
            "foreground" => self.toggle_foreground(ui),
            "update" => self.apply_update(ui),
            "update-later" => ui.set_update_ready(false),
            "pdf" | "html" => self.export(ui, command == "html"),
            "print" => self.print(ui),
            "reveal-export" => {
                if let Err(error) = workspace::reveal_in_explorer(Path::new(ui.get_exported_path().as_str())) {
                    self.shell.fail("toast.openFailed", error);
                }
            }
            "open-export" => match workspace::open_with_default_app(Path::new(ui.get_exported_path().as_str())) {
                Ok(()) => ui.set_export_visible(false),
                Err(error) => self.shell.fail("toast.openFailed", error),
            },
            "close-export" => {
                // Closed too soon, it is not wanted any more.
                self.shell.unwanted.store(true, std::sync::atomic::Ordering::Relaxed);
                ui.set_export_visible(false);
            }
            _ => {}
        }
    }

    /// The note in front as it is now, for a file or a printer.
    fn note(&self) -> Option<export::Note> {
        Some(export::Note {
            blocks: self.document.blocks.clone(),
            title: strip_md(&self.shell.tab()?.title).to_owned(),
            images: self.shell.images_dir(),
            lang: self.shell.lang,
        })
    }

    fn export(&mut self, ui: &BlitzWindow, html: bool) {
        self.cancel_composition();
        let Some(note) = self.note().filter(|_| !ui.get_exporting()) else { return };
        let (dir, lang) = (self.shell.target_dir(), self.shell.lang);
        let name = format!("{}.{}", note.title, if html { "html" } else { "pdf" });
        let failed = if html { "toast.exportHtmlFailed" } else { "toast.exportPdfFailed" };
        dialog(
            move || {
                // Debug aid: the answer of the dialog.
                if let Some(path) = std::env::var_os("MDNOTE_PICK") {
                    return Ok(Some(path.into()));
                }
                let kind = if html { workspace::Dialog::Html(&name) } else { workspace::Dialog::Pdf(&name) };
                workspace::file_dialog(kind, dir.as_deref(), lang)
            },
            move |ui, app, picked: std::io::Result<Option<PathBuf>>| {
                let path = match picked {
                    Ok(Some(path)) => path,
                    Ok(None) => return,
                    Err(error) => return app.shell.fail(failed, error),
                };
                if crate::not_a_note(&path).is_err() {
                    let message = app.shell.lang.pick("不能覆盖笔记文件", "This would replace a note");
                    return app.shell.fail(failed, message);
                }
                ui.set_export_html(html);
                ui.set_exporting(true);
                ui.set_export_visible(true);
                let unwanted = Arc::new(std::sync::atomic::AtomicBool::new(false));
                app.shell.unwanted = unwanted.clone();
                export::on_paper(move || {
                    let make = || {
                        let bytes = if html {
                            Some(export::html(&note).into_bytes())
                        } else {
                            export::pdf(&note, export::LETTER, &unwanted).map_err(|e| e.to_string())?
                        };
                        let Some(bytes) = bytes.filter(|_| !unwanted.load(std::sync::atomic::Ordering::Relaxed)) else {
                            return Ok(None);
                        };
                        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
                        Ok(Some(path))
                    };
                    let result: Result<Option<PathBuf>, String> = make();
                    on_ui(move |ui, app| {
                        ui.set_exporting(false);
                        match result {
                            Ok(Some(path)) => ui.set_exported_path(path.to_string_lossy().as_ref().into()),
                            Ok(None) => (),
                            Err(error) => {
                                ui.set_export_visible(false);
                                app.shell.fail(failed, error);
                            }
                        }
                    });
                });
            },
        );
    }

    /// Shows the pages first, as the old one did.
    fn print(&mut self, ui: &BlitzWindow) {
        self.cancel_composition();
        if let Some(note) = self.note().filter(|_| self.shell.preview.is_none()) {
            self.preview(ui, note, None);
        }
    }

    fn preview(&mut self, ui: &BlitzWindow, note: export::Note, printer: Option<export::Printer>) {
        let wide = (ui.get_preview_width() * ui.window().scale_factor()).round().max(1.) as u32;
        let pages = Rc::new(VecModel::default());
        ui.set_preview_pages(ModelRc::from(pages.clone()));
        ui.set_preview_open(true);
        let own = Arc::new(());
        let whose = Arc::downgrade(&own);
        let asked = Arc::new(Mutex::new(HashSet::new()));
        let ask = export::preview(note.clone(), printer.as_ref(), wide, asked.clone(), move |shown| {
            // Not what an earlier preview still sends.
            if whose.strong_count() == 0 {
                return;
            }
            let whose = whose.clone();
            on_ui(move |ui, app| {
                let Some(preview) = app.shell.preview.as_mut().filter(|_| whose.strong_count() > 0) else { return };
                match shown {
                    export::Shown::Pages(count, paper) => {
                        let ratio = paper.height / paper.width;
                        ui.set_preview_ratio(ratio);
                        preview.paper = Some(paper);
                        preview.pages.set_vec(vec![slint::Image::default(); count]);
                        let high = ui.window().size().height as f32 / ui.window().scale_factor();
                        app.preview_seen(0, (high / (ui.get_preview_width() * ratio + 16.)) as i32);
                    }
                    export::Shown::Page(i, pixels) if preview.asked.lock().unwrap().contains(&i) => preview.pages.set_row_data(i, slint::Image::from_rgba8_premultiplied(pixels)),
                    _ => {}
                }
            });
        });
        self.shell.preview = Some(Preview { note, printer, paper: None, ask, pages, asked, _own: own });
    }

    /// Draws the pages that can be seen, and lets go of those far away.
    fn preview_seen(&mut self, first: i32, last: i32) {
        let Some(preview) = &mut self.shell.preview else { return };
        let near = |by: i32| (first - by).max(0) as usize..=(last + by).max(0) as usize;
        let mut asked = preview.asked.lock().unwrap();
        let far: Vec<usize> = asked.iter().copied().filter(|i| !near(4).contains(i)).collect();
        for i in far {
            asked.remove(&i);
            preview.pages.set_row_data(i, slint::Image::default());
        }
        for i in near(1).filter(|i| *i < preview.pages.row_count()) {
            if asked.insert(i) {
                let _ = preview.ask.send(i);
            }
        }
    }

    fn preview_done(&mut self, ui: &BlitzWindow, print: bool) {
        let Some(preview) = self.shell.preview.take() else { return };
        preview.asked.lock().unwrap().clear();
        ui.set_preview_open(false);
        ui.set_preview_pages(ModelRc::default());
        let Preview { note, printer, paper, .. } = preview;
        match printer {
            _ if !print => {}
            Some(printer) => self.put_on_paper(note, printer),
            None => dialog(export::Printer::choose, move |ui, app, printer| match printer {
                // On other paper the pages are others, which are to be seen too.
                Ok(Some(printer)) if printer.paper() != paper => app.preview(ui, note, Some(printer)),
                Ok(Some(printer)) => app.put_on_paper(note, printer),
                Ok(None) => (),
                Err(error) => app.print_failed(error),
            }),
        }
    }

    fn print_failed(&mut self, error: String) {
        let message = self.shell.lang.pick("打印失败", "Printing failed");
        self.shell.say(format!("{message}: {error}"));
    }

    fn put_on_paper(&mut self, note: export::Note, printer: export::Printer) {
        export::on_paper(move || {
            if let Err(error) = printer.print(&note).map_err(|e| e.to_string()) {
                on_ui(|_, app| app.print_failed(error));
            }
        });
    }

    pub fn set_zoom(&mut self, ui: &BlitzWindow, zoom: i32) {
        self.shell.zoom = zoom.clamp(50, 150);
        ui.set_zoom(self.shell.zoom);
        resize(ui, self);
        self.moved = true;
    }

    /// Keys that work wherever the focus is; returns whether this was one.
    pub fn shortcut(&mut self, ui: &BlitzWindow, logical: &Key, physical: winit::keyboard::PhysicalKey) -> bool {
        use winit::keyboard::{KeyCode::*, PhysicalKey::Code};
        if !self.modifiers.control_key() || self.modifiers.alt_key() || self.modifiers.super_key() {
            return false;
        }
        let zoom = match physical {
            Code(Equal | NumpadAdd) => Some(self.shell.zoom + 10),
            Code(Minus | NumpadSubtract) => Some(self.shell.zoom - 10),
            Code(Digit0 | Numpad0) => Some(100),
            _ => None,
        };
        if let Some(zoom) = zoom.filter(|_| !self.shell.settings_active) {
            self.set_zoom(ui, zoom);
            return true;
        }
        let Key::Character(letter) = logical else { return false };
        let command = match letter.to_lowercase().as_str() {
            "s" if self.modifiers.shift_key() => "save-as",
            "s" => "save",
            "o" => "open",
            "n" => "new",
            "f" => "find",
            "h" => {
                // The old editor also saw it as its own key.
                if self.modifiers.shift_key() && ui.get_editor_focused() && !self.shell.settings_active {
                    self.toggle_other(|m| m.highlight.is_some(), |m, on| m.highlight = on.then(String::new));
                }
                "replace"
            }
            "w" => {
                self.close(vec![self.shell.active]);
                return true;
            }
            _ => return false,
        };
        self.cancel_composition();
        self.command(ui, command);
        true
    }

    fn show_settings(&mut self, ui: &BlitzWindow) {
        let s = &self.shell.settings;
        ui.set_set_language(match s.language.as_str() {
            "zh" => 0,
            "en" => 1,
            _ => 2,
        });
        ui.set_set_numbering(s.outline_auto_number);
        ui.set_set_grammar(s.grammar_check_enabled);
        ui.set_set_sync(s.sync_enabled);
        ui.set_set_url(s.sync_url.as_str().into());
        ui.set_set_user(s.sync_username.as_str().into());
        ui.set_set_password(s.sync_password.as_str().into());
        ui.set_set_interval(slint::format!("{}", s.sync_interval_minutes.clamp(1, LONGEST)));
        ui.set_test_state(0);
        ui.set_settings_saved(false);
    }

    fn save_settings(&mut self, ui: &BlitzWindow) {
        let language = ["zh", "en", "system"][ui.get_set_language().clamp(0, 2) as usize];
        match config::save_app_settings(&self.shell.config, language.into(), ui.get_set_numbering(), ui.get_set_grammar()) {
            Ok(settings) => {
                self.shell.lang = Lang::resolve(&settings.language, &system_language()).make_current();
                self.shell.settings = allowed(settings);
                self.derive();
                self.plan_spelling();
            }
            Err(error) => self.shell.fail("toast.saveSettingsFailed", error),
        }
    }

    fn save_sync(&mut self, ui: &BlitzWindow, verified: bool, tell: bool) {
        let interval = config::interval(&ui.get_set_interval());
        let result = config::update_settings(&self.shell.config, |s| {
            s.sync_enabled = ui.get_set_sync();
            s.sync_url = ui.get_set_url().trim().trim_end_matches('/').into();
            s.sync_username = ui.get_set_user().into();
            s.sync_password = ui.get_set_password().into();
            s.sync_interval_minutes = interval;
            s.sync_verified = verified && !s.sync_url.is_empty() && !s.sync_username.is_empty() && !s.sync_password.is_empty();
        });
        match result {
            Ok(settings) => {
                self.shell.settings = allowed(settings);
                self.plan_sync(false);
                if tell {
                    ui.set_settings_saved(true);
                    self.shell.feedback.start(slint::TimerMode::SingleShot, Duration::from_secs(2), || {
                        with_app(|ui, _| ui.set_settings_saved(false));
                    });
                }
            }
            Err(error) => self.shell.fail("toast.saveSettingsFailed", error),
        }
    }

    fn remote(&self, url: &str, username: &str, password: &str) -> sync::Remote {
        sync::Remote {
            url: url.trim().trim_end_matches('/').into(),
            username: username.into(),
            password: password.into(),
            lang: self.shell.lang,
            timeout: None,
        }
    }

    fn test_sync(&mut self, ui: &BlitzWindow) {
        ui.set_test_state(1);
        let entered = |ui: &BlitzWindow| (ui.get_set_url(), ui.get_set_user(), ui.get_set_password());
        let tested = entered(ui);
        let remote = self.remote(&tested.0, &tested.1, &tested.2);
        aside(
            move || sync::test_connection(&remote),
            move |ui, app, result| match result {
                // The answer is about something else than what is entered by now.
                _ if entered(ui) != tested => {
                    if ui.get_test_state() == 1 {
                        ui.set_test_state(0);
                    }
                }
                Ok(()) => {
                    ui.set_test_state(2);
                    app.save_sync(ui, true, false);
                }
                Err(message) => {
                    ui.set_test_state(3);
                    ui.set_test_message(message.into());
                }
            },
        );
    }

    /// Something was changed here that the cloud does not have; a save is synced after 10 s.
    fn local_change(&mut self, saved: bool) {
        self.shell.sync.local += 1;
        if saved {
            self.shell.sync.pending = false;
            self.shell.save_sync.start(slint::TimerMode::SingleShot, Duration::from_secs(10), || {
                with_app(|_, app| {
                    app.shell.sync.pending = true;
                    app.pending_sync();
                });
            });
        }
    }

    fn pending_sync(&mut self) {
        if self.shell.sync.pending && !self.shell.sync.running && !self.shell.sync.held {
            self.shell.sync.pending = false;
            if self.shell.settings.sync_enabled && self.shell.configured() {
                self.sync_now();
            }
        }
    }

    /// Wakes up when the next sync is due, not before.
    fn plan_sync(&mut self, start: bool) {
        let s = &self.shell.settings;
        if !s.sync_enabled || !self.shell.configured() {
            return self.shell.sync_timer.stop();
        }
        let interval = s.sync_interval_minutes.clamp(1, LONGEST) * 60;
        let since = chrono::DateTime::parse_from_rfc3339(&s.last_sync_time)
            .map_or(interval, |t| (chrono::Utc::now() - t.to_utc()).num_seconds());
        let wait = (interval - since).clamp(if start { 10 } else { 1 }, interval) as u64;
        self.shell.sync_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(wait), || {
            with_app(|_, app| app.sync_now());
        });
    }

    pub fn sync_now(&mut self) {
        let shell = &mut self.shell;
        if shell.sync.running || shell.sync.held || !shell.configured() || shell.root().is_none() {
            return;
        }
        shell.sync.running = true;
        shell.sync.started = shell.sync.local;
        let (config, manifest) = (shell.config.clone(), shell.data.join("syncstate.json"));
        let (history, unsaved) = (shell.history(), shell.unsaved.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        shell.sync.cancel = cancel.clone();
        let (ending, done) = mpsc::channel::<()>();
        shell.sync.done = Some(done);
        let open = self.contents();
        let s = &self.shell.settings;
        let remote = self.remote(&s.sync_url, &s.sync_username, &s.sync_password);
        aside(
            move || {
                let protected = |path: &Path| unsaved.lock().is_ok_and(|set| set.iter().any(|p| same_path(p, path)));
                // Dropped at the end, which `before_exit` waits for.
                let _ending = ending;
                let result = sync::perform(&remote, &history, &manifest, &protected, &open, &cancel);
                // Stopped by the window closing, it says nothing about the account.
                let stopped = !result.success && cancel.load(std::sync::atomic::Ordering::Relaxed);
                let settings = (!stopped).then(|| {
                    config::update_settings(&config, |s| {
                        s.last_sync_time = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                        s.last_sync_error = if result.success { String::new() } else { result.message.clone() };
                    })
                });
                (result, settings)
            },
            |_, app, (result, settings)| {
                app.shell.sync.running = false;
                if let Some(Ok(settings)) = settings {
                    app.shell.settings.last_sync_time = settings.last_sync_time;
                    app.shell.settings.last_sync_error = settings.last_sync_error;
                }
                if result.success {
                    app.shell.sync.synced = app.shell.sync.started;
                } else {
                    app.shell.fail("settings.sync.syncFailed", result.message);
                }
                // Pictures may have arrived.
                if app.view.misses_images() {
                    app.new_view();
                    app.reveal = false;
                }
                app.reload_tabs();
                app.plan_sync(false);
                app.pending_sync();
            },
        );
    }

    /// Takes over what a sync changed on disk.
    fn reload_tabs(&mut self) {
        self.shell.refresh_tree();
        let open: Vec<(u64, u64, PathBuf)> = self.shell.tabs.iter().filter_map(|t| Some((t.id, t.saves, t.path.clone()?))).collect();
        let history = self.shell.history();
        self.shell.work(
            move || {
                let read = |(id, saves, path): (u64, u64, PathBuf)| (id, saves, notes::read(&history, &path).map_err(|_| path.is_file()), path);
                open.into_iter().map(read).collect::<Vec<_>>()
            },
            |_, app, files| {
                for (id, saves, content, path) in files {
                    let active = id == app.shell.active;
                    let dirty = app.dirty(id);
                    let saved = app.document.saved.clone();
                    let Some(tab) = app.shell.tab_mut(id).filter(|t| t.path.as_ref() == Some(&path) && t.saving.is_none() && t.saves == saves) else { continue };
                    let content = match content {
                        Ok(content) => content,
                        Err(exists) => {
                            tab.missing = !exists;
                            continue;
                        }
                    };
                    tab.missing = false;
                    let baseline = if active { &saved } else { tab.parked.as_ref().map_or(&tab.text, |d| &d.saved) };
                    if content == *baseline {
                        continue;
                    }
                    if dirty {
                        let message = app.shell.lang.pick(
                            "云端文档已更新；你的未保存修改已保留，保存时将另存冲突副本。",
                            "Cloud document changed. Your edits are kept and will save as a conflict copy.",
                        );
                        app.shell.say(message);
                    } else if active {
                        app.document = Document::parse(content);
                        app.show_document();
                    } else {
                        tab.parked = None;
                        tab.text = content;
                    }
                }
            },
        );
    }

    // The icon picker.

    pub fn menu_opened(&mut self, ui: &BlitzWindow, name: &str, target: &str) {
        if name.is_empty() {
            self.menus_closed();
        }
        match name {
            // Closed: the pictures of the icon picker are not needed any more.
            "" => {
                ui.set_emoji_entries(ModelRc::default());
                ui.set_emoji_recent(ModelRc::default());
            }
            "tab" => {
                let index = self.shell.tabs.iter().position(|t| Some(t.id) == target.parse().ok());
                let Some(index) = index else { return };
                ui.set_tab_has_others(self.shell.tabs.len() > 1);
                ui.set_tab_has_left(index > 0);
                ui.set_tab_has_right(index + 1 < self.shell.tabs.len());
                ui.set_tab_has_path(self.shell.tabs[index].path.is_some());
            }
            "emoji" => {
                let path = PathBuf::from(target);
                let entry = self.shell.tree.children.get(&parent(&path)).and_then(|e| e.iter().find(|e| e.path == path));
                let current = entry.map(|e| e.emoji.clone()).unwrap_or_default();
                let recent = self.shell.root().and_then(|root| icons::get_recent_file_emojis(&root).ok()).unwrap_or_default();
                let recent = supported_recent_emojis(&recent, EMOJI_CATALOGUE).into_iter().map(|e| (e, ""));
                ui.set_emoji_recent(emoji_items(recent.collect()));
                let icons = ["☺", "☝", "❀", "☕", "✈", "⚽", "⌨", "♯", "⚑"];
                let coloured = ["☝", "☕", "⚽"];
                let glyphs = crate::blitz_view::emoji_images(&coloured, EMOJI_SIZE);
                let glyph = |icon| coloured.iter().position(|c| *c == icon).map(|i| glyphs[i].clone());
                let categories = EMOJI_CATALOGUE.iter().zip(icons).map(|(c, icon)| EmojiCategory {
                    has_glyph: glyph(icon).is_some(),
                    glyph: glyph(icon).unwrap_or_default(),
                    id: c.id.into(),
                    label_key: c.label_key.into(),
                    icon: icon.into(),
                });
                ui.set_emoji_categories(ModelRc::new(VecModel::from(categories.collect::<Vec<_>>())));
                let category = EMOJI_CATALOGUE.iter().find(|c| c.entries.iter().any(|e| e.emoji == current)).unwrap_or(&EMOJI_CATALOGUE[0]);
                ui.set_emoji_current(current.into());
                ui.set_emoji_error(SharedString::new());
                self.shell.emoji_target = Some(path);
                self.emoji_category(ui, category.id);
            }
            _ => {}
        }
    }


    pub fn emoji_category(&mut self, ui: &BlitzWindow, id: &str) {
        let Some(category) = EMOJI_CATALOGUE.iter().find(|c| c.id == id) else { return };
        ui.set_emoji_category(id.into());
        ui.set_emoji_category_label(self.shell.lang.text(category.label_key).into());
        ui.set_emoji_entries(emoji_items(category.entries.iter().map(|e| (e.emoji, e.name)).collect()));
    }

    pub fn emoji_picked(&mut self, emoji: &str) {
        let Some((path, root)) = self.shell.emoji_target.clone().zip(self.shell.root()) else { return };
        with_window(|ui| match icons::set_file_emoji(&root, &path, emoji) {
            Ok(()) => {
                ui.set_popup(SharedString::new());
                self.local_change(false);
                self.shell.refresh_tree();
            }
            // It stays open for another try.
            Err(error) => ui.set_emoji_error(slint::format!("{}: {error}", self.shell.lang.text("emoji.saveFailed"))),
        });
    }

    /// Brings the window in line with the state; cheap when nothing changed.
    pub fn show_shell(&mut self, ui: &BlitzWindow) {
        let tabs: Vec<TabItem> = self
            .shell
            .tabs
            .iter()
            .map(|t| TabItem {
                id: slint::format!("{}", t.id),
                title: strip_md(&t.title).into(),
                path: t.path.as_deref().map(text).unwrap_or_default().into(),
                is_dirty: self.dirty(t.id),
                is_missing: t.missing,
                is_renaming: self.shell.renaming_tab == Some(t.id),
            })
            .collect();
        if let Ok(mut unsaved) = self.shell.unsaved.lock() {
            *unsaved = tabs.iter().filter(|t| t.is_dirty && !t.path.is_empty()).map(|t| PathBuf::from(t.path.as_str())).collect();
        }
        let unsynced = self.shell.sync.local != self.shell.sync.synced || tabs.iter().any(|t| t.is_dirty);
        set(&self.shell.shown_tabs, tabs);
        ui.set_active_tab(slint::format!("{}", self.shell.active));
        ui.set_note_title(self.shell.tab().map(|t| strip_md(&t.title).into()).unwrap_or_default());
        ui.set_can_undo(self.document.can_undo());
        ui.set_can_redo(self.document.can_redo());
        self.shell.shown = Some(self.shown_now());

        let mut rows = self.shell.rows();
        // A hint is as high as its words.
        let scale = ui.window().scale_factor();
        let hint = ((12.5 * 1.0791 * scale).round() + (12.5 * 0.251 * scale).round()) / scale + 8.;
        let mut top = 0.;
        for row in &mut rows {
            (row.top, row.height) = (top, if row.is_loading || row.is_empty_hint { hint } else { 28. });
            top += row.height;
        }
        ui.set_rows_height(top);
        ui.set_root_empty(rows.is_empty());
        set(&self.shell.shown_rows, rows);
        let shell = &self.shell;
        let root = shell.root();
        ui.set_has_root(root.is_some());
        ui.set_root_name(file_name(Path::new(&shell.settings.root_dir)).into());
        ui.set_root_selected(root.is_some() && shell.tree.selected.as_ref().map(|s| &s.0) == root.as_ref());
        ui.set_root_drop_active(root.is_some() && shell.tree.over.as_ref().map(|o| &o.0) == root.as_ref());
        ui.set_ghost(shell.tree.dragging.is_some());
        if let Some((_, label, folder)) = &shell.tree.dragging {
            ui.set_ghost_label(label.as_str().into());
            ui.set_ghost_dir(*folder);
        }
        ui.set_settings_open(shell.settings_open);
        ui.set_settings_active(shell.settings_active);
        ui.set_zoom(shell.zoom);
        ui.set_toast(shell.toast.as_str().into());
        ui.global::<crate::Texts>().set_language(match shell.lang {
            Lang::Zh => 0,
            Lang::En => 1,
        });
        ui.global::<crate::Theme>().set_scale(ui.window().scale_factor());
        ui.set_find_count(shell.find.matches.len() as i32);
        ui.set_find_index(shell.find.active.map_or(-1, |i| i as i32));

        ui.set_confirm_visible(shell.asking.is_some());
        match &shell.asking {
            Some(Asking::Close { missing, .. }) => ui.set_confirm_mode(i32::from(*missing)),
            Some(Asking::Delete { path, dir }) => {
                let name = file_name(path);
                let kind = shell.lang.text(if *dir { "confirm.deleteFolder" } else { "confirm.deleteFile" });
                ui.set_confirm_mode(2);
                ui.set_confirm_message(shell.lang.format("confirm.deleteTitle", &[("type", kind), ("name", &name)]).into());
            }
            None => {}
        }

        let s = &shell.settings;
        let configured = shell.configured();
        let done = sync_time(&s.last_sync_time, shell.lang);
        let failed = !s.last_sync_error.is_empty();
        ui.set_sync_enabled(s.sync_enabled);
        ui.set_sync_configured(configured);
        ui.set_syncing(shell.sync.running);
        ui.set_sync_possible(s.sync_verified && configured && !shell.sync.running);
        ui.set_sync_tip(if failed { s.last_sync_error.as_str().into() } else { SharedString::new() });
        ui.set_root_path(s.root_dir.as_str().into());
        let (state, message) = match &done {
            _ if shell.sync.running => (3, shell.lang.text("statusbar.sync.syncing").into()),
            _ if failed => (2, shell.lang.text("statusbar.sync.failed").into()),
            _ if unsynced => (3, shell.lang.text("statusbar.sync.pending").into()),
            Some(time) => (1, shell.lang.format("statusbar.sync.synced", &[("time", time)])),
            None => (0, shell.lang.text("statusbar.sync.never").into()),
        };
        ui.set_sync_state(state);
        ui.set_sync_text(message.into());
        ui.set_last_sync(done.unwrap_or_else(|| shell.lang.text("settings.sync.never").into()).into());
        if self.repaint || self.moved {
            ui.window().request_redraw();
        }
    }

    /// Whether the tab bar and buttons are behind the document.
    pub fn shell_behind(&self) -> bool {
        self.shell.shown != Some(self.shown_now())
    }

    fn shown_now(&self) -> (u64, bool, bool, bool, usize) {
        let document = &self.document;
        (self.shell.active, document.dirty(), document.can_undo(), document.can_redo(), self.shell.find.matches.len())
    }
}

/// Device pixels of an icon's picture; shown at half of that or less.
const EMOJI_SIZE: u32 = 48;

fn emoji_items(emojis: Vec<(&str, &str)>) -> ModelRc<EmojiItem> {
    let images = crate::blitz_view::emoji_images(&emojis.iter().map(|e| e.0).collect::<Vec<_>>(), EMOJI_SIZE);
    let items = emojis.iter().zip(images).map(|((emoji, name), glyph)| EmojiItem {
        emoji: (*emoji).into(),
        name: (*name).into(),
        glyph,
        has_glyph: true,
    });
    ModelRc::new(VecModel::from(items.collect::<Vec<_>>()))
}

/// The system's colour dialog, which begins with the colour `now`; the answer is "#rrggbb".
pub(super) fn pick_system_color(now: &str, then: impl FnOnce(&mut State, String) + Send + 'static) {
    use windows::Win32::{
        Foundation::COLORREF,
        UI::Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW},
    };
    let now = rgb(now).unwrap_or([0xff, 0xff, 0]);
    dialog(
        move || {
            let mut custom = [COLORREF(0xff_ffff); 16];
            let mut choice = CHOOSECOLORW {
                lStructSize: size_of::<CHOOSECOLORW>() as u32,
                rgbResult: COLORREF(u32::from_le_bytes([now[0], now[1], now[2], 0])),
                lpCustColors: custom.as_mut_ptr(),
                Flags: CC_FULLOPEN | CC_RGBINIT,
                ..Default::default()
            };
            let [r, g, b, _] = unsafe { ChooseColorW(&mut choice) }.as_bool().then_some(choice.rgbResult.0)?.to_le_bytes();
            Some(format!("#{r:02x}{g:02x}{b:02x}"))
        },
        |_, state, color| {
            if let Some(color) = color {
                then(state, color);
            }
        },
    );
}

/// "#rrggbb", "#rgb" or "rgb(r, g, b)", as notes have colours.
fn rgb(color: &str) -> Option<[u8; 3]> {
    let color = color.trim();
    if let Some(hex) = color.strip_prefix('#') {
        let digits: Vec<u8> = hex.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<_>>()?;
        return match digits[..] {
            [r, g, b] => Some([r * 17, g * 17, b * 17]),
            [a, b, c, d, e, f] => Some([a * 16 + b, c * 16 + d, e * 16 + f]),
            _ => None,
        };
    }
    let parts: Vec<u8> = color.strip_prefix("rgb(")?.strip_suffix(')')?.split(',').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

pub(super) fn with_window(then: impl FnOnce(&BlitzWindow)) {
    if let Some(ui) = APP.with(|app| app.borrow().as_ref().and_then(|a| a.0.upgrade())) {
        then(&ui);
    }
}

/// Shows a system dialog from a thread of its own; the window takes no input meanwhile.
pub(super) fn dialog<T: Send + 'static>(
    show: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&BlitzWindow, &mut State, T) + Send + 'static,
) {
    use windows::Win32::UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::SetForegroundWindow};
    let enable = |ui: &BlitzWindow, on: bool| {
        if let Some(hwnd) = window_handle(ui) {
            unsafe {
                let _ = EnableWindow(hwnd, on);
                if on {
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
    };
    with_window(|ui| enable(ui, false));
    aside(show, move |ui, state, result| {
        enable(ui, true);
        then(ui, state, result);
    });
}

pub(super) fn window_handle(ui: &BlitzWindow) -> Option<windows::Win32::Foundation::HWND> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let mut handle = None;
    ui.window().with_winit_window(|window| {
        if let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw()) {
            handle = Some(windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _));
        }
    });
    handle
}

/// The row of the tree at a point of the window: its path, whether it takes entries, and whether
/// the point is in its lower half.
fn row_at(ui: &BlitzWindow, x: f32, y: f32) -> Option<(String, bool, bool)> {
    let root = Some((String::new(), true, false));
    // Below the header.
    if x < 0. || x > ui.get_sidebar_size() || y < 34. || y > ui.get_rows_bottom() {
        return None;
    }
    let at = y - ui.get_rows_y() - ui.get_rows_scroll();
    if at < 0. {
        return root;
    }
    match ui.get_rows().iter().find(|r| at < r.top + r.height) {
        Some(row) if !row.path.is_empty() => Some((row.path.into(), row.is_dir, at >= row.top + row.height / 2.)),
        Some(_) => None,
        None => root,
    }
}

/// Connects the window's callbacks to the state.
pub(super) fn connect(ui: &BlitzWindow, state: &Rc<RefCell<State>>) {
    APP.with(|app| *app.borrow_mut() = Some((ui.as_weak(), state.clone())));
    ui.global::<crate::Texts>().on_get(|key, language| {
        let lang = if language == 1 { Lang::En } else { Lang::Zh };
        lang.text(&key).into()
    });
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    {
        let shell = &state.borrow().shell;
        ui.set_tabs(shell.shown_tabs.clone().into());
        ui.set_rows(shell.shown_rows.clone().into());
        ui.set_outline_items(shell.shown_outline.clone().into());
        ui.set_table_bits(shell.shown_bits.clone().into());
    }
    ui.on_handle_event(|step, x, y| {
        with_app(|ui, state| {
            let zoom = state.zoom();
            state.handle_event(ui, step, (x - ui.get_area_x()) / zoom, (y - ui.get_area_y()) / zoom);
        });
    });
    ui.on_word_picked(|word| with_app(|ui, state| state.word_picked(ui, Some(&word))));
    ui.on_text_command(|command| with_app(|ui, state| state.text_command(ui, &command)));
    ui.on_word_known(|| with_app(|ui, state| state.word_picked(ui, None)));
    ui.on_resize_window(|edge| {
        use winit::window::ResizeDirection::*;
        with_window(|ui| {
            ui.window().with_winit_window(|w| match [North, South, East, West, NorthEast, NorthWest, SouthEast, SouthWest].get(edge as usize) {
                Some(direction) => w.drag_resize_window(*direction),
                None => w.drag_window(),
            });
        });
    });
    ui.on_image_command(|command| with_app(|ui, state| state.picture_command(ui, &command)));
    ui.on_table_command(|command| with_app(|ui, state| state.table_command(ui, &command)));
    ui.on_cell_menu_hovered(|over| with_app(|_, state| state.hover_cell_menu(over)));
    ui.on_table_scrolled(|offset| with_app(|_, state| state.scroll_table(offset)));
    ui.on_block_command(|command, key| with_app(|ui, state| state.block_command(ui, &command, &key)));
    ui.on_slash_picked(|key| {
        with_app(|ui, state| {
            ui.invoke_focus_editor();
            state.slash_pick(&key);
        });
    });
    ui.on_slash_pointed(|i| with_app(|_, state| state.slash_point(i as usize)));
    ui.on_format(|command| {
        with_app(|ui, state| {
            ui.invoke_focus_editor();
            state.format_command(&command);
        });
    });
    ui.on_colors_wanted(|kind, x, y| with_app(|ui, state| state.open_colors(ui, &kind, x, y)));
    ui.on_color_picked(|kind, color| {
        with_app(|ui, state| {
            ui.invoke_focus_editor();
            match kind {
                0 => state.pick_color(None),
                1 => state.pick_color(Some(format!("#{:02x}{:02x}{:02x}", color.red(), color.green(), color.blue()))),
                _ => state.custom_color(),
            }
            ui.set_popup(SharedString::new());
        });
    });
    ui.on_language_picked(|language| {
        with_app(|ui, state| {
            ui.invoke_focus_editor();
            state.pick_language(&language);
            ui.set_popup(SharedString::new());
        });
    });
    ui.on_link_action(|choice| with_app(|ui, state| state.link_answer(ui, choice)));
    ui.on_focus_moved(|focused| {
        // It may move while the state is in use.
        let _ = slint::invoke_from_event_loop(move || {
            with_app(|_, state| {
                if !focused {
                    state.close_slash();
                }
                let before = blitz_paint::SELECTION_ACTIVE.swap(focused, std::sync::atomic::Ordering::Relaxed);
                state.repaint |= before != focused && !state.document.selection.collapsed();
                state.moved = true;
            });
        });
    });
    ui.on_command(|command| with_app(|ui, state| state.command(ui, &command)));
    ui.on_tab_command(|command, id| with_app(|ui, state| state.tab_command(ui, &command, &id)));
    ui.on_tab_moved(|from, to| with_app(|_, state| state.tab_moved(&from, &to)));
    ui.on_tab_renamed(|id, name| with_app(|_, state| state.tab_renamed(&id, &name)));
    ui.on_tree_command(|command, path| with_app(|ui, state| state.tree_command(ui, &command, &path)));
    ui.on_tree_clicked(|path, folder| with_app(|_, state| state.tree_clicked(&path, folder)));
    ui.on_tree_renamed(|path, name| with_app(|_, state| state.tree_renamed(&path, &name)));
    ui.on_tree_new_entry(|name| with_app(|_, state| state.tree_new_entry(&name)));
    ui.on_tree_drag(|path, label, folder, x, y, step| {
        with_app(|ui, state| {
            ui.set_ghost_x(x);
            ui.set_ghost_y(y);
            let start = (step == 0).then(|| (path.to_string(), label.to_string(), folder));
            state.tree_drag(row_at(ui, x, y), start, step);
        });
    });
    ui.on_outline_jump(|id| {
        with_app(|ui, state| {
            ui.invoke_focus_editor();
            state.outline_jump(id);
        });
    });
    ui.on_menu_opened(|name, target| with_app(|ui, state| state.menu_opened(ui, &name, &target)));
    ui.on_emoji_picked(|emoji| with_app(|_, state| state.emoji_picked(&emoji)));
    ui.on_emoji_category_picked(|id| with_app(|ui, state| state.emoji_category(ui, &id)));
    ui.on_preview_seen(|first, last| with_app(|_, state| state.preview_seen(first, last)));
    ui.on_preview_done(|print| {
        with_app(|ui, state| {
            state.preview_done(ui, print);
            ui.invoke_focus_editor();
        });
    });
    ui.on_find_changed(|query| with_app(|_, state| state.find_for(&query, Some(0))));
    ui.on_confirm_action(|choice| {
        with_app(|ui, state| {
            state.answer(choice);
            // Not while there is a next question, whose keys the dialog takes.
            if state.shell.asking.is_none() {
                ui.invoke_focus_editor();
            }
        });
    });
}

/// Tests and scripted runs write only copies, never the user's notes.
const READ_ONLY_COPY: &str = "测试运行只写入 build\\test-workspace 和临时文件夹内的副本";

fn guarded() -> bool {
    cfg!(any(test, debug_assertions)) || std::env::var_os("MDNOTE_BLITZ_SCRIPT").is_some()
}

fn may_write(path: &Path) -> bool {
    !guarded() || is_test_copy(path)
}

/// Everything that changes notes starts from the root: without one that is there (or, in a
/// test, is a copy) nothing is changed.
pub(super) fn allowed(mut settings: Settings) -> Settings {
    let root = Path::new(&settings.root_dir);
    if !may_write(root) || !root.is_dir() {
        settings.root_dir.clear();
    }
    settings
}

/// `picture` averaged down to fit so many pixels; none when it is not larger.
pub fn shrunk(picture: &slint::Image, width: f32, height: f32) -> Option<slint::Image> {
    let from = picture.size();
    let scale = (width / from.width as f32).min(height / from.height as f32);
    if !(scale > 0. && scale < 1.) {
        return None;
    }
    let source = picture.to_rgba8_premultiplied()?;
    Some(slint::Image::from_rgba8_premultiplied(averaged(source.as_bytes(), (from.width, from.height), scale)))
}

/// RGBA pixels averaged down to `scale` of their size.
pub fn averaged(pixels: &[u8], (width, height): (u32, u32), scale: f32) -> export::Pixels {
    let side = |n: u32| ((n as f32 * scale).round() as u32).max(1);
    let mut out = export::Pixels::new(side(width), side(height));
    let (columns, rows) = (width as f32 / out.width() as f32, height as f32 / out.height() as f32);
    // How much of each source pixel is in the output pixel `n`.
    let parts = |n: u32, step: f32, end: u32| {
        let (start, stop) = (n as f32 * step, (n + 1) as f32 * step);
        (start as u32..(stop.ceil() as u32).min(end)).map(move |i| (i, stop.min(i as f32 + 1.) - start.max(i as f32)))
    };
    let wide = out.width();
    for (i, pixel) in out.make_mut_slice().iter_mut().enumerate() {
        let mut sum = [0f32; 4];
        for (y, h) in parts(i as u32 / wide, rows, height) {
            for (x, w) in parts(i as u32 % wide, columns, width) {
                let at = (y as usize * width as usize + x as usize) * 4;
                for (sum, v) in sum.iter_mut().zip(&pixels[at..at + 4]) {
                    *sum += *v as f32 * w * h;
                }
            }
        }
        let [r, g, b, a] = sum.map(|v| (v / (columns * rows)).round() as u8);
        *pixel = slint::Rgba8Pixel { r, g, b, a };
    }
    out
}
