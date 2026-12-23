//! Interface texts.

/// (key, Chinese, English), sorted by key.
static TEXTS: &[(&str, &str, &str)] = include!("../data/texts.rs");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

static ENGLISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Lang {
    /// The language of the interface, for what is made far from the settings.
    pub fn current() -> Lang {
        if ENGLISH.load(std::sync::atomic::Ordering::Relaxed) { Lang::En } else { Lang::Zh }
    }

    pub fn make_current(self) -> Lang {
        ENGLISH.store(self == Lang::En, std::sync::atomic::Ordering::Relaxed);
        self
    }

    /// `setting` is the language value of config.ini: `zh`, `en` or `system`.
    pub fn resolve(setting: &str, system_locale: &str) -> Lang {
        match setting {
            "zh" => Lang::Zh,
            "en" => Lang::En,
            _ if system_locale.is_empty() => Lang::Zh,
            _ if system_locale.to_lowercase().starts_with("zh") => Lang::Zh,
            _ => Lang::En,
        }
    }

    pub fn pick<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        match self {
            Lang::Zh => zh,
            Lang::En => en,
        }
    }

    pub fn text(self, key: &str) -> &'static str {
        match TEXTS.binary_search_by(|text| text.0.cmp(key)) {
            Ok(i) => self.pick(TEXTS[i].1, TEXTS[i].2),
            Err(_) => {
                debug_assert!(false, "unknown text {key}");
                ""
            }
        }
    }

    /// `text` with every `{name}` replaced.
    pub fn format(self, key: &str, values: &[(&str, &str)]) -> String {
        let mut text = self.text(key).to_string();
        for (name, value) in values {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_complete() {
        assert_eq!(TEXTS.len(), 252);
        assert!(TEXTS.windows(2).all(|w| w[0].0 < w[1].0));
        for (key, zh, en) in TEXTS {
            assert!(!zh.is_empty() && !en.is_empty(), "{key}");
            assert_eq!(zh.matches('{').count(), en.matches('{').count(), "{key}");
        }
        assert_eq!(Lang::En.text("block.copied"), "Copied");
    }

    #[test]
    fn replaces_placeholders() {
        let text = Lang::Zh.format("editor.blockCount", &[("n", "3")]);
        assert!(text.contains('3') && !text.contains('{'));
    }

    #[test]
    fn resolves_language() {
        assert_eq!(Lang::resolve("system", "zh-CN"), Lang::Zh);
        assert_eq!(Lang::resolve("system", "de-DE"), Lang::En);
        assert_eq!(Lang::resolve("en", "zh-CN"), Lang::En);
        assert_eq!(Lang::resolve("", ""), Lang::Zh);
    }
}
