//! The keys against what the old editor (Tiptap) does with them. Each case is a line: the note as
//! HTML with `¦` at the caret or at both ends of the selection, the keys, and what the old editor
//! made of it: the blocks before, after, and the selection as leaf@offset.

use crate::{
    blocks::{Block, Document, Kind, Nodes, Pos, Rich, Selection, leaves, leaves_of},
    clipboard::parse_html,
    edit::{Draft, sound},
    joining::Switch,
    markdown_out::serialize,
};
use std::{collections::BTreeMap, sync::Arc};

fn show(blocks: &[Arc<Block>]) -> String {
    blocks.iter().map(|b| one(b)).collect::<Vec<_>>().join(" ")
}

fn one(block: &Block) -> String {
    let (name, inner) = match &block.kind {
        Kind::Paragraph => ("p".into(), text(&block.text)),
        Kind::Heading(level) => (format!("h{level}"), text(&block.text)),
        Kind::Summary => ("summary".into(), text(&block.text)),
        Kind::Code(_) => ("code".into(), if block.text.is_empty() { String::new() } else { format!("{:?}", block.text.text()) }),
        kind => {
            let name = match kind {
                Kind::Rule => "hr",
                Kind::Image(_) => "mdImage",
                Kind::Bullet { .. } => "ul",
                Kind::Ordered { .. } => "ol",
                Kind::Tasks => "tasks",
                Kind::Item => "li",
                Kind::Task(true) => "taskx",
                Kind::Task(false) => "task-",
                Kind::Quote => "quote",
                Kind::Toggle(_) => "toggleList",
                Kind::Callout => "callout",
                Kind::Columns(_) => "columns",
                Kind::Column => "column",
                Kind::Table { .. } => "table",
                Kind::Row => "tr",
                Kind::Cell(attrs) => if attrs.header { "th" } else { "td" },
                _ => "opaque",
            };
            (name.into(), show(&block.children))
        }
    };
    if inner.is_empty() { name } else { format!("{name}({inner})") }
}

fn text(text: &Rich) -> String {
    let mut out: Vec<String> = Vec::new();
    for (run, marks) in &text.0 {
        for (i, line) in run.split('\n').enumerate() {
            if i > 0 {
                out.push("⏎".into());
            }
            if !line.is_empty() {
                out.push(format!("{line:?}{}", if marks.bold { "{bold}" } else { "" }));
            }
        }
    }
    out.join(" ")
}

/// Line breaks that came out of a code block are plain newlines in the old text.
fn breaks(shown: &str) -> String {
    shown.replace("\\n", "\" ⏎ \"").replace("\"\" ", "").replace(" \"\"", "")
}

fn place(document: &Document, pos: Pos) -> String {
    let order = leaves(&document.blocks);
    let index = order.iter().position(|l| l.id == pos.block).unwrap();
    let text = order[index].text.text();
    format!("{index}@{}", text[..pos.offset.min(text.len())].chars().count())
}

fn document(html: &str) -> Document {
    let mut document = Document::parse(String::new());
    let blocks: Nodes = parse_html(html).blocks.iter().map(|b| document.numbered(b)).collect();
    let mut ends = Vec::new();
    for leaf in leaves(&blocks) {
        let text = leaf.text.text();
        ends.extend(text.match_indices('¦').enumerate().map(|(i, (at, _))| Pos { block: leaf.id, offset: at - i * '¦'.len_utf8() }));
    }
    fn clean(blocks: &mut Nodes) {
        for block in blocks {
            let block = Arc::make_mut(block);
            while let Some(at) = block.text.text().find('¦') {
                let mut text = block.text.slice(0, at);
                text.append(&block.text.slice(at + '¦'.len_utf8(), block.text.len()));
                block.text = text;
            }
            clean(&mut block.children);
        }
    }
    document.blocks = blocks;
    clean(&mut document.blocks);
    if let (Some(anchor), Some(focus)) = (ends.first(), ends.last()) {
        document.selection = document.settled(Selection { anchor: *anchor, focus: *focus });
    }
    document
}

impl Document {
    /// What the program does for a key in the text.
    fn press(&mut self, key: &str) {
        let selection = self.selection;
        let revision = match key {
            "Backspace" => self.delete_backward(selection),
            "Delete" => self.delete_forward(selection),
            "Enter" => self.split(selection),
            "shift+Enter" | "ctrl+Enter" => self.break_line(selection),
            "Tab" | "shift+Tab" => {
                let out = key != "Tab";
                match self.next_cell(selection.focus.block, out) {
                    Some(revision) => Ok(revision),
                    None => self.indent(selection, out).map(|r| r.unwrap_or_else(|| self.unchanged(selection))),
                }
            }
            "ctrl+shift+7" => self.switch_block(selection, Switch::Ordered),
            "ctrl+shift+8" => self.switch_block(selection, Switch::Bullet),
            "ctrl+shift+9" => self.switch_block(selection, Switch::Tasks),
            "ctrl+shift+b" => self.switch_block(selection, Switch::Quote),
            "ctrl+alt+0" => self.switch_block(selection, Switch::Paragraph),
            "ctrl+alt+2" => self.switch_block(selection, Switch::Heading(2)),
            "ctrl+alt+c" => self.switch_block(selection, Switch::Code),
            key => panic!("{key}"),
        };
        if let Ok(revision) = revision {
            self.commit(revision, false);
        }
    }
}

/// Returns what differs, if anything.
fn differs(line: &str) -> Option<(String, String)> {
    let [html, keys, before, after, selection] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
    if after == "-" || after.starts_with('!') {
        return None;
    }
    let same = |old: &str, new: &str| {
        let (old, new) = (breaks(old), breaks(new));
        old == new || old.strip_suffix(" p") == Some(&new)
    };
    let mut document = document(html);
    // The old editor joins lists side by side with the first change.
    let joined = Draft::new(&document).finish(document.selection);
    document.commit(joined, false);
    let source = show(&document.blocks);
    if !same(before, &source) {
        return Some((if before.contains("tasks(") { "待办里的其他内容" } else { "开头" }.into(), format!("{html}\n  旧 {before}\n  新 {source}")));
    }
    for key in keys.split(',') {
        document.press(key);
    }
    let got = show(&document.blocks);
    let at = match document.selection {
        s if document.taken(s).is_some() => {
            let block = document.find(s.focus.block).unwrap();
            let inside = leaves_of(block);
            let at = |leaf: &Block| place(&document, Pos { block: leaf.id, offset: 0 });
            match block.kind {
                Kind::Table { .. } => format!("cells {} {}", at(inside[0]), at(inside[inside.len() - 1])),
                _ => "?".into(),
            }
        }
        s if s.collapsed() => place(&document, s.focus),
        s => format!("{}..{}", place(&document, s.anchor), place(&document, s.focus)),
    };
    assert!(document.blocks.iter().all(|b| sound(b)), "{html} {keys}: {got}");
    serialize(&document).unwrap();
    // The empty line that the old editor always keeps at the end is only drawn here.
    let cells = |shown: &str| shown.matches("th(").count() + shown.matches("td(").count();
    let columns = |shown: &str| shown.matches("column(").count();
    if keys == "Delete" && cells(after) < cells(before) && cells(&got) == cells(before) && document.selection.collapsed() {
        return Some(("旧版会并掉单元格".into(), format!("{html}\n  前 {before}\n  旧 {after} ⟨{selection}⟩\n  新 {got} ⟨{at}⟩")));
    }
    if keys.starts_with("Enter") && columns(after) > columns(before) {
        return Some(("旧版会多出一栏".into(), format!("{html}\n  前 {before}\n  旧 {after} ⟨{selection}⟩\n  新 {got} ⟨{at}⟩")));
    }
    // After joining a table with what was before it, the old caret is one line too far.
    let joined = same(after, &got) && cells(&got) < cells(before);
    // A line that the old editor selects as a whole is selected as text.
    let line = selection == "?" && after == before && !document.selection.collapsed();
    let fine = same(after, &got) && (joined || line || selection == at || selection == "gap" || (selection == "all"));
    (!fine).then(|| (keys.to_owned(), format!("{html}\n  前 {before}\n  旧 {after} ⟨{selection}⟩\n  新 {got} ⟨{at}⟩")))
}

/// A sample, or all of them from the file that MDNOTE_OLD_CASES names; writes a report next to that.
#[test]
fn keys_like_the_old_editor() {
    let path = std::env::var("MDNOTE_OLD_CASES").ok();
    let cases = match &path {
        Some(path) => std::fs::read_to_string(path).unwrap(),
        None => include_str!("testdata/old-editor-keys.txt").to_owned(),
    };
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut count = 0;
    for line in cases.trim_start_matches('\u{feff}').lines().filter(|l| l.contains('\t')) {
        count += 1;
        let result = std::panic::catch_unwind(|| differs(line));
        match result {
            Ok(None) => {}
            Ok(Some((key, message))) => groups.entry(key).or_default().push(message),
            Err(_) => groups.entry("崩溃".into()).or_default().push(line.into()),
        }
    }
    let mut report = String::new();
    for (key, messages) in &groups {
        report.push_str(&format!("#### {key}: {}\n", messages.len()));
    }
    for (key, messages) in &groups {
        report.push_str(&format!("\n#### {key}\n{}\n", messages.join("\n")));
    }
    eprintln!("{count} cases, {} differ", groups.values().map(Vec::len).sum::<usize>());
    match path {
        Some(path) => std::fs::write(format!("{path}.report"), report).unwrap(),
        None => {
            // Where the old editor loses or adds cells and columns, this one is meant to differ.
            groups.retain(|key, _| !key.starts_with("旧版会"));
            assert!(count > 500 && groups.is_empty(), "{report}");
        }
    }
}