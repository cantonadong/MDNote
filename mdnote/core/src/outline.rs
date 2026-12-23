//! Outline numbering ported from `outline.ts` and `Outline.svelte`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineItem<'a> {
    pub level: u8,
    pub text: &'a str,
    pub number: String,
}

/// Computes hierarchical section numbers matching `numberOutline` in `outline.ts`.
pub fn number_outline(headings: &[(u8, &str)]) -> Vec<String> {
    let mut counters: Vec<usize> = Vec::new();
    headings
        .iter()
        .map(|&(level, _)| {
            // Level 0 has no counter slot; clear to match JS setting `counters.length = 0`.
            let Some(idx) = level.checked_sub(1).map(usize::from) else {
                counters.clear();
                return String::new();
            };
            if counters.len() <= idx {
                counters.resize(idx + 1, 0);
            } else {
                counters.truncate(idx + 1);
            }
            counters[idx] += 1;
            counters
                .iter()
                .map(|&c| (if c == 0 { 1 } else { c }).to_string())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect()
}

pub fn build_outline<'a>(headings: &[(u8, &'a str)]) -> Vec<OutlineItem<'a>> {
    number_outline(headings)
        .into_iter()
        .zip(headings)
        .map(|(number, &(level, text))| OutlineItem { level, text, number })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input() {
        assert!(build_outline(&[]).is_empty());
        assert!(number_outline(&[]).is_empty());
    }

    #[test]
    fn nested_and_reset_english() {
        let headings = [
            (1, "Intro"),
            (2, "Background"),
            (2, "Goals"),
            (1, "Design"),
            (2, "API"),
        ];
        let items = build_outline(&headings);
        let got: Vec<(&str, &str)> =
            items.iter().map(|i| (i.number.as_str(), i.text)).collect();
        assert_eq!(
            got,
            vec![
                ("1", "Intro"),
                ("1.1", "Background"),
                ("1.2", "Goals"),
                ("2", "Design"),
                ("2.1", "API"),
            ]
        );
    }

    #[test]
    fn chinese_mixed_and_emoji() {
        let headings = [
            (1, "第一章 概览"),
            (2, "背景与目标"),
            (3, "Markdown 与 😀 Emoji"),
            (1, "总结 ✅"),
            (2, ""),
        ];
        let items = build_outline(&headings);
        let numbers: Vec<&str> = items.iter().map(|i| i.number.as_str()).collect();
        assert_eq!(numbers, vec!["1", "1.1", "1.1.1", "2", "2.1"]);
        assert_eq!(items[2].text, "Markdown 与 😀 Emoji");
        assert_eq!(items[3].level, 1);
        assert_eq!(items[3].text, "总结 ✅");
        assert_eq!(items[4].text, "");
    }

    #[test]
    fn skipped_levels_fill_with_one() {
        let headings = [
            (1, "H1"),
            (3, "H3"),
            (2, "H2"),
            (3, "H3b"),
            (5, "H5"),
        ];
        assert_eq!(
            number_outline(&headings),
            vec!["1", "1.1.1", "1.1", "1.1.1", "1.1.1.1.1"]
        );
    }

    #[test]
    fn starts_deep_and_returns_to_top() {
        let headings = [(3, "A"), (3, "B"), (1, "C"), (4, "D")];
        assert_eq!(
            number_outline(&headings),
            vec!["1.1.1", "1.1.2", "1", "1.1.1.1"]
        );
    }

    #[test]
    fn level_zero_resets_without_panicking() {
        let headings = [(1, "A"), (0, "Invalid"), (2, "B")];
        assert_eq!(number_outline(&headings), vec!["1", "", "1.1"]);
    }
}
