//! Where words begin and end, as the browser has it: ICU, which Windows brings along, with its
//! dictionary for Chinese.

use unicode_segmentation::UnicodeSegmentation;
use windows::{
    Win32::Globalization::{UBRK_WORD, UErrorCode, ubrk_close, ubrk_next, ubrk_open},
    core::s,
};

/// The byte offsets between words, both ends included.
fn bounds(text: &str) -> Vec<usize> {
    if text.is_ascii() {
        return text.split_word_bound_indices().map(|(i, _)| i).chain([text.len()]).collect();
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    // The byte offset of every UTF-16 unit.
    let mut bytes = Vec::with_capacity(wide.len() + 1);
    for (i, c) in text.char_indices() {
        bytes.extend(std::iter::repeat_n(i, c.len_utf16()));
    }
    bytes.push(text.len());
    let mut out = vec![0];
    let mut status = UErrorCode(0);
    // SAFETY: `wide` outlives the iterator, which is closed below.
    unsafe {
        let words = ubrk_open(UBRK_WORD, s!("zh"), wide.as_ptr(), wide.len() as i32, &mut status);
        if status.0 > 0 || words.is_null() {
            return text.split_word_bound_indices().map(|(i, _)| i).chain([text.len()]).collect();
        }
        while let Ok(at) = usize::try_from(ubrk_next(words)) {
            out.extend(bytes.get(at));
        }
        ubrk_close(words);
    }
    out.dedup();
    out
}

/// The word that has the character at `at`, or the last one.
pub fn around(text: &str, at: usize) -> (usize, usize) {
    let bounds = bounds(text);
    let end = bounds.iter().position(|b| *b > at).unwrap_or(bounds.len() - 1);
    (bounds[end.saturating_sub(1)], bounds[end])
}

/// Where the word before `at` begins.
pub fn before(text: &str, at: usize) -> usize {
    let starts = |b: &usize| *b < at && text[*b..].starts_with(|c: char| !c.is_whitespace()) && !inside(text, *b);
    bounds(text).into_iter().rev().find(starts).unwrap_or(0)
}

/// Where the word after `at` ends, or with `next` the one after that begins.
pub fn after(text: &str, at: usize, next: bool) -> usize {
    let wanted = |b: &usize| {
        let c = if next { text[*b..].chars().next() } else { text[..*b].chars().next_back() };
        *b > at && c.is_none_or(|c| !c.is_whitespace()) && !inside(text, *b)
    };
    bounds(text).into_iter().find(wanted).unwrap_or(text.len())
}

/// Whether an offset is within a run of punctuation.
fn inside(text: &str, at: usize) -> bool {
    let mark = |c: Option<char>| c.is_some_and(|c| !c.is_alphanumeric() && !c.is_whitespace() && c != crate::blocks::CHIP);
    mark(text[..at].chars().next_back()) && mark(text[at..].chars().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_and_english() {
        let text = "我们喜欢北京 foo, bar……x";
        let word = |at| {
            let (from, to) = around(text, at);
            &text[from..to]
        };
        assert_eq!((word(0), word(3), word(15), word(19)), ("我们", "我们", "北京", "foo"));
        assert_eq!(around("", 0), (0, 0));
        assert_eq!(around("ab", 2), (0, 2));
        let mut at = text.len();
        let mut parts = Vec::new();
        while at > 0 {
            let from = before(text, at);
            parts.push(&text[from..at]);
            at = from;
        }
        assert_eq!(parts, ["x", "……", "bar", ", ", "foo", "北京 ", "喜欢", "我们"]);
        let steps = |next| {
            let mut at = 0;
            std::iter::from_fn(|| {
                let from = at;
                at = after(text, at, next);
                (from < at).then(|| &text[from..at])
            })
            .collect::<Vec<_>>()
        };
        assert_eq!(steps(true), ["我们", "喜欢", "北京 ", "foo", ", ", "bar", "……", "x"]);
        assert_eq!(steps(false), ["我们", "喜欢", "北京", " foo", ",", " bar", "……", "x"]);
        assert_eq!(after("a😀b", 1, false), 5);
    }
}
