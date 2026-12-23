//! What typing does beyond inserting text: paired punctuation (autoPairPunctuation.ts), Markdown
//! shortcuts (Tiptap's input rules), links from typed addresses, and when the slash menu opens.

use crate::{
    blocks::{Document, Kind, Marks, Pos, Revision, Rich, Selection, leaves_of},
    edit::Draft,
};
use mdnote_core::linkify::link_in;

/// Typing that did more than insert its text.
pub struct Typed {
    pub revision: Revision,
    /// The text as typed, for the state before: Backspace right after a shortcut goes back to it.
    pub literal: Option<Revision>,
    /// Formatting for what is typed next, if not that of the text before the caret.
    pub marks: Option<Marks>,
}

const PAIRS: [(&str, &str); 5] = [("（", "）"), ("“", "”"), ("‘", "’"), ("《", "》"), ("【", "】")];

/// `\s` in JavaScript.
fn space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// What the start of a line can turn its block into.
#[derive(Debug, PartialEq)]
enum Start {
    Heading(u8),
    Code(String),
    Bullet,
    Ordered(u64),
    Task(bool),
    Quote,
    Rule,
}

/// `line` is the block's text up to and including what was just typed.
fn start(line: &str) -> Option<Start> {
    let last = line.chars().next_back()?;
    let body = &line[..line.len() - last.len_utf8()];
    if matches!(line, "---" | "—-") || (space(last) && matches!(body, "___" | "***")) {
        return Some(Start::Rule);
    }
    if !space(last) || body.is_empty() {
        return None;
    }
    let count = body.chars().count();
    if count <= 6 && ["#", "＃"].iter().any(|mark| body.replace(mark, "").is_empty()) {
        return Some(Start::Heading(count as u8));
    }
    if let Some(language) = body.strip_prefix("```").or(body.strip_prefix("~~~")) {
        let fine = language.bytes().all(|b| b.is_ascii_lowercase());
        return fine.then(|| Start::Code(if language.is_empty() { "plaintext" } else { language }.into()));
    }
    if let Some(number) = body.strip_suffix('.').filter(|n| n.bytes().all(|b| b.is_ascii_digit())) {
        return number.parse().ok().map(Start::Ordered);
    }
    Some(match body.trim_start_matches(space) {
        "-" | "+" | "*" => Start::Bullet,
        ">" => Start::Quote,
        "[x]" => Start::Task(true),
        "[]" | "[ ]" | "[(]" | "[|]" => Start::Task(false),
        _ => return None,
    })
}

type Set = fn(&mut Marks);

/// The delimiters that format what they enclose.
const DELIMITERS: [(&str, Set); 6] = [
    ("**", |m| m.bold = true),
    ("__", |m| m.bold = true),
    ("*", |m| m.italic = true),
    ("_", |m| m.italic = true),
    ("~~", |m| m.strike = true),
    ("==", |m| m.highlight = Some(String::new())),
];

/// Where the text formatted by `delimiter` begins with and without it, and where it ends, if
/// `line` ends in the closing one.
fn enclosed(line: &str, delimiter: &str) -> Option<(usize, usize, usize)> {
    let rest = line.strip_suffix(delimiter)?;
    let inner = rest.rfind(delimiter.chars().next()?)? + 1;
    let open = rest[..inner].strip_suffix(delimiter)?;
    let fine = if delimiter == "`" {
        inner < rest.len() && !open.ends_with('`')
    } else {
        !rest[inner..].chars().all(space) && (open.is_empty() || open.ends_with(space))
    };
    fine.then_some((open.len(), inner, rest.len()))
}

/// Links the last word of `text`, unless it is code or has a link.
fn link_last_word(text: &Rich) -> Option<Rich> {
    let plain = text.text();
    let blank = |c: char| c <= ' ' || (space(c) && !matches!(c, '\u{85}' | '\u{202f}' | '\u{feff}'));
    let end = plain.trim_end_matches(blank).len();
    let begin = plain[..end].rfind(blank).map_or(0, |i| i + plain[i..].chars().next().unwrap().len_utf8());
    let (range, address) = link_in(&plain[begin..end])?;
    let (from, to) = (begin + range.start, begin + range.end);
    let mut out = text.slice(0, from);
    for (part, mut marks) in text.slice(from, to).0 {
        if marks.code || marks.link.is_some() {
            return None;
        }
        marks.link = Some(vec![("href".into(), address.clone())]);
        out.push(&part, &marks);
    }
    out.append(&text.slice(to, plain.len()));
    Some(out)
}

/// The opening mark that `text` is or, with the closing one, that it begins with.
pub fn opener(text: &str) -> Option<&'static str> {
    PAIRS.iter().find(|(open, close)| text == *open || text.strip_prefix(open) == Some(close)).map(|(open, _)| *open)
}

impl Document {
    /// Text typed or committed by an input method over `selection`, where more is to happen than
    /// inserting it.
    pub fn typed(&self, selection: Selection, text: &str, marks: &Marks) -> Option<Typed> {
        for (open, close) in PAIRS {
            if text == open || text.strip_prefix(open) == Some(close) {
                let mut revision = self.replace(selection, &format!("{open}{close}"), marks).ok()?;
                let caret = Pos { offset: revision.after.focus.offset - close.len(), ..revision.after.focus };
                revision.after = Selection { anchor: caret, focus: caret };
                return Some(Typed { revision, literal: None, marks: None });
            }
        }
        if let Some(typed) = self.shortcut(selection, text, marks) {
            return Some(typed);
        }
        if !text.ends_with(space) {
            return None;
        }
        let (mut draft, caret) = self.over(selection)?;
        let path = draft.path(caret.block).ok()?;
        let leaf = &mut draft.edit(&path).text;
        let mut head = leaf.slice(0, caret.offset);
        head.push(text, marks);
        let mut linked = link_last_word(&head)?;
        let caret = Pos { offset: linked.len(), ..caret };
        linked.append(&leaf.slice(caret.offset - text.len(), leaf.len()));
        *leaf = linked;
        Some(Typed { revision: draft.caret(caret), literal: None, marks: None })
    }

    /// Enter, where it completes a shortcut or a typed address.
    pub fn entered(&self, selection: Selection) -> Option<Typed> {
        if !selection.collapsed() {
            return None;
        }
        if let Some(typed) = self.shortcut(selection, "\n", &self.marks_for(selection)) {
            return Some(typed);
        }
        let (mut draft, caret) = self.over(selection)?;
        let path = draft.path(caret.block).ok()?;
        if draft.get(&path).kind == Kind::Summary {
            return None;
        }
        let leaf = &mut draft.edit(&path).text;
        let mut linked = link_last_word(&leaf.slice(0, caret.offset))?;
        linked.append(&leaf.slice(caret.offset, leaf.len()));
        *leaf = linked;
        let caret = draft.enter(caret, true).ok()?;
        Some(Typed { revision: draft.caret(caret), literal: None, marks: None })
    }

    /// A draft without the selected content, and the caret, if it is in text that shortcuts work
    /// in.
    fn over(&self, selection: Selection) -> Option<(Draft<'_>, Pos)> {
        let mut draft = Draft::new(self);
        let (a, b) = draft.ordered(selection).ok()?;
        let caret = if a == b { a } else { draft.make_room(selection).ok()? };
        let path = draft.path(caret.block).ok()?;
        let leaf = draft.get(&path);
        let code = matches!(leaf.kind, Kind::Code(_)) || leaf.text.marks_at(caret.offset).code;
        (leaf.kind.is_text() && !code).then_some((draft, caret))
    }

    fn shortcut(&self, selection: Selection, text: &str, marks: &Marks) -> Option<Typed> {
        let (mut draft, caret) = self.over(selection)?;
        let path = draft.path(caret.block).ok()?;
        let leaf = draft.get(&path);
        let mut head = leaf.text.slice(0, caret.offset);
        let rest = leaf.text.slice(caret.offset, leaf.text.len());
        head.push(text, marks);
        let line = head.text();
        let literal = || self.replace(selection, text, marks).ok();
        if let Some(to) = start(&line)
            && draft.begin(&path, to, &rest)
        {
            // In an empty item, Backspace removes the item instead.
            let now = draft.path(caret.block).ok()?;
            let item = (1..now.len()).rev().map(|d| draft.get(&now[..d])).find(|b| b.kind.is_item());
            let empty = item.is_some_and(|item| leaves_of(item).iter().all(|l| l.text.is_empty()));
            let revision = draft.caret(Pos { offset: 0, ..caret });
            return Some(Typed { revision, literal: if empty { None } else { literal() }, marks: None });
        }
        let code: (&str, Set) = ("`", |m| {
            if m.chip.is_none() {
                *m = Marks { code: true, ..Marks::default() }
            }
        });
        let ((from, inner, to), set) =
            DELIMITERS.iter().chain([&code]).find_map(|(d, set)| Some((enclosed(&line, d)?, set)))?;
        let inside = head.slice(inner, to);
        if inside.0.iter().any(|(_, marks)| marks.code) {
            return None;
        }
        let mut text = head.slice(0, from);
        for (part, mut marks) in inside.0.iter().cloned() {
            set(&mut marks);
            text.push(&part, &marks);
        }
        // What follows is not formatted like this any more.
        let mut after = inside.0.last()?.1.clone();
        let mut only = Marks::default();
        set(&mut only);
        if only.code {
            after = Marks::default();
        }
        after.bold &= !only.bold;
        after.italic &= !only.italic;
        after.strike &= !only.strike;
        after.highlight = after.highlight.filter(|_| only.highlight.is_none());
        let caret = Pos { offset: text.len(), ..caret };
        text.append(&rest);
        draft.edit(&path).text = text;
        Some(Typed { revision: draft.caret(caret), literal: literal(), marks: Some(after) })
    }

    /// Where the query of the slash menu begins, if what was just typed opens it.
    pub fn slash_opened(&self) -> Option<Pos> {
        let caret = self.selection.focus;
        let leaf = self.find(caret.block).filter(|b| self.selection.collapsed() && b.kind.is_text())?;
        let text = leaf.text.text();
        let before = text.get(..caret.offset)?.strip_suffix(['/', '／'])?;
        // As in the old editor, not in a line after a break or with a link to a page or file.
        let plain = !before.contains(['\n', crate::blocks::CHIP]);
        (plain && (before.is_empty() || before.ends_with(space))).then_some(caret)
    }

    /// What has been typed into the slash menu opened at `from`; `None` closes it.
    pub fn slash_query(&self, from: Pos) -> Option<String> {
        let caret = self.selection.focus;
        if !self.selection.collapsed() || caret.block != from.block {
            return None;
        }
        let text = self.find(from.block)?.text.text();
        let query = text.get(from.offset..caret.offset)?;
        (!query.contains(space)).then(|| query.to_owned())
    }
}

impl Draft<'_> {
    /// Makes the leaf at `path`, left with the text `rest`, what `to` says; false where that
    /// cannot be.
    fn begin(&mut self, path: &[usize], to: Start, rest: &Rich) -> bool {
        let (last, parent) = path.split_last().unwrap();
        let kind = self.get(path).kind.clone();
        let list = matches!(to, Start::Bullet | Start::Ordered(_) | Start::Task(_));
        // An item begins with a paragraph, and so does what a list is made of.
        let first = *last == 0 && self.container(parent).is_some_and(Kind::is_item);
        if kind == Kind::Summary || (first && to != Start::Rule) || (list && kind != Kind::Paragraph) {
            return false;
        }
        self.edit(path).text = rest.clone();
        let (list, item) = match to {
            Start::Heading(level) => {
                self.edit(path).kind = Kind::Heading(level);
                return true;
            }
            Start::Code(language) => {
                let block = self.edit(path);
                block.kind = Kind::Code(Some(language));
                block.text = Rich::new(&rest.plain(), Marks::default());
                return true;
            }
            Start::Rule => {
                let rule = self.block(Kind::Rule, Rich::default(), Vec::new());
                self.insert(path, [rule]);
                return true;
            }
            Start::Quote => {
                let leaf = self.remove(path);
                let before = last.checked_sub(1).map(|i| [parent, &[i]].concat());
                match before.filter(|p| self.get(p).kind == Kind::Quote) {
                    Some(quote) => self.edit(&quote).children.push(leaf),
                    None => {
                        let quote = self.block(Kind::Quote, Rich::default(), vec![leaf]);
                        self.insert(path, [quote]);
                    }
                }
                return true;
            }
            Start::Bullet => (Kind::Bullet { tight: true }, Kind::Item),
            Start::Ordered(start) => (Kind::Ordered { start, tight: true }, Kind::Item),
            Start::Task(checked) => (Kind::Tasks, Kind::Task(checked)),
        };
        let leaf = self.remove(path);
        let item = self.block(item, Rich::default(), vec![leaf]);
        let list = self.block(list, Rich::default(), vec![item]);
        self.insert(path, [list]);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        blocks::leaves,
        edit::sound,
        markdown_out::serialize,
        tests::{NESTED, Random, SAMPLE, outline, rounds},
    };

    /// Types character by character like the app does; `⏎` is Enter and `|` in the source the
    /// caret. Returns the outline and the last extra action.
    #[test]
    fn slash_menu_opens_as_in_the_old_editor() {
        for (source, opens) in [("甲 /", true), ("/", true), ("甲/", false), ("甲\\\n/", false)] {
            let mut document = Document::parse(source.into());
            let last = crate::blocks::leaves(&document.blocks).last().map(|l| (l.id, l.text.len())).unwrap();
            document.selection = Selection::caret(last.0, last.1);
            assert_eq!(document.slash_opened().is_some(), opens, "{source}");
        }
        assert_eq!((opener("（"), opener("（）"), opener("（甲")), (Some("（"), Some("（"), None));
    }

    #[test]
    fn a_chip_does_not_become_code() {
        let chip = r##"<a data-path="D:\甲.md" data-type="page-link" href="#" class="link-chip" title="D:\甲.md"><span class="link-chip-icon">📄</span>甲</a>"##;
        let mut document = Document::parse(format!("前 {chip} 后\n"));
        let before = crate::markdown_out::serialize(&document).unwrap();
        document.select_all();
        let code = document.format(document.selection, &|m| *m = Marks { code: true, ..Marks::default() }).unwrap();
        document.commit(code, false);
        let after = crate::markdown_out::serialize(&document).unwrap();
        assert!(before.contains("page-link") && after.contains("page-link") && after.contains('`'), "{after}");
    }

    fn run(source: &str, keys: &str) -> (Document, Option<Typed>) {
        let marked = Document::parse(source.into());
        let index = leaves(&marked.blocks).iter().position(|b| b.text.text().contains('|')).unwrap();
        let offset = leaves(&marked.blocks)[index].text.text().find('|').unwrap();
        let mut document = Document::parse(source.replace('|', ""));
        document.selection = Selection::caret(leaves(&document.blocks)[index].id, offset);
        let (mut last, mut marks) = (None, None);
        for key in keys.chars() {
            let selection = document.selection;
            let now = marks.take().unwrap_or_else(|| document.marks_for(selection));
            last = if key == '⏎' { document.entered(selection) } else { document.typed(selection, &key.to_string(), &now) };
            let revision = match &last {
                Some(typed) => {
                    marks = typed.marks.clone();
                    typed.revision.clone()
                }
                None if key == '⏎' => document.split(selection).unwrap(),
                None => document.replace(selection, &key.to_string(), &now).unwrap(),
            };
            document.commit(revision, false);
        }
        (document, last)
    }

    fn tree(source: &str, keys: &str) -> String {
        let (document, _) = run(source, keys);
        assert!(document.blocks.iter().all(|b| sound(b)));
        serialize(&document).unwrap();
        outline(&document.blocks).trim_end().replace(" \n", "\n")
    }

    #[test]
    fn starts_of_lines() {
        assert_eq!(tree("|文", "### "), "Heading(3) 文");
        assert_eq!(tree("|文", "＃＃ "), "Heading(2) 文");
        assert_eq!(tree("|文", "####### "), "Paragraph ####### 文");
        assert_eq!(tree("x|文", "# "), "Paragraph x# 文");
        assert_eq!(tree("|文", "- "), "Bullet { tight: true }\n Item\n  Paragraph 文");
        assert_eq!(tree("|文", "7. "), "Ordered { start: 7, tight: true }\n Item\n  Paragraph 文");
        assert_eq!(tree("|文", "[] "), "Tasks\n Task(false)\n  Paragraph 文");
        assert_eq!(tree("|文", "[x] "), "Tasks\n Task(true)\n  Paragraph 文");
        assert_eq!(tree("|文", "> "), "Quote\n Paragraph 文");
        assert_eq!(tree("> 前\n\n|文", "> "), "Quote\n Paragraph 前\n Paragraph 文");
        assert_eq!(tree("|文", "```sql "), "Code(Some(\"sql\")) 文");
        assert_eq!(tree("|文", "~~~⏎"), "Code(Some(\"plaintext\")) 文");
        assert_eq!(tree("|文", "---"), "Rule\nParagraph 文");
        assert_eq!(tree("|文", "*** "), "Rule\nParagraph 文");
        // A list next to one of its kind goes on with it.
        assert_eq!(tree("- 前\n\n|文", "* ").matches("Bullet").count(), 1);
    }

    #[test]
    fn where_shortcuts_do_not_work() {
        // An item begins with a paragraph; a list has no heading in it; code is code.
        assert_eq!(tree("- |文", "# "), "Bullet { tight: true }\n Item\n  Paragraph # 文");
        assert_eq!(tree("# |文", "- "), "Heading(1) - 文");
        assert_eq!(tree("# |文", "### "), "Heading(3) 文");
        assert_eq!(tree("```\n|文\n```", "# "), "Code(None) # 文");
        assert_eq!(tree("`a|b`", "**x**"), "Paragraph a**x**b");
        assert!(tree("<details open=\"\">\n<summary>|文</summary><p>内</p>\n</details>", "- ").contains("Summary - 文"));
    }

    #[test]
    fn delimiters() {
        let text = |keys: &str| run("|", keys).0.blocks[0].text.clone();
        let marked = |inner: &str, set: Set| {
            let mut marks = Marks::default();
            set(&mut marks);
            Rich::new(inner, marks)
        };
        assert_eq!(text("**粗 体**"), marked("粗 体", |m| m.bold = true));
        assert_eq!(text("__粗__"), marked("粗", |m| m.bold = true));
        assert_eq!(text("*斜*"), marked("斜", |m| m.italic = true));
        assert_eq!(text("~~删~~"), marked("删", |m| m.strike = true));
        assert_eq!(text("==亮=="), marked("亮", |m| m.highlight = Some(String::new())));
        assert_eq!(text("`码`"), marked("码", |m| m.code = true));
        for plain in ["a**x**", "** **", "****", "2*3*4", "``x`", "snake_case_name"] {
            assert_eq!(text(plain), Rich::new(plain, Marks::default()), "{plain}");
        }
        // What is typed after it is plain again.
        let mut mixed = Rich::new("a ", Marks::default());
        mixed.append(&marked("b", |m| m.bold = true));
        mixed.push("c", &Marks::default());
        assert_eq!(text("a **b**c"), mixed);
    }

    #[test]
    fn pairs() {
        for (open, close) in PAIRS {
            let (document, _) = run("前|后", open);
            assert_eq!(document.blocks[0].text.text(), format!("前{open}{close}后"));
            assert_eq!(document.selection.focus.offset, "前".len() + open.len());
        }
        let document = Document::parse("选中".into());
        let block = document.blocks[0].id;
        let all = Selection { anchor: Pos { block, offset: 0 }, focus: Pos { block, offset: 6 } };
        let typed = document.typed(all, "“”", &Marks::default()).unwrap();
        assert_eq!(document.preview(&typed.revision)[0].text.text(), "“”");
        assert_eq!(typed.revision.after, Selection::caret(block, 3));
    }

    #[test]
    fn going_back_to_what_was_typed() {
        for (keys, literal) in [("# ", "# 文"), ("**x**", "**x**文"), ("---", "---文")] {
            let (mut document, last) = run("|文", keys);
            assert!(document.undo());
            document.commit(last.unwrap().literal.unwrap(), false);
            assert_eq!(document.blocks[0].text.text(), literal);
        }
        assert!(run("|", "- ").1.unwrap().literal.is_none());
    }

    #[test]
    fn addresses() {
        let linked = |keys: &str| -> Vec<(String, String)> {
            let (document, _) = run("|", keys);
            serialize(&document).unwrap();
            let text = document.blocks[0].text.clone();
            text.0.into_iter().filter_map(|(t, m)| Some((t, m.link?[0].1.clone()))).collect()
        };
        let one = |text: &str, to: &str| vec![(text.to_owned(), to.to_owned())];
        assert_eq!(linked("看 http://a.b/c "), one("http://a.b/c", "http://a.b/c"));
        assert_eq!(linked("(www.a.com)\u{3000}"), one("www.a.com", "http://www.a.com"));
        assert_eq!(linked("a@b.com⏎"), one("a@b.com", "mailto:a@b.com"));
        assert!(linked("http://a.b").is_empty() && linked("看http://a.b ").is_empty() && linked("3.14 ").is_empty());
    }

    #[test]
    fn slash_menu() {
        let query = |keys: &str| {
            let (document, _) = run("|", &keys[..keys.find(['/', '／']).map_or(keys.len(), |i| i + keys[i..].chars().next().unwrap().len_utf8())]);
            let from = document.slash_opened()?;
            let (mut document, _) = (document, ());
            for key in keys[from.offset..].chars() {
                let revision = document.replace(document.selection, &key.to_string(), &Marks::default()).unwrap();
                document.commit(revision, false);
            }
            document.slash_query(from)
        };
        assert_eq!(query("/"), Some("".into()));
        assert_eq!(query("／标题"), Some("标题".into()));
        assert_eq!(query("文 /h1"), Some("h1".into()));
        assert_eq!(query("/h 1"), None);
        assert_eq!(query("a/b"), None);
    }

    #[test]
    fn random_typing_can_be_saved_and_undone() {
        const KEYS: &[&str] = &[
            "#", "＃", " ", " ", " ", "-", "*", "*", "_", "~", "=", "`", ">", "[", "]", "x", "1", ".", "（", "“", "a.com", "字", "⏎", "⏎",
        ];
        for seed in 1..=(10 * rounds() as u64) {
            let mut random = Random(seed * 0x9E37_79B9);
            for source in [SAMPLE, NESTED] {
                let mut document = Document::parse(source.into());
                let (mut typed_keys, mut marks) = (String::new(), None);
                for _ in 0..60 {
                    if random.below(12) == 0 {
                        let all = leaves(&document.blocks);
                        let leaf = random.pick(&all);
                        if leaf.editable() {
                            document.selection = Selection::caret(leaf.id, 0);
                        }
                        typed_keys.push('^');
                    }
                    let (key, selection) = (*random.pick(KEYS), document.selection);
                    typed_keys.push_str(key);
                    let now: Marks = marks.take().unwrap_or_else(|| document.marks_for(selection));
                    let typed = if key == "⏎" { document.entered(selection) } else { document.typed(selection, key, &now) };
                    let revision = match typed {
                        Some(typed) => {
                            marks = typed.marks;
                            typed.revision
                        }
                        None if key == "⏎" => document.split(selection).unwrap(),
                        None => document.replace(selection, key, &now).unwrap(),
                    };
                    document.commit(revision, false);
                    let context = || format!("seed {seed}: {typed_keys}\n{}", outline(&document.blocks));
                    for block in document.blocks.iter().filter(|b| b.source.is_none()) {
                        assert!(sound(block), "{}", context());
                    }
                    let caret = document.selection.focus;
                    let text = document.find(caret.block).unwrap().text.text();
                    assert!(text.is_char_boundary(caret.offset), "{}", context());
                }
                if let Err(error) = serialize(&document) {
                    panic!("{error} seed {seed}: {typed_keys}\n{}", outline(&document.blocks));
                }
                while document.undo() {}
                assert_eq!(serialize(&document).unwrap(), source, "seed {seed}");
            }
        }
    }
}
