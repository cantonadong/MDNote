//! Pictures: their menu, their size, and putting them into the note (Editor.svelte).

use super::{shell::with_app, *};
use crate::blitz_view::Area;
use mdnote_core::images;
use std::path::PathBuf;

/// The bars at both sides of a picture that change its size.
const BAR: (f32, f32) = (7., 32.);

pub struct Resize {
    id: BlockId,
    right: bool,
    at: f32,
    /// The width of the picture at first, and what the whole text column has.
    width: f32,
    column: f32,
    most: f32,
    percent: f64,
}

/// A picture that is on its way into the note.
pub enum Source {
    /// A file or an address.
    Path(String),
    /// Pixels from the clipboard.
    Pixels(arboard::ImageData<'static>),
}

fn bars(frame: Area) -> [Area; 2] {
    let y = frame.y + (frame.height - BAR.1) / 2.;
    [frame.x + 10., frame.x + frame.width - 10. - BAR.0].map(|x| Area { x, y, width: BAR.0, height: BAR.1 })
}

impl State {
    fn picture(&self, id: BlockId) -> Option<Picture> {
        match &self.document.find(id)?.kind {
            Kind::Image(picture) => Some(picture.clone()),
            _ => None,
        }
    }

    /// The picture whose bars are shown.
    fn barred(&mut self) -> Option<(BlockId, Area)> {
        let id = self.over.resize.as_ref().map(|r| r.id).or(self.over.picture)?;
        self.view.picture_area(id).map(|area| (id, area))
    }

    /// Follows the pointer; returns its shape over a bar.
    pub fn hover_picture(&mut self, at: Option<(f32, f32)>) -> Option<i32> {
        self.over.picture = at.and_then(|(x, y)| self.view.picture_at(x, y)).map(|(id, _)| id);
        let (_, frame) = self.barred()?;
        let (x, y) = at?;
        bars(frame).iter().any(|b| contains(*b, x, y)).then_some(7)
    }

    /// A press on a picture: on a bar it changes the size, elsewhere it may begin to drag the
    /// block. Returns whether it was on a bar or in blocks that are chosen, which stay so.
    pub fn press_picture(&mut self, ui: &BlitzWindow, x: f32, y: f32) -> bool {
        self.hover_picture(Some((x, y)));
        let Some((id, frame)) = self.barred() else { return false };
        let Some(side) = bars(frame).iter().position(|b| contains(*b, x, y)) else {
            let inside = self.document.cell_of(id).is_some();
            return !inside && self.hold_picture(id, x, y);
        };
        let column = self.view.column_area().width.max(120.);
        let edge = 24.;
        let room = if side == 1 { self.view.width() - edge - frame.x } else { frame.x + frame.width - edge };
        let percent = self.picture(id).map_or(100., |p| p.width);
        self.over.resize = Some(Resize { id, right: side == 1, at: x, width: frame.width, column, most: room.max(column), percent });
        ui.set_page_cursor(7);
        self.moved = true;
        true
    }

    /// The pointer moved with a bar held, or let go of it (`done`). Returns whether one is.
    pub fn drag_picture(&mut self, x: f32, done: bool) -> bool {
        let Some(resize) = &mut self.over.resize else { return false };
        let delta = if resize.right { x - resize.at } else { resize.at - x };
        let width = (resize.width + delta).max(96f32.min(resize.column)).min(resize.most);
        resize.percent = ((width / resize.column) as f64 * 1000.).round() / 10.;
        let (id, percent) = (resize.id, resize.percent);
        self.moved = true;
        self.repaint = true;
        let centered = self.picture(id).is_some_and(|p| p.centered);
        self.view.size_picture(id, centered, percent);
        if done {
            self.over.resize = None;
            let percent = if (percent - 100.).abs() < 1. { 100. } else { percent };
            self.view.size_picture(id, centered, percent);
            self.change_picture(id, |picture| picture.width = percent);
        }
        true
    }

    /// Its size is not changed after all.
    pub fn leave_bar(&mut self) {
        if let Some(id) = self.over.resize.take().map(|r| r.id)
            && let Some(picture) = self.picture(id)
        {
            self.view.size_picture(id, picture.centered, picture.width);
        }
    }

    fn change_picture(&mut self, id: BlockId, change: impl FnOnce(&mut Picture)) {
        let Some(mut picture) = self.picture(id) else { return };
        let before = picture.clone();
        change(&mut picture);
        if picture != before {
            self.foreign = None;
            let revision = self.document.set_kind(id, Kind::Image(picture));
            self.edit(revision, false);
            self.reveal = false;
        }
    }

    /// Opens the menu of the picture at a point; returns whether there is one.
    pub fn open_picture_menu(&mut self, ui: &BlitzWindow, x: f32, y: f32) -> bool {
        let Some((id, _)) = self.view.picture_at(x, y).filter(|(_, on)| *on) else { return false };
        let (Some(picture), Some(area)) = (self.picture(id), self.view.picture_area(id)) else { return false };
        self.document.selection = Selection::caret(id, 0);
        self.foreign = None;
        self.typing = None;
        self.show_selection();
        self.repaint = true;
        self.over.menu_picture = Some(id);
        let zoom = self.zoom();
        ui.set_image_centered(picture.centered);
        ui.set_popup_x(ui.get_area_x() + (area.x + area.width / 2.) * zoom);
        ui.set_popup_y(ui.get_area_y() + (area.y * zoom - 8. - 104.).max(0.));
        ui.set_popup("image".into());
        true
    }

    pub fn picture_command(&mut self, ui: &BlitzWindow, command: &str) {
        let Some(id) = self.over.menu_picture else { return };
        let Some(picture) = self.picture(id) else {
            ui.set_popup(Default::default());
            return;
        };
        let lang = self.shell.lang;
        // These leave the menu open.
        match command {
            "center" => {
                ui.set_image_centered(!picture.centered);
                return self.change_picture(id, |p| p.centered = !p.centered);
            }
            "reset" => return self.change_picture(id, |p| p.width = 100.),
            "save-as" => {
                let root = self.shell.root().unwrap_or_default();
                return shell::dialog(
                    move || images::save_image_dialog(&root, &picture.src, lang),
                    |_, state, result| {
                        if let Err(error) = result {
                            state.shell.fail("toast.saveImageFailed", error);
                        }
                    },
                );
            }
            "reveal" => {
                let root = self.shell.root().unwrap_or_default();
                if let Err(error) = images::reveal_image_in_explorer(&root, &picture.src) {
                    self.shell.fail("toast.revealFailed", error);
                }
                return;
            }
            _ => {}
        }
        ui.set_popup(Default::default());
        ui.invoke_focus_editor();
        match command {
            "copy" => {
                let done = self.copy();
                self.shell.say(lang.text(if done { "block.copied" } else { "block.copyFailed" }));
            }
            "delete" => {
                let revision = self.document.delete_backward(Selection::caret(id, 0));
                self.edit(revision, false);
            }
            _ => {}
        }
    }

    /// Stores pictures with the notes and puts them where the selection is.
    pub fn insert_pictures(&mut self, sources: Vec<Source>) {
        self.insert_pictures_and_open(sources, Vec::new());
    }

    /// The files are opened when the pictures are in the note that they were dropped on.
    fn insert_pictures_and_open(&mut self, sources: Vec<Source>, files: Vec<PathBuf>) {
        let root = self.shell.root();
        if root.is_none() && !sources.is_empty() {
            let reason = self.shell.lang.pick("尚未设置笔记根目录", "there is no notes folder yet");
            self.shell.fail("toast.insertImageFailed", reason);
        }
        let Some(root) = root.filter(|_| !sources.is_empty()) else {
            for path in &files {
                self.open(path, false, true, true);
            }
            return;
        };
        let tab = self.shell.active;
        self.shell.storing += 1;
        self.shell.tabs.iter_mut().filter(|t| t.id == tab).for_each(|t| t.waiting += 1);
        shell::aside(
            move || {
                let store = |source| match source {
                    Source::Path(path) => images::save_document_image(&root, &path, ""),
                    Source::Pixels(pixels) => {
                        let mut png = std::io::Cursor::new(Vec::new());
                        let (width, height) = (pixels.width as u32, pixels.height as u32);
                        image::write_buffer_with_format(
                            &mut png,
                            &pixels.bytes,
                            width,
                            height,
                            image::ColorType::Rgba8,
                            image::ImageFormat::Png,
                        )
                        .map_err(std::io::Error::other)?;
                        images::save_image_bytes(&root, png.get_ref(), "image/png")
                    }
                };
                sources.into_iter().map(store).collect::<Vec<std::io::Result<String>>>()
            },
            move |ui, state, stored| {
                state.shell.storing -= 1;
                let mut pictures = Vec::new();
                for src in stored {
                    match src {
                        Ok(src) => pictures.push(Kind::Image(Picture { src, alt: String::new(), centered: false, width: 100. })),
                        Err(error) => state.shell.fail("toast.insertImageFailed", error),
                    }
                }
                // All at once: each would take the place of the one before, which is selected then.
                state.insert_into(tab, &Slice::of(pictures));
                for path in &files {
                    state.open(path, false, true, true);
                }
                refresh(ui, state);
            },
        );
    }

    /// Files dropped on the window, with the pointer at `at` on the page.
    pub fn drop_files(&mut self, paths: Vec<PathBuf>, at: (f32, f32)) {
        // The settings are in front of the note.
        let shown = !self.shell.settings_active;
        let pictures: Vec<Source> = paths
            .iter()
            .filter(|_| shown)
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|p| clipboard::is_picture_path(p))
            .map(Source::Path)
            .collect();
        if !pictures.is_empty() {
            self.cancel_composition();
            let column = self.view.column_area();
            let x = at.0.clamp(column.x + 1., column.x + column.width - 1.);
            if let Some(Hit::Text(place)) = self.view.hit(x, at.1.clamp(1., self.view.height() - 1.)) {
                self.go(place, false);
                self.repaint = true;
            }
        }
        let text = |path: &PathBuf| {
            path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["md", "txt"].iter().any(|t| e.eq_ignore_ascii_case(t)))
        };
        self.insert_pictures_and_open(pictures, paths.into_iter().filter(text).collect());
    }

    /// The bars of the picture under the pointer, for `place_table`.
    pub fn picture_bars(&mut self) -> Vec<Area> {
        self.barred().map_or(Vec::new(), |(_, frame)| bars(frame).to_vec())
    }
}

fn contains(area: Area, x: f32, y: f32) -> bool {
    (area.x..=area.x + area.width).contains(&x) && (area.y..=area.y + area.height).contains(&y)
}

/// The dropped files come one by one; together they are one drop.
pub fn dropped(ui: &BlitzWindow, path: PathBuf) {
    thread_local! {
        static FILES: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let first = FILES.with(|files| {
        files.borrow_mut().push(path);
        files.borrow().len() == 1
    });
    if !first {
        return;
    }
    // While files are dragged the window hears nothing of the pointer.
    let mut at = windows::Win32::Foundation::POINT::default();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut at) };
    let origin = ui.window().with_winit_window(|w| w.inner_position().ok()).flatten().unwrap_or_default();
    let scale = ui.window().scale_factor();
    let x = (at.x - origin.x) as f32 / scale - ui.get_area_x();
    let y = (at.y - origin.y) as f32 / scale - ui.get_area_y();
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        let files = FILES.with(|files| std::mem::take(&mut *files.borrow_mut()));
        with_app(|ui, state| {
            let zoom = state.zoom();
            state.drop_files(files, (x / zoom, y / zoom));
            refresh(ui, state);
        });
    });
}
