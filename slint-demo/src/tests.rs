//! Tests for what could damage notes: the file format, edit operations and incremental layout.
//! Run with `test.ps1`.

use crate::{
    blitz_view::BlitzView,
    blocks::{Document, Kind, Mark, Marks, Pos, Rich, Selection, Splice, Underline},
    markdown_out::serialize,
};
use std::path::Path;

/// Every kind of block the notes have, editable or not.
const SAMPLE: &str = r##"# 标题 1

<p data-mdnote-empty="true"></p>

## 标题 *二* `code`

纯文本，**粗体**、*斜体*、~~删除线~~、`代码` 和 [链接](http://a.b "标题")。

第一行\
第二行

　　全角缩进 <u>下划线</u> <span data-wavy="">波浪</span>

<span style="color: rgb(248, 184, 119);">橙</span><mark data-color="#7edef1" style="background-color: rgb(126, 222, 241); color: inherit;"><span style="color: inherit;">高亮</span></mark><span data-underline-color="rgb(45, 180, 67)" style="--mdnote-underline-color: rgb(45, 180, 67); text-decoration-color: rgb(45, 180, 67); text-underline-offset: 2px;"><span data-wavy="">彩色</span></span>

- 列表
- 项目
  1. 嵌套

- [ ] 待办

- [x] 完成

> 引用

```java
int a = 1;

int b = 2;
```

    缩进代码

| a | b |
| --- | --- |
| 1 | **2** |

<details open="">
<summary>折叠</summary><p>内容</p>
</details>

<details>
<summary>拆开的</summary>

中间 **段落**

</details>

<div data-type="callout">
<p>提示</p>
</div>

---

![](Images/x.png)

<a data-path="D:\x.md" data-id="1" data-type="page-link" href="#" class="link-chip" title="x"><span class="link-chip-icon">📄</span>x</a>

[ref]: http://example.com

文字 [引用][ref] <kbd>未知</kbd>

Setext
======

结尾
"##;

/// xorshift; the seed is in the failure message.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// MDNOTE_TEST_ROUNDS multiplies the random tests for a longer search.
fn rounds() -> usize {
    std::env::var("MDNOTE_TEST_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
}

fn boundary(text: &str, random: &mut Random) -> usize {
    let mut all: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    all.push(text.len());
    *random.pick(&all)
}

fn marks(random: &mut Random) -> Marks {
    let mut marks = Marks::default();
    match random.below(10) {
        0 => marks.code = true,
        1 => marks.link = Some(vec![("href".into(), "http://a.b/c?d=1&e=2".into())]),
        _ => {}
    }
    if marks.code {
        return marks;
    }
    marks.bold = random.below(3) == 0;
    marks.italic = random.below(4) == 0;
    marks.strike = random.below(5) == 0;
    marks.underline = match random.below(8) {
        0 => Some(Underline::Solid),
        1 => Some(Underline::Wavy),
        2 => Some(Underline::Dots),
        _ => None,
    };
    if random.below(8) == 0 {
        marks.color = Some("rgb(1, 2, 3)".into());
    }
    if random.below(8) == 0 {
        marks.highlight = Some("#7edef1".into());
    }
    if random.below(8) == 0 {
        marks.underline_color = Some("rgb(4, 5, 6)".into());
    }
    marks
}

const TEXTS: &[&str] = &[
    "文字", "a", "“重点”", "（注）", "。", "，", " ", "  ", "*", "**", "_", "~~", "`", "``", "[x](y)", "<b>", "&amp;", "&",
    "# ", "- ", "+ ", "1. ", "2) ", "> ", "|", "---", "===", "\\", "!", "\n", "　", "👨‍👩‍👧", "é", "http://x.y", ":--", "\t", "abc_def",
];

fn position(document: &Document, random: &mut Random) -> Pos {
    loop {
        let block = random.pick(&document.blocks);
        if block.editable() {
            return Pos { block: block.id, offset: boundary(&block.text.text(), random) };
        }
    }
}

/// One random edit; what it changed.
fn edit(document: &mut Document, random: &mut Random) -> Vec<Splice> {
    let anchor = position(document, random);
    let near = document.blocks.iter().find(|b| b.id == anchor.block).unwrap().text.text();
    let focus = match random.below(6) {
        0 => position(document, random),
        1 | 2 => Pos { offset: boundary(&near, random), ..anchor },
        _ => anchor,
    };
    let selection = Selection { anchor, focus };
    document.selection = selection;
    let revision = match random.below(12) {
        0 | 1 => document.split(selection),
        2 | 3 => document.delete_backward(selection),
        4 => document.delete_forward(selection),
        5 | 6 => {
            let mark = *random.pick(&[Mark::Bold, Mark::Italic, Mark::Strike, Mark::Underline(Underline::Wavy)]);
            document.toggle_mark(selection, mark)
        }
        7 => {
            let parts: Vec<Rich> = (0..1 + random.below(3)).map(|_| Rich::new(random.pick(TEXTS), marks(random))).collect();
            document.replace_rich(selection, &parts)
        }
        _ => document.replace(selection, random.pick(TEXTS), &marks(random)),
    };
    let Ok(revision) = revision else { return Vec::new() };
    let splices = revision.splices.clone();
    document.commit(revision, random.below(2) == 0);
    splices
}

fn content(document: &Document) -> Vec<(Kind, Rich, String)> {
    document.blocks.iter().map(|b| (b.kind, b.text.clone(), b.markup.clone())).collect()
}

/// The sample, plus real files: the repository's own documents and the workspace copy.
fn files() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![SAMPLE.to_owned()];
    for folder in ["docs", "build/slint-workspace"] {
        for entry in std::fs::read_dir(root.join(folder)).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|e| e == "md") {
                files.push(std::fs::read_to_string(entry.path()).unwrap());
            }
        }
    }
    files
}

fn only_block(source: &str) -> Document {
    let document = Document::parse(source.into());
    assert_eq!(document.blocks.len(), 1, "{source:?}");
    document
}

#[test]
fn unedited_files_keep_every_byte() {
    let mut sources = files();
    sources.extend(
        [
            "", "\n", "\n\n\n", "a", "a\n", "a\n\n\n", "a\n\n\n\nb", "\n\na\n", "```\nunclosed", "<!-- open", "<div>\n\nx",
            "[only]: http://x\n", "a\n\n[only]: http://x", "  a\n\n    code\n\nb", "- a\n\n\n- b\n\n\nc",
        ]
        .map(String::from),
    );
    for source in sources {
        for source in [source.clone(), source.replace("\r\n", "\n").replace('\n', "\r\n"), format!("\u{feff}{source}")] {
            let mut document = Document::parse(source.clone());
            assert_eq!(serialize(&document).unwrap(), source);
            // The pieces themselves add up, not just the untouched shortcut.
            let mut whole = document.head.clone();
            for block in &document.blocks {
                let part = block.source.as_ref().unwrap();
                whole.push_str(&part.prefix);
                whole.push_str(&part.text);
            }
            whole.push_str(&document.tail);
            assert_eq!(whole, source);
            document.undo();
            assert!(!document.dirty());
        }
    }
}

#[test]
fn sample_kinds() {
    let document = Document::parse(SAMPLE.into());
    let editable: Vec<String> = document.blocks.iter().filter(|b| b.editable()).map(|b| b.text.text()).collect();
    assert_eq!(
        editable,
        [
            "标题 1", "", "标题 二 code", "纯文本，粗体、斜体、删除线、代码 和 链接。", "第一行\n第二行",
            "　　全角缩进 下划线 波浪", "橙高亮彩色", "Setext", "结尾",
        ]
    );
    // An element split by blank lines is one block, or its parts would be shown apart.
    assert!(document.blocks.iter().any(|b| b.markup.contains("拆开的") && b.markup.contains("</details>")));
    assert!(document.blocks.iter().any(|b| b.markup.is_empty() && b.kind == Kind::Opaque), "link definition kept");
}

#[test]
fn what_marks_cannot_hold_is_read_only() {
    for source in [
        "a <kbd>b</kbd>", "<p style=\"text-align: center\">x</p>", "<span class=\"x\">a</span> b",
        "<span style=\"color: red; font-size: 9px\">a</span> b", "a <!-- c --> b", "a ![](x.png)", "<u><span data-wavy=\"\">a</span></u> b",
        "<h2 id=\"x\">a</h2>", "a <br class=\"x\"> b", "<mark data-color=\"red\" style=\"background-color: blue\">a</mark> b",
        "<strong title=\"t\">a</strong> b", "a [](http://x.y) b", "a <u></u> b",
    ] {
        let document = only_block(source);
        assert_eq!(document.blocks[0].kind, Kind::Opaque, "{source}");
        let pos = Selection::caret(document.blocks[0].id, 0);
        assert!(document.replace(pos, "x", &Marks::default()).is_err());
    }
}

#[test]
fn spaces_like_the_old_app() {
    for (source, text) in [
        ("a\nb", "a b"),
        ("a\\\nb", "a\nb"),
        ("a  \nb", "a\nb"),
        // tiptap-markdown drops a newline right after an element.
        ("**a**\nb", "ab"),
        ("　　a", "　　a"),
        ("<p>a <strong> b</strong></p>", "a b"),
        ("<p>a<br>\n b</p>", "a\nb"),
        ("~a~ b", "~a~ b"),
    ] {
        assert_eq!(only_block(source).blocks[0].text.text(), text, "{source:?}");
    }
}

/// Problem A of the plan: editing one paragraph must not swallow the next.
#[test]
fn editing_leaves_neighbours_alone() {
    let source = "第一段\n\n第二段 **重要** 和 [链接](http://a.b)\n";
    let mut document = Document::parse(source.into());
    let caret = Selection::caret(document.blocks[0].id, "第一段".len());
    let revision = document.replace(caret, "改", &Marks::default()).unwrap();
    document.commit(revision, true);
    let saved = serialize(&document).unwrap();
    assert_eq!(saved, "第一段改\n\n第二段 **重要** 和 [链接](http://a.b)\n");
    let again = Document::parse(saved);
    assert!(again.blocks[1].text.0.iter().any(|(t, m)| t == "重要" && m.bold));
    assert!(again.blocks[1].text.0.iter().any(|(t, m)| t == "链接" && m.link.is_some()));
}

#[test]
fn each_block_edited_alone() {
    for source in files() {
        let count = Document::parse(source.clone()).blocks.len();
        // Long files: a spread of blocks is enough.
        for i in (0..count).step_by(count / 60 + 1) {
            let mut document = Document::parse(source.clone());
            if !document.blocks[i].editable() {
                continue;
            }
            let caret = Selection::caret(document.blocks[i].id, document.blocks[i].text.len());
            let revision = document.replace(caret, "改 ", &Marks::default()).unwrap();
            document.commit(revision, true);
            let saved = serialize(&document).unwrap_or_else(|e| panic!("{e}: {:?}", document.blocks[i].text));
            let again = Document::parse(saved);
            for (j, (a, b)) in document.blocks.iter().zip(&again.blocks).enumerate() {
                if j != i {
                    let (a, b) = (a.source.as_ref().unwrap(), b.source.as_ref().unwrap());
                    assert_eq!(a.text.trim(), b.text.trim());
                }
            }
            assert!(again.blocks[i].text.text().ends_with('改'));
        }
    }
}

/// The formats of tiptap-markdown 0.9.
#[test]
fn written_like_the_old_app() {
    let write = |kind: Kind, parts: &[(&str, Marks)]| {
        let mut document = Document::parse(String::new());
        document.blocks[0].kind = kind;
        document.blocks[0].source = None;
        for (text, marks) in parts {
            document.blocks[0].text.push(text, marks);
        }
        serialize(&document).unwrap()
    };
    let none = Marks::default;
    let bold = Marks { bold: true, ..none() };
    let link = |href: &str| Marks { link: Some(vec![("href".into(), href.into())]), ..none() };
    let p = Kind::Paragraph;
    for (got, want) in [
        (write(Kind::Heading(2), &[("标题", none())]), "## 标题"),
        (write(Kind::Heading(2), &[("a #", none())]), "## a \\#"),
        (write(Kind::Heading(2), &[("a\nb", none())]), "<h2>a<br>b</h2>"),
        (write(p, &[]), "<p data-mdnote-empty=\"true\"></p>"),
        (write(p, &[("a", none()), ("b", bold.clone()), ("c", none())]), "a**b**c"),
        (write(p, &[("a", Marks { italic: true, ..none() })]), "*a*"),
        (write(p, &[("a", Marks { strike: true, ..none() })]), "~~a~~"),
        (write(p, &[("a`b", Marks { code: true, ..none() })]), "`` a`b ``"),
        (write(p, &[("x", link("http://a.b/(c)"))]), "[x](http://a.b/\\(c\\))"),
        (write(p, &[("http://a.b", link("http://a.b"))]), "<http://a.b>"),
        (write(p, &[("a\nb", none())]), "a\\\nb"),
        (write(p, &[("a", bold.clone()), ("\n", none()), ("b", bold.clone())]), "**a\\\nb**"),
        // Whitespace moves out of the delimiters.
        (write(p, &[("a", none()), (" b ", bold.clone()), ("c", none())]), "a **b** c"),
        (write(p, &[("a", bold.clone()), (" ", none())]), "**a**"),
        // Delimiters do not work here, tags do.
        (write(p, &[("“重点”", bold.clone()), ("文字", none())]), "<strong>“重点”</strong>文字"),
        (write(p, &[("- a", none())]), "\\- a"),
        (write(p, &[("1. a", none())]), "1\\. a"),
        (write(p, &[("# a", none())]), "\\# a"),
        (write(p, &[("> a", none())]), "&gt; a"),
        (write(p, &[("a_b *c* [d] <e> & &lt;", none())]), "a_b \\*c\\* \\[d\\] &lt;e&gt; & &amp;lt;"),
        (write(p, &[("    a", none())]), "a"),
        (write(p, &[("a\n", none())]), "<p>a<br></p>"),
        (write(p, &[("!", none()), ("x", link("y"))]), "\\![x](y)"),
        (
            write(p, &[("x", Marks { color: Some("rgb(1, 2, 3)".into()), ..none() })]),
            "<span style=\"color: rgb(1, 2, 3);\">x</span>",
        ),
        (
            write(p, &[("x", Marks { highlight: Some("#7edef1".into()), ..none() })]),
            "<mark data-color=\"#7edef1\" style=\"background-color: rgb(126, 222, 241); color: inherit;\">x</mark>",
        ),
        (write(p, &[("x", Marks { underline: Some(Underline::Solid), ..none() })]), "<u>x</u>"),
        (write(p, &[("x", Marks { underline: Some(Underline::Wavy), ..none() })]), "<span data-wavy=\"\">x</span>"),
    ] {
        assert_eq!(got, want);
    }
}

#[test]
fn random_paragraphs_survive_saving() {
    let mut random = Random(7);
    let mut dump = String::new();
    for round in 0..4000 * rounds() {
        let mut document = Document::parse("前\n\nx\n\n后\n".into());
        let block = &mut document.blocks[1];
        block.source = None;
        block.text = Rich::default();
        block.kind = if random.below(4) == 0 { Kind::Heading(1 + random.below(6) as u8) } else { Kind::Paragraph };
        for _ in 0..random.below(7) {
            block.text.push(random.pick(TEXTS), &marks(&mut random));
        }
        // `serialize` reads the result back itself and refuses anything that differs.
        let saved = serialize(&document).unwrap_or_else(|e| panic!("round {round}: {e}: {:?}", document.blocks[1].text));
        assert!(saved.starts_with("前\n\n") && saved.ends_with("\n\n后\n"), "{saved:?}");
        dump.push_str(&format!("{}\u{1}{}\u{2}", saved, Document::parse(saved.clone()).blocks[1].html().0));
        // Saving what was read again changes nothing.
        let mut again = Document::parse(saved.clone());
        assert_eq!(again.blocks.len(), 3, "{saved:?}");
        again.blocks[1].source = None;
        let second = serialize(&again).unwrap();
        let mut third = Document::parse(second.clone());
        third.blocks[1].source = None;
        assert_eq!(serialize(&third).unwrap(), second, "round {round}");
    }
    // For tools/check-markdown-it.cjs, which reads the same text with the old app's parser.
    if let Ok(path) = std::env::var("MDNOTE_TEST_DUMP") {
        std::fs::write(path, dump).unwrap();
    }
}

#[test]
fn undo_and_redo_restore_everything() {
    for seed in 1..=8 * rounds() as u64 {
        let mut random = Random(seed);
        let mut document = Document::parse(SAMPLE.into());
        let start = content(&document);
        // In portions the history holds completely.
        for _ in 0..5 {
            let before = content(&document);
            for _ in 0..200 {
                edit(&mut document, &mut random);
            }
            let end = content(&document);
            while !document.undo().is_empty() {}
            assert_eq!(content(&document), start, "seed {seed}");
            assert!(!document.dirty());
            assert_eq!(serialize(&document).unwrap(), SAMPLE);
            while !document.redo().is_empty() {}
            assert_eq!(content(&document), end, "seed {seed}");
            assert!(document.dirty() || end == before);
            let saved = serialize(&document).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            // Saving marks this state clean; going back and forth keeps track of it.
            document.mark_saved(saved);
            assert!(!document.dirty());
            if !document.undo().is_empty() {
                assert!(document.dirty());
                document.redo();
                assert!(!document.dirty());
            }
            document = Document::parse(SAMPLE.into());
        }
    }
}

#[test]
fn typing_merges_into_one_step_but_not_across_a_save() {
    let mut document = Document::parse("a".into());
    let typed = |document: &mut Document, text: &str| {
        let revision = document.replace(document.selection, text, &Marks::default()).unwrap();
        document.commit(revision, true);
    };
    document.selection = Selection::caret(document.blocks[0].id, 1);
    typed(&mut document, "b");
    typed(&mut document, "c");
    let saved = serialize(&document).unwrap();
    document.mark_saved(saved);
    typed(&mut document, "d");
    assert!(document.dirty());
    document.undo();
    assert_eq!(document.blocks[0].text.text(), "abc");
    assert!(!document.dirty());
    document.undo();
    assert_eq!(document.blocks[0].text.text(), "a");
    assert!(document.dirty());
}

#[test]
fn deleting_takes_whole_characters() {
    for text in ["中文", "👨‍👩‍👧", "e\u{301}", "🇨🇳", "a\n"] {
        let mut document = Document::parse("x".into());
        let id = document.blocks[0].id;
        let revision = document.replace(Selection::caret(id, 1), text, &Marks::default()).unwrap();
        document.commit(revision, false);
        let count = unicode_segmentation::UnicodeSegmentation::graphemes(text, true).count();
        for _ in 0..count {
            let revision = document.delete_backward(document.selection).unwrap();
            document.commit(revision, false);
        }
        assert_eq!(document.blocks[0].text.text(), "x");
        for _ in 0..count {
            document.undo();
        }
        document.selection = Selection::caret(id, 1);
        for _ in 0..count {
            let revision = document.delete_forward(document.selection).unwrap();
            document.commit(revision, false);
        }
        assert_eq!(document.blocks[0].text.text(), "x");
    }
}

#[test]
fn enter_and_joining() {
    let run = |source: &str, block: usize, offset: usize, f: &dyn Fn(&Document) -> crate::blocks::Revision| {
        let mut document = Document::parse(source.into());
        document.selection = Selection::caret(document.blocks[block].id, offset);
        let revision = f(&document);
        document.commit(revision, false);
        document.blocks.iter().map(|b| (b.kind, b.text.text())).collect::<Vec<_>>()
    };
    let (p, h) = (Kind::Paragraph, Kind::Heading(2));
    let split = |d: &Document| d.split(d.selection).unwrap();
    let back = |d: &Document| d.delete_backward(d.selection).unwrap();
    let s = String::from;
    assert_eq!(run("## ab", 0, 2, &split), [(h, s("ab")), (p, s(""))]);
    assert_eq!(run("## ab", 0, 1, &split), [(h, s("a")), (h, s("b"))]);
    assert_eq!(run("## ab", 0, 0, &split), [(p, s("")), (h, s("ab"))]);
    assert_eq!(run("## ab\n\nc", 1, 0, &back), [(h, s("abc"))]);
    assert_eq!(run("<p data-mdnote-empty=\"true\"></p>\n\n## c", 1, 0, &back), [(h, s("c"))]);
    assert_eq!(run("##", 0, 0, &back), [(p, s(""))]);
    // Next to a read-only block nothing happens.
    assert_eq!(run("- a\n\nc", 1, 0, &back).len(), 2);
}

/// The incremental page against one built from scratch, after each of 500 edits, undos and
/// redos.
#[test]
fn incremental_layout_matches_a_fresh_one() {
    let mut random = Random(99);
    let mut document = Document::parse(SAMPLE.into());
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(800., 600., 1.5);
    view.set_css_viewport_height(600.);
    assert_eq!(view.compare(&document.blocks), None);
    for round in 0..500 * rounds() {
        let splices = match random.below(8) {
            0 => document.undo(),
            1 => document.redo(),
            _ => edit(&mut document, &mut random),
        };
        for splice in &splices {
            view.apply(splice, None);
        }
        assert_eq!(view.compare(&document.blocks), None, "round {round}: {splices:?}");
    }
}

/// Offsets mean the same in the model and in the laid-out text, and a click on a caret finds
/// the same place again.
#[test]
fn carets_and_clicks_agree() {
    let source = format!("{SAMPLE}\n\n{}\n", "很长的一段文字 with words ".repeat(40));
    let document = Document::parse(source);
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(700., 500., 1.);
    for scroll in [0., 640.] {
        view.scroll_by(scroll);
        for (index, block) in document.blocks.iter().enumerate().filter(|(_, b)| b.editable()) {
            for (offset, _) in block.text.text().char_indices().step_by(7) {
                let place = crate::blitz_view::Place { index, offset, upstream: false };
                let caret = view.caret(place).unwrap();
                let hit = view.hit(caret.x + 0.5, caret.y + caret.height / 2.).unwrap();
                assert_eq!(hit, crate::blitz_view::Hit::Text(place), "{:?}", block.text.text());
            }
        }
    }
}

/// Elements outside the viewport are skipped when painting; nothing visible may go with them.
#[test]
fn scrolled_pages_show_the_same_pixels() {
    let document = Document::parse(SAMPLE.into());
    let mut tall = BlitzView::new(&document.blocks, None);
    // As wide as the page beside the other view's 23 px scrollbar.
    tall.set_viewport(1027. / 1.5, 6000., 1.5);
    assert!(tall.content_height() <= 6000.);
    let whole = tall.pixels();
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(700., 300., 1.5);
    let row = 1050 * 4;
    let shown = 1027 * 4;
    let mut top = 0;
    while (top as f32) < (view.content_height() - 300.) * 1.5 {
        let page = view.pixels();
        assert_eq!((view.scroll_y() * 1.5).round() as usize, top);
        for y in 0..450 {
            let (a, b) = (&page[y * row..][..shown], &whole[(top + y) * shown..][..shown]);
            // Anti-aliasing rounds differently at another height, by 1 or 2 of 255.
            assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 2), "line {y} at scroll {top}");
        }
        view.scroll_by(74.);
        top += 111;
    }
    assert!(top > 1000);
}
/// Not a check: prints how long typing takes in a long note, without a window.
/// `test.ps1 -Filter typing_speed`, with `$env:MDNOTE_TEST_SPEED` set.
#[test]
fn typing_speed() {
    if std::env::var_os("MDNOTE_TEST_SPEED").is_none() {
        return;
    }
    let source: String = (0..1000)
        .map(|i| format!("第 {i} 段，**粗体** 与 *斜体* 混排的一段普通中文内容，with some English words，再加 `代码` 和足够折行的文字，让这一段在编辑区里至少占据两行左右的高度。\n\n"))
        .collect();
    let mut document = Document::parse(source);
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(900., 700., 1.5);
    for block in [0, 999] {
        document.selection = Selection::caret(document.blocks[block].id, 0);
        view.reveal(crate::blitz_view::Place { index: block, offset: 0, upstream: false });
        view.render();
        let (mut layouts, mut paints) = (Vec::new(), Vec::new());
        for _ in 0..60 {
            let revision = document.replace(document.selection, "字", &Marks::default()).unwrap();
            let splices = revision.splices.clone();
            document.commit(revision, true);
            let start = std::time::Instant::now();
            splices.iter().for_each(|s| view.apply(s, None));
            view.layout();
            layouts.push(start.elapsed().as_secs_f64() * 1000.);
            let start = std::time::Instant::now();
            view.render();
            paints.push(start.elapsed().as_secs_f64() * 1000.);
        }
        for (name, mut times) in [("layout", layouts), ("paint", paints)] {
            times.sort_by(f64::total_cmp);
            println!("SPEED block {block} {name}: p50 {:.1} p95 {:.1} max {:.1} ms", times[30], times[57], times[59]);
        }
    }
}
/// A block whose content an edit does not change keeps its own way of being written.
#[test]
fn neighbours_of_an_edit_keep_their_bytes() {
    let source = "删掉\n\n__粗__ 和 _斜_\n\n标题\n====\n";
    let run = |f: &dyn Fn(&Document) -> crate::blocks::Revision| {
        let mut document = Document::parse(source.into());
        let revision = f(&document);
        document.commit(revision, false);
        let saved = serialize(&document).unwrap();
        while !document.undo().is_empty() {}
        assert_eq!(serialize(&document).unwrap(), source);
        saved
    };
    let caret = |d: &Document, i: usize, offset| Selection::caret(d.blocks[i].id, offset);
    let across = |d: &Document| Selection { anchor: caret(d, 0, 0).anchor, focus: caret(d, 1, 0).focus };
    assert_eq!(run(&|d| d.delete_forward(across(d)).unwrap()), "__粗__ 和 _斜_\n\n标题\n====\n");
    let end = |d: &Document| d.split(caret(d, 2, "标题".len())).unwrap();
    assert_eq!(run(&end), "删掉\n\n__粗__ 和 _斜_\n\n标题\n====\n\n<p data-mdnote-empty=\"true\"></p>\n");
    let start = |d: &Document| d.split(caret(d, 1, 0)).unwrap();
    assert_eq!(run(&start), "删掉\n\n<p data-mdnote-empty=\"true\"></p>\n\n__粗__ 和 _斜_\n\n标题\n====\n");
}

#[test]
fn pasted_text() {
    let paragraphs = |text: &str| -> Vec<String> {
        crate::blocks::paragraphs(text, &Marks::default()).iter().map(Rich::text).collect()
    };
    assert_eq!(paragraphs("a\r\nb\r\n\r\n\r\nc\r\n"), ["a\nb", "c"]);
    // Blanks replace the selection too, they do not just delete it.
    assert_eq!(paragraphs("\r\n"), ["\n"]);
    assert_eq!(paragraphs("\t"), ["\t"]);
    assert_eq!(paragraphs(" "), [" "]);
}

#[test]
fn a_huge_edit_can_still_be_undone() {
    let mut document = Document::parse("a".into());
    let big = "字".repeat(4 * 1024 * 1024);
    let revision = document.replace(document.selection, &big, &Marks::default()).unwrap();
    document.commit(revision, false);
    assert!(!document.undo().is_empty());
    assert_eq!(document.blocks[0].text.text(), "a");
}