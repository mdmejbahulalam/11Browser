//! CSS selector matching (`querySelector`, `matches`, `closest`) on the arena DOM.

use std::borrow::Borrow;
use std::fmt;

use cssparser::{serialize_identifier, serialize_string, Parser as CssParser, ToCss};
use html5ever::ns;
use precomputed_hash::PrecomputedHash;
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
    SelectorCaches,
};
use selectors::matching::{matches_selector_list, ElementSelectorFlags};
use selectors::parser::{ParseRelative, SelectorImpl, SelectorList, SelectorParseErrorKind};
use selectors::{Element, OpaqueElement};

use crate::tree::{Dom, NodeData, NodeId, Quirks};

/// String type used for every selector component.
#[derive(Clone, Eq, PartialEq, Default, Debug)]
pub struct Atom(String);

impl From<&str> for Atom {
    fn from(s: &str) -> Self {
        Atom(s.to_owned())
    }
}

impl Borrow<str> for Atom {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Atom {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PrecomputedHash for Atom {
    fn precomputed_hash(&self) -> u32 {
        // FNV-1a
        let mut h: u32 = 0x811c_9dc5;
        for b in self.0.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        h
    }
}

impl ToCss for Atom {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        serialize_identifier(&self.0, dest)
    }
}

/// Attribute values serialize as quoted strings.
#[derive(Clone, Eq, PartialEq, Default, Debug)]
pub struct AttrVal(String);

impl From<&str> for AttrVal {
    fn from(s: &str) -> Self {
        AttrVal(s.to_owned())
    }
}
impl AsRef<str> for AttrVal {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
impl ToCss for AttrVal {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        serialize_string(&self.0, dest)
    }
}

/// No non-tree-structural pseudo-classes (`:hover`, `:checked`, ...) yet.
#[derive(Clone, Eq, PartialEq, Debug)]
pub enum NonTs {}

impl ToCss for NonTs {
    fn to_css<W: fmt::Write>(&self, _: &mut W) -> fmt::Result {
        match *self {}
    }
}

impl selectors::parser::NonTSPseudoClass for NonTs {
    fn is_active_or_hover(&self) -> bool {
        match *self {}
    }
    fn is_user_action_state(&self) -> bool {
        match *self {}
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum PseudoEl {}

impl ToCss for PseudoEl {
    fn to_css<W: fmt::Write>(&self, _: &mut W) -> fmt::Result {
        match *self {}
    }
}

impl selectors::parser::PseudoElement for PseudoEl {}

#[derive(Clone, Debug)]
pub struct Impl;

impl SelectorImpl for Impl {
    type ExtraMatchingData<'a> = ();
    type AttrValue = AttrVal;
    type Identifier = Atom;
    type LocalName = Atom;
    type NamespaceUrl = Atom;
    type NamespacePrefix = Atom;
    type BorrowedNamespaceUrl = str;
    type BorrowedLocalName = str;
    type NonTSPseudoClass = NonTs;
    type PseudoElement = PseudoEl;
}

struct SelParser;

impl<'i> selectors::parser::Parser<'i> for SelParser {
    type Impl = Impl;
    type Error = SelectorParseErrorKind;

    fn parse_is_and_where(&self) -> bool {
        true
    }
    fn parse_has(&self) -> bool {
        true
    }
    fn parse_nth_child_of(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid selector `{selector}`: {reason}")]
pub struct SelectorError {
    pub selector: String,
    pub reason: String,
}

/// A parsed selector list.
pub struct Selector(SelectorList<Impl>);

impl Selector {
    pub fn parse(s: &str) -> Result<Self, SelectorError> {
        let mut parser = CssParser::new(s);
        parser
            .parse_entirely(|p| SelectorList::parse(&SelParser, p, ParseRelative::No))
            .map(Selector)
            .map_err(|e| SelectorError {
                selector: s.to_owned(),
                reason: format!("{:?}", e.kind),
            })
    }

    /// Highest specificity among the selectors of the list, packed as
    /// `ids << 20 | classes << 10 | types` (so plain `u32` comparison works).
    pub fn specificity(&self) -> u32 {
        self.0
            .slice()
            .iter()
            .map(|s| s.specificity())
            .max()
            .unwrap_or(0)
    }

    /// Does the element `id` match this selector?
    pub fn matches(&self, dom: &Dom, id: NodeId) -> bool {
        if dom.element(id).is_none() {
            return false;
        }
        let mut caches = SelectorCaches::default();
        let quirks = match dom.quirks {
            Quirks::Quirks => QuirksMode::Quirks,
            Quirks::LimitedQuirks => QuirksMode::LimitedQuirks,
            Quirks::NoQuirks => QuirksMode::NoQuirks,
        };
        let mut ctx = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            quirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        matches_selector_list(&self.0, El { dom, id }, &mut ctx)
    }
}

#[derive(Clone, Copy)]
struct El<'a> {
    dom: &'a Dom,
    id: NodeId,
}

impl fmt::Debug for El<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "El({})", self.id.index())
    }
}

impl<'a> El<'a> {
    fn at(&self, id: NodeId) -> El<'a> {
        El { dom: self.dom, id }
    }
    fn is_el(&self, id: NodeId) -> bool {
        self.dom.element(id).is_some()
    }
    fn data(&self) -> &'a crate::tree::ElementData {
        // Only constructed for element nodes.
        match self.dom.data(self.id) {
            NodeData::Element(e) => e,
            _ => unreachable!("selector element is always an element node"),
        }
    }
}

impl Element for El<'_> {
    type Impl = Impl;

    fn opaque(&self) -> OpaqueElement {
        OpaqueElement::new(self.dom.identity(self.id))
    }
    fn parent_element(&self) -> Option<Self> {
        self.dom
            .parent(self.id)
            .filter(|p| self.is_el(*p))
            .map(|p| self.at(p))
    }
    fn parent_node_is_shadow_root(&self) -> bool {
        false
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }
    fn is_pseudo_element(&self) -> bool {
        false
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        let mut cur = self.dom.prev_sibling(self.id);
        while let Some(n) = cur {
            if self.is_el(n) {
                return Some(self.at(n));
            }
            cur = self.dom.prev_sibling(n);
        }
        None
    }
    fn next_sibling_element(&self) -> Option<Self> {
        let mut cur = self.dom.next_sibling(self.id);
        while let Some(n) = cur {
            if self.is_el(n) {
                return Some(self.at(n));
            }
            cur = self.dom.next_sibling(n);
        }
        None
    }
    fn first_element_child(&self) -> Option<Self> {
        self.dom
            .children(self.id)
            .find(|c| self.is_el(*c))
            .map(|c| self.at(c))
    }
    fn is_html_element_in_html_document(&self) -> bool {
        self.data().name.ns == ns!(html)
    }
    fn has_local_name(&self, local_name: &str) -> bool {
        &*self.data().name.local == local_name
    }
    fn has_namespace(&self, ns: &str) -> bool {
        &*self.data().name.ns == ns
    }
    fn is_same_type(&self, other: &Self) -> bool {
        let (a, b) = (self.data(), other.data());
        a.name.local == b.name.local && a.name.ns == b.name.ns
    }
    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&Atom>,
        local_name: &Atom,
        operation: &AttrSelectorOperation<&AttrVal>,
    ) -> bool {
        self.data().attrs.iter().any(|a| {
            let ns_ok = match ns {
                NamespaceConstraint::Any => true,
                NamespaceConstraint::Specific(n) => &*a.name.ns == n.0.as_str(),
            };
            ns_ok
                && str::eq_ignore_ascii_case(&a.name.local, &local_name.0)
                && operation.eval_str(&a.value)
        })
    }
    fn match_non_ts_pseudo_class(&self, pc: &NonTs, _: &mut MatchingContext<Impl>) -> bool {
        match *pc {}
    }
    fn match_pseudo_element(&self, pe: &PseudoEl, _: &mut MatchingContext<Impl>) -> bool {
        match *pe {}
    }
    fn apply_selector_flags(&self, _: ElementSelectorFlags) {}
    fn is_link(&self) -> bool {
        let d = self.data();
        matches!(d.local_name(), "a" | "area" | "link") && d.attr("href").is_some()
    }
    fn is_html_slot_element(&self) -> bool {
        false
    }
    fn has_id(&self, id: &Atom, cs: CaseSensitivity) -> bool {
        self.data()
            .attr("id")
            .is_some_and(|v| cs.eq(v.as_bytes(), id.0.as_bytes()))
    }
    fn has_class(&self, name: &Atom, cs: CaseSensitivity) -> bool {
        self.data().attr("class").is_some_and(|v| {
            v.split_ascii_whitespace()
                .any(|c| cs.eq(c.as_bytes(), name.0.as_bytes()))
        })
    }
    fn has_custom_state(&self, _: &Atom) -> bool {
        false
    }
    fn imported_part(&self, _: &Atom) -> Option<Atom> {
        None
    }
    fn is_part(&self, _: &Atom) -> bool {
        false
    }
    fn is_empty(&self) -> bool {
        self.dom.children(self.id).all(|c| match self.dom.data(c) {
            NodeData::Element(_) => false,
            NodeData::Text(t) => t.is_empty(),
            _ => true,
        })
    }
    fn is_root(&self) -> bool {
        self.dom.parent(self.id) == Some(self.dom.document())
    }
    fn add_element_unique_hashes(&self, _: &mut BloomFilter) -> bool {
        false
    }
}

impl Dom {
    /// First descendant element of `root` matching `selector`.
    pub fn query_selector(
        &self,
        root: NodeId,
        selector: &str,
    ) -> Result<Option<NodeId>, SelectorError> {
        let sel = Selector::parse(selector)?;
        Ok(self.descendants(root).find(|n| sel.matches(self, *n)))
    }

    /// All descendant elements of `root` matching `selector`, in document order.
    pub fn query_selector_all(
        &self,
        root: NodeId,
        selector: &str,
    ) -> Result<Vec<NodeId>, SelectorError> {
        let sel = Selector::parse(selector)?;
        Ok(self
            .descendants(root)
            .filter(|n| sel.matches(self, *n))
            .collect())
    }

    /// Does element `id` match `selector`?
    pub fn matches(&self, id: NodeId, selector: &str) -> Result<bool, SelectorError> {
        Ok(Selector::parse(selector)?.matches(self, id))
    }

    /// Nearest inclusive ancestor of `id` matching `selector`.
    pub fn closest(&self, id: NodeId, selector: &str) -> Result<Option<NodeId>, SelectorError> {
        let sel = Selector::parse(selector)?;
        Ok(std::iter::once(id)
            .chain(self.ancestors(id))
            .find(|n| sel.matches(self, *n)))
    }
}
