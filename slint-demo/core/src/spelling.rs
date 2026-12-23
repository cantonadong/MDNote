//! English spelling check: which words get a squiggle, what the context menu suggests, and the
//! silent fix after a space. Ported from frontend/src/lib/editor/grammarCheck.ts.

use std::collections::HashMap;
use std::ops::Range;

static CORRECTIONS: &[(&str, &str)] = include!("../data/corrections.rs");

/// Correct contractions the dictionary does not know as one word.
const CONTRACTIONS: &[&str] = &[
    "it's", "that's", "there's", "here's", "what's", "who's", "how's", "where's", "when's",
    "let's", "i'm", "i've", "i'll", "i'd", "he's", "she's", "we're", "we've", "we'll", "we'd",
    "you're", "you've", "you'll", "you'd", "they're", "they've", "they'll", "they'd",
];

/// The loaded dictionary takes a few MB, so create it only while the check is switched on.
pub struct Checker {
    dictionary: spellbook::Dictionary,
}

impl Checker {
    pub fn new() -> Result<Self, String> {
        let dictionary = spellbook::Dictionary::new(
            include_str!("../data/en.aff"),
            include_str!("../data/en.dic"),
        )
        .map_err(|e| e.to_string())?;
        Ok(Self { dictionary })
    }

    /// Byte ranges to underline in one run of text (code is not passed in at all).
    pub fn check(&self, text: &str, custom: &[String]) -> Vec<Range<usize>> {
        let mut seen: HashMap<&str, bool> = HashMap::new();
        let mut previous: Option<Range<usize>> = None;
        let mut result = Vec::new();
        for range in words(text) {
            let word = &text[range.clone()];
            let repeated = previous.is_some_and(|p| {
                text[p.clone()].eq_ignore_ascii_case(word)
                    && text[p.end..range.start].chars().all(char::is_whitespace)
            });
            if repeated || *seen.entry(word).or_insert_with(|| self.misspelled(word, custom)) {
                result.push(range.clone());
            }
            previous = Some(range);
        }
        result
    }

    fn misspelled(&self, word: &str, custom: &[String]) -> bool {
        if word.len() < 2 || custom.iter().any(|w| w == word) {
            return false;
        }
        let lower = word.to_ascii_lowercase();
        if CONTRACTIONS.contains(&lower.as_str()) {
            return false;
        }
        if correction(&lower).is_some() {
            return true;
        }
        if word.bytes().all(|b| b.is_ascii_uppercase()) {
            return false; // an acronym
        }
        !self.dictionary.check(word) && !self.dictionary.check(&lower)
    }

    /// At most five suggestions; a custom word that differs only in case comes first.
    pub fn suggest(&self, word: &str, custom: &[String]) -> Vec<String> {
        let mut found = Vec::new();
        self.dictionary.suggest(word, &mut found);
        if let Some(own) = custom.iter().find(|w| w.to_lowercase() == word.to_lowercase()) {
            found.retain(|w| w != own);
            found.insert(0, own.clone());
        }
        found.truncate(5);
        found
    }
}

/// `before` is the text of the block up to the caret, ending with the space just typed. Returns
/// the bytes to replace and their replacement: a repeated word goes, a known typo is corrected.
pub fn autocorrect(before: &str) -> Option<(Range<usize>, String)> {
    let end = before.strip_suffix(' ')?.len();
    let all: Vec<_> = words(before).collect();
    let current = all.last().filter(|r| r.end == end)?.clone();
    let word = &before[current.clone()];
    if let Some(previous) = all.len().checked_sub(2).map(|i| all[i].clone()) {
        let mut gap = before[previous.end..current.start].chars();
        if gap.next().is_some_and(char::is_whitespace)
            && gap.next().is_none()
            && before[previous.clone()].eq_ignore_ascii_case(word)
        {
            return Some((previous.start..current.start, String::new()));
        }
    }
    let fixed = apply_case(word, correction(&word.to_ascii_lowercase())?);
    (fixed != word).then_some((current, fixed))
}

fn correction(lower: &str) -> Option<&'static str> {
    CORRECTIONS
        .binary_search_by_key(&lower, |(typo, _)| typo)
        .ok()
        .map(|i| CORRECTIONS[i].1)
}

fn apply_case(original: &str, replacement: &str) -> String {
    if !original.bytes().any(|b| b.is_ascii_lowercase()) {
        return replacement.to_ascii_uppercase();
    }
    if original.starts_with(|c: char| c.is_ascii_uppercase()) {
        return replacement[..1].to_ascii_uppercase() + &replacement[1..];
    }
    replacement.to_string()
}

/// `[A-Za-z]+(?:'[A-Za-z]+)*`
fn words(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let bytes = text.as_bytes();
    let letter = move |i: usize| bytes.get(i).is_some_and(u8::is_ascii_alphabetic);
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() && !letter(at) {
            at += 1;
        }
        let start = at;
        while letter(at) || (at > start && bytes.get(at) == Some(&b'\'') && letter(at + 1)) {
            at += 1;
        }
        (at > start).then_some(start..at)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked<'a>(checker: &Checker, text: &'a str, custom: &[&str]) -> Vec<&'a str> {
        let custom: Vec<String> = custom.iter().map(|w| w.to_string()).collect();
        checker.check(text, &custom).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn splits_words() {
        let split = |t: &'static str| words(t).map(|r| &t[r]).collect::<Vec<_>>();
        assert_eq!(split("it's a rock'n'roll 'quoted' x''y"), ["it's", "a", "rock'n'roll", "quoted", "x", "y"]);
        assert_eq!(split("中文mixed文字 don't，end"), ["mixed", "don't", "end"]);
        assert!(split("123 中文").is_empty());
    }

    #[test]
    fn marks_misspelled_and_repeated_words() {
        let checker = Checker::new().unwrap();
        assert_eq!(marked(&checker, "The quick brown fox recieved xqzzt", &[]), ["recieved", "xqzzt"]);
        assert_eq!(marked(&checker, "It's fine, I'm an API with HTTPX x", &[]), Vec::<&str>::new());
        assert_eq!(marked(&checker, "see the The end, the, the", &[]), ["The"]);
        assert_eq!(marked(&checker, "中文 xqzzt 中文", &[]), ["xqzzt"]);
        // Own words count only in the exact spelling that was added.
        assert_eq!(marked(&checker, "Xqzzt and xqzzt", &["Xqzzt"]), ["xqzzt"]);
    }

    #[test]
    fn suggests_own_spelling_first() {
        let checker = Checker::new().unwrap();
        assert!(checker.suggest("speling", &[]).contains(&"spelling".to_string()));
        let found = checker.suggest("mdnote", &["MDNote".to_string()]);
        assert_eq!(found[0], "MDNote");
        assert!(found.len() <= 5);
    }

    #[test]
    fn corrects_after_a_space() {
        let fix = |text: &str| {
            autocorrect(text).map(|(range, new)| {
                let mut text = text.to_string();
                text.replace_range(range, &new);
                text
            })
        };
        assert_eq!(fix("中文 teh ").as_deref(), Some("中文 the "));
        assert_eq!(fix("Teh ").as_deref(), Some("The "));
        assert_eq!(fix("TEH ").as_deref(), Some("THE "));
        assert_eq!(fix("noone ").as_deref(), Some("no one "));
        assert_eq!(fix("see the the ").as_deref(), Some("see the "));
        assert_eq!(fix("the  the "), None); // two spaces: only underlined
        assert_eq!(fix("the, the "), None);
        assert_eq!(fix("teh"), None);
        assert_eq!(fix("xqzzt "), None);
        assert!(CORRECTIONS.is_sorted());
        assert_eq!(CORRECTIONS.len(), 184);
    }
}
