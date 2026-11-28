//! Content extraction: readable text, links and Markdown.

use url::Url;

use crate::tree::{Dom, NodeData, NodeId};

/// Recursion guard for the Markdown renderer (the parser already caps depth
/// at 511, but trees built through the API are unbounded).
const MAX_MD_DEPTH: usize = 512;

const SKIP: &[&str] = &[
    "script", "style", "noscript", "template", "head", "title", "iframe", "object", "svg",
];

const BLOCK: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "tr",
    "ul",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub url: Url,
    pub text: String,
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collapse 3+ newlines to one blank line, trim line ends and the whole text.
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_owned()
}

impl Dom {
    /// Human-readable text of the subtree: scripts, styles and the head are
    /// dropped, block elements start new lines, whitespace is collapsed.
    pub fn readable_text(&self, root: NodeId) -> String {
        enum Step {
            Enter(NodeId),
            Exit(NodeId),
        }
        let mut out = String::new();
        let mut stack = vec![Step::Enter(root)];
        let mut pre_depth = 0usize;
        while let Some(step) = stack.pop() {
            match step {
                Step::Enter(n) => match self.data(n) {
                    NodeData::Text(t) => {
                        if pre_depth > 0 {
                            out.push_str(t);
                        } else {
                            let c = collapse_ws(t);
                            if c.is_empty() {
                                if t.chars().any(char::is_whitespace)
                                    && !out.ends_with([' ', '\n'])
                                    && !out.is_empty()
                                {
                                    out.push(' ');
                                }
                            } else {
                                if t.starts_with(char::is_whitespace)
                                    && !out.ends_with([' ', '\n'])
                                    && !out.is_empty()
                                {
                                    out.push(' ');
                                }
                                out.push_str(&c);
                                if t.ends_with(char::is_whitespace) {
                                    out.push(' ');
                                }
                            }
                        }
                    }
                    NodeData::Element(e) => {
                        let name = e.local_name();
                        if SKIP.contains(&name) {
                            continue;
                        }
                        if name == "br" {
                            out.push('\n');
                            continue;
                        }
                        if BLOCK.contains(&name) && !out.is_empty() && !out.ends_with('\n') {
                            out.push('\n');
                        }
                        if name == "pre" {
                            pre_depth += 1;
                        }
                        stack.push(Step::Exit(n));
                        let kids: Vec<NodeId> = self.children(n).collect();
                        for k in kids.into_iter().rev() {
                            stack.push(Step::Enter(k));
                        }
                    }
                    NodeData::Document | NodeData::DocumentFragment => {
                        let kids: Vec<NodeId> = self.children(n).collect();
                        for k in kids.into_iter().rev() {
                            stack.push(Step::Enter(k));
                        }
                    }
                    _ => {}
                },
                Step::Exit(n) => {
                    if let Some(e) = self.element(n) {
                        if e.local_name() == "pre" {
                            pre_depth -= 1;
                        }
                        if BLOCK.contains(&e.local_name())
                            && !out.is_empty()
                            && !out.ends_with('\n')
                        {
                            out.push('\n');
                        }
                    }
                }
            }
        }
        tidy(&out)
    }

    /// `<base href>` resolved against the document URL, else the document URL.
    pub fn base_url(&self, document_url: &Url) -> Url {
        self.query_selector(self.document(), "base[href]")
            .ok()
            .flatten()
            .and_then(|b| self.element(b).and_then(|e| e.attr("href")))
            .and_then(|h| document_url.join(h).ok())
            .unwrap_or_else(|| document_url.clone())
    }

    /// Absolute http(s) links from `a[href]` and `area[href]`, in document
    /// order, first occurrence of each URL only. `#fragment`-only hrefs,
    /// `javascript:`, `mailto:` and other schemes are skipped.
    pub fn extract_links(&self, document_url: &Url) -> Vec<Link> {
        let base = self.base_url(document_url);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for n in self
            .query_selector_all(self.document(), "a[href], area[href]")
            .unwrap_or_default()
        {
            let Some(href) = self.element(n).and_then(|e| e.attr("href")) else {
                continue;
            };
            let href = href.trim();
            if href.is_empty() || href.starts_with('#') {
                continue;
            }
            let Ok(url) = base.join(href) else { continue };
            if !matches!(url.scheme(), "http" | "https") {
                continue;
            }
            if seen.insert(url.as_str().to_owned()) {
                out.push(Link {
                    url,
                    text: collapse_ws(&self.text_content(n)),
                });
            }
        }
        out
    }

    /// Convert the subtree to Markdown.
    pub fn to_markdown(&self, root: NodeId, base: &Url) -> String {
        let mut md = Md {
            dom: self,
            base,
            out: String::new(),
            in_pre: false,
            in_li: 0,
        };
        md.node(root, 0);
        tidy(&md.out)
    }
}

struct Md<'a> {
    dom: &'a Dom,
    base: &'a Url,
    out: String,
    in_pre: bool,
    in_li: usize,
}

impl<'a> Md<'a> {
    fn block_break(&mut self) {
        let trimmed = self.out.trim_end_matches([' ', '\t']).len();
        self.out.truncate(trimmed);
        if self.out.is_empty() || self.out.ends_with("\n\n") {
            return;
        }
        if self.out.ends_with('\n') {
            self.out.push('\n');
        } else {
            self.out.push_str("\n\n");
        }
    }

    fn line_break(&mut self) {
        let trimmed = self.out.trim_end_matches([' ', '\t']).len();
        self.out.truncate(trimmed);
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn children(&mut self, n: NodeId, depth: usize) {
        let kids: Vec<NodeId> = self.dom.children(n).collect();
        for k in kids {
            self.node(k, depth + 1);
        }
    }

    /// Render the children of `n` into a separate string.
    fn render(&mut self, n: NodeId, depth: usize) -> String {
        let saved = std::mem::take(&mut self.out);
        self.children(n, depth);
        std::mem::replace(&mut self.out, saved)
    }

    fn resolve(&self, raw: &str) -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        self.base.join(raw).ok().map(|u| u.to_string())
    }

    fn text(&mut self, t: &str) {
        if self.in_pre {
            self.out.push_str(t);
            return;
        }
        let c = collapse_ws(t);
        let needs_space = |out: &str| !out.is_empty() && !out.ends_with([' ', '\n']);
        if c.is_empty() {
            if t.chars().any(char::is_whitespace) && needs_space(&self.out) {
                self.out.push(' ');
            }
            return;
        }
        if t.starts_with(char::is_whitespace) && needs_space(&self.out) {
            self.out.push(' ');
        }
        self.out.push_str(&c);
        if t.ends_with(char::is_whitespace) {
            self.out.push(' ');
        }
    }

    fn node(&mut self, n: NodeId, depth: usize) {
        if depth > MAX_MD_DEPTH {
            return;
        }
        let dom: &'a Dom = self.dom;
        match dom.data(n) {
            NodeData::Text(t) => self.text(t),
            NodeData::Document | NodeData::DocumentFragment => self.children(n, depth),
            NodeData::Element(e) => {
                let attr = |k: &str| e.attr(k).map(str::to_owned);
                self.element(n, e.local_name(), &attr, depth);
            }
            _ => {}
        }
    }

    fn element(
        &mut self,
        n: NodeId,
        name: &str,
        attr: &dyn Fn(&str) -> Option<String>,
        depth: usize,
    ) {
        if SKIP.contains(&name) {
            return;
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = usize::from(name.as_bytes()[1] - b'0');
                let inner = collapse_ws(&self.render(n, depth));
                if !inner.is_empty() {
                    self.block_break();
                    self.out.push_str(&"#".repeat(level));
                    self.out.push(' ');
                    self.out.push_str(&inner);
                    self.block_break();
                }
            }
            "p" | "blockquote" | "table" | "dl" => {
                self.block_break();
                if name == "blockquote" {
                    let inner = tidy(&self.render(n, depth));
                    for line in inner.lines() {
                        self.out.push_str("> ");
                        self.out.push_str(line);
                        self.out.push('\n');
                    }
                } else if name == "table" {
                    self.table(n, depth);
                } else {
                    self.children(n, depth);
                }
                self.block_break();
            }
            "br" => self.out.push('\n'),
            "hr" => {
                self.block_break();
                self.out.push_str("---");
                self.block_break();
            }
            "a" => {
                let inner = collapse_ws(&self.render(n, depth));
                match attr("href")
                    .filter(|h| !h.trim_start().starts_with('#'))
                    .and_then(|h| self.resolve(&h))
                {
                    Some(url) if !inner.is_empty() => {
                        self.out.push_str(&format!("[{inner}]({url})"));
                    }
                    _ => self.out.push_str(&inner),
                }
            }
            "strong" | "b" | "em" | "i" | "del" | "s" | "code" if !self.in_pre => {
                let marker = match name {
                    "strong" | "b" => "**",
                    "em" | "i" => "*",
                    "del" | "s" => "~~",
                    _ => "`",
                };
                let inner = self.render(n, depth);
                let inner = inner.trim();
                if !inner.is_empty() {
                    self.out.push_str(&format!("{marker}{inner}{marker}"));
                }
            }
            "img" => {
                if let Some(src) = attr("src").and_then(|s| self.resolve(&s)) {
                    let alt = attr("alt").unwrap_or_default();
                    self.out
                        .push_str(&format!("![{}]({src})", collapse_ws(&alt)));
                }
            }
            "pre" => {
                self.block_break();
                let lang = self
                    .dom
                    .query_selector(n, "code")
                    .ok()
                    .flatten()
                    .and_then(|c| self.dom.element(c))
                    .and_then(|c| c.attr("class"))
                    .and_then(|cl| {
                        cl.split_whitespace()
                            .find_map(|c| c.strip_prefix("language-"))
                    })
                    .unwrap_or("")
                    .to_owned();
                let code = self.dom.text_content(n);
                self.out.push_str("```");
                self.out.push_str(&lang);
                self.out.push('\n');
                self.out.push_str(code.trim_end_matches('\n'));
                self.out.push_str("\n```");
                self.block_break();
            }
            "ul" | "ol" => {
                if self.in_li > 0 {
                    self.line_break();
                } else {
                    self.block_break();
                }
                let ordered = name == "ol";
                let items: Vec<NodeId> = self
                    .dom
                    .children(n)
                    .filter(|c| self.dom.element(*c).is_some_and(|e| e.local_name() == "li"))
                    .collect();
                for (i, li) in items.into_iter().enumerate() {
                    self.in_li += 1;
                    let inner = tidy(&self.render(li, depth));
                    self.in_li -= 1;
                    let marker = if ordered {
                        format!("{}. ", i + 1)
                    } else {
                        "- ".to_owned()
                    };
                    let indent = " ".repeat(marker.len());
                    for (j, line) in inner.lines().enumerate() {
                        if j == 0 {
                            self.out.push_str(&marker);
                        } else if !line.is_empty() {
                            self.out.push_str(&indent);
                        }
                        self.out.push_str(line);
                        self.out.push('\n');
                    }
                    if inner.is_empty() {
                        self.out.push_str(&marker);
                        self.out.push('\n');
                    }
                }
                if self.in_li == 0 {
                    self.block_break();
                }
            }
            _ if BLOCK.contains(&name) => {
                self.line_break();
                self.children(n, depth);
                self.line_break();
            }
            _ => self.children(n, depth),
        }
    }

    fn table(&mut self, table: NodeId, depth: usize) {
        let rows = self.dom.query_selector_all(table, "tr").unwrap_or_default();
        for (i, tr) in rows.into_iter().enumerate() {
            let cells: Vec<NodeId> = self
                .dom
                .children(tr)
                .filter(|c| {
                    self.dom
                        .element(*c)
                        .is_some_and(|e| matches!(e.local_name(), "td" | "th"))
                })
                .collect();
            let texts: Vec<String> = cells
                .iter()
                .map(|c| collapse_ws(&self.render(*c, depth)).replace('|', "\\|"))
                .collect();
            self.out.push_str(&format!("| {} |\n", texts.join(" | ")));
            if i == 0 {
                self.out
                    .push_str(&format!("|{}\n", " --- |".repeat(texts.len())));
            }
        }
    }
}
