//! Arena DOM tree. Nodes are addressed by `NodeId`, a plain index.
//!
//! Invariants enforced here:
//! - inserting a node under itself or one of its own descendants is rejected;
//! - traversal helpers that walk whole subtrees take a hard cap.

use html5ever::{ns, LocalName, QualName};

/// Hard cap used by [`Dom::descendants`] so a corrupt or hostile tree cannot
/// hang the engine.
pub const MAX_DESCENDANTS: usize = 5_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub(crate) u32);

impl NodeId {
    pub fn index(self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomError {
    #[error("cannot insert a node into itself or its own descendant")]
    HierarchyRequest,
    #[error("reference node is not a child of the parent")]
    NotFound,
    #[error("node was removed (stale handle)")]
    Stale,
    #[error("node cannot have children")]
    InvalidParent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub name: QualName,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct ElementData {
    pub name: QualName,
    pub attrs: Vec<Attr>,
    /// For `<template>`: the document fragment holding the parsed contents.
    pub template_contents: Option<NodeId>,
    pub(crate) mathml_annotation_xml_integration_point: bool,
}

impl ElementData {
    pub fn local_name(&self) -> &str {
        &self.name.local
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| &*a.name.local == name)
            .map(|a| a.value.as_str())
    }
}

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    DocumentFragment,
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    Element(ElementData),
    Text(String),
    Comment(String),
    ProcessingInstruction {
        target: String,
        data: String,
    },
}

#[derive(Debug, Clone)]
struct Node {
    parent: Option<NodeId>,
    first_child: Option<NodeId>,
    last_child: Option<NodeId>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
    data: NodeData,
    /// Bumped every time the slot is freed; invalidates old [`NodeRef`]s.
    generation: u32,
    live: bool,
}

/// A checked handle for long-lived holders (the JS layer): it stops
/// resolving once the node is removed, even if its slot is reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeRef {
    id: NodeId,
    generation: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quirks {
    Quirks,
    LimitedQuirks,
    #[default]
    NoQuirks,
}

#[derive(Debug)]
pub struct Dom {
    nodes: Vec<Node>,
    /// Indices of freed slots available for reuse.
    free: Vec<u32>,
    pub quirks: Quirks,
    /// First few tokenizer/tree-builder parse errors (capped).
    pub parse_errors: Vec<String>,
    /// Elements attached by flattening excessive nesting while parsing.
    pub(crate) flattened: usize,
    /// Set by the parser sink when nesting is so deep that the parser's own
    /// open-element scans turn quadratic; the driver then stops feeding input.
    pub(crate) parse_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Default for Dom {
    fn default() -> Self {
        Self::new()
    }
}

impl Dom {
    pub fn new() -> Self {
        let mut dom = Self {
            nodes: Vec::new(),
            free: Vec::new(),
            quirks: Quirks::NoQuirks,
            parse_errors: Vec::new(),
            flattened: 0,
            parse_stop: std::sync::Arc::default(),
        };
        dom.alloc(NodeData::Document);
        dom
    }

    pub fn document(&self) -> NodeId {
        NodeId(0)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        false // the document node always exists
    }

    /// Number of live nodes (freed slots excluded).
    pub fn live_count(&self) -> usize {
        self.nodes.len() - self.free.len()
    }

    fn alloc(&mut self, data: NodeData) -> NodeId {
        if let Some(idx) = self.free.pop() {
            let n = &mut self.nodes[idx as usize];
            n.data = data;
            n.live = true;
            return NodeId(idx);
        }
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node {
            parent: None,
            first_child: None,
            last_child: None,
            prev: None,
            next: None,
            data,
            generation: 0,
            live: true,
        });
        id
    }

    /// True if `id` addresses a node that has not been removed.
    pub fn is_live(&self, id: NodeId) -> bool {
        self.nodes.get(id.0 as usize).is_some_and(|n| n.live)
    }

    /// Checked handle for `id`, or `None` if it is not live.
    pub fn node_ref(&self, id: NodeId) -> Option<NodeRef> {
        let n = self.nodes.get(id.0 as usize).filter(|n| n.live)?;
        Some(NodeRef {
            id,
            generation: n.generation,
        })
    }

    /// Resolve a handle; `None` if the node was removed since it was issued.
    pub fn resolve(&self, r: NodeRef) -> Option<NodeId> {
        let n = self.nodes.get(r.id.0 as usize)?;
        (n.live && n.generation == r.generation).then_some(r.id)
    }

    /// Detach `id` and free it together with its whole subtree (and any
    /// `<template>` contents). Freed slots are reused by later allocations
    /// and every outstanding [`NodeRef`] to them stops resolving.
    /// The document node cannot be removed.
    pub fn remove(&mut self, id: NodeId) -> Result<(), DomError> {
        if !self.is_live(id) {
            return Err(DomError::Stale);
        }
        if id == self.document() {
            return Err(DomError::HierarchyRequest);
        }
        self.detach(id);
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let mut child = self.node(n).first_child;
            while let Some(k) = child {
                child = self.node(k).next;
                stack.push(k);
            }
            if let NodeData::Element(e) = &self.node(n).data {
                if let Some(t) = e.template_contents {
                    if self.is_live(t) {
                        stack.push(t);
                    }
                }
            }
            let slot = self.node_mut(n);
            slot.parent = None;
            slot.first_child = None;
            slot.last_child = None;
            slot.prev = None;
            slot.next = None;
            slot.data = NodeData::Text(String::new());
            slot.live = false;
            slot.generation = slot.generation.wrapping_add(1);
            self.free.push(n.0);
        }
        Ok(())
    }

    fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0 as usize]
    }

    /// Stable address of a node's data, used as element identity by selector matching.
    pub(crate) fn identity(&self, id: NodeId) -> &NodeData {
        &self.node(id).data
    }

    fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.0 as usize]
    }

    // ---- creation -------------------------------------------------------

    pub fn create_element(&mut self, name: QualName, attrs: Vec<Attr>) -> NodeId {
        self.alloc(NodeData::Element(ElementData {
            name,
            attrs,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
        }))
    }

    pub fn create_text(&mut self, text: impl Into<String>) -> NodeId {
        self.alloc(NodeData::Text(text.into()))
    }

    pub fn create_comment(&mut self, text: impl Into<String>) -> NodeId {
        self.alloc(NodeData::Comment(text.into()))
    }

    pub fn create_fragment(&mut self) -> NodeId {
        self.alloc(NodeData::DocumentFragment)
    }

    pub fn create_node(&mut self, data: NodeData) -> NodeId {
        self.alloc(data)
    }

    // ---- accessors ------------------------------------------------------

    pub fn data(&self, id: NodeId) -> &NodeData {
        &self.node(id).data
    }

    pub fn data_mut(&mut self, id: NodeId) -> &mut NodeData {
        &mut self.node_mut(id).data
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.node(id).data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        match &mut self.node_mut(id).data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).parent
    }
    pub fn first_child(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).first_child
    }
    pub fn last_child(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).last_child
    }
    pub fn prev_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).prev
    }
    pub fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).next
    }

    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children {
            dom: self,
            next: self.first_child(id),
        }
    }

    /// Pre-order descendants of `root` (excluding `root`), capped at
    /// [`MAX_DESCENDANTS`].
    pub fn descendants(&self, root: NodeId) -> Descendants<'_> {
        self.descendants_capped(root, MAX_DESCENDANTS)
    }

    pub fn descendants_capped(&self, root: NodeId, cap: usize) -> Descendants<'_> {
        Descendants {
            dom: self,
            root,
            next: self.first_child(root),
            remaining: cap,
        }
    }

    /// Ancestors from the parent upward.
    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.parent(id), move |n| self.parent(*n))
    }

    /// Number of ancestors above `id` (document has depth 0).
    pub fn depth(&self, id: NodeId) -> usize {
        self.ancestors(id).count()
    }

    /// True if `ancestor` is `node` or one of its ancestors.
    pub fn is_inclusive_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        ancestor == node || self.ancestors(node).any(|a| a == ancestor)
    }

    // ---- mutation -------------------------------------------------------

    fn can_have_children(&self, id: NodeId) -> bool {
        matches!(
            self.node(id).data,
            NodeData::Document | NodeData::DocumentFragment | NodeData::Element(_)
        )
    }

    fn check_insert(&self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        if !self.is_live(parent) || !self.is_live(child) {
            return Err(DomError::Stale);
        }
        if !self.can_have_children(parent) {
            return Err(DomError::InvalidParent);
        }
        if self.is_inclusive_ancestor(child, parent) {
            return Err(DomError::HierarchyRequest);
        }
        Ok(())
    }

    /// Remove `id` from its parent (no-op if detached). The node stays alive.
    pub fn detach(&mut self, id: NodeId) {
        let Node {
            parent, prev, next, ..
        } = *self.node(id);
        let Some(parent) = parent else { return };
        match prev {
            Some(p) => self.node_mut(p).next = next,
            None => self.node_mut(parent).first_child = next,
        }
        match next {
            Some(n) => self.node_mut(n).prev = prev,
            None => self.node_mut(parent).last_child = prev,
        }
        let n = self.node_mut(id);
        n.parent = None;
        n.prev = None;
        n.next = None;
    }

    /// Append `child` as the last child of `parent`, moving it if attached.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), DomError> {
        self.check_insert(parent, child)?;
        self.detach(child);
        let last = self.node(parent).last_child;
        {
            let c = self.node_mut(child);
            c.parent = Some(parent);
            c.prev = last;
            c.next = None;
        }
        match last {
            Some(l) => self.node_mut(l).next = Some(child),
            None => self.node_mut(parent).first_child = Some(child),
        }
        self.node_mut(parent).last_child = Some(child);
        Ok(())
    }

    /// Insert `child` before `reference` (or append when `None`).
    pub fn insert_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        reference: Option<NodeId>,
    ) -> Result<(), DomError> {
        let Some(reference) = reference else {
            return self.append_child(parent, child);
        };
        self.check_insert(parent, child)?;
        if self.node(reference).parent != Some(parent) {
            return Err(DomError::NotFound);
        }
        if reference == child {
            return Ok(());
        }
        self.detach(child);
        let prev = self.node(reference).prev;
        {
            let c = self.node_mut(child);
            c.parent = Some(parent);
            c.prev = prev;
            c.next = Some(reference);
        }
        self.node_mut(reference).prev = Some(child);
        match prev {
            Some(p) => self.node_mut(p).next = Some(child),
            None => self.node_mut(parent).first_child = Some(child),
        }
        Ok(())
    }

    /// Move all children of `from` to the end of `to`.
    pub fn move_children(&mut self, from: NodeId, to: NodeId) -> Result<(), DomError> {
        if from == to {
            return Ok(());
        }
        let kids: Vec<NodeId> = self.children(from).collect();
        for k in kids {
            self.append_child(to, k)?;
        }
        Ok(())
    }

    // ---- text helpers ---------------------------------------------------

    /// Concatenated text of all text descendants.
    pub fn text_content(&self, id: NodeId) -> String {
        match &self.node(id).data {
            NodeData::Text(t) | NodeData::Comment(t) => return t.clone(),
            _ => {}
        }
        let mut out = String::new();
        for d in self.descendants(id) {
            if let NodeData::Text(t) = &self.node(d).data {
                out.push_str(t);
            }
        }
        out
    }
}

impl NodeRef {
    /// Rebuild a handle from the two numbers handed to a script.
    pub fn from_parts(index: u32, generation: u32) -> Self {
        Self {
            id: NodeId(index),
            generation,
        }
    }

    /// The `(index, generation)` pair that identifies this handle.
    pub fn parts(self) -> (u32, u32) {
        (self.id.0, self.generation)
    }
}

impl Dom {
    /// Create an HTML-namespace element; the tag is lower-cased.
    pub fn create_html_element(&mut self, tag: &str) -> NodeId {
        let name = QualName::new(None, ns!(html), LocalName::from(tag.to_ascii_lowercase()));
        self.create_element(name, Vec::new())
    }

    /// Set (or add) an attribute on an element; `false` if not an element.
    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: &str) -> bool {
        let name = name.to_ascii_lowercase();
        let Some(el) = self.element_mut(id) else {
            return false;
        };
        if let Some(a) = el.attrs.iter_mut().find(|a| *a.name.local == *name) {
            a.value = value.to_owned();
        } else {
            el.attrs.push(Attr {
                name: QualName::new(None, ns!(), LocalName::from(name)),
                value: value.to_owned(),
            });
        }
        true
    }

    /// Remove an attribute; `false` if it was absent or `id` is not an element.
    pub fn remove_attribute(&mut self, id: NodeId, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        let Some(el) = self.element_mut(id) else {
            return false;
        };
        let before = el.attrs.len();
        el.attrs.retain(|a| *a.name.local != *name);
        el.attrs.len() != before
    }

    fn clone_node_data(&mut self, other: &Dom, id: NodeId) -> NodeId {
        let mut data = other.data(id).clone();
        if let NodeData::Element(e) = &mut data {
            e.template_contents = None;
        }
        self.alloc(data)
    }

    /// Deep-copy the subtree rooted at `src` in `other` into this DOM and
    /// return the (detached) copy of its root. Iterative, so depth is safe.
    pub fn import_subtree(&mut self, other: &Dom, src: NodeId) -> NodeId {
        let root = self.clone_node_data(other, src);
        let mut stack = vec![(src, root)];
        while let Some((s, d)) = stack.pop() {
            if let Some(t) = other.element(s).and_then(|e| e.template_contents) {
                let frag = self.create_fragment();
                if let Some(e) = self.element_mut(d) {
                    e.template_contents = Some(frag);
                }
                stack.push((t, frag));
            }
            for c in other.children(s) {
                let nc = self.clone_node_data(other, c);
                // The destination was created from a node that could hold
                // children, so appending to it cannot fail or cycle.
                let _ = self.append_child(d, nc);
                stack.push((c, nc));
            }
        }
        root
    }
}

pub struct Children<'a> {
    dom: &'a Dom,
    next: Option<NodeId>,
}

impl Iterator for Children<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        self.next = self.dom.next_sibling(cur);
        Some(cur)
    }
}

pub struct Descendants<'a> {
    dom: &'a Dom,
    root: NodeId,
    next: Option<NodeId>,
    remaining: usize,
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        if self.remaining == 0 {
            return None;
        }
        let cur = self.next?;
        self.remaining -= 1;
        // Compute the following node in pre-order without recursion.
        self.next = match self.dom.first_child(cur) {
            Some(c) => Some(c),
            None => {
                let mut n = cur;
                loop {
                    if n == self.root {
                        break None;
                    }
                    if let Some(s) = self.dom.next_sibling(n) {
                        break Some(s);
                    }
                    match self.dom.parent(n) {
                        Some(p) => n = p,
                        None => break None,
                    }
                }
            }
        };
        Some(cur)
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use html5ever::{ns, LocalName, QualName};

    use super::*;

    fn div(dom: &mut Dom) -> NodeId {
        dom.create_element(
            QualName::new(None, ns!(html), LocalName::from("div")),
            vec![],
        )
    }

    #[test]
    fn remove_frees_subtree_and_invalidates_refs() {
        let mut dom = Dom::new();
        let root = dom.document();
        let a = div(&mut dom);
        let b = div(&mut dom);
        let t = dom.create_text("hi");
        dom.append_child(root, a).unwrap();
        dom.append_child(a, b).unwrap();
        dom.append_child(b, t).unwrap();
        let (ra, rb, rt) = (
            dom.node_ref(a).unwrap(),
            dom.node_ref(b).unwrap(),
            dom.node_ref(t).unwrap(),
        );
        assert_eq!(dom.live_count(), 4);
        dom.remove(a).unwrap();
        assert_eq!(dom.live_count(), 1);
        assert!(dom.first_child(root).is_none());
        for r in [ra, rb, rt] {
            assert_eq!(dom.resolve(r), None);
        }
    }

    #[test]
    fn slot_reuse_does_not_revive_old_handles() {
        let mut dom = Dom::new();
        let a = div(&mut dom);
        let old = dom.node_ref(a).unwrap();
        dom.remove(a).unwrap();
        let b = div(&mut dom);
        assert_eq!(a, b, "slot should be reused");
        assert_eq!(dom.resolve(old), None);
        assert_eq!(dom.resolve(dom.node_ref(b).unwrap()), Some(b));
        assert_eq!(dom.len(), 2);
    }

    #[test]
    fn operations_on_freed_nodes_fail_cleanly() {
        let mut dom = Dom::new();
        let root = dom.document();
        let a = div(&mut dom);
        dom.remove(a).unwrap();
        assert_eq!(dom.append_child(root, a), Err(DomError::Stale));
        assert_eq!(dom.append_child(a, root), Err(DomError::Stale));
        assert_eq!(dom.remove(a), Err(DomError::Stale));
        assert_eq!(dom.remove(root), Err(DomError::HierarchyRequest));
        assert!(!dom.is_live(NodeId(9999)));
    }

    #[test]
    fn deep_tree_removal_is_iterative() {
        let mut dom = Dom::new();
        let mut parent = dom.document();
        for _ in 0..50_000 {
            let n = div(&mut dom);
            dom.append_child(parent, n).unwrap();
            parent = n;
        }
        let top = dom.first_child(dom.document()).unwrap();
        dom.remove(top).unwrap();
        assert_eq!(dom.live_count(), 1);
    }

    #[test]
    fn removing_template_frees_its_contents() {
        let dom = crate::parse_html("<template><p>x</p></template>");
        let mut dom = dom;
        let before = dom.live_count();
        let tpl = dom
            .descendants(dom.document())
            .find(|n| {
                dom.element(*n)
                    .is_some_and(|e| e.local_name() == "template")
            })
            .unwrap();
        dom.remove(tpl).unwrap();
        assert!(dom.live_count() < before - 1);
    }
}
