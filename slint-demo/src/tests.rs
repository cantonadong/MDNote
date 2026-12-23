//! Tests for what could damage notes: the file format, edit operations and incremental layout.
//! Run with `test.ps1`.

use crate::{
    blitz_view::BlitzView,
    blocks::{Block, Document, Kind, Mark, Marks, Nodes, Pos, Rich, Selection, Underline, leaves, leaves_of},
    markdown_out::serialize,
};
use std::path::Path;

/// Every kind of block the notes have, editable or not.
pub const SAMPLE: &str = r##"# 标题 1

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

<table data-show-header-row="true" style="min-width: 165px;">
<colgroup><col style="width: 140px;"><col style="min-width: 25px;"></colgroup><tbody><tr><th colspan="2" rowspan="1" colwidth="140,0"><p>跨列</p></th></tr><tr><td colspan="1" rowspan="2" colwidth="140"><p>跨行</p><ul class="tight" data-tight="true"><li><p>项</p></li></ul></td><td colspan="1" rowspan="1" style="text-align: right;"><p>右</p></td></tr><tr><td colspan="1" rowspan="1"><p></p></td></tr></tbody>
</table>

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

/// Containers in containers, as the old app writes them.
pub const NESTED: &str = r##"- 一
  - 二
    - 三

      第二段
      1. 四
      2. 五
    - 六
- 七

* 另一个

- 宽松

- 列表

  ```sql
  select 1
  ```

3. 从三开始
4. 继续

> 引用
>
> - 列表 **粗**
>   - 更深
>
> > 双层
>
> ```
> 代码
> ```

- [ ] 任务

  - 任务里的列表

- [x] 完成

<details open="">
<summary>外层 <strong>标题</strong></summary><p>正文</p><ul class="tight" data-tight="true"><li><p>项</p><ul class="tight" data-tight="true"><li><p>子项</p></li></ul></li></ul><details><summary>内层</summary><blockquote><p>引用</p></blockquote></details><ul data-type="taskList"><li data-checked="true" data-type="taskItem"><label><input type="checkbox" checked="checked"><span></span></label><div><p>做完</p></div></li></ul><pre><code class="language-java">int a;&#10;&#10;int b;</code></pre>
</details>

<div data-count="2" data-type="columns">
<div data-type="column"><p>左</p><ol><li><p>一</p></li></ol></div><div data-type="column"><div data-type="callout"><p>右 <em>斜</em></p></div><hr></div>
</div>

<figure data-src="Images/a b.png" data-centered="true" data-width-percent="50" data-type="mdnote-image" class="mdnote-image">
<span class="mdnote-image-frame" style="width: 50%;"><img src="file://Images/a%20b.png" alt=""><figcaption data-role="missing">图片已失效</figcaption></span>
</figure>

尾
"##;

/// xorshift; the seed is in the failure message.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// MDNOTE_TEST_ROUNDS multiplies the random tests for a longer search.
pub fn rounds() -> usize {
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
    let leaves = leaves(&document.blocks);
    loop {
        let block = random.pick(&leaves);
        if block.editable() {
            return Pos { block: block.id, offset: boundary(&block.text.text(), random) };
        }
    }
}

/// One random edit; the result has to be a tree the editor can hold.
fn edit(document: &mut Document, random: &mut Random) {
    let anchor = position(document, random);
    let near = document.find(anchor.block).unwrap().text.text();
    let focus = match random.below(6) {
        0 => position(document, random),
        1 | 2 => Pos { offset: boundary(&near, random), ..anchor },
        3 if random.below(2) == 0 => Pos { offset: 0, ..anchor },
        _ => anchor,
    };
    let start = random.below(3) == 0;
    let anchor = if start && focus.offset == 0 && focus.block == anchor.block { focus } else { anchor };
    let taken = document.taken(document.selection).is_some() && random.below(3) > 0;
    let selection = if taken { document.selection } else { Selection { anchor, focus } };
    document.selection = selection;
    let revision = match random.below(16) {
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
        8 | 9 | 10 => match document.indent(selection, random.below(2) == 0) {
            Ok(Some(revision)) => Ok(revision),
            _ => return,
        },
        11 => {
            let mut all = Vec::new();
            fn collect(blocks: &Nodes, out: &mut Vec<(u64, Kind)>) {
                for block in blocks {
                    let kind = match block.kind.clone() {
                        Kind::Toggle(open) => Kind::Toggle(!open),
                        Kind::Task(checked) => Kind::Task(!checked),
                        Kind::Code(_) => Kind::Code(Some("sql".into())),
                        Kind::Image(picture) => {
                            Kind::Image(crate::blocks::Picture { centered: !picture.centered, width: 35.5, ..picture })
                        }
                        _ => {
                            collect(&block.children, out);
                            continue;
                        }
                    };
                    out.push((block.id, kind));
                    collect(&block.children, out);
                }
            }
            collect(&document.blocks, &mut all);
            if all.is_empty() {
                return;
            }
            let (id, kind) = random.pick(&all).clone();
            document.set_kind(id, kind)
        }
        _ => document.replace(selection, random.pick(TEXTS), &marks(random)),
    };
    let Ok(revision) = revision else { return };
    let before = document.blocks.clone();
    document.commit(revision, random.below(2) == 0);
    for block in document.blocks.iter().filter(|b| b.source.is_none()) {
        let fits = !matches!(block.kind, Kind::Summary | Kind::Item | Kind::Task(_) | Kind::Column | Kind::Row | Kind::Cell(_));
        assert!(fits && crate::edit::sound(block), "{selection:?} of\n{}\nmade {block:?}", outline(&before));
    }
    for pos in [document.selection.anchor, document.selection.focus] {
        let block = document.find(pos.block).expect("the caret is in the note");
        // A block that is selected as a whole has the caret itself.
        let whole = document.taken(document.selection) == Some(block.id) && pos.offset == 0;
        assert!(whole || !block.kind.container() && block.text.text().is_char_boundary(pos.offset), "{pos:?} in {block:?}");
    }
    let mut ids = Vec::new();
    fn collect(blocks: &Nodes, ids: &mut Vec<u64>) {
        for block in blocks {
            ids.push(block.id);
            collect(&block.children, ids);
        }
    }
    collect(&document.blocks, &mut ids);
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), count, "an id is used twice");
}
/// The sample, plus real files: the repository's own documents and the workspace copy.
fn files() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![SAMPLE.to_owned(), NESTED.to_owned()];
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

/// Kinds and texts of a tree, indented by depth.
pub fn outline(blocks: &Nodes) -> String {
    fn write(blocks: &Nodes, depth: usize, out: &mut String) {
        for block in blocks {
            out.push_str(&format!("{}{:?} {}\n", " ".repeat(depth), block.kind, block.text.text().replace('\n', "⏎")));
            write(&block.children, depth + 1, out);
        }
    }
    let mut out = String::new();
    write(blocks, 0, &mut out);
    out
}

#[test]
fn sample_kinds() {
    let document = Document::parse(SAMPLE.into());
    let texts: Vec<String> = document.blocks.iter().filter(|b| b.kind.is_text()).map(|b| b.text.text()).collect();
    assert_eq!(
        texts,
        [
            "标题 1", "", "标题 二 code", "纯文本，粗体、斜体、删除线、代码 和 链接。", "第一行\n第二行",
            "　　全角缩进 下划线 波浪", "橙高亮彩色", "int a = 1;\n\nint b = 2;", "缩进代码", "\u{fffc}", "Setext", "结尾",
        ]
    );
    let read_only: Vec<&str> = document.blocks.iter().filter(|b| !b.editable()).map(|b| b.source.as_ref().unwrap().text.trim()).collect();
    assert_eq!(read_only.len(), 3, "{read_only:?}");
    // One Markdown list with and without check boxes.
    assert!(read_only[0].starts_with("- 列表"));
    assert!(read_only[1].starts_with("[ref]:") && read_only[2].contains("<kbd>"));
}

#[test]
fn nested_kinds() {
    let document = Document::parse(NESTED.into());
    assert_eq!(
        outline(&document.blocks),
        "Bullet { tight: true } \n Item \n  Paragraph 一\n  Bullet { tight: true } \n   Item \n    Paragraph 二\n    Bullet { tight: false } \n     Item \n      Paragraph 三\n      Paragraph 第二段\n      Ordered { start: 1, tight: true } \n       Item \n        Paragraph 四\n       Item \n        Paragraph 五\n     Item \n      Paragraph 六\n Item \n  Paragraph 七\n"
            .to_owned()
            + "Bullet { tight: true } \n Item \n  Paragraph 另一个\n"
            + "Bullet { tight: false } \n Item \n  Paragraph 宽松\n Item \n  Paragraph 列表\n  Code(Some(\"sql\")) select 1\n"
            + "Ordered { start: 3, tight: true } \n Item \n  Paragraph 从三开始\n Item \n  Paragraph 继续\n"
            + "Quote \n Paragraph 引用\n Bullet { tight: true } \n  Item \n   Paragraph 列表 粗\n   Bullet { tight: true } \n    Item \n     Paragraph 更深\n Quote \n  Paragraph 双层\n Code(None) 代码\n"
            + "Tasks \n Task(false) \n  Paragraph 任务\n  Bullet { tight: true } \n   Item \n    Paragraph 任务里的列表\n Task(true) \n  Paragraph 完成\n"
            + "Toggle(true) \n Summary 外层 标题\n Paragraph 正文\n Bullet { tight: true } \n  Item \n   Paragraph 项\n   Bullet { tight: true } \n    Item \n     Paragraph 子项\n Toggle(false) \n  Summary 内层\n  Quote \n   Paragraph 引用\n Tasks \n  Task(true) \n   Paragraph 做完\n Code(Some(\"java\")) int a;⏎⏎int b;\n"
            + "Columns(2) \n Column \n  Paragraph 左\n  Ordered { start: 1, tight: false } \n   Item \n    Paragraph 一\n Column \n  Callout \n   Paragraph 右 斜\n  Rule \n"
            + "Image(Picture { src: \"Images/a b.png\", alt: \"\", centered: true, width: 50.0 }) \nParagraph 尾\n"
    );
}

/// What the old app wrote as HTML is written the same again after an edit.
#[test]
fn html_blocks_are_written_like_the_old_app() {
    let document = Document::parse(NESTED.into());
    for start in ["<details", "<div data-count", "<figure", "> 引用", "- [ ]", "3. "] {
        let source = document.blocks.iter().find_map(|b| Some(&b.source.as_ref()?.text).filter(|t| t.starts_with(start))).unwrap();
        let mut document = Document::parse(source.clone());
        assert_eq!(document.blocks.len(), 1, "{source}");
        std::sync::Arc::make_mut(&mut document.blocks[0]).source = None;
        assert_eq!(serialize(&document).unwrap().trim_end(), source.trim_end());
    }
}
#[test]
fn what_marks_cannot_hold_is_read_only() {
    for source in [
        "a <kbd>b</kbd>", "<p style=\"text-align: center\">x</p>", "<span class=\"x\">a</span> b",
        "<span style=\"color: red; font-size: 9px\">a</span> b", "a <!-- c --> b", "a **![](x.png)**", "<u><span data-wavy=\"\">a</span></u> b",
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
fn chips_and_mentions() {
    let chip = |path: &str, label: &str| {
        format!("<a data-path=\"{path}\" data-id=\"1f\" data-type=\"page-link\" href=\"#\" class=\"link-chip\" title=\"{path}\"><span class=\"link-chip-icon\">📄</span>{label}</a>")
    };
    let source = format!("见 {} 和 @张三 说@李@王 `@码`", chip("D:\\a\\页.md", "页"));
    let mut document = only_block(&source);
    assert_eq!(document.blocks[0].text.text(), "见 \u{fffc} 和 @张三 说@李@王 @码");
    let end = document.blocks[0].text.len();
    let caret = Selection::caret(document.blocks[0].id, end);
    let revision = document.replace(caret, "。", &Marks::default()).unwrap();
    document.commit(revision, false);
    let saved = serialize(&document).unwrap();
    let (before, after) = saved.split_once("</a>").unwrap();
    assert!(source.starts_with(before), "{saved}");
    let mentions: Vec<&str> = after.split("data-type=\"mention\">").skip(1).map(|p| p.split("</span>").next().unwrap()).collect();
    // Code is not marked, but does not end one either.
    assert_eq!(mentions, ["@张三", "@李", "@王", "。"]);
    // What is typed next to a chip is text, and text can replace it.
    let id = document.blocks[0].id;
    let at = "见 \u{fffc}".len();
    assert_eq!(document.marks_for(Selection::caret(id, at)), Marks::default());
    let revision = document.delete_backward(Selection::caret(id, at)).unwrap();
    document.commit(revision, false);
    assert!(document.blocks[0].text.text().starts_with("见  和"));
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
            let texts: Vec<(u64, usize)> =
                leaves_of(&document.blocks[i]).iter().filter(|b| b.kind.is_text()).map(|b| (b.id, b.text.len())).collect();
            for (id, len) in texts.into_iter().take(4) {
                let revision = document.replace(Selection::caret(id, len), "改 ", &Marks::default()).unwrap();
                document.commit(revision, true);
                let saved = serialize(&document).unwrap_or_else(|e| panic!("{e}: {:?}", document.blocks[i]));
                let again = Document::parse(saved);
                assert_eq!(document.blocks.len(), again.blocks.len());
                // An edited list takes in the one next to it, so there can be one block less.
                for (a, b) in document.blocks.iter().zip(&again.blocks) {
                    if let Some(a) = &a.source {
                        assert_eq!(a.text.trim(), b.source.as_ref().unwrap().text.trim());
                    }
                }
                assert_eq!(document.blocks.iter().filter(|b| b.source.is_none()).count(), 1);
                assert!(leaves(&again.blocks).iter().any(|b| b.text.text().trim_end().ends_with('改')));
            }
        }
    }
}
/// The formats of tiptap-markdown 0.9.
#[test]
fn written_like_the_old_app() {
    let write = |kind: Kind, parts: &[(&str, Marks)]| {
        let mut document = Document::parse(String::new());
        let block = std::sync::Arc::make_mut(&mut document.blocks[0]);
        (block.kind, block.source) = (kind, None);
        for (text, marks) in parts {
            block.text.push(text, marks);
        }
        serialize(&document).unwrap()
    };
    let none = Marks::default;
    let bold = Marks { bold: true, ..none() };
    let link = |href: &str| Marks { link: Some(vec![("href".into(), href.into())]), ..none() };
    let p = || Kind::Paragraph;
    for (got, want) in [
        (write(Kind::Heading(2), &[("标题", none())]), "## 标题"),
        (write(Kind::Heading(2), &[("a #", none())]), "## a \\#"),
        (write(Kind::Heading(2), &[("a\nb", none())]), "<h2>a<br>b</h2>"),
        (write(p(), &[]), "<p data-mdnote-empty=\"true\"></p>"),
        (write(p(), &[("a", none()), ("b", bold.clone()), ("c", none())]), "a**b**c"),
        (write(p(), &[("a", Marks { italic: true, ..none() })]), "*a*"),
        (write(p(), &[("a", Marks { strike: true, ..none() })]), "~~a~~"),
        (write(p(), &[("a`b", Marks { code: true, ..none() })]), "`` a`b ``"),
        (write(p(), &[("x", link("http://a.b/(c)"))]), "[x](http://a.b/\\(c\\))"),
        (write(p(), &[("http://a.b", link("http://a.b"))]), "<http://a.b>"),
        (write(p(), &[("a\nb", none())]), "a\\\nb"),
        (write(p(), &[("a", bold.clone()), ("\n", none()), ("b", bold.clone())]), "**a\\\nb**"),
        // Whitespace moves out of the delimiters.
        (write(p(), &[("a", none()), (" b ", bold.clone()), ("c", none())]), "a **b** c"),
        (write(p(), &[("a", bold.clone()), (" ", none())]), "**a**"),
        // Delimiters do not work here, tags do.
        (write(p(), &[("“重点”", bold.clone()), ("文字", none())]), "<strong>“重点”</strong>文字"),
        (write(p(), &[("- a", none())]), "\\- a"),
        (write(p(), &[("1. a", none())]), "1\\. a"),
        (write(p(), &[("# a", none())]), "\\# a"),
        (write(p(), &[("> a", none())]), "&gt; a"),
        (write(p(), &[("a_b *c* [d] <e> & &lt;", none())]), "a_b \\*c\\* \\[d\\] &lt;e&gt; & &amp;lt;"),
        (write(p(), &[("    a", none())]), "a"),
        (write(p(), &[("a\n", none())]), "<p>a<br></p>"),
        (write(p(), &[("!", none()), ("x", link("y"))]), "\\![x](y)"),
        (
            write(p(), &[("x", Marks { color: Some("rgb(1, 2, 3)".into()), ..none() })]),
            "<span style=\"color: rgb(1, 2, 3);\">x</span>",
        ),
        (
            write(p(), &[("x", Marks { highlight: Some("#7edef1".into()), ..none() })]),
            "<mark data-color=\"#7edef1\" style=\"background-color: rgb(126, 222, 241); color: inherit;\">x</mark>",
        ),
        (write(p(), &[("x", Marks { underline: Some(Underline::Solid), ..none() })]), "<u>x</u>"),
        (write(p(), &[("x", Marks { underline: Some(Underline::Wavy), ..none() })]), "<span data-wavy=\"\">x</span>"),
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
        let block = std::sync::Arc::make_mut(&mut document.blocks[1]);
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
        std::sync::Arc::make_mut(&mut again.blocks[1]).source = None;
        let second = serialize(&again).unwrap();
        let mut third = Document::parse(second.clone());
        std::sync::Arc::make_mut(&mut third.blocks[1]).source = None;
        assert_eq!(serialize(&third).unwrap(), second, "round {round}");
    }
    // For tools/check-markdown-it.cjs, which reads the same text with the old app's parser.
    if let Ok(path) = std::env::var("MDNOTE_TEST_DUMP") {
        std::fs::write(path, dump).unwrap();
    }
}

fn undo_and_redo(source: &str, seeds: std::ops::Range<u64>) {
    for seed in seeds.start..seeds.start + (seeds.end - seeds.start) * rounds() as u64 {
        let mut random = Random(seed);
        // In portions the history holds completely.
        for _ in 0..5 {
            let mut document = Document::parse(source.into());
            let start = document.blocks.clone();
            for _ in 0..200 {
                edit(&mut document, &mut random);
            }
            let end = document.blocks.clone();
            while document.undo() {}
            assert_eq!(document.blocks, start, "seed {seed}");
            assert!(!document.dirty());
            assert_eq!(serialize(&document).unwrap(), source);
            while document.redo() {}
            assert_eq!(document.blocks, end, "seed {seed}");
            assert!(document.dirty() || end == start);
            let saved = serialize(&document).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            // Saving marks this state clean; going back and forth keeps track of it.
            document.mark_saved(saved, document.state());
            assert!(!document.dirty());
            if document.undo() {
                assert!(document.dirty());
                document.redo();
                assert!(!document.dirty());
            }
        }
    }
}

#[test]
fn undo_and_redo_restore_everything() {
    undo_and_redo(SAMPLE, 1..5);
}

#[test]
fn undo_and_redo_restore_nested_blocks() {
    undo_and_redo(NESTED, 1..5);
}

/// Every state on the way can be saved, not just the last one.
#[test]
fn every_edit_can_be_saved() {
    for seed in 1..=6 * rounds() as u64 {
        let mut random = Random(seed * 77);
        for source in [SAMPLE, NESTED] {
            let mut document = Document::parse(source.into());
            for round in 0..60 {
                edit(&mut document, &mut random);
                let saved = serialize(&document).unwrap_or_else(|e| panic!("seed {seed} round {round}: {e}\n{}", outline(&document.blocks)));
                let again = Document::parse(saved);
                assert_eq!(again.blocks.len(), document.blocks.len());
            }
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
    document.mark_saved(saved, document.state());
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
        document.blocks.iter().map(|b| (b.kind.clone(), b.text.text())).collect::<Vec<_>>()
    };
    let (p, h) = (|| Kind::Paragraph, || Kind::Heading(2));
    let split = |d: &Document| d.split(d.selection).unwrap();
    let back = |d: &Document| d.delete_backward(d.selection).unwrap();
    let s = String::from;
    assert_eq!(run("## ab", 0, 2, &split), [(h(), s("ab")), (p(), s(""))]);
    assert_eq!(run("## ab", 0, 1, &split), [(h(), s("a")), (p(), s("b"))]);
    assert_eq!(run("## ab", 0, 0, &split), [(p(), s("")), (h(), s("ab"))]);
    assert_eq!(run("## ab\n\nc", 1, 0, &back), [(h(), s("abc"))]);
    assert_eq!(run("<p data-mdnote-empty=\"true\"></p>\n\n## c", 1, 0, &back), [(h(), s("c"))]);
    assert_eq!(run("##", 0, 0, &back), [(p(), s(""))]);
    // Next to a read-only block nothing happens.
    assert_eq!(run("| a |\n| - |\n\nc", 1, 0, &back).len(), 2);
}

/// Keys in containers, as Tiptap handles them. `|` is the caret.
#[test]
fn keys_in_containers() {
    let run = |source: &str, keys: &str| {
        let mut document = Document::parse(source.replace('|', ""));
        let marked = Document::parse(source.into());
        let index = leaves(&marked.blocks).iter().position(|b| b.text.text().contains('|')).unwrap();
        let offset = leaves(&marked.blocks)[index].text.text().find('|').unwrap();
        document.selection = Selection::caret(leaves(&document.blocks)[index].id, offset);
        for key in keys.split(' ') {
            let selection = document.selection;
            let revision = match key {
                "enter" => document.split(selection).unwrap(),
                "back" => document.delete_backward(selection).unwrap(),
                "del" => document.delete_forward(selection).unwrap(),
                "tab" => document.indent(selection, false).unwrap().unwrap(),
                "out" => document.indent(selection, true).unwrap().unwrap(),
                text => document.replace(selection, text, &Marks::default()).unwrap(),
            };
            document.commit(revision, false);
        }
        let revision = document.replace(document.selection, "¦", &Marks::default()).unwrap();
        document.commit(revision, false);
        serialize(&document).unwrap().trim_end().to_owned()
    };
    for (source, keys, want) in [
        ("- a|b", "enter", "- a\n- ¦b"),
        ("- a|", "enter x enter y", "- a\n- x\n- y¦"),
        ("- a\n- b|", "enter enter", "- a\n- b\n\n¦"),
        ("- a\n- b|", "tab", "- a\n  - b¦"),
        ("- a\n  - b|", "out", "- a\n- b¦"),
        ("- a\n  - b|", "enter enter", "- a\n  - b\n- ¦"),
        ("- a\n- |b\n- c", "back", "- a\n\n¦b\n\n- c"),
        ("- a|", "tab", "- a¦"),
        ("1. a\n2. b|", "enter", "1. a\n2. b\n3. ¦"),
        ("- [x] a|", "enter", "- [x] a\n\n- [ ] ¦"),
        ("> a|", "enter enter", "> a\n\n¦"),
        ("```java\n  a|\n```", "enter", "```java\n  a\n  ¦\n```"),
        ("```\n|\n```", "back", "¦"),
        ("a\n\n---\n\n|b", "back", "a\n\n¦b"),
        ("- a\n\n|b\n\n- c", "back", "- a¦b\n- c"),
    ] {
        assert_eq!(run(source, keys), want, "{source:?} {keys}");
    }
}

/// The incremental page against one built from scratch, after each of many edits, undos and
/// redos.
fn incremental(source: &str, seed: u64) {
    let mut random = Random(seed);
    let mut document = Document::parse(source.into());
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(800., 600., 1.5);
    view.set_css_viewport_height(600.);
    assert_eq!(view.compare(&document.blocks), None);
    for round in 0..200 * rounds() {
        let before = outline(&document.blocks);
        match random.below(8) {
            0 => {
                document.undo();
            }
            1 => {
                document.redo();
            }
            _ => edit(&mut document, &mut random),
        }
        view.show(&document.blocks, Default::default());
        let mut result = view.compare(&document.blocks);
        // A rebuilt picture is loaded in the background.
        for _ in 0..20 {
            if result.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            view.invalidate();
            result = view.compare(&document.blocks);
        }
        assert!(result.is_none(), "seed {seed} round {round}: {result:?}\n{before}\n=>\n{}", outline(&document.blocks));
    }
}

#[test]
fn incremental_layout_matches_a_fresh_one() {
    incremental(SAMPLE, 99);
}

#[test]
fn incremental_layout_matches_a_fresh_one_2() {
    incremental(SAMPLE, 100);
}

#[test]
fn incremental_layout_of_nested_blocks() {
    incremental(NESTED, 101);
}

#[test]
fn incremental_layout_of_nested_blocks_2() {
    incremental(NESTED, 102);
}

/// Pictures among text are blocks, as the old app has them, and the text around can be edited.
#[test]
fn pictures_in_paragraphs() {
    let picture = |src: &str| format!("Image(Picture {{ src: \"{src}\", alt: \"\", centered: false, width: 100.0 }}) \n");
    for (source, expected) in [
        ("前 ![](a.png) 后\n", format!("Paragraph 前\n{}Paragraph 后\n", picture("a.png"))),
        ("![](a.png)\n后", format!("{}Paragraph 后\n", picture("a.png"))),
        ("![](a.png)\n![](b.png)\n\n尾", format!("{}Paragraph \n{}Paragraph 尾\n", picture("a.png"), picture("b.png"))),
        ("- 甲 ![](a.png) 乙", format!("Bullet {{ tight: true }} \n Item \n  Paragraph 甲\n  {}  Paragraph 乙\n", picture("a.png"))),
        (
            "| x |\n| --- |\n| 甲 ![](a.png) |",
            format!(
                "Table {{ header_row: false, header_column: false, index: false }} \n Row \n  Cell(H) \n   Paragraph x\n Row \n  Cell(D) \n   Paragraph 甲\n   {}",
                picture("a.png")
            ),
        ),
    ] {
        let document = Document::parse(source.into());
        let cells = |s: String| s.lines().map(|l| match l.find("Cell(") {
            Some(at) => format!("{}Cell({}) \n", &l[..at], if l.contains("header: true") { "H" } else { "D" }),
            None => format!("{l}\n"),
        }).collect::<String>();
        assert_eq!(cells(outline(&document.blocks)), expected, "{source}");
        assert_eq!(serialize(&document).unwrap(), source);
        let texts: Vec<_> = leaves(&document.blocks).iter().filter(|b| b.kind.is_text()).map(|b| b.id).collect();
        for id in texts {
            let mut document = Document::parse(source.into());
            let revision = document.replace(Selection::caret(id, 0), "新", &Marks::default()).unwrap();
            document.commit(revision, false);
            let saved = serialize(&document).unwrap();
            let loose = |d: &Document| outline(&d.blocks).replace("tight: true", "tight: false");
            assert_eq!(loose(&Document::parse(saved.clone())), loose(&document), "{saved}");
        }
    }
}

/// Text in cells is not broken where the column is as wide as the text.
#[test]
fn cells_without_set_widths_do_not_wrap() {
    let mut document = Document::parse("第一行文字\n\n| 名称 | 数量 | 说明 |\n| --- | --- | --- |\n| 苹果 | 3 | 红色 |\n| 梨 | 12 | 黄色的梨，说明长一些 |\n| 香蕉 | 7 | |\n\n中间\n".into());
    let table = document.blocks[1].id;
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(800., 600., 1.5);
    view.set_viewport(800., 300., 1.5);
    for (from, to) in [(0, 2), (1, 0), (2, 1), (0, 1)] {
        view.render();
        assert!(view.lines().iter().all(|l| l.0.is_empty() || l.1 == 1), "{:?}", view.lines());
        let revision = document.change_table(table, |grid, content| (grid.move_column(from, to, content), None));
        document.commit(revision.unwrap().unwrap(), false);
        view.show(&document.blocks, Default::default());
    }
}

/// The same for what is done to tables as a whole, with set column widths and without.
#[test]
fn incremental_layout_of_tables() {
    let plain = "| a | b | c |\n| --- | --- | --- |\n| 1 | 2 | 3 |\n| 4 | 5 | 6 |\n";
    for wide in [false, true] {
        let mut random = Random(7);
        let mut document = Document::parse(format!("x\n\n{plain}\ny\n"));
        let table = document.blocks[1].id;
        let mut view = BlitzView::new(&document.blocks, None);
        view.set_viewport(800., 600., 1.5);
        for round in 0..80 {
            let (row, column) = (random.below(6), random.below(6));
            let revision = document.change_table(table, |grid, content| {
                let (rows, columns) = (grid.row_count(), grid.col_count());
                let changed = match random.below(10) {
                    0 => grid.add_row(row.min(rows), content),
                    1 => grid.add_column(column.min(columns), content),
                    2 => rows > 2 && grid.delete_row(row % rows, content),
                    3 => columns > 2 && grid.delete_column(column % columns, content),
                    4 | 5 => grid.move_row(row % rows, column % rows, content),
                    6 => grid.move_column(row % columns, column % columns, content),
                    7 => grid.set_show_index_column(!grid.show_index_column, content),
                    8 => grid.merge_cells(
                        mdnote_core::table::Rect::new(0, 1, 1 + row % rows, 2 + column % (columns - 1)),
                        crate::tables::is_empty,
                        |into, from| into.extend(from.iter().cloned()),
                    ),
                    _ => (0..rows).any(|y| (0..columns).any(|x| grid.split_cell((y, x)))),
                };
                if wide {
                    let widths = vec![90 * (1 + random.below(3)) as u32; grid.col_count()];
                    return (grid.set_column_widths(&widths) || changed, None);
                }
                (changed, None)
            });
            if let Ok(Some(revision)) = revision {
                document.commit(revision, false);
            }
            view.show(&document.blocks, Default::default());
            assert_eq!(view.compare(&document.blocks), None, "round {round}\n{}", outline(&document.blocks));
        }
    }
}

/// Offsets mean the same in the model and in the laid-out text, and a click on a caret finds
/// the same place again.
#[test]
fn carets_and_clicks_agree() {
    let long = "很长的一段文字 with words ".repeat(40);
    let document = Document::parse(format!("{SAMPLE}\n\n{NESTED}\n\n{long}\n\n```\n{}\n```\n", long.trim()));
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(700., 500., 1.);
    for scroll in [0., 640.] {
        view.scroll_by(scroll);
        for block in crate::blocks::visible(&document.blocks).into_iter().filter(|b| b.kind.is_text()) {
            for (offset, _) in block.text.text().char_indices().step_by(7) {
                let place = crate::blitz_view::Place { block: block.id, offset, upstream: false };
                let caret = view.caret(place).unwrap_or_else(|| panic!("no caret in {block:?}"));
                let hit = view.hit(caret.x + 0.5, caret.y + caret.height / 2.).unwrap();
                assert_eq!(hit, crate::blitz_view::Hit::Text(place), "{:?}", block.text.text());
            }
        }
    }
}

/// Up and down reach every line and come back.
#[test]
fn moving_by_lines_reaches_every_block() {
    let document = Document::parse(NESTED.into());
    let mut view = BlitzView::new(&document.blocks, None);
    view.set_viewport(700., 500., 1.);
    let order: Vec<&Block> = crate::blocks::visible(&document.blocks).into_iter().map(|b| &**b).collect();
    let mut place = crate::blitz_view::Place { block: order[0].id, offset: 0, upstream: false };
    let mut seen = vec![place.block];
    while let Some(next) = view.line_move(place, false, 100.) {
        assert!(!seen.contains(&next.block) || next.block == place.block, "{next:?}");
        seen.push(next.block);
        place = next;
        assert!(seen.len() < 200);
    }
    // The right column is not under x = 100.
    let missed: Vec<String> = order.iter().filter(|b| !seen.contains(&b.id)).map(|b| b.text.text()).collect();
    assert_eq!(missed, ["右 斜", ""]);
    while let Some(next) = view.line_move(place, true, 100.) {
        place = next;
    }
    assert_eq!(place.block, order[0].id);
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
        view.reveal(crate::blitz_view::Place { block: document.blocks[block].id, offset: 0, upstream: false });
        view.render();
        let (mut layouts, mut paints) = (Vec::new(), Vec::new());
        for _ in 0..60 {
            let revision = document.replace(document.selection, "字", &Marks::default()).unwrap();
            document.commit(revision, true);
            let start = std::time::Instant::now();
            view.show(&document.blocks, Default::default());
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
        while document.undo() {}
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
fn a_huge_edit_can_still_be_undone() {
    let mut document = Document::parse("a".into());
    let big = "字".repeat(4 * 1024 * 1024);
    let revision = document.replace(document.selection, &big, &Marks::default()).unwrap();
    document.commit(revision, false);
    assert!(document.undo());
    assert_eq!(document.blocks[0].text.text(), "a");
}