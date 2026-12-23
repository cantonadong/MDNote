//! Word counting ported from `frontend/src/lib/wordcount.ts`.

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

// Matches ECMAScript `\s` (WhiteSpace + LineTerminator), which differs from `char::is_whitespace`
// on U+0085 (not JS `\s`) and U+FEFF (is JS `\s`).
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Counts CJK characters individually and every other non-whitespace run as one word.
pub fn count_words(text: &str) -> usize {
    let mut count = 0;
    let mut in_word = false;
    for ch in text.chars() {
        if is_cjk(ch) {
            count += 1;
            in_word = false;
        } else if is_js_whitespace(ch) {
            in_word = false;
        } else if !in_word {
            count += 1;
            in_word = true;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_whitespace() {
        assert_eq!(count_words(""), 0);
        assert_eq!(count_words("   \t\n\r\u{000B}\u{000C}"), 0);
        assert_eq!(count_words("\u{00A0}\u{2028}\u{2029}\u{3000}\u{FEFF}"), 0);
    }

    #[test]
    fn chinese() {
        assert_eq!(count_words("你好世界"), 4);
        assert_eq!(count_words("你好,世界"), 5);
        assert_eq!(count_words("你好，世界！"), 6);
    }

    #[test]
    fn english() {
        assert_eq!(count_words("Hello world"), 2);
        assert_eq!(count_words("  Hello,   world!  "), 2);
        assert_eq!(count_words("one-two three/four"), 2);
    }

    #[test]
    fn mixed_and_emoji() {
        assert_eq!(count_words("你好hello世界world"), 6);
        assert_eq!(count_words("你好 hello 😀 世界"), 6);
        assert_eq!(count_words("😀🎉"), 1);
        assert_eq!(count_words("😀 🎉"), 2);
        assert_eq!(count_words("测试123😀"), 3);
    }

    #[test]
    fn js_regex_boundaries() {
        // Exact endpoints of the three BMP CJK ranges in `wordcount.ts`.
        assert_eq!(count_words("\u{3400}\u{4DBF}\u{4E00}\u{9FFF}\u{F900}\u{FAFF}"), 6);
        assert_eq!(count_words("\u{33FF}\u{4DC0}\u{4DFF}\u{A000}\u{F8FF}\u{FB00}"), 1);
        // CJK Extension B is outside the original BMP regex ranges.
        assert_eq!(count_words("\u{20000}\u{20001}"), 1);
        // U+0085 is not JS `\s`, while U+FEFF is.
        assert_eq!(count_words("a\u{0085}b"), 1);
        assert_eq!(count_words("a\u{FEFF}b"), 2);
    }
}
