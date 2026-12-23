//! Port of the highlight.js 11.11.1 core plus the three grammars the old editor registered with
//! lowlight 3.3 (`sql`, `java`, `plaintext`; see frontend/src/lib/editor/nodes/codeBlock.ts).
//! It reproduces the token class lists Tiptap's CodeBlockLowlight turned into decorations, so the
//! reused `.hljs-*` editor CSS colours code exactly like the old app.
//!
//! The engine mirrors hljs's mode compiler and lexer (`compileLanguage`, `_highlight`) step by
//! step, including its quirks (resumable multi-regex, zero-width guards, relevance counting for
//! auto-detection). JS regex sources are translated to fancy-regex: `\w`, `\d` and `\b` are ASCII
//! in JS (no `u` flag), so they are spelled out instead of using the Unicode classes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use fancy_regex::Regex;

/// One flattened text leaf: the text and every class of its enclosing hljs scopes, outermost
/// first (Tiptap's `parseNodes`). Leaves without classes are plain text.
pub type Token = (String, Vec<String>);

/// Highlights `code` the way Tiptap's lowlight plugin did for a code block whose language
/// attribute is `language` (already defaulted to `plaintext`).
pub fn tokens(language: &str, code: &str) -> Vec<Token> {
    let plain = || vec![(code.to_string(), Vec::new())];
    if code.is_empty() {
        return Vec::new();
    }
    LANGUAGES.with(|languages| {
        let languages = languages.borrow();
        let Some(languages) = languages.as_ref() else {
            return plain();
        };
        let lookup = language.to_lowercase();
        let named = match lookup.as_str() {
            "sql" => Some(Some(&languages.sql)),
            "java" | "jsp" => Some(Some(&languages.java)),
            "plaintext" | "text" | "txt" => Some(None),
            _ => None,
        };
        match named {
            Some(Some(lang)) => highlight(lang, code).map_or_else(plain, |(tokens, _)| tokens),
            Some(None) => plain(),
            // lowlight.highlightAuto: registered languages in order, first strictly better
            // relevance wins; plaintext always scores 0, and no winner leaves the text bare.
            None => {
                let mut best: Option<(Vec<Token>, i32)> = None;
                for lang in [&languages.sql, &languages.java] {
                    if let Some((tokens, relevance)) = highlight(lang, code) {
                        if relevance > best.as_ref().map_or(0, |b| b.1) {
                            best = Some((tokens, relevance));
                        }
                    }
                }
                best.map_or_else(plain, |b| b.0)
            }
        }
    })
}

struct Languages {
    sql: Language,
    java: Language,
}

thread_local! {
    static LANGUAGES: RefCell<Option<Languages>> = RefCell::new(build_languages());
}

fn build_languages() -> Option<Languages> {
    let result = (|| {
        Ok::<_, fancy_regex::Error>(Languages {
            sql: Language::compile(&sql())?,
            java: Language::compile(&java())?,
        })
    })();
    match result {
        Ok(languages) => Some(languages),
        Err(error) => {
            eprintln!("highlight: grammar failed to compile: {error}");
            None
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Regex translation

const WORD_CLASS: &str = "0-9A-Za-z_";
const WORD_BOUNDARY: &str =
    "(?:(?<=[0-9A-Za-z_])(?![0-9A-Za-z_])|(?<![0-9A-Za-z_])(?=[0-9A-Za-z_]))";
const NOT_WORD_BOUNDARY: &str =
    "(?:(?<=[0-9A-Za-z_])(?=[0-9A-Za-z_])|(?<![0-9A-Za-z_])(?![0-9A-Za-z_]))";

/// JS (non-unicode) regex source to fancy-regex source with the same meaning.
fn translate(src: &str) -> String {
    let mut out = String::with_capacity(src.len() * 2);
    let mut chars = src.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let Some(next) = chars.next() else {
                    out.push_str("\\\\");
                    break;
                };
                match (next, in_class) {
                    ('w', false) => out.push_str("[0-9A-Za-z_]"),
                    ('w', true) => out.push_str(WORD_CLASS),
                    ('W', false) => out.push_str("[^0-9A-Za-z_]"),
                    ('d', false) => out.push_str("[0-9]"),
                    ('d', true) => out.push_str("0-9"),
                    ('D', false) => out.push_str("[^0-9]"),
                    ('b', false) => out.push_str(WORD_BOUNDARY),
                    ('B', false) => out.push_str(NOT_WORD_BOUNDARY),
                    ('u', _) => {
                        let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                        out.push_str(&format!("\\x{{{hex}}}"));
                    }
                    ('/', _) => out.push('/'),
                    _ => {
                        out.push('\\');
                        out.push(next);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                if chars.peek() == Some(&'^') {
                    out.push(chars.next().unwrap());
                }
            }
            // Rust classes nest and support set operators; JS treats these literally.
            '[' => out.push_str("\\["),
            '&' | '~' if in_class => {
                out.push('\\');
                out.push(c);
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            _ => out.push(c),
        }
    }
    out
}

fn flags(case_insensitive: bool) -> &'static str {
    if case_insensitive { "(?m)(?i)" } else { "(?m)" }
}

fn lang_re(src: &str, case_insensitive: bool) -> Result<Regex, fancy_regex::Error> {
    Regex::new(&format!("{}{}", flags(case_insensitive), translate(src)))
}

fn count_groups(src: &str) -> Result<usize, fancy_regex::Error> {
    Ok(Regex::new(&translate(src))?.captures_len() - 1)
}

/// Same as hljs `regex.either` (non-capturing alternation of sources).
fn either(parts: &[&str]) -> String {
    format!("(?:{})", parts.join("|"))
}

// ---------------------------------------------------------------------------------------------
// Raw grammar modes (the JS object literals)

#[derive(Clone, Default)]
struct Raw {
    scope: Option<&'static str>,
    begin: Option<String>,
    /// `begin`/`match` given as an array, with `className: {n: scope}`.
    begin_multi: Option<Vec<String>>,
    multi_scope: Vec<(usize, &'static str)>,
    end: Option<String>,
    begin_keywords: Option<&'static str>,
    keywords: Option<Keywords>,
    illegal: Option<String>,
    contains: Option<Vec<Child>>,
    variants: Vec<Raw>,
    relevance: Option<i32>,
    ends_parent: bool,
    exclude_begin: bool,
}

#[derive(Clone)]
enum Child {
    Mode(Rc<Raw>),
    SelfRef,
}

#[derive(Clone, Default)]
struct Keywords {
    pattern: Option<String>,
    lists: Vec<(&'static str, Vec<String>)>,
}

impl Keywords {
    fn of(lists: &[(&'static str, &[&str])]) -> Self {
        Keywords {
            pattern: None,
            lists: lists
                .iter()
                .map(|(scope, words)| (*scope, words.iter().map(|w| w.to_string()).collect()))
                .collect(),
        }
    }
}

fn rc(raw: Raw) -> Child {
    Child::Mode(Rc::new(raw))
}

/// hljs `inherit(mode, {variants: null}, variant)`.
fn inherit_variant(base: &Raw, variant: &Raw) -> Raw {
    Raw {
        scope: variant.scope.or(base.scope),
        begin: variant.begin.clone().or_else(|| base.begin.clone()),
        begin_multi: variant.begin_multi.clone().or_else(|| base.begin_multi.clone()),
        multi_scope: if variant.multi_scope.is_empty() {
            base.multi_scope.clone()
        } else {
            variant.multi_scope.clone()
        },
        end: variant.end.clone().or_else(|| base.end.clone()),
        begin_keywords: variant.begin_keywords.or(base.begin_keywords),
        keywords: variant.keywords.clone().or_else(|| base.keywords.clone()),
        illegal: variant.illegal.clone().or_else(|| base.illegal.clone()),
        contains: variant.contains.clone().or_else(|| base.contains.clone()),
        variants: Vec::new(),
        relevance: variant.relevance.or(base.relevance),
        ends_parent: variant.ends_parent || base.ends_parent,
        exclude_begin: variant.exclude_begin || base.exclude_begin,
    }
}

// ---------------------------------------------------------------------------------------------
// Compiled language

#[derive(Clone, Copy)]
enum RuleKind {
    Begin(usize),
    End,
    Illegal,
}

struct Multi {
    re: Regex,
    /// (wrapper group number, position within this matcher, rule)
    rules: Vec<(usize, usize, RuleKind)>,
}

struct Mode {
    scope: Option<&'static str>,
    /// Multi-class begin: (group number, optional scope) for each top-level part.
    multi: Option<Vec<(usize, Option<&'static str>)>>,
    begin: String,
    end_re: Option<Regex>,
    terminator_end: Option<String>,
    illegal: Option<String>,
    keywords: Option<HashMap<String, (&'static str, i32)>>,
    keyword_re: Regex,
    contains: Vec<usize>,
    relevance: i32,
    ends_parent: bool,
    exclude_begin: bool,
    skip_after_dot: bool,
    rules: Vec<(String, RuleKind)>,
    begin_count: usize,
    matchers: RefCell<HashMap<usize, Rc<Multi>>>,
}

struct Language {
    case_insensitive: bool,
    modes: Vec<Mode>,
}

struct Grammar {
    case_insensitive: bool,
    top: Raw,
}

const COMMON_KEYWORDS: &[&str] =
    &["of", "and", "for", "in", "not", "or", "if", "then", "parent", "list", "value"];

fn compile_keywords(
    keywords: &Keywords,
    case_insensitive: bool,
) -> HashMap<String, (&'static str, i32)> {
    let mut out = HashMap::new();
    for (scope, list) in &keywords.lists {
        for keyword in list {
            let keyword = if case_insensitive { keyword.to_lowercase() } else { keyword.clone() };
            let (word, score) = match keyword.split_once('|') {
                Some((word, score)) => (word.to_string(), Some(score)),
                None => (keyword.clone(), None),
            };
            // `split('|')[1]` is a non-empty string, which JS treats as truthy even for "0".
            let score = match score {
                Some(s) if !s.is_empty() => s.split('|').next().unwrap().parse().unwrap_or(0),
                _ if COMMON_KEYWORDS.contains(&word.to_lowercase().as_str()) => 0,
                _ => 1,
            };
            out.insert(word, (*scope, score));
        }
    }
    out
}

struct Compiler {
    case_insensitive: bool,
    modes: Vec<Option<Mode>>,
    memo: HashMap<(*const Raw, usize), usize>,
}

impl Language {
    fn compile(grammar: &Grammar) -> Result<Self, fancy_regex::Error> {
        let mut compiler = Compiler {
            case_insensitive: grammar.case_insensitive,
            modes: Vec::new(),
            memo: HashMap::new(),
        };
        compiler.compile_one(&grammar.top, None, true)?;
        let mut modes: Vec<Mode> = compiler.modes.into_iter().map(Option::unwrap).collect();
        // Build each mode's rule list (contains' begins, then end, then illegal).
        for index in 0..modes.len() {
            let mut rules: Vec<(String, RuleKind)> = modes[index]
                .contains
                .iter()
                .map(|&c| (modes[c].begin.clone(), RuleKind::Begin(c)))
                .collect();
            let begin_count = rules.len();
            if let Some(end) = modes[index].terminator_end.clone() {
                rules.push((end, RuleKind::End));
            }
            if let Some(illegal) = modes[index].illegal.clone() {
                rules.push((illegal, RuleKind::Illegal));
            }
            modes[index].rules = rules;
            modes[index].begin_count = begin_count;
        }
        let language = Language { case_insensitive: grammar.case_insensitive, modes };
        // Fail early on any untranslatable rule.
        for index in 0..language.modes.len() {
            language.matcher(index, 0)?;
        }
        Ok(language)
    }

    fn matcher(&self, mode: usize, start: usize) -> Result<Rc<Multi>, fancy_regex::Error> {
        let m = &self.modes[mode];
        if let Some(found) = m.matchers.borrow().get(&start) {
            return Ok(found.clone());
        }
        let mut source = String::from(flags(self.case_insensitive));
        let mut rules = Vec::new();
        let mut match_at = 1;
        for (position, (src, kind)) in m.rules[start.min(m.rules.len())..].iter().enumerate() {
            if position > 0 {
                source.push('|');
            }
            source.push('(');
            source.push_str(&translate(src));
            source.push(')');
            rules.push((match_at, position, *kind));
            match_at += count_groups(src)? + 1;
        }
        if rules.is_empty() {
            // Matches nothing (hljs: `exec = () => null`).
            source.push_str("(?!)");
        }
        let multi = Rc::new(Multi { re: Regex::new(&source)?, rules });
        m.matchers.borrow_mut().insert(start, multi.clone());
        Ok(multi)
    }
}

impl Compiler {
    fn compile_child(&mut self, child: &Rc<Raw>) -> Result<Vec<usize>, fancy_regex::Error> {
        let ptr = Rc::as_ptr(child);
        if child.variants.is_empty() {
            if let Some(&index) = self.memo.get(&(ptr, 0)) {
                return Ok(vec![index]);
            }
            return Ok(vec![self.compile_one(child, Some((ptr, 0)), false)?]);
        }
        let mut out = Vec::new();
        for (i, variant) in child.variants.iter().enumerate() {
            if let Some(&index) = self.memo.get(&(ptr, i + 1)) {
                out.push(index);
                continue;
            }
            let merged = inherit_variant(child, variant);
            out.push(self.compile_one(&merged, Some((ptr, i + 1)), false)?);
        }
        Ok(out)
    }

    fn compile_one(
        &mut self,
        raw: &Raw,
        key: Option<(*const Raw, usize)>,
        top: bool,
    ) -> Result<usize, fancy_regex::Error> {
        let ci = self.case_insensitive;
        let index = self.modes.len();
        self.modes.push(None);
        if let Some(key) = key {
            self.memo.insert(key, index);
        }

        let mut multi = None;
        let mut begin = raw.begin.clone();
        if let Some(parts) = &raw.begin_multi {
            // remapScopeNames + _rewriteBackreferences
            let mut emit = Vec::new();
            let mut offset = 0;
            for (i, part) in parts.iter().enumerate() {
                let n = i + 1;
                let scope = raw.multi_scope.iter().find(|(k, _)| *k == n).map(|(_, s)| *s);
                emit.push((n + offset, scope));
                offset += count_groups(part)?;
            }
            multi = Some(emit);
            begin = Some(parts.iter().map(|p| format!("({p})")).collect());
        }
        let mut keywords = raw.keywords.clone();
        let mut relevance = raw.relevance;
        let mut skip_after_dot = false;
        if let Some(words) = raw.begin_keywords {
            if !top {
                begin = Some(format!(
                    "\\b({})(?!\\.)(?=\\b|\\s)",
                    words.split(' ').collect::<Vec<_>>().join("|")
                ));
                skip_after_dot = true;
                if keywords.is_none() {
                    keywords = Some(Keywords {
                        pattern: None,
                        lists: vec![("keyword", words.split(' ').map(String::from).collect())],
                    });
                }
                relevance.get_or_insert(0);
            }
        }
        let relevance = relevance.unwrap_or(1);
        let keyword_re = lang_re(
            keywords.as_ref().and_then(|k| k.pattern.as_deref()).unwrap_or("\\w+"),
            ci,
        )?;
        let keywords = keywords.map(|k| compile_keywords(&k, ci));

        let mut end_re = None;
        let mut terminator_end = None;
        let begin = if top {
            String::new()
        } else {
            let begin = begin.unwrap_or_else(|| "\\B|\\b".into());
            let end = raw.end.clone().unwrap_or_else(|| "\\B|\\b".into());
            // `startsWith(endRe, rest)`: the first match starts at 0 iff one exists there.
            end_re = Some(Regex::new(&format!("{}\\A(?:{})", flags(ci), translate(&end)))?);
            terminator_end = Some(end);
            begin
        };

        let mut contains = Vec::new();
        for child in raw.contains.iter().flatten() {
            match child {
                Child::SelfRef => contains.push(index),
                Child::Mode(mode) => contains.extend(self.compile_child(mode)?),
            }
        }

        self.modes[index] = Some(Mode {
            scope: raw.scope,
            multi,
            begin,
            end_re,
            terminator_end,
            illegal: raw.illegal.clone(),
            keywords,
            keyword_re,
            contains,
            relevance,
            ends_parent: raw.ends_parent,
            exclude_begin: raw.exclude_begin,
            skip_after_dot,
            rules: Vec::new(),
            begin_count: 0,
            matchers: RefCell::new(HashMap::new()),
        });
        Ok(index)
    }
}

// ---------------------------------------------------------------------------------------------
// Emitter (lowlight's HastEmitter, flattened like Tiptap's parseNodes)

enum Node {
    Text(String),
    Element(Vec<String>, Vec<Node>),
}

struct Emitter {
    stack: Vec<(Vec<String>, Vec<Node>)>,
}

impl Emitter {
    fn new() -> Self {
        Emitter { stack: vec![(Vec::new(), Vec::new())] }
    }

    fn add_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let children = &mut self.stack.last_mut().unwrap().1;
        if let Some(Node::Text(tail)) = children.last_mut() {
            tail.push_str(text);
        } else {
            children.push(Node::Text(text.to_string()));
        }
    }

    fn open(&mut self, name: &str) {
        let classes = name
            .split('.')
            .enumerate()
            .map(|(i, part)| {
                if i == 0 { format!("hljs-{part}") } else { format!("{part}{}", "_".repeat(i)) }
            })
            .collect();
        self.stack.push((classes, Vec::new()));
    }

    fn close(&mut self) {
        if self.stack.len() > 1 {
            let (classes, children) = self.stack.pop().unwrap();
            self.stack.last_mut().unwrap().1.push(Node::Element(classes, children));
        }
    }

    fn finish(mut self) -> Vec<Token> {
        while self.stack.len() > 1 {
            self.close();
        }
        let mut out = Vec::new();
        flatten(&self.stack.pop().unwrap().1, &[], &mut out);
        out
    }
}

fn flatten(nodes: &[Node], classes: &[String], out: &mut Vec<Token>) {
    for node in nodes {
        match node {
            Node::Text(text) => out.push((text.clone(), classes.to_vec())),
            Node::Element(own, children) => {
                let mut all = classes.to_vec();
                all.extend(own.iter().cloned());
                flatten(children, &all, out);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Lexer (hljs `_highlight` with ignoreIllegals = true, as lowlight calls it)

struct Match {
    index: usize,
    /// Groups of the matched rule's own regex; [0] is the whole lexeme.
    groups: Vec<Option<(usize, usize)>>,
    position: usize,
    kind: RuleKind,
}

const MAX_KEYWORD_HITS: u32 = 7;

struct Highlighter<'a> {
    lang: &'a Language,
    code: &'a str,
    emitter: Emitter,
    buffer: String,
    relevance: i32,
    stack: Vec<usize>,
    keyword_hits: HashMap<String, u32>,
    regex_index: Vec<usize>,
    resume: bool,
    last_match: Option<(bool, usize)>, // (was begin, index)
}

fn char_len_at(text: &str, index: usize) -> usize {
    text.get(index..).and_then(|s| s.chars().next()).map_or(1, char::len_utf8)
}

impl<'a> Highlighter<'a> {
    fn top(&self) -> usize {
        *self.stack.last().unwrap()
    }

    fn mode(&self, index: usize) -> &'a Mode {
        &self.lang.modes[index]
    }

    fn text(&self, range: Option<(usize, usize)>) -> &'a str {
        range.map_or("", |(a, b)| &self.code[a..b])
    }

    fn exec_multi(&self, multi: &Multi, at: usize) -> Result<Option<Match>, fancy_regex::Error> {
        if at > self.code.len() {
            return Ok(None);
        }
        let Some(caps) = multi.re.captures_from_pos(self.code, at)? else {
            return Ok(None);
        };
        let Some(&(group, position, kind)) =
            multi.rules.iter().find(|(group, _, _)| caps.get(*group).is_some())
        else {
            return Ok(None);
        };
        let groups = (group..caps.len()).map(|i| caps.get(i).map(|m| (m.start(), m.end()))).collect();
        Ok(Some(Match { index: caps.get(0).unwrap().start(), groups, position, kind }))
    }

    /// ResumableMultiRegex.exec
    fn exec(&mut self, at: usize) -> Result<Option<Match>, fancy_regex::Error> {
        let top = self.top();
        let start = self.regex_index[top];
        let multi = self.lang.matcher(top, start)?;
        let mut result = self.exec_multi(&multi, at)?;
        if start != 0 && !result.as_ref().is_some_and(|m| m.index == at) {
            let full = self.lang.matcher(top, 0)?;
            result = self.exec_multi(&full, at + char_len_at(self.code, at))?;
        }
        if let Some(m) = &result {
            self.regex_index[top] += m.position + 1;
            if self.regex_index[top] == self.mode(top).begin_count {
                self.regex_index[top] = 0;
            }
        }
        Ok(result)
    }

    fn process_keywords(&mut self) {
        let top = self.mode(self.top());
        let buffer = std::mem::take(&mut self.buffer);
        let Some(keywords) = &top.keywords else {
            self.emitter.add_text(&buffer);
            return;
        };
        let mut last = 0;
        let mut text = String::new();
        for found in top.keyword_re.find_iter(&buffer) {
            let Ok(found) = found else { break };
            text.push_str(&buffer[last..found.start()]);
            let raw = found.as_str();
            let word = if self.lang.case_insensitive { raw.to_lowercase() } else { raw.to_string() };
            if let Some(&(kind, score)) = keywords.get(&word) {
                self.emitter.add_text(&text);
                text.clear();
                let hits = self.keyword_hits.entry(word).or_insert(0);
                *hits += 1;
                if *hits <= MAX_KEYWORD_HITS {
                    self.relevance += score;
                }
                if kind.starts_with('_') {
                    text.push_str(raw);
                } else {
                    self.emit_keyword(raw, kind);
                }
            } else {
                text.push_str(raw);
            }
            last = found.end();
        }
        text.push_str(&buffer[last..]);
        self.emitter.add_text(&text);
    }

    fn process_buffer(&mut self) {
        self.process_keywords();
        self.buffer.clear();
    }

    fn emit_keyword(&mut self, text: &str, scope: &str) {
        if text.is_empty() {
            return;
        }
        self.emitter.open(scope);
        self.emitter.add_text(text);
        self.emitter.close();
    }

    fn start_new_mode(&mut self, mode: usize, m: &Match) {
        let def = self.mode(mode);
        if let Some(scope) = def.scope {
            self.emitter.open(scope);
        }
        if let Some(emit) = &def.multi {
            for &(group, scope) in emit {
                let text = self.text(m.groups.get(group).copied().flatten());
                match scope {
                    Some(scope) => self.emit_keyword(text, scope),
                    None => {
                        self.buffer = text.to_string();
                        self.process_keywords();
                        self.buffer.clear();
                    }
                }
            }
            self.buffer.clear();
        }
        self.stack.push(mode);
    }

    /// Returns the stack position of the mode that ends.
    fn end_of_mode(&self, rest: &str) -> Option<usize> {
        let pos = self.stack.len() - 1;
        let matched = self.mode(self.stack[pos])
            .end_re
            .as_ref()
            .is_some_and(|re| re.is_match(rest).unwrap_or(false));
        if !matched {
            return None;
        }
        let mut pos = pos;
        while self.mode(self.stack[pos]).ends_parent && pos > 0 {
            pos -= 1;
        }
        Some(pos)
    }

    fn do_ignore(&mut self, lexeme: &str) -> usize {
        if self.regex_index[self.top()] == 0 {
            let first = lexeme.chars().next().map_or(0, char::len_utf8);
            self.buffer.push_str(&lexeme[..first]);
            first.max(1)
        } else {
            self.resume = true;
            0
        }
    }

    fn do_begin(&mut self, m: &Match, mode: usize) -> usize {
        let lexeme = self.text(m.groups[0]);
        let def = self.mode(mode);
        if def.skip_after_dot && self.code[..m.index].ends_with('.') {
            return self.do_ignore(lexeme);
        }
        if def.exclude_begin {
            self.buffer.push_str(lexeme);
        }
        self.process_buffer();
        if !def.exclude_begin {
            self.buffer = lexeme.to_string();
        }
        self.start_new_mode(mode, m);
        lexeme.len()
    }

    fn do_end(&mut self, m: &Match) -> Option<usize> {
        let lexeme = self.text(m.groups[0]);
        let end_pos = self.end_of_mode(&self.code[m.index..])?;
        self.buffer.push_str(lexeme);
        self.process_buffer();
        loop {
            let top = self.mode(self.top());
            if top.scope.is_some() {
                self.emitter.close();
            }
            self.relevance += top.relevance;
            self.stack.pop();
            if self.stack.len() <= end_pos.max(1) {
                break;
            }
        }
        Some(lexeme.len())
    }

    fn process_lexeme(&mut self, before: &str, m: Option<&Match>) -> usize {
        self.buffer.push_str(before);
        let Some(m) = m else {
            self.process_buffer();
            return 0;
        };
        let lexeme = self.text(m.groups[0]);
        let is_end = matches!(m.kind, RuleKind::End);
        if self.last_match == Some((true, m.index)) && is_end && lexeme.is_empty() {
            let len = char_len_at(self.code, m.index);
            if let Some(ch) = self.code.get(m.index..m.index + len) {
                self.buffer.push_str(ch);
            }
            return len;
        }
        self.last_match = Some((matches!(m.kind, RuleKind::Begin(_)), m.index));
        match m.kind {
            RuleKind::Begin(mode) => return self.do_begin(m, mode),
            RuleKind::End => {
                if let Some(n) = self.do_end(m) {
                    return n;
                }
            }
            RuleKind::Illegal => {}
        }
        if matches!(m.kind, RuleKind::Illegal) && lexeme.is_empty() {
            self.buffer.push('\n');
            return char_len_at(self.code, m.index);
        }
        self.buffer.push_str(lexeme);
        lexeme.len()
    }
}

fn highlight(lang: &Language, code: &str) -> Option<(Vec<Token>, i32)> {
    let mut h = Highlighter {
        lang,
        code,
        emitter: Emitter::new(),
        buffer: String::new(),
        relevance: 0,
        stack: vec![0],
        keyword_hits: HashMap::new(),
        regex_index: vec![0; lang.modes.len()],
        resume: false,
        last_match: None,
    };
    let mut index = 0;
    let mut iterations: usize = 0;
    loop {
        iterations += 1;
        if h.resume {
            h.resume = false;
        } else {
            let top = h.top();
            h.regex_index[top] = 0;
        }
        let m = h.exec(index).ok()?;
        let Some(m) = m else { break };
        // hljs bails out of runaway grammars (SAFE_MODE); lowlight then highlights nothing.
        if iterations > 100_000 && iterations > m.index * 3 {
            return None;
        }
        let before = &code[index.min(code.len())..m.index.max(index.min(code.len()))];
        let processed = h.process_lexeme(before, Some(&m));
        index = m.index + processed;
    }
    let rest = code.get(index..).unwrap_or("");
    h.process_lexeme(rest, None);
    let relevance = h.relevance;
    Some((h.emitter.finish(), relevance))
}

// ---------------------------------------------------------------------------------------------
// Shared hljs modes

fn backslash_escape() -> Child {
    rc(Raw { begin: Some("\\\\[\\s\\S]".into()), relevance: Some(0), ..Default::default() })
}

fn string_mode(quote: &str) -> Raw {
    Raw {
        scope: Some("string"),
        begin: Some(quote.into()),
        end: Some(quote.into()),
        illegal: Some("\\n".into()),
        contains: Some(vec![backslash_escape()]),
        ..Default::default()
    }
}

/// hljs.COMMENT(begin, end, modeOptions)
fn comment(begin: &str, end: &str, contains: Vec<Child>, relevance: Option<i32>) -> Raw {
    let mut contains = contains;
    contains.push(rc(Raw {
        scope: Some("doctag"),
        begin: Some("[ ]*(?=(TODO|FIXME|NOTE|BUG|OPTIMIZE|HACK|XXX):)".into()),
        end: Some("(TODO|FIXME|NOTE|BUG|OPTIMIZE|HACK|XXX):".into()),
        exclude_begin: true,
        relevance: Some(0),
        ..Default::default()
    }));
    let english_word = either(&[
        "I", "a", "is", "so", "us", "to", "at", "if", "in", "it", "on",
        "[A-Za-z]+['](d|ve|re|ll|t|s|n)",
        "[A-Za-z]+[-][a-z]+",
        "[A-Za-z][a-z]{2,}",
    ]);
    contains.push(rc(Raw {
        begin: Some(format!("[ ]+({english_word}[.]?[:]?([.][ ]|[ ])){{3}}")),
        ..Default::default()
    }));
    Raw {
        scope: Some("comment"),
        begin: Some(begin.into()),
        end: Some(end.into()),
        contains: Some(contains),
        relevance,
        ..Default::default()
    }
}

fn c_block_comment() -> Raw {
    comment("/\\*", "\\*/", Vec::new(), None)
}

fn c_line_comment() -> Raw {
    comment("//", "$", Vec::new(), None)
}

// ---------------------------------------------------------------------------------------------
// highlight.js/lib/languages/sql.js

fn sql() -> Grammar {
    const LITERALS: &[&str] = &["true", "false", "unknown"];
    const MULTI_WORD_TYPES: &[&str] =
        &["double precision", "large object", "with timezone", "without timezone"];
    const TYPES: &[&str] = &[
        "bigint", "binary", "blob", "boolean", "char", "character", "clob", "date", "dec",
        "decfloat", "decimal", "float", "int", "integer", "interval", "nchar", "nclob",
        "national", "numeric", "real", "row", "smallint", "time", "timestamp", "varchar",
        "varying", "varbinary",
    ];
    const NON_RESERVED_WORDS: &[&str] =
        &["add", "asc", "collation", "desc", "final", "first", "last", "view"];
    const RESERVED_WORDS: &[&str] = &[
        "abs", "acos", "all", "allocate", "alter", "and", "any", "are", "array", "array_agg",
        "array_max_cardinality", "as", "asensitive", "asin", "asymmetric", "at", "atan",
        "atomic", "authorization", "avg", "begin", "begin_frame", "begin_partition", "between",
        "bigint", "binary", "blob", "boolean", "both", "by", "call", "called", "cardinality",
        "cascaded", "case", "cast", "ceil", "ceiling", "char", "char_length", "character",
        "character_length", "check", "classifier", "clob", "close", "coalesce", "collate",
        "collect", "column", "commit", "condition", "connect", "constraint", "contains",
        "convert", "copy", "corr", "corresponding", "cos", "cosh", "count", "covar_pop",
        "covar_samp", "create", "cross", "cube", "cume_dist", "current", "current_catalog",
        "current_date", "current_default_transform_group", "current_path", "current_role",
        "current_row", "current_schema", "current_time", "current_timestamp", "current_path",
        "current_role", "current_transform_group_for_type", "current_user", "cursor", "cycle",
        "date", "day", "deallocate", "dec", "decimal", "decfloat", "declare", "default",
        "define", "delete", "dense_rank", "deref", "describe", "deterministic", "disconnect",
        "distinct", "double", "drop", "dynamic", "each", "element", "else", "empty", "end",
        "end_frame", "end_partition", "end-exec", "equals", "escape", "every", "except",
        "exec", "execute", "exists", "exp", "external", "extract", "false", "fetch", "filter",
        "first_value", "float", "floor", "for", "foreign", "frame_row", "free", "from", "full",
        "function", "fusion", "get", "global", "grant", "group", "grouping", "groups",
        "having", "hold", "hour", "identity", "in", "indicator", "initial", "inner", "inout",
        "insensitive", "insert", "int", "integer", "intersect", "intersection", "interval",
        "into", "is", "join", "json_array", "json_arrayagg", "json_exists", "json_object",
        "json_objectagg", "json_query", "json_table", "json_table_primitive", "json_value",
        "lag", "language", "large", "last_value", "lateral", "lead", "leading", "left", "like",
        "like_regex", "listagg", "ln", "local", "localtime", "localtimestamp", "log", "log10",
        "lower", "match", "match_number", "match_recognize", "matches", "max", "member",
        "merge", "method", "min", "minute", "mod", "modifies", "module", "month", "multiset",
        "national", "natural", "nchar", "nclob", "new", "no", "none", "normalize", "not",
        "nth_value", "ntile", "null", "nullif", "numeric", "octet_length", "occurrences_regex",
        "of", "offset", "old", "omit", "on", "one", "only", "open", "or", "order", "out",
        "outer", "over", "overlaps", "overlay", "parameter", "partition", "pattern", "per",
        "percent", "percent_rank", "percentile_cont", "percentile_disc", "period", "portion",
        "position", "position_regex", "power", "precedes", "precision", "prepare", "primary",
        "procedure", "ptf", "range", "rank", "reads", "real", "recursive", "ref", "references",
        "referencing", "regr_avgx", "regr_avgy", "regr_count", "regr_intercept", "regr_r2",
        "regr_slope", "regr_sxx", "regr_sxy", "regr_syy", "release", "result", "return",
        "returns", "revoke", "right", "rollback", "rollup", "row", "row_number", "rows",
        "running", "savepoint", "scope", "scroll", "search", "second", "seek", "select",
        "sensitive", "session_user", "set", "show", "similar", "sin", "sinh", "skip",
        "smallint", "some", "specific", "specifictype", "sql", "sqlexception", "sqlstate",
        "sqlwarning", "sqrt", "start", "static", "stddev_pop", "stddev_samp", "submultiset",
        "subset", "substring", "substring_regex", "succeeds", "sum", "symmetric", "system",
        "system_time", "system_user", "table", "tablesample", "tan", "tanh", "then", "time",
        "timestamp", "timezone_hour", "timezone_minute", "to", "trailing", "translate",
        "translate_regex", "translation", "treat", "trigger", "trim", "trim_array", "true",
        "truncate", "uescape", "union", "unique", "unknown", "unnest", "update", "upper",
        "user", "using", "value", "values", "value_of", "var_pop", "var_samp", "varbinary",
        "varchar", "varying", "versioning", "when", "whenever", "where", "width_bucket",
        "window", "with", "within", "without", "year",
    ];
    const RESERVED_FUNCTIONS: &[&str] = &[
        "abs", "acos", "array_agg", "asin", "atan", "avg", "cast", "ceil", "ceiling",
        "coalesce", "corr", "cos", "cosh", "count", "covar_pop", "covar_samp", "cume_dist",
        "dense_rank", "deref", "element", "exp", "extract", "first_value", "floor",
        "json_array", "json_arrayagg", "json_exists", "json_object", "json_objectagg",
        "json_query", "json_table", "json_table_primitive", "json_value", "lag", "last_value",
        "lead", "listagg", "ln", "log", "log10", "lower", "max", "min", "mod", "nth_value",
        "ntile", "nullif", "percent_rank", "percentile_cont", "percentile_disc", "position",
        "position_regex", "power", "rank", "regr_avgx", "regr_avgy", "regr_count",
        "regr_intercept", "regr_r2", "regr_slope", "regr_sxx", "regr_sxy", "regr_syy",
        "row_number", "sin", "sinh", "sqrt", "stddev_pop", "stddev_samp", "substring",
        "substring_regex", "sum", "tan", "tanh", "translate", "translate_regex", "treat",
        "trim", "trim_array", "unnest", "upper", "value_of", "var_pop", "var_samp",
        "width_bucket",
    ];
    const POSSIBLE_WITHOUT_PARENS: &[&str] = &[
        "current_catalog", "current_date", "current_default_transform_group", "current_path",
        "current_role", "current_schema", "current_transform_group_for_type", "current_user",
        "session_user", "system_time", "system_user", "current_time", "localtime",
        "current_timestamp", "localtimestamp",
    ];
    const COMBOS: &[&str] = &[
        "create table", "insert into", "primary key", "foreign key", "not null", "alter table",
        "add constraint", "grouping sets", "on overflow", "character set", "respect nulls",
        "ignore nulls", "nulls first", "nulls last", "depth first", "breadth first",
    ];

    let kws_to_regex = |list: &[&str]| {
        let parts: Vec<String> = list.iter().map(|kw| kw.replacen(' ', "\\s+", 1)).collect();
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        format!("\\b{}\\b", either(&parts))
    };
    let keywords: Vec<String> = RESERVED_WORDS
        .iter()
        .chain(NON_RESERVED_WORDS)
        .filter(|k| !RESERVED_FUNCTIONS.contains(k))
        .map(|k| if k.len() < 3 { format!("{k}|0") } else { k.to_string() })
        .collect();
    let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();

    let top = Raw {
        illegal: Some("[{}]|</".into()),
        keywords: Some(Keywords {
            pattern: Some("\\b[\\w\\.]+".into()),
            lists: vec![
                ("keyword", keywords),
                ("literal", owned(LITERALS)),
                ("type", owned(TYPES)),
                ("built_in", owned(POSSIBLE_WITHOUT_PARENS)),
            ],
        }),
        contains: Some(vec![
            rc(Raw {
                scope: Some("type"),
                begin: Some(kws_to_regex(MULTI_WORD_TYPES)),
                ..Default::default()
            }),
            rc(Raw {
                scope: Some("keyword"),
                begin: Some(kws_to_regex(COMBOS)),
                relevance: Some(0),
                ..Default::default()
            }),
            rc(Raw {
                begin: Some(format!("\\b{}\\s*\\(", either(RESERVED_FUNCTIONS))),
                relevance: Some(0),
                keywords: Some(Keywords::of(&[("built_in", RESERVED_FUNCTIONS)])),
                ..Default::default()
            }),
            rc(Raw {
                scope: Some("variable"),
                begin: Some("@[a-z0-9][a-z0-9_]*".into()),
                ..Default::default()
            }),
            rc(Raw {
                scope: Some("string"),
                variants: vec![Raw {
                    begin: Some("'".into()),
                    end: Some("'".into()),
                    contains: Some(vec![rc(Raw { begin: Some("''".into()), ..Default::default() })]),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            rc(Raw {
                begin: Some("\"".into()),
                end: Some("\"".into()),
                contains: Some(vec![rc(Raw { begin: Some("\"\"".into()), ..Default::default() })]),
                ..Default::default()
            }),
            rc(Raw {
                scope: Some("number"),
                begin: Some(
                    "(-?)(\\b0[xX][a-fA-F0-9]+|(\\b\\d+(\\.\\d*)?|\\.\\d+)([eE][-+]?\\d+)?)".into(),
                ),
                relevance: Some(0),
                ..Default::default()
            }),
            rc(c_block_comment()),
            rc(comment("--", "$", Vec::new(), None)),
            rc(Raw {
                scope: Some("operator"),
                begin: Some("[-+*/=%^~]|&&?|\\|\\|?|!=?|<(?:=>?|<|>)?|>[>=]?".into()),
                relevance: Some(0),
                ..Default::default()
            }),
        ]),
        ..Default::default()
    };
    Grammar { case_insensitive: true, top }
}

// ---------------------------------------------------------------------------------------------
// highlight.js/lib/languages/java.js

fn java() -> Grammar {
    const IDENT: &str = "[\\x{00C0}-\\x{02B8}a-zA-Z_$][\\x{00C0}-\\x{02B8}a-zA-Z_$0-9]*";
    const UNDERSCORE_IDENT: &str = "[a-zA-Z_]\\w*";
    const MAIN_KEYWORDS: &[&str] = &[
        "synchronized", "abstract", "private", "var", "static", "if", "const ", "for", "while",
        "strictfp", "finally", "protected", "import", "native", "final", "void", "enum", "else",
        "break", "transient", "catch", "instanceof", "volatile", "case", "assert", "package",
        "default", "public", "try", "switch", "continue", "throws", "protected", "public",
        "private", "module", "requires", "exports", "do", "sealed", "yield", "permits", "goto",
        "when",
    ];
    let keywords = Keywords::of(&[
        ("keyword", MAIN_KEYWORDS),
        ("literal", &["false", "true", "null"]),
        ("type", &["char", "boolean", "long", "float", "int", "byte", "short", "double"]),
        ("built_in", &["super", "this"]),
    ]);

    fn recur(re: &str, depth: i32) -> String {
        if depth == -1 {
            return String::new();
        }
        re.replace("~~~", &recur(re, depth - 1))
    }
    let generic_ident = format!(
        "{IDENT}{}",
        recur(&format!("(?:<{IDENT}~~~(?:\\s*,\\s*{IDENT}~~~)*>)?"), 2)
    );

    let dd = "[0-9](_*[0-9])*";
    let frac = format!("\\.({dd})");
    let hd = "[0-9a-fA-F](_*[0-9a-fA-F])*";
    let numeric = Rc::new(Raw {
        scope: Some("number"),
        relevance: Some(0),
        variants: [
            format!("(\\b({dd})(({frac})|\\.)?|({frac}))[eE][+-]?({dd})[fFdD]?\\b"),
            format!("\\b({dd})(({frac})[fFdD]?\\b|\\.([fFdD]\\b)?)"),
            format!("({frac})[fFdD]?\\b"),
            format!("\\b({dd})[fFdD]\\b"),
            format!("\\b0[xX](({hd})\\.?|({hd})?\\.({hd}))[pP][+-]?({dd})[fFdD]?\\b"),
            "\\b(0|[1-9](_*[0-9])*)[lL]?\\b".to_string(),
            format!("\\b0[xX]({hd})[lL]?\\b"),
            "\\b0(_*[0-7])*[lL]?\\b".to_string(),
            "\\b0[bB][01](_*[01])*[lL]?\\b".to_string(),
        ]
        .into_iter()
        .map(|begin| Raw { begin: Some(begin), ..Default::default() })
        .collect(),
        ..Default::default()
    });

    let block_comment = Rc::new(c_block_comment());
    let line_comment = Rc::new(c_line_comment());
    let apos = Rc::new(string_mode("'"));
    let quote = Rc::new(string_mode("\""));
    let annotation = Rc::new(Raw {
        scope: Some("meta"),
        begin: Some(format!("@{IDENT}")),
        contains: Some(vec![rc(Raw {
            begin: Some("\\(".into()),
            end: Some("\\)".into()),
            contains: Some(vec![Child::SelfRef]),
            ..Default::default()
        })]),
        ..Default::default()
    });
    let params = Rc::new(Raw {
        scope: Some("params"),
        begin: Some("\\(".into()),
        end: Some("\\)".into()),
        keywords: Some(keywords.clone()),
        relevance: Some(0),
        contains: Some(vec![Child::Mode(block_comment.clone())]),
        ends_parent: true,
        ..Default::default()
    });
    let m = |r: &Rc<Raw>| Child::Mode(r.clone());

    let top = Raw {
        keywords: Some(keywords.clone()),
        illegal: Some("</|#".into()),
        contains: Some(vec![
            rc(comment(
                "/\\*\\*",
                "\\*/",
                vec![
                    rc(Raw { begin: Some("\\w+@".into()), relevance: Some(0), ..Default::default() }),
                    rc(Raw {
                        scope: Some("doctag"),
                        begin: Some("@[A-Za-z]+".into()),
                        ..Default::default()
                    }),
                ],
                Some(0),
            )),
            rc(Raw {
                begin: Some("import java\\.[a-z]+\\.".into()),
                keywords: Some(Keywords::of(&[("keyword", &["import"])])),
                relevance: Some(2),
                ..Default::default()
            }),
            m(&line_comment),
            m(&block_comment),
            rc(Raw {
                begin: Some("\"\"\"".into()),
                end: Some("\"\"\"".into()),
                scope: Some("string"),
                contains: Some(vec![backslash_escape()]),
                ..Default::default()
            }),
            m(&apos),
            m(&quote),
            rc(Raw {
                begin_multi: Some(vec![
                    "\\b(?:class|interface|enum|extends|implements|new)".into(),
                    "\\s+".into(),
                    IDENT.into(),
                ]),
                multi_scope: vec![(1, "keyword"), (3, "title.class")],
                ..Default::default()
            }),
            rc(Raw { begin: Some("non-sealed".into()), scope: Some("keyword"), ..Default::default() }),
            rc(Raw {
                begin_multi: Some(vec![
                    format!("(?!else){IDENT}"),
                    "\\s+".into(),
                    IDENT.into(),
                    "\\s+".into(),
                    "=(?!=)".into(),
                ]),
                multi_scope: vec![(1, "type"), (3, "variable"), (5, "operator")],
                ..Default::default()
            }),
            rc(Raw {
                begin_multi: Some(vec!["record".into(), "\\s+".into(), IDENT.into()]),
                multi_scope: vec![(1, "keyword"), (3, "title.class")],
                contains: Some(vec![m(&params), m(&line_comment), m(&block_comment)]),
                ..Default::default()
            }),
            rc(Raw {
                begin_keywords: Some("new throw return else"),
                relevance: Some(0),
                ..Default::default()
            }),
            rc(Raw {
                begin_multi: Some(vec![
                    format!("(?:{generic_ident}\\s+)"),
                    UNDERSCORE_IDENT.into(),
                    "\\s*(?=\\()".into(),
                ]),
                multi_scope: vec![(2, "title.function")],
                keywords: Some(keywords.clone()),
                contains: Some(vec![
                    rc(Raw {
                        scope: Some("params"),
                        begin: Some("\\(".into()),
                        end: Some("\\)".into()),
                        keywords: Some(keywords.clone()),
                        relevance: Some(0),
                        contains: Some(vec![
                            m(&annotation),
                            m(&apos),
                            m(&quote),
                            m(&numeric),
                            m(&block_comment),
                        ]),
                        ..Default::default()
                    }),
                    m(&line_comment),
                    m(&block_comment),
                ]),
                ..Default::default()
            }),
            m(&numeric),
            m(&annotation),
        ]),
        ..Default::default()
    };
    Grammar { case_insensitive: false, top }
}

/// Debug aid (`--hl-dump <language> <input> <output>`): one token per line as
/// `classes<TAB>text` with `\n` and `\\` escaped, for diffing against lowlight.
pub fn dump(language: &str, input: &str, output: &str) -> std::io::Result<()> {
    let code = std::fs::read_to_string(input)?;
    let mut out = String::new();
    for (text, classes) in tokens(language, &code) {
        out.push_str(&classes.join(" "));
        out.push('\t');
        out.push_str(&text.replace('\\', "\\\\").replace('\n', "\\n"));
        out.push('\n');
    }
    std::fs::write(output, out)
}
