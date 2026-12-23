//! Text search and active-match selection ported from `searchHighlight.ts` and `FindReplace.svelte`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub block: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
}

/// Lowercases `text` with `str::to_lowercase` while mapping each lowercased char back to its
/// original UTF-8 byte range `(lower_byte, orig_start, orig_end)` plus a trailing sentinel.
fn lowercase_with_map(text: &str) -> (String, Vec<(usize, usize, usize)>) {
    let lower = text.to_lowercase();
    let mut entries = Vec::with_capacity(text.len() + 1);
    let mut lb = 0;
    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            entries.push((lb, orig_start, orig_end));
            lb += lc.len_utf8();
        }
    }
    entries.push((lb, text.len(), text.len()));
    if lb == lower.len() && entries.iter().all(|&(b, _, _)| lower.is_char_boundary(b)) {
        return (lower, entries);
    }
    let mut rebuilt = String::with_capacity(text.len());
    let mut rebuilt_entries = Vec::with_capacity(text.len() + 1);
    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            rebuilt_entries.push((rebuilt.len(), orig_start, orig_end));
            rebuilt.push(lc);
        }
    }
    rebuilt_entries.push((rebuilt.len(), text.len(), text.len()));
    (rebuilt, rebuilt_entries)
}

/// Finds non-overlapping matches across `blocks`, returning UTF-8 byte offsets into each block.
pub fn find_matches(blocks: &[&str], query: &str, options: SearchOptions) -> Vec<SearchMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let lowered_query = if options.case_sensitive {
        None
    } else {
        Some(query.to_lowercase())
    };
    let mut matches = Vec::new();
    for (block_index, &block) in blocks.iter().enumerate() {
        if block.is_empty() {
            continue;
        }
        let Some(needle) = lowered_query.as_deref() else {
            let mut cursor = 0;
            while let Some(rel) = block[cursor..].find(query) {
                let start = cursor + rel;
                let end = start + query.len();
                matches.push(SearchMatch { block: block_index, start, end });
                cursor = end;
            }
            continue;
        };
        if block.is_ascii() {
            if !needle.is_ascii() {
                continue;
            }
            let lower = block.to_ascii_lowercase();
            let mut cursor = 0;
            while let Some(rel) = lower[cursor..].find(needle) {
                let start = cursor + rel;
                let end = start + needle.len();
                matches.push(SearchMatch { block: block_index, start, end });
                cursor = end;
            }
            continue;
        }
        let (lower, entries) = lowercase_with_map(block);
        let mut cursor = 0;
        while let Some(rel) = lower[cursor..].find(needle) {
            let found = cursor + rel;
            let end = found + needle.len();
            let start_idx = entries.partition_point(|&(b, _, _)| b < found);
            let end_idx = entries.partition_point(|&(b, _, _)| b < end);
            if let (Some(&(_, orig_start, _)), Some(prev)) = (
                entries.get(start_idx),
                end_idx.checked_sub(1).and_then(|i| entries.get(i)),
            ) {
                matches.push(SearchMatch { block: block_index, start: orig_start, end: prev.2 });
            }
            cursor = end;
        }
    }
    matches
}

/// Mirrors `searchHighlight.ts` clamping: `0..match_count`, or `None` when empty.
pub fn clamp_active_index(active: Option<usize>, match_count: usize) -> Option<usize> {
    if match_count == 0 {
        None
    } else {
        Some(active.unwrap_or(0).min(match_count - 1))
    }
}

/// Advances to the next match, wrapping from the last match back to `0`.
pub fn next_match(active: Option<usize>, match_count: usize) -> Option<usize> {
    if match_count == 0 {
        return None;
    }
    Some(match active {
        None => 0,
        Some(i) => {
            let cur = i.min(match_count - 1);
            if cur < match_count - 1 { cur + 1 } else { 0 }
        }
    })
}

/// Moves to the previous match, wrapping from `0` back to the last match.
pub fn prev_match(active: Option<usize>, match_count: usize) -> Option<usize> {
    if match_count == 0 {
        return None;
    }
    Some(match active {
        None => match_count - 1,
        Some(i) => {
            let cur = i.min(match_count - 1);
            if cur > 0 { cur - 1 } else { match_count - 1 }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slices<'a>(blocks: &[&'a str], matches: &[SearchMatch]) -> Vec<(usize, &'a str)> {
        matches
            .iter()
            .map(|m| (m.block, &blocks[m.block][m.start..m.end]))
            .collect()
    }

    #[test]
    fn empty_and_non_overlapping() {
        let opts = SearchOptions::default();
        assert!(find_matches(&["abc"], "", opts).is_empty());
        assert!(find_matches(&[], "a", opts).is_empty());
        assert!(find_matches(&[""], "a", opts).is_empty());
        assert_eq!(
            find_matches(&["aaaa"], "aa", opts),
            vec![
                SearchMatch { block: 0, start: 0, end: 2 },
                SearchMatch { block: 0, start: 2, end: 4 },
            ]
        );
    }

    #[test]
    fn english_case_options() {
        let blocks = ["Hello HELLO", "world hello"];
        let insensitive = find_matches(&blocks, "hello", SearchOptions { case_sensitive: false });
        assert_eq!(
            slices(&blocks, &insensitive),
            vec![(0, "Hello"), (0, "HELLO"), (1, "hello")]
        );
        let sensitive = find_matches(&blocks, "hello", SearchOptions { case_sensitive: true });
        assert_eq!(slices(&blocks, &sensitive), vec![(1, "hello")]);
    }

    #[test]
    fn chinese_mixed_and_emoji_byte_offsets() {
        let blocks = ["你好Hello世界", "😀Hello🎉你好", "👋"];
        let matches = find_matches(&blocks, "hello", SearchOptions::default());
        assert_eq!(
            matches,
            vec![
                SearchMatch { block: 0, start: 6, end: 11 },
                SearchMatch { block: 1, start: 4, end: 9 },
            ]
        );
        assert_eq!(slices(&blocks, &matches), vec![(0, "Hello"), (1, "Hello")]);

        let zh = find_matches(&blocks, "你好", SearchOptions::default());
        assert_eq!(slices(&blocks, &zh), vec![(0, "你好"), (1, "你好")]);

        let em = find_matches(&blocks, "🎉", SearchOptions::default());
        assert_eq!(em, vec![SearchMatch { block: 1, start: 9, end: 13 }]);
        assert_eq!(slices(&blocks, &em), vec![(1, "🎉")]);
    }

    #[test]
    fn lowercase_length_change_keeps_valid_offsets() {
        // U+0130 (`İ`, 2 bytes) lowercases to `i\u{0307}` (3 bytes).
        let blocks = ["aİbİc"];
        let matches = find_matches(&blocks, "İ", SearchOptions::default());
        assert_eq!(slices(&blocks, &matches), vec![(0, "İ"), (0, "İ")]);

        let partial = find_matches(&blocks, "i", SearchOptions::default());
        assert_eq!(slices(&blocks, &partial), vec![(0, "İ"), (0, "İ")]);

        let tail = find_matches(&blocks, "c", SearchOptions::default());
        assert_eq!(tail, vec![SearchMatch { block: 0, start: 6, end: 7 }]);

        // U+1E9E (`ẞ`, 3 bytes) lowercases to `ß` (2 bytes).
        let sharp = ["ẞaß"];
        let sm = find_matches(&sharp, "ß", SearchOptions::default());
        assert_eq!(slices(&sharp, &sm), vec![(0, "ẞ"), (0, "ß")]);

        // Greek final sigma: `ΟΣ` lowercases to `ος`.
        let greek = ["ΟΣ ΣΑ"];
        assert_eq!(slices(&greek, &find_matches(&greek, "ς", SearchOptions::default())), vec![(0, "Σ")]);
        assert_eq!(slices(&greek, &find_matches(&greek, "σ", SearchOptions::default())), vec![(0, "Σ")]);

        // Kelvin sign (U+212A, 3 bytes) lowercases to ASCII `k`.
        let kelvin = ["KK"];
        assert_eq!(slices(&kelvin, &find_matches(&kelvin, "k", SearchOptions::default())), vec![(0, "K"), (0, "K")]);
    }

    #[test]
    fn active_index_navigation() {
        assert_eq!(clamp_active_index(None, 0), None);
        assert_eq!(clamp_active_index(Some(0), 0), None);
        assert_eq!(clamp_active_index(None, 3), Some(0));
        assert_eq!(clamp_active_index(Some(5), 3), Some(2));

        assert_eq!(next_match(None, 0), None);
        assert_eq!(prev_match(None, 0), None);
        assert_eq!(next_match(None, 3), Some(0));
        assert_eq!(prev_match(None, 3), Some(2));
        assert_eq!(next_match(Some(0), 1), Some(0));
        assert_eq!(prev_match(Some(0), 1), Some(0));
        assert_eq!(next_match(Some(2), 3), Some(0));
        assert_eq!(prev_match(Some(0), 3), Some(2));
        assert_eq!(next_match(Some(1), 3), Some(2));
        assert_eq!(prev_match(Some(2), 3), Some(1));
    }
}
