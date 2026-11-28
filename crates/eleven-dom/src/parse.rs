//! html5ever tree sink that builds a [`Dom`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{
    local_name, ns, parse_document, parse_fragment, Attribute, LocalName, Namespace, ParseOpts,
    QualName,
};

use crate::tree::{Attr, Dom, NodeData, NodeId, Quirks};

/// Elements nested deeper than this are attached to the ancestor at this
/// depth instead, like Chromium (which flattens at about 512 levels). This
/// keeps every later recursive consumer safe.
pub const MAX_PARSE_DEPTH: usize = 511;

const MAX_PARSE_ERRORS: usize = 64;

/// After this many elements were flattened (nesting beyond
/// [`MAX_PARSE_DEPTH`]) the rest of the input is dropped. html5ever scans its
/// stack of open elements for most start tags, so unbounded nesting is
/// quadratic: 50,000 nested divs took over 20 seconds.
const MAX_FLATTENED: usize = 4096;

/// Feed `html` to the parser in chunks so a runaway nesting can stop it.
fn drive<P: TendrilSink<html5ever::tendril::fmt::UTF8>>(
    mut parser: P,
    stop: &AtomicBool,
    html: &str,
) -> P::Output {
    const CHUNK: usize = 16 * 1024;
    let mut rest = html;
    while !rest.is_empty() && !stop.load(Ordering::Relaxed) {
        let mut end = CHUNK.min(rest.len());
        while !rest.is_char_boundary(end) {
            end += 1;
        }
        let (head, tail) = rest.split_at(end);
        parser.process(StrTendril::from_slice(head));
        rest = tail;
    }
    parser.finish()
}

/// Parse a complete HTML document.
pub fn parse_html(html: &str) -> Dom {
    let sink = Sink::new();
    let stop = sink.stop_flag();
    drive(parse_document(sink, ParseOpts::default()), &stop, html)
}

/// Parse UTF-8 bytes (invalid sequences become U+FFFD).
pub fn parse_html_bytes(bytes: &[u8]) -> Dom {
    parse_html(&String::from_utf8_lossy(bytes))
}

/// Parse a fragment as if it were the children of `<context>` (for example
/// `div` for `innerHTML`). Returns the DOM and the fragment root node whose
/// children are the parsed nodes.
pub fn parse_html_fragment(html: &str, context: &str) -> (Dom, NodeId) {
    let ctx = QualName::new(None, ns!(html), LocalName::from(context));
    let sink = Sink::new();
    let stop = sink.stop_flag();
    let mut dom = drive(
        parse_fragment(sink, ParseOpts::default(), ctx, Vec::new(), false),
        &stop,
        html,
    );
    // html5ever wraps fragment output in an <html> element under the document.
    let root = dom
        .first_child(dom.document())
        .unwrap_or_else(|| dom.document());
    let frag = dom.create_fragment();
    // Moving children of an existing subtree into a fresh fragment cannot cycle.
    if dom.move_children(root, frag).is_err() {
        dom.parse_errors.push("fragment move failed".into());
    }
    (dom, frag)
}

#[derive(Debug)]
pub struct OwnedName(QualName);

impl ElemName for OwnedName {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }
    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

pub struct Sink {
    dom: RefCell<Dom>,
}

impl Sink {
    pub fn new() -> Self {
        Self {
            dom: RefCell::new(Dom::new()),
        }
    }

    fn stop_flag(&self) -> Arc<AtomicBool> {
        self.dom.borrow().parse_stop.clone()
    }

    fn attach(dom: &mut Dom, parent: NodeId, child: NodeId) {
        // Flatten pathological nesting.
        let mut target = parent;
        let depth = dom.depth(parent);
        if depth >= MAX_PARSE_DEPTH {
            dom.flattened += 1;
            if dom.flattened > MAX_FLATTENED {
                dom.parse_stop
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            for _ in 0..(depth - MAX_PARSE_DEPTH + 1) {
                match dom.parent(target) {
                    Some(p) => target = p,
                    None => break,
                }
            }
        }
        if let Err(e) = dom.append_child(target, child) {
            push_error(dom, format!("append failed: {e}"));
        }
    }
}

impl Default for Sink {
    fn default() -> Self {
        Self::new()
    }
}

fn push_error(dom: &mut Dom, msg: String) {
    if dom.parse_errors.len() < MAX_PARSE_ERRORS {
        dom.parse_errors.push(msg);
    }
}

fn convert_attrs(attrs: Vec<Attribute>) -> Vec<Attr> {
    attrs
        .into_iter()
        .map(|a| Attr {
            name: a.name,
            value: a.value.to_string(),
        })
        .collect()
}

/// Append text to a trailing text node or create one.
fn append_text(dom: &mut Dom, parent: NodeId, text: &str) {
    if let Some(last) = dom.last_child(parent) {
        if let NodeData::Text(t) = dom.data_mut(last) {
            t.push_str(text);
            return;
        }
    }
    let t = dom.create_text(text);
    Sink::attach(dom, parent, t);
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Dom;
    type ElemName<'a> = OwnedName;

    fn finish(self) -> Dom {
        self.dom.into_inner()
    }

    fn parse_error(&self, msg: Cow<'static, str>) {
        push_error(&mut self.dom.borrow_mut(), msg.into_owned());
    }

    fn get_document(&self) -> NodeId {
        self.dom.borrow().document()
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> OwnedName {
        let dom = self.dom.borrow();
        match dom.element(*target) {
            Some(e) => OwnedName(e.name.clone()),
            // The tree builder only asks for element names.
            None => OwnedName(QualName::new(None, ns!(), local_name!(""))),
        }
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeId {
        let mut dom = self.dom.borrow_mut();
        let id = dom.create_element(name, convert_attrs(attrs));
        if flags.template {
            let frag = dom.create_fragment();
            if let Some(e) = dom.element_mut(id) {
                e.template_contents = Some(frag);
            }
        }
        if let Some(e) = dom.element_mut(id) {
            e.mathml_annotation_xml_integration_point =
                flags.mathml_annotation_xml_integration_point;
        }
        id
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.dom.borrow_mut().create_comment(text.to_string())
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeId {
        self.dom
            .borrow_mut()
            .create_node(NodeData::ProcessingInstruction {
                target: target.to_string(),
                data: data.to_string(),
            })
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut dom = self.dom.borrow_mut();
        match child {
            NodeOrText::AppendNode(n) => Sink::attach(&mut dom, *parent, n),
            NodeOrText::AppendText(t) => append_text(&mut dom, *parent, &t),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = self.dom.borrow().parent(*element).is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let mut dom = self.dom.borrow_mut();
        let d = dom.create_node(NodeData::Doctype {
            name: name.to_string(),
            public_id: public_id.to_string(),
            system_id: system_id.to_string(),
        });
        let doc = dom.document();
        Sink::attach(&mut dom, doc, d);
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        let dom = self.dom.borrow();
        dom.element(*target)
            .and_then(|e| e.template_contents)
            .unwrap_or(*target)
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.dom.borrow_mut().quirks = match mode {
            QuirksMode::Quirks => Quirks::Quirks,
            QuirksMode::LimitedQuirks => Quirks::LimitedQuirks,
            QuirksMode::NoQuirks => Quirks::NoQuirks,
        };
    }

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut dom = self.dom.borrow_mut();
        let Some(parent) = dom.parent(*sibling) else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(n) => {
                if let Err(e) = dom.insert_before(parent, n, Some(*sibling)) {
                    push_error(&mut dom, format!("insert failed: {e}"));
                }
            }
            NodeOrText::AppendText(t) => {
                if let Some(prev) = dom.prev_sibling(*sibling) {
                    if let NodeData::Text(existing) = dom.data_mut(prev) {
                        existing.push_str(&t);
                        return;
                    }
                }
                let n = dom.create_text(t.to_string());
                if let Err(e) = dom.insert_before(parent, n, Some(*sibling)) {
                    push_error(&mut dom, format!("insert failed: {e}"));
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut dom = self.dom.borrow_mut();
        if let Some(e) = dom.element_mut(*target) {
            for a in attrs {
                if !e.attrs.iter().any(|x| x.name == a.name) {
                    e.attrs.push(Attr {
                        name: a.name,
                        value: a.value.to_string(),
                    });
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.dom.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut dom = self.dom.borrow_mut();
        if let Err(e) = dom.move_children(*node, *new_parent) {
            push_error(&mut dom, format!("reparent failed: {e}"));
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, h: &NodeId) -> bool {
        self.dom
            .borrow()
            .element(*h)
            .is_some_and(|e| e.mathml_annotation_xml_integration_point)
    }
}
