//! Arena DOM for 11Browser: tree, HTML parsing, serialization, selectors.

mod extract;
mod parse;
mod select;
mod serialize;
mod tree;

pub use extract::Link;
pub use parse::{parse_html, parse_html_bytes, parse_html_fragment, MAX_PARSE_DEPTH};
pub use select::{Selector, SelectorError};
pub use serialize::{escape_attr, escape_text};
pub use tree::{
    Attr, Children, Descendants, Dom, DomError, ElementData, NodeData, NodeId, NodeRef, Quirks,
    MAX_DESCENDANTS,
};

#[cfg(test)]
mod tests;
