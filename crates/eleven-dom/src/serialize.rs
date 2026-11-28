//! HTML serialization (iterative, safe for arbitrarily deep trees).

use crate::tree::{Dom, NodeData, NodeId};

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr", "param", "keygen", "basefont", "bgsound", "frame",
];

/// Elements whose text children are emitted verbatim.
const RAW_TEXT: &[&str] = &[
    "style",
    "script",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

pub fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(c),
        }
    }
}

pub fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(c),
        }
    }
}

enum Step {
    Enter(NodeId),
    Exit(NodeId),
}

impl Dom {
    /// Serialize `id` and its subtree (outerHTML for elements, whole document
    /// for the document node).
    pub fn outer_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_into(id, true, &mut out);
        out
    }

    /// Serialize only the children of `id` (innerHTML).
    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_into(id, false, &mut out);
        out
    }

    fn serialize_into(&self, root: NodeId, include_root: bool, out: &mut String) {
        let mut stack: Vec<Step> = Vec::new();
        if include_root {
            stack.push(Step::Enter(root));
        } else {
            self.push_children(root, &mut stack);
        }
        while let Some(step) = stack.pop() {
            match step {
                Step::Enter(n) => self.enter(n, &mut stack, out),
                Step::Exit(n) => {
                    if let Some(e) = self.element(n) {
                        let name = e.local_name();
                        if !VOID.contains(&name) {
                            out.push_str("</");
                            out.push_str(name);
                            out.push('>');
                        }
                    }
                }
            }
        }
    }

    fn push_children(&self, parent: NodeId, stack: &mut Vec<Step>) {
        // Push reversed so the first child pops first.
        let kids: Vec<NodeId> = self.children(parent).collect();
        for k in kids.into_iter().rev() {
            stack.push(Step::Enter(k));
        }
    }

    fn enter(&self, n: NodeId, stack: &mut Vec<Step>, out: &mut String) {
        match self.data(n) {
            NodeData::Document | NodeData::DocumentFragment => self.push_children(n, stack),
            NodeData::Doctype { name, .. } => {
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                out.push('>');
            }
            NodeData::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeData::ProcessingInstruction { target, data } => {
                out.push_str("<?");
                out.push_str(target);
                out.push(' ');
                out.push_str(data);
                out.push('>');
            }
            NodeData::Text(t) => {
                let raw = self
                    .parent(n)
                    .and_then(|p| self.element(p))
                    .is_some_and(|e| RAW_TEXT.contains(&e.local_name()));
                if raw {
                    out.push_str(t);
                } else {
                    escape_text(t, out);
                }
            }
            NodeData::Element(e) => {
                let name = e.local_name();
                out.push('<');
                out.push_str(name);
                for a in &e.attrs {
                    out.push(' ');
                    out.push_str(&a.name.local);
                    out.push_str("=\"");
                    escape_attr(&a.value, out);
                    out.push('"');
                }
                out.push('>');
                if VOID.contains(&name) {
                    return;
                }
                stack.push(Step::Exit(n));
                let content = e.template_contents.unwrap_or(n);
                self.push_children(content, stack);
            }
        }
    }
}
