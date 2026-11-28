//! Box layout with Taffy (block, flex and grid) over computed styles.
//!
//! Scope of this slice: element boxes only. Text nodes take no space (inline
//! text arrives with slice 4), and inline-level elements lay out as blocks.
//! Floats, tables, transforms and inset offsets are later slices. Layout never
//! fetches anything.

use std::collections::HashMap;

use eleven_dom::{Dom, NodeData, NodeId};
use taffy::compute_leaf_layout;
use taffy::prelude::*;
use taffy::tree::LayoutInput;

use crate::images::Images;
use crate::style::{
    Align, Clear, ComputedStyle, Display, FlexDirection, FlexWrap, Float, Justify, Position,
    Styles, Track, WhiteSpace,
};
use crate::text::{font_kind, Span, TextEngine, TextRun, MAX_RUN_BYTES};
use crate::values::Length as CssLen;

/// Deepest element nesting laid out; deeper subtrees are left out.
const MAX_DEPTH: usize = 600;

/// A laid-out border box in CSS pixels, relative to the document origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

fn dim(l: CssLen) -> Dimension {
    match l {
        CssLen::Px(v) => length(v),
        CssLen::Percent(v) => percent(v / 100.0),
        CssLen::Auto => auto(),
    }
}

fn lpa(l: CssLen) -> LengthPercentageAuto {
    match l {
        CssLen::Px(v) => length(v),
        CssLen::Percent(v) => percent(v / 100.0),
        CssLen::Auto => auto(),
    }
}

fn lp(l: CssLen) -> LengthPercentage {
    match l {
        CssLen::Px(v) => length(v),
        CssLen::Percent(v) => percent(v / 100.0),
        CssLen::Auto => length(0.0),
    }
}

fn track(t: Track) -> GridTemplateComponent<String> {
    match t {
        Track::Px(v) => length(v),
        Track::Percent(v) => percent(v / 100.0),
        Track::Fr(v) => fr(v),
        Track::Auto => auto(),
    }
}

fn justify(j: Justify) -> JustifyContent {
    match j {
        Justify::Normal => JustifyContent::NORMAL,
        Justify::FlexStart => JustifyContent::FLEX_START,
        Justify::FlexEnd => JustifyContent::FLEX_END,
        Justify::Start => JustifyContent::START,
        Justify::End => JustifyContent::END,
        Justify::Center => JustifyContent::CENTER,
        Justify::SpaceBetween => JustifyContent::SPACE_BETWEEN,
        Justify::SpaceAround => JustifyContent::SPACE_AROUND,
        Justify::SpaceEvenly => JustifyContent::SPACE_EVENLY,
        Justify::Stretch => JustifyContent::STRETCH,
    }
}

fn align(a: Align) -> AlignItems {
    match a {
        Align::Normal => AlignItems::NORMAL,
        Align::FlexStart => AlignItems::FLEX_START,
        Align::FlexEnd => AlignItems::FLEX_END,
        Align::Start => AlignItems::START,
        Align::End => AlignItems::END,
        Align::Center => AlignItems::CENTER,
        Align::Baseline => AlignItems::BASELINE,
        Align::Stretch => AlignItems::STRETCH,
    }
}

fn taffy_style(cs: &ComputedStyle) -> Style {
    let display = match cs.display {
        Display::Flex | Display::InlineFlex => taffy::Display::Flex,
        Display::Grid => taffy::Display::Grid,
        Display::None => taffy::Display::None,
        _ => taffy::Display::Block,
    };
    // A right float is approximated as an out-of-flow box at the right edge
    // of its parent: it does not push later content aside.
    let right_float = cs.float == Float::Right
        && matches!(cs.position, Position::Static | Position::Relative)
        && cs.display != Display::None;
    let border = |i: usize| length::<f32, LengthPercentage>(cs.border_width[i]);
    Style {
        display,
        box_sizing: if cs.border_box {
            BoxSizing::BorderBox
        } else {
            BoxSizing::ContentBox
        },
        float: match cs.float {
            Float::Left => taffy::Float::Left,
            // Taffy 0.16 places right floats on the left; see `right_float` below.
            Float::Right => taffy::Float::None,
            Float::None => taffy::Float::None,
        },
        clear: match cs.clear {
            Clear::Left => taffy::Clear::Left,
            Clear::Right => taffy::Clear::Right,
            Clear::Both => taffy::Clear::Both,
            Clear::None => taffy::Clear::None,
        },
        position: match cs.position {
            Position::Absolute | Position::Fixed => taffy::Position::Absolute,
            _ if right_float => taffy::Position::Absolute,
            _ => taffy::Position::Relative,
        },
        inset: Rect {
            top: lpa(cs.inset[0]),
            right: if right_float && cs.inset[1] == CssLen::Auto {
                length(0.0)
            } else {
                lpa(cs.inset[1])
            },
            bottom: lpa(cs.inset[2]),
            left: lpa(cs.inset[3]),
        },
        size: Size {
            width: dim(cs.width),
            height: dim(cs.height),
        },
        min_size: Size {
            width: lpa(cs.min_width),
            height: lpa(cs.min_height),
        },
        max_size: Size {
            width: lpa(cs.max_width),
            height: lpa(cs.max_height),
        },
        margin: Rect {
            top: lpa(cs.margin[0]),
            right: lpa(cs.margin[1]),
            bottom: lpa(cs.margin[2]),
            left: lpa(cs.margin[3]),
        },
        padding: Rect {
            top: lp(cs.padding[0]),
            right: lp(cs.padding[1]),
            bottom: lp(cs.padding[2]),
            left: lp(cs.padding[3]),
        },
        border: Rect {
            top: border(0),
            right: border(1),
            bottom: border(2),
            left: border(3),
        },
        flex_direction: match cs.flex_direction {
            FlexDirection::Row => taffy::FlexDirection::Row,
            FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
            FlexDirection::Column => taffy::FlexDirection::Column,
            FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
        },
        flex_wrap: match cs.flex_wrap {
            FlexWrap::Nowrap => taffy::FlexWrap::NoWrap,
            FlexWrap::Wrap => taffy::FlexWrap::Wrap,
            FlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
        },
        flex_grow: cs.flex_grow,
        flex_shrink: cs.flex_shrink,
        justify_content: justify(cs.justify_content),
        align_items: align(cs.align_items),
        gap: Size {
            width: lp(cs.column_gap),
            height: lp(cs.row_gap),
        },
        grid_template_columns: cs.grid_columns.iter().copied().map(track).collect(),
        grid_template_rows: cs.grid_rows.iter().copied().map(track).collect(),
        ..Style::default()
    }
}

/// Layout of the document: element boxes plus the text runs inside them.
#[derive(Debug, Default)]
pub struct LayoutTree {
    boxes: HashMap<u32, BoxRect>,
    /// Height of the whole document (the scroll height).
    pub content_height: f32,
    runs: Vec<TextRun>,
    texts: Vec<TextBox>,
}

/// Where one text run was placed; shape it again at `rect.width` to paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextBox {
    pub rect: BoxRect,
    pub run: usize,
    /// The element whose inline content this is.
    pub owner: NodeId,
}

impl LayoutTree {
    pub fn get(&self, id: NodeId) -> Option<BoxRect> {
        self.boxes.get(&id.index()).copied()
    }

    pub fn len(&self) -> usize {
        self.boxes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    pub fn text_boxes(&self) -> &[TextBox] {
        &self.texts
    }

    pub fn run(&self, index: usize) -> Option<&TextRun> {
        self.runs.get(index)
    }
}

/// Most text runs laid out in one document.
const MAX_RUNS: usize = 50_000;

type Tree = TaffyTree<usize>;

struct Builder<'a> {
    images: &'a Images,
    dom: &'a Dom,
    styles: &'a Styles,
    tree: Tree,
    nodes: Vec<(NodeId, taffy::NodeId)>,
    runs: Vec<TextRun>,
    text_nodes: Vec<(taffy::NodeId, usize, NodeId)>,
    /// Table rows and sections with the cells whose union is their box.
    groups: Vec<(NodeId, Vec<taffy::NodeId>)>,
}

/// One inline-level piece found while walking a block's children.
enum Item<'a> {
    Text(&'a str, &'a ComputedStyle),
    Break(&'a ComputedStyle),
    Block(NodeId),
    /// Inline-block and inline-flex boxes: sized by their own content.
    Atomic(NodeId),
}

impl<'a> Builder<'a> {
    fn walk(&self, id: NodeId, parent: &'a ComputedStyle, items: &mut Vec<Item<'a>>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        match self.dom.data(id) {
            NodeData::Text(t) => items.push(Item::Text(t.as_str(), parent)),
            NodeData::Element(e) => {
                let Some(cs) = self.styles.get(id) else {
                    return;
                };
                match cs.display {
                    Display::None => {}
                    _ if cs.float != Float::None => items.push(Item::Block(id)),
                    Display::Inline => {
                        if e.local_name() == "br" {
                            items.push(Item::Break(cs));
                        } else {
                            for c in self.dom.children(id) {
                                self.walk(c, cs, items, depth + 1);
                            }
                        }
                    }
                    Display::InlineBlock | Display::InlineFlex if cs.float == Float::None => {
                        items.push(Item::Atomic(id))
                    }
                    _ => items.push(Item::Block(id)),
                }
            }
            _ => {}
        }
    }

    fn element(&mut self, id: NodeId, depth: usize) -> Option<taffy::NodeId> {
        self.dom.element(id)?;
        let styles = self.styles;
        let cs = styles.get(id)?;
        if cs.display == Display::None || depth > MAX_DEPTH {
            return None;
        }
        if cs.display == Display::Table {
            return self.table(id, cs, depth);
        }
        let replaced = self
            .dom
            .element(id)
            .is_some_and(|e| matches!(e.local_name(), "img" | "svg" | "canvas"));
        let mut items = Vec::new();
        // The content of svg and canvas is drawn into the element's bitmap.
        if !replaced {
            for c in self.dom.children(id) {
                self.walk(c, cs, &mut items, depth);
            }
        }
        let mixed = items.iter().any(|i| matches!(i, Item::Atomic(_)));
        let mut kids = Vec::new();
        let mut pending: Vec<Item> = Vec::new();
        for item in items {
            match item {
                Item::Block(b) | Item::Atomic(b) => {
                    self.flush(&mut pending, id, cs, &mut kids);
                    if let Some(n) = self.element(b, depth + 1) {
                        kids.push(n);
                    }
                }
                other => pending.push(other),
            }
        }
        self.flush(&mut pending, id, cs, &mut kids);
        let mut style = taffy_style(cs);
        let control = self
            .dom
            .element(id)
            .is_some_and(|e| matches!(e.local_name(), "input" | "select" | "button" | "textarea"));
        if control && cs.height == CssLen::Auto && !cs.border_box {
            // Controls have intrinsic content; give them one line of height.
            style.min_size.height = length(15.0);
        }
        if let Some(e) = self
            .dom
            .element(id)
            .filter(|e| matches!(e.local_name(), "img" | "svg" | "canvas"))
        {
            // Size from the CSS px size or attributes, then the decoded image.
            let attr = |k: &str| {
                e.attr(k)
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| *v >= 0.0 && *v <= 32768.0)
            };
            let px = |l: CssLen| match l {
                CssLen::Px(v) => Some(v),
                _ => None,
            };
            let w = px(cs.width).or_else(|| attr("width"));
            let h = px(cs.height).or_else(|| attr("height"));
            // A decoded image fills in what is missing, keeping its aspect ratio.
            let (w, h) = match (w, h, self.images.size(id)) {
                (None, None, Some((iw, ih))) => (Some(iw), Some(ih)),
                (Some(w), None, Some((iw, ih))) if iw > 0.0 => (Some(w), Some(w * ih / iw)),
                (None, Some(h), Some((iw, ih))) if ih > 0.0 => (Some(h * iw / ih), Some(h)),
                other => (other.0, other.1),
            };
            if cs.width == CssLen::Auto {
                if let Some(w) = w {
                    style.size.width = length(w);
                }
            }
            if cs.height == CssLen::Auto {
                if let Some(h) = h {
                    style.size.height = length(h);
                }
            }
        }
        if mixed && style.display == taffy::Display::Block {
            // Approximation of line boxes: pieces flow in a wrapping row.
            style.display = taffy::Display::Flex;
            style.flex_wrap = taffy::FlexWrap::Wrap;
            style.align_items = AlignItems::FLEX_START;
            style.align_content = AlignContent::FLEX_START;
        }
        let node = self.tree.new_with_children(style, &kids).ok()?;
        self.nodes.push((id, node));
        Some(node)
    }

    /// Turn the pending inline items into one anonymous text leaf.
    fn flush(
        &mut self,
        pending: &mut Vec<Item>,
        owner: NodeId,
        cs: &ComputedStyle,
        kids: &mut Vec<taffy::NodeId>,
    ) {
        let items = std::mem::take(pending);
        if items.is_empty() || self.runs.len() >= MAX_RUNS {
            return;
        }
        let Some(run) = build_run(&items, cs) else {
            return;
        };
        let idx = self.runs.len();
        if let Ok(leaf) = self.tree.new_leaf_with_context(Style::default(), idx) {
            self.runs.push(run);
            self.text_nodes.push((leaf, idx, owner));
            kids.push(leaf);
        }
    }
}

/// Cell of a table grid: the DOM cell, its first row and column, and spans.
struct Cell {
    id: NodeId,
    row: u16,
    col: u16,
    rowspan: u16,
    colspan: u16,
}

/// Most rows, columns and span a table honours; beyond it cells are dropped.
const MAX_TABLE_DIM: usize = 1000;

impl Builder<'_> {
    /// A table becomes a Taffy grid. Cells are placed by row and column
    /// (with spans); row and section boxes are the union of their cells.
    fn table(&mut self, id: NodeId, cs: &ComputedStyle, depth: usize) -> Option<taffy::NodeId> {
        let span_attr = |n: NodeId, k: &str| -> u16 {
            self.dom
                .element(n)
                .and_then(|e| e.attr(k))
                .and_then(|v| v.trim().parse::<u16>().ok())
                .map_or(1, |v| v.clamp(1, 1000))
        };
        let is_row = |n: NodeId| {
            self.styles
                .get(n)
                .is_some_and(|s| s.display == Display::TableRow)
        };
        let is_cell = |n: NodeId| {
            self.styles
                .get(n)
                .is_some_and(|s| s.display == Display::TableCell)
        };
        let is_group = |n: NodeId| {
            self.styles
                .get(n)
                .is_some_and(|s| s.display == Display::TableRowGroup)
        };
        // (section or none, row element)
        let mut rows: Vec<(Option<NodeId>, NodeId)> = Vec::new();
        for c in self.dom.children(id) {
            if is_row(c) {
                rows.push((None, c));
            } else if is_group(c) {
                for r in self.dom.children(c).filter(|r| is_row(*r)) {
                    rows.push((Some(c), r));
                }
            }
        }
        let mut occupied: std::collections::HashSet<(usize, usize)> =
            std::collections::HashSet::new();
        let mut cells: Vec<Cell> = Vec::new();
        let mut cols = 0usize;
        for (ri, (_, row)) in rows.iter().enumerate().take(MAX_TABLE_DIM) {
            let mut ci = 0usize;
            for cell in self.dom.children(*row).filter(|c| is_cell(*c)) {
                while occupied.contains(&(ri, ci)) {
                    ci += 1;
                }
                let (cspan, rspan) = (span_attr(cell, "colspan"), span_attr(cell, "rowspan"));
                if ci + usize::from(cspan) > MAX_TABLE_DIM {
                    break;
                }
                for dr in 0..usize::from(rspan) {
                    for dc in 0..usize::from(cspan) {
                        occupied.insert((ri + dr, ci + dc));
                    }
                }
                cells.push(Cell {
                    id: cell,
                    row: ri as u16,
                    col: ci as u16,
                    rowspan: rspan,
                    colspan: cspan,
                });
                cols = cols.max(ci + usize::from(cspan));
                ci += usize::from(cspan);
            }
        }
        let mut cell_nodes: HashMap<u32, taffy::NodeId> = HashMap::new();
        let mut kids = Vec::new();
        for c in &cells {
            let Some(n) = self.element(c.id, depth + 1) else {
                continue;
            };
            if let Ok(mut st) = self.tree.style(n).cloned() {
                st.grid_row = taffy::Line {
                    start: line(i16::try_from(c.row + 1).unwrap_or(1)),
                    end: span(c.rowspan),
                };
                st.grid_column = taffy::Line {
                    start: line(i16::try_from(c.col + 1).unwrap_or(1)),
                    end: span(c.colspan),
                };
                let _ = self.tree.set_style(n, st);
            }
            cell_nodes.insert(c.id.index(), n);
            kids.push(n);
        }
        let mut style = taffy_style(cs);
        style.display = taffy::Display::Grid;
        style.grid_template_columns = (0..cols.max(1)).map(|_| auto()).collect();
        style.gap = Size {
            width: length(cs.border_spacing[0]),
            height: length(cs.border_spacing[1]),
        };
        let node = self.tree.new_with_children(style, &kids).ok()?;
        self.nodes.push((id, node));
        // Row and section boxes: the union of their cells.
        let mut groups: HashMap<u32, (NodeId, Vec<taffy::NodeId>)> = HashMap::new();
        for c in &cells {
            let Some(&n) = cell_nodes.get(&c.id.index()) else {
                continue;
            };
            if let Some((section, row)) = rows.get(usize::from(c.row)) {
                groups
                    .entry(row.index())
                    .or_insert((*row, Vec::new()))
                    .1
                    .push(n);
                if let Some(s) = section {
                    groups
                        .entry(s.index())
                        .or_insert((*s, Vec::new()))
                        .1
                        .push(n);
                }
            }
        }
        self.groups.extend(groups.into_values());
        Some(node)
    }
}

fn span_of(text: String, s: &ComputedStyle) -> Span {
    Span {
        text,
        size: s.font_size,
        line_height: s.line_height_px(),
        weight: s.font_weight,
        italic: s.italic,
        font: font_kind(&s.font_family),
        color: s.color,
    }
}

/// Collapse white space as CSS `white-space` asks and build the run.
fn build_run(items: &[Item], cs: &ComputedStyle) -> Option<TextRun> {
    let mut spans: Vec<Span> = Vec::new();
    let mut prev_space = true;
    let mut bytes = 0usize;
    let mut meaningful = false;
    for item in items {
        match item {
            Item::Break(s) => {
                if let Some(last) = spans.last_mut() {
                    if last.text.ends_with(' ') {
                        last.text.pop();
                    }
                }
                spans.push(span_of("\n".to_owned(), s));
                prev_space = true;
                meaningful = true;
            }
            Item::Text(t, s) => {
                let collapse = matches!(
                    s.white_space,
                    WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
                );
                let mut out = String::new();
                for ch in t.chars() {
                    if bytes + out.len() >= MAX_RUN_BYTES {
                        break;
                    }
                    if !collapse {
                        out.push(ch);
                        prev_space = false;
                    } else if ch == '\n' && s.white_space == WhiteSpace::PreLine {
                        out.push('\n');
                        prev_space = true;
                    } else if ch.is_ascii_whitespace() {
                        if !prev_space {
                            out.push(' ');
                            prev_space = true;
                        }
                    } else {
                        out.push(ch);
                        prev_space = false;
                    }
                }
                if out.is_empty() {
                    continue;
                }
                if !collapse || out.chars().any(|c| !c.is_ascii_whitespace()) {
                    meaningful = true;
                }
                bytes += out.len();
                spans.push(span_of(out, s));
            }
            Item::Block(_) | Item::Atomic(_) => {}
        }
    }
    if !meaningful {
        return None;
    }
    if let Some(last) = spans.last_mut() {
        if last.text.ends_with(' ') && prev_space {
            last.text.pop();
        }
    }
    spans.retain(|s| !s.text.is_empty());
    Some(TextRun {
        spans,
        base_size: cs.font_size,
        base_line_height: cs.line_height_px(),
        align: cs.text_align,
        nowrap: cs.white_space == WhiteSpace::Nowrap || cs.white_space == WhiteSpace::Pre,
    })
}

/// Lay out the document for a viewport of the given width. The page is as
/// tall as its content; `content_height` reports it.
pub fn layout_document(dom: &Dom, styles: &Styles, viewport_width: f32) -> LayoutTree {
    layout_document_with(dom, styles, viewport_width, &mut TextEngine::new())
}

/// Like [`layout_document`], sharing a text engine (font loading is the slow part).
pub fn layout_document_with(
    dom: &Dom,
    styles: &Styles,
    viewport_width: f32,
    engine: &mut TextEngine,
) -> LayoutTree {
    layout_document_images(dom, styles, viewport_width, engine, &Images::default())
}

/// Like [`layout_document_with`], with decoded images giving `<img>` its intrinsic size.
pub fn layout_document_images(
    dom: &Dom,
    styles: &Styles,
    viewport_width: f32,
    engine: &mut TextEngine,
    images: &Images,
) -> LayoutTree {
    let mut b = Builder {
        dom,
        styles,
        images,
        tree: {
            let mut t = TaffyTree::new();
            t.disable_rounding();
            t
        },
        nodes: Vec::new(),
        runs: Vec::new(),
        text_nodes: Vec::new(),
        groups: Vec::new(),
    };
    let mut top = Vec::new();
    for child in dom.children(dom.document()) {
        if let Some(n) = b.element(child, 0) {
            top.push(n);
        }
    }
    let root_style = Style {
        display: taffy::Display::Block,
        size: Size {
            width: length(viewport_width),
            height: auto(),
        },
        ..Style::default()
    };
    let mut out = LayoutTree::default();
    let Ok(root) = b.tree.new_with_children(root_style, &top) else {
        return out;
    };
    let space = Size {
        width: AvailableSpace::Definite(viewport_width),
        height: AvailableSpace::MaxContent,
    };
    let runs = std::mem::take(&mut b.runs);
    let measured = b.tree.compute_layout_with_measure(
        root,
        space,
        |inputs: LayoutInput, _node, ctx: Option<&mut usize>, style: &Style| {
            compute_leaf_layout(
                inputs,
                style,
                |_, v| v,
                |known, avail| {
                    let Some(run) = ctx.and_then(|i| runs.get(*i)) else {
                        return Size::ZERO;
                    };
                    let width = known.width.or(match avail.width {
                        AvailableSpace::Definite(w) => Some(w),
                        AvailableSpace::MinContent => Some(0.0),
                        AvailableSpace::MaxContent => None,
                    });
                    let (w, h) = engine.measure(run, width);
                    Size {
                        width: known.width.unwrap_or(w.ceil()),
                        height: known.height.unwrap_or(h),
                    }
                },
            )
        },
    );
    if measured.is_err() {
        return out;
    }
    let tree = &b.tree;
    if let Ok(l) = tree.layout(root) {
        out.content_height = l.size.height;
    }
    // Taffy locations are relative to the parent; accumulate to absolute.
    let mut abs: HashMap<taffy::NodeId, (f32, f32)> = HashMap::new();
    abs.insert(root, (0.0, 0.0));
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let (ox, oy) = abs.get(&n).copied().unwrap_or((0.0, 0.0));
        for &c in tree.children(n).unwrap_or_default().iter() {
            if let Ok(l) = tree.layout(c) {
                abs.insert(c, (ox + l.location.x, oy + l.location.y));
                stack.push(c);
            }
        }
    }
    let rect_of = |t: taffy::NodeId| -> Option<BoxRect> {
        let l = tree.layout(t).ok()?;
        let &(x, y) = abs.get(&t)?;
        Some(BoxRect {
            x,
            y,
            width: l.size.width,
            height: l.size.height,
        })
    };
    for &(dom_id, t) in &b.nodes {
        if let Some(r) = rect_of(t) {
            out.boxes.insert(dom_id.index(), r);
        }
    }
    for (dom_id, cells) in &b.groups {
        let rects: Vec<BoxRect> = cells.iter().filter_map(|&c| rect_of(c)).collect();
        let Some(first) = rects.first() else { continue };
        let (mut l, mut t, mut r, mut bt) = (
            first.x,
            first.y,
            first.x + first.width,
            first.y + first.height,
        );
        for q in &rects {
            l = l.min(q.x);
            t = t.min(q.y);
            r = r.max(q.x + q.width);
            bt = bt.max(q.y + q.height);
        }
        out.boxes.insert(
            dom_id.index(),
            BoxRect {
                x: l,
                y: t,
                width: r - l,
                height: bt - t,
            },
        );
    }
    for &(t, run, owner) in &b.text_nodes {
        if let Some(rect) = rect_of(t) {
            out.texts.push(TextBox { rect, run, owner });
        }
    }
    out.runs = runs;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::compute_styles;
    use eleven_dom::parse_html;

    fn rect(html: &str, sel: &str, w: f32) -> Option<BoxRect> {
        let dom = parse_html(html);
        let styles = compute_styles(&dom, &[]);
        let tree = layout_document(&dom, &styles, w);
        let id = dom.query_selector(dom.document(), sel).ok()??;
        tree.get(id)
    }

    #[test]
    fn nested_boxes_get_absolute_positions() {
        let h = "<style>body{margin:0}#o{padding:10px;border:3px solid #000}#i{margin-left:7px;width:20px;height:5px}</style><div id=o><div id=i></div></div>";
        let r = rect(h, "#i", 300.0).unwrap();
        assert_eq!((r.x, r.y, r.width, r.height), (20.0, 13.0, 20.0, 5.0));
        let o = rect(h, "#o", 300.0).unwrap();
        assert_eq!((o.width, o.height), (300.0, 31.0));
    }

    #[test]
    fn floats_sit_side_by_side_and_images_use_attributes() {
        let h = "<style>body{margin:0}#w{width:400px}.f{float:left;width:100px;height:20px}#r{float:right;width:50px;height:20px}</style>\
<div id=w><div class=f id=a></div><div class=f id=b></div><div id=r></div><img id=i width=30 height=12></div>";
        let a = rect(h, "#a", 400.0).unwrap();
        let b = rect(h, "#b", 400.0).unwrap();
        assert_eq!((a.x, a.y, b.x, b.y), (0.0, 0.0, 100.0, 0.0));
        let r = rect(h, "#r", 400.0).unwrap();
        assert_eq!((r.x, r.width), (350.0, 50.0));
        let i = rect(h, "#i", 400.0).unwrap();
        assert_eq!((i.width, i.height), (30.0, 12.0));
    }

    #[test]
    fn tables_place_cells_in_rows_with_spans() {
        let h = "<style>body{margin:0}table{width:300px;border-spacing:0}td{height:10px;padding:0}</style>\
<table><tr id=r1><td id=a>x</td><td id=b>y</td><td id=c>z</td></tr>\
<tr id=r2><td id=d colspan=2>w</td><td id=e rowspan=1>v</td></tr></table>";
        let a = rect(h, "#a", 400.0).unwrap();
        let c = rect(h, "#c", 400.0).unwrap();
        let d = rect(h, "#d", 400.0).unwrap();
        let e = rect(h, "#e", 400.0).unwrap();
        assert_eq!(a.y, 0.0);
        assert!(c.x > a.x);
        assert_eq!(d.y, 10.0_f32.max(d.y));
        assert!(d.y >= a.y + 10.0);
        assert!(d.width > a.width);
        assert_eq!(e.x, c.x);
        let r2 = rect(h, "#r2", 400.0).unwrap();
        assert_eq!((r2.x, r2.y), (d.x, d.y));
        assert_eq!(r2.width, 300.0);
    }

    #[test]
    fn insets_shift_relative_and_place_absolute_boxes() {
        let h =
            "<style>body{margin:0}#c{position:relative;width:200px;height:100px;margin-left:30px}\
#rel{position:relative;left:10px;top:5px;width:20px;height:10px}\
#abs{position:absolute;right:0;bottom:0;width:40px;height:20px}</style>\
<div id=c><div id=rel></div><div id=abs></div></div>";
        let rel = rect(h, "#rel", 400.0).unwrap();
        assert_eq!((rel.x, rel.y), (40.0, 5.0));
        let abs = rect(h, "#abs", 400.0).unwrap();
        assert_eq!(
            (abs.x, abs.y, abs.width, abs.height),
            (190.0, 80.0, 40.0, 20.0)
        );
    }

    #[test]
    fn display_none_subtrees_have_no_boxes_and_wrap_works() {
        let h = "<style>body{margin:0}#n{display:none}#w{display:flex;flex-wrap:wrap;width:100px}#w div{width:60px;height:10px}</style><div id=n><p id=x></p></div><div id=w><div id=a></div><div id=b></div></div>";
        assert!(rect(h, "#n", 200.0).is_none());
        assert!(rect(h, "#x", 200.0).is_none());
        assert_eq!(rect(h, "#b", 200.0).unwrap().y, 10.0);
    }

    #[test]
    fn deep_nesting_and_empty_documents_do_not_panic() {
        let deep = "<div>".repeat(400) + &"</div>".repeat(400);
        let dom = parse_html(&deep);
        let styles = compute_styles(&dom, &[]);
        assert!(!layout_document(&dom, &styles, 100.0).is_empty());
        let dom = parse_html("");
        let styles = compute_styles(&dom, &[]);
        let _ = layout_document(&dom, &styles, 100.0);
    }

    #[test]
    fn grid_and_flex_properties_parse() {
        let dom = parse_html("<style>#g{display:grid;grid-template-columns:repeat(2, 1fr) 10px;gap:4px 8px}#f{flex:2;justify-content:center;align-items:flex-end}#bad{grid-template-columns:minmax(1px,2px)}</style><div id=g></div><div id=f></div><div id=bad></div>");
        let styles = compute_styles(&dom, &[]);
        let get = |s: &str| {
            styles
                .get(dom.query_selector(dom.document(), s).unwrap().unwrap())
                .unwrap()
                .clone()
        };
        assert_eq!(
            get("#g").value_of("grid-template-columns").unwrap(),
            "1fr 1fr 10px"
        );
        assert_eq!(get("#g").value_of("column-gap").unwrap(), "8px");
        assert_eq!(get("#f").value_of("flex-grow").unwrap(), "2");
        assert_eq!(get("#f").value_of("justify-content").unwrap(), "center");
        assert_eq!(
            get("#bad").value_of("grid-template-columns").unwrap(),
            "none"
        );
    }

    #[test]
    fn text_sets_block_height_wraps_and_breaks() {
        let css = "<style>body{margin:0}p{margin:0}</style>";
        let one = rect(
            &format!(r#"{css}<p id=p style="font-size:20px;line-height:30px">hi</p>"#),
            "#p",
            300.0,
        )
        .unwrap();
        assert_eq!(one.height, 30.0);
        let wrapped = rect(
            &format!(r#"{css}<p id=p style="font-size:20px;line-height:30px;width:100px">aaaa bbbb cccc dddd eeee ffff</p>"#),
            "#p",
            300.0,
        )
        .unwrap();
        assert!(
            wrapped.height >= 90.0 && wrapped.height % 30.0 == 0.0,
            "{}",
            wrapped.height
        );
        let nowrap = rect(
            &format!(r#"{css}<p id=p style="font-size:20px;line-height:30px;width:50px;white-space:nowrap">aaaa bbbb cccc</p>"#),
            "#p",
            300.0,
        )
        .unwrap();
        assert_eq!(nowrap.height, 30.0);
        let br = rect(
            &format!(r#"{css}<p id=p style="line-height:10px">a<br>b<br>c</p>"#),
            "#p",
            300.0,
        )
        .unwrap();
        assert_eq!(br.height, 30.0);
        let pre = rect(
            &format!(
                r#"{css}<pre id=p style="line-height:10px;margin:0">a

  b</pre>"#
            ),
            "#p",
            300.0,
        )
        .unwrap();
        assert_eq!(pre.height, 30.0);
        let empty = rect(&format!(r#"{css}<p id=p>   </p>"#), "#p", 300.0).unwrap();
        assert_eq!(empty.height, 0.0);
    }

    #[test]
    fn inline_elements_share_a_line_and_mixed_content_makes_anonymous_blocks() {
        let css = "<style>body{margin:0}p,div{margin:0;line-height:10px}</style>";
        let h =
            format!(r#"{css}<div id=d>one <b>two</b> <i>three</i><p id=p>block</p>after</div>"#);
        let d = rect(&h, "#d", 400.0).unwrap();
        assert_eq!(d.height, 30.0); // line, block, line
        let p = rect(&h, "#p", 400.0).unwrap();
        assert_eq!(p.y, 10.0);
        assert!(rect(&h, "b", 400.0).is_none()); // inline elements have no box yet
    }

    #[test]
    fn text_boxes_are_reported_for_painting() {
        let dom = parse_html(
            r#"<style>body{margin:0}</style><p style="margin:0">hello <em>there</em></p>"#,
        );
        let styles = compute_styles(&dom, &[]);
        let tree = layout_document(&dom, &styles, 200.0);
        assert_eq!(tree.text_boxes().len(), 1);
        let run = tree.run(tree.text_boxes()[0].run).unwrap();
        assert_eq!(run.spans.len(), 2);
        assert!(run.spans[1].italic);
    }
}
