//! Words that are spelled wrong: marked in the text, with suggestions on a right click and quiet
//! corrections while typing (grammarCheck.ts).

use super::{shell::aside, *};
use crate::blocks::{Block, Note, leaves};
use mdnote_core::{config, spelling::{self, Checker}};
use slint::{ModelRc, SharedString, VecModel};
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
pub struct Spelling {
    /// Only there while the check is on; the dictionary takes a few MB.
    checker: Option<Checker>,
    /// What was found in blocks that have not changed since.
    found: RefCell<HashMap<BlockId, (Arc<Block>, Vec<(usize, usize)>)>>,
    /// The word with a menu.
    menu: Option<(BlockId, usize, usize, String)>,
}

impl State {
    /// Brings the dictionary in line with the setting.
    pub fn plan_spelling(&mut self) {
        if !self.shell.settings.grammar_check_enabled {
            if self.shell.spelling.checker.take().is_some() {
                self.shell.spelling.found.take();
                self.show_notes();
            }
        } else if self.shell.spelling.checker.is_none() {
            aside(Checker::new, |_, state, checker| {
                if state.shell.settings.grammar_check_enabled {
                    state.shell.spelling.checker = checker.ok();
                    state.show_notes();
                }
            });
        }
    }

    pub fn misspelled(&self, notes: &mut crate::blitz_view::Notes) {
        let Some(checker) = &self.shell.spelling.checker else { return };
        let mut known = self.shell.spelling.found.borrow_mut();
        let mut now = HashMap::with_capacity(known.len());
        for leaf in leaves(&self.document.blocks) {
            if !leaf.kind.is_text() || matches!(leaf.kind, Kind::Code(_)) {
                continue;
            }
            let found = match known.remove(&leaf.id) {
                Some((block, found)) if Arc::ptr_eq(&block, leaf) => found,
                _ => {
                    let mut found = Vec::new();
                    let mut at = 0;
                    for (text, marks) in &leaf.text.0 {
                        if !marks.code && marks.chip.is_none() {
                            // A line break is no space between words here.
                            let words = checker.check(&text.replace('\n', "\u{1}"), &self.shell.settings.custom_dictionary);
                            found.extend(words.into_iter().map(|r| (at + r.start, at + r.end)));
                        }
                        at += text.len();
                    }
                    found
                }
            };
            if !found.is_empty() {
                let marks = found.iter().map(|(from, to)| Note { from: *from, to: *to, class: "grammar-error" });
                notes.entry(leaf.id).or_default().extend(marks);
            }
            now.insert(leaf.id, (leaf.clone(), found));
        }
        *known = now;
    }

    /// A space typed after a repeated or a commonly mistyped word also corrects that. Returns
    /// whether it did.
    pub fn autocorrect(&mut self) -> bool {
        let selection = self.document.selection;
        if self.shell.spelling.checker.is_none() || !selection.collapsed() || self.foreign.is_some() {
            return false;
        }
        let marks = self.marks();
        let focus = selection.focus;
        let Some(block) = self.document.find(focus.block) else { return false };
        if matches!(block.kind, Kind::Code(_)) || !block.kind.is_text() || marks.code {
            return false;
        }
        // A line break is no space between words here.
        let before = block.text.text()[..focus.offset].replace('\n', "\u{1}") + " ";
        let Some((range, fixed)) = spelling::autocorrect(&before) else { return false };
        let text = fixed + &before[range.end..];
        let from = Pos { block: focus.block, offset: range.start };
        let mut revision = self.document.replace(Selection { anchor: from, focus }, &text, &marks);
        if let Ok(revision) = &mut revision {
            // As any other space, it is one step to undo with what was typed before it.
            revision.before = selection;
        }
        self.edit(revision, true)
    }

    /// Whether a point is on a stretch of text.
    pub fn on_text(&mut self, x: f32, y: f32, block: BlockId, from: usize, to: usize) -> bool {
        let start = self.view.caret(Place { block, offset: from, upstream: false });
        let end = self.view.caret(Place { block, offset: to, upstream: true });
        let Some((start, end)) = start.zip(end) else { return false };
        let (top, bottom) = (start.y, end.y + end.height);
        let same = (start.y - end.y).abs() < 1.;
        (top..=bottom).contains(&y) && if same { (start.x..=end.x).contains(&x) } else { x >= start.x || x <= end.x }
    }

    /// Opens the menu of the marked word at a point; returns whether there is one.
    pub fn open_word_menu(&mut self, ui: &BlitzWindow, x: f32, y: f32) -> bool {
        let Some(Hit::Text(place)) = self.view.hit(x, y) else { return false };
        let found = self.shell.spelling.found.borrow().get(&place.block).map(|f| f.1.clone()).unwrap_or_default();
        let word = found.into_iter().find(|(from, to)| (*from..=*to).contains(&place.offset));
        let Some((from, to)) = word.filter(|(from, to)| self.on_text(x, y, place.block, *from, *to)) else { return false };
        let (Some(checker), Some(block)) = (&self.shell.spelling.checker, self.document.find(place.block)) else { return false };
        let word = block.text.slice(from, to).text();
        let suggestions = checker.suggest(&word, &self.shell.settings.custom_dictionary);
        let suggestions: Vec<SharedString> = suggestions.into_iter().map(Into::into).collect();
        ui.set_suggestions(ModelRc::new(VecModel::from(suggestions)));
        self.shell.spelling.menu = Some((place.block, from, to, word));
        let zoom = self.zoom();
        ui.set_popup_x(ui.get_area_x() + x * zoom);
        ui.set_popup_y(ui.get_area_y() + y * zoom);
        ui.set_popup("word".into());
        true
    }

    /// `None` puts the word into the dictionary.
    pub fn word_picked(&mut self, ui: &BlitzWindow, suggestion: Option<&str>) {
        let menu = self.shell.spelling.menu.take();
        ui.set_popup(Default::default());
        let Some((block, from, to, word)) = menu else { return };
        // The note may have been loaded anew in the meantime.
        if self.document.find(block).is_none_or(|b| b.text.slice(from.min(b.text.len()), to.min(b.text.len())).text() != word) {
            return;
        }
        match suggestion {
            Some(suggestion) => {
                let revision = self.document.replace_ranges(&[(block, from, to)], suggestion);
                self.edit(revision, false);
                ui.invoke_focus_editor();
            }
            None => {
                match config::add_dictionary_word(&self.shell.config_path(), word) {
                    Ok(settings) => self.shell.settings = shell::allowed(settings),
                    Err(error) => self.shell.fail("toast.saveSettingsFailed", error),
                }
                self.shell.spelling.found.take();
                self.show_notes();
            }
        }
    }
}