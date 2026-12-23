//! The window among others: in front of them all, one per user, updates, and the dictionary that
//! asks what is under the pointer.

use super::{shell::{aside, on_ui, window_handle}, *};
use mdnote_core::{config, platform, update};
use std::ffi::OsString;
use unicode_segmentation::UnicodeSegmentation;

/// The old app listens on 57391.
const PORT: u16 = 57393;
const RELEASES: &str = "https://api.github.com/repos/cantonadong/MDNote/releases/latest";

/// Makes this the one running instance. `None`: there is one already, and it has been told.
pub fn only_instance(data: &std::path::Path, initial: Option<&std::path::Path>) -> std::io::Result<Option<Option<platform::SingleInstance>>> {
    let port = std::env::var("MDNOTE_PORT").ok().and_then(|p| p.parse().ok());
    // Checks run many at a time, each with a folder of its own.
    if port.is_none() && std::env::var_os("MDNOTE_DATA_DIR").is_some() {
        let lock = platform::lock_data(&data.join("MDNote.lock"))?;
        // Held until the program ends.
        return Ok(lock.map(|lock| {
            std::mem::forget(lock);
            None
        }));
    }
    let instance = platform::acquire_single_instance(&data.join("MDNote.lock"), port.unwrap_or(PORT), initial, |file| {
        on_ui(move |ui, state| {
            if let Some(hwnd) = window_handle(ui) {
                platform::bring_to_front(hwnd);
            }
            if let Some(file) = file {
                state.open(&file, false, false, true);
            }
        });
    })?;
    Ok(instance.map(Some))
}

/// Answers TouchDict, which wants the word under the pointer and its sentence.
pub fn serve_dictionary() -> Option<platform::TouchDict> {
    let ask = |reply: std::sync::mpsc::Sender<String>| {
        on_ui(move |ui, state| {
            let found = ui.get_popup().is_empty().then(|| state.word_under_pointer()).flatten();
            let _ = reply.send(found.map_or("{}".into(), |(word, sentence)| {
                format!("{{\"text\":{},\"context\":{}}}", json(&word), json(&sentence))
            }));
        });
    };
    platform::serve_touch_dict(ask).ok()
}

fn json(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' | '\\' => out.extend(['\\', ch]),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out + "\""
}

/// The English word around `at` and its sentence.
fn word_at(text: &str, at: usize) -> Option<(std::ops::Range<usize>, String)> {
    let mut words: Vec<std::ops::Range<usize>> = Vec::new();
    let mut joint = None;
    for (i, ch) in text.char_indices() {
        let end = i + ch.len_utf8();
        match words.last_mut() {
            _ if !ch.is_ascii_alphabetic() => joint = matches!(ch, '\'' | '’' | '-').then_some((i, end)),
            Some(word) if word.end == i || joint.is_some_and(|j| j.0 == word.end && j.1 == i) => word.end = end,
            _ => words.push(i..end),
        }
    }
    let word = words.into_iter().find(|w| (w.start..=w.end).contains(&at))?;
    let sentence = text.split_sentence_bound_indices().find(|(i, s)| (*i..i + s.len()).contains(&word.start));
    let sentence = sentence.map_or(text, |s| s.1).trim().chars().take(1200).collect();
    Some((word, sentence))
}

impl State {
    fn word_under_pointer(&mut self) -> Option<(String, String)> {
        let (x, y) = self.shell.pointed?;
        let Some(Hit::Text(place)) = self.view.hit(x, y) else { return None };
        let text = self.document.find(place.block)?.text.text();
        let (word, sentence) = word_at(&text, place.offset)?;
        self.on_text(x, y, place.block, word.start, word.end).then(|| (text[word].into(), sentence))
    }

    /// The note alone, in front of all windows, where it was; or back.
    pub fn toggle_foreground(&mut self, ui: &BlitzWindow) {
        let Some(hwnd) = window_handle(ui) else { return };
        let on = !ui.get_foreground();
        let lang = self.shell.lang;
        let result = platform::install_foreground(hwnd).and_then(|_| {
            let (left, right) = if on { (ui.get_sidebar_size() as f64, ui.get_outline_size() as f64) } else { (0., 0.) };
            platform::update_foreground(hwnd, left, right, on, on, lang)
        });
        match result {
            Ok(()) => ui.set_foreground(on),
            Err(error) => self.shell.say(error.to_string()),
        }
        self.repaint = true;
    }

    /// Looks for a new version, once a day.
    pub fn look_for_update(&mut self) {
        let Ok(exe) = std::env::current_exe() else { return };
        let config = self.shell.config_path();
        let (lang, before) = (self.shell.lang, self.shell.settings.last_update_check_date.clone());
        let url = std::env::var("MDNOTE_UPDATE_URL").unwrap_or_else(|_| RELEASES.into());
        aside(
            move || {
                let mut last = before.clone();
                let found = update::check_for_updates_daily(&url, &exe, env!("CARGO_PKG_VERSION"), &mut last, lang);
                if last != before {
                    let _ = config::update_settings(&config, |s| s.last_update_check_date = last);
                }
                found.ok().flatten()
            },
            |ui, state, ready| {
                let Some(ready) = ready else { return };
                ui.set_update_detail(state.shell.lang.format("update.downloaded", &[("version", &ready.version)]).into());
                ui.set_update_ready(true);
                state.shell.update = Some(ready);
            },
        );
    }

    pub fn apply_update(&mut self, ui: &BlitzWindow) {
        let Some(ready) = &self.shell.update else { return };
        if self.any_dirty() {
            let message = self.shell.lang.text("update.saveFirst");
            return self.shell.say(message);
        }
        let started = std::env::current_exe().and_then(|exe| update::apply_update(&exe, ready, self.shell.lang));
        match started {
            Ok(()) if self.quit() => {
                self.before_exit(ui);
                let _ = slint::quit_event_loop();
            }
            Ok(()) => {}
            Err(error) => self.shell.fail("update.failed", error),
        }
    }
}

/// What `main` does before there is a window; whether that was all.
pub fn prepare_update(args: &[OsString]) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    match update::run_update_helper(&exe, args) {
        Ok(false) => {}
        Ok(true) => return true,
        Err(_) => {
            // The old program is still there: back to it.
            if let Some(current) = args.get(3).map(std::path::Path::new).filter(|p| p.is_file()) {
                let _ = std::process::Command::new(current).spawn();
            }
            return true;
        }
    }
    let args = args.to_vec();
    if args.len() == 4 {
        std::thread::spawn(move || update::cleanup_update_files(&exe, &args));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_for_the_dictionary() {
        let text = "你好 One's well-known. Second sentence, \"x\"!";
        let at = |needle: &str| text.find(needle).unwrap() + 1;
        let word = |at| word_at(text, at).map(|(w, s)| (text[w].to_owned(), s));
        assert_eq!(word(at("ne's")), Some(("One's".into(), "你好 One's well-known.".into())));
        assert_eq!(word(at("known")), Some(("well-known".into(), "你好 One's well-known.".into())));
        assert_eq!(word(at("sentence")), Some(("sentence".into(), "Second sentence, \"x\"!".into())));
        assert_eq!(word(3), None);
        assert_eq!(json("a\"\\\n"), "\"a\\\"\\\\\\u000a\"");
    }
}