//! Cascade and computed style.
//!
//! Sources, lowest to highest: user-agent sheet, author sheets (`<style>`
//! elements in document order, then extra sheets the host passes in), the
//! `style` attribute; `!important` reverses that. Within a level the higher
//! specificity wins, then the later rule. Only the properties in
//! [`PROPERTIES`] are computed; others are ignored. Not supported: `@media`
//! and other at-rules, `var()`/custom properties, `calc()`, pseudo-classes
//! like `:hover` and pseudo-elements (rules using them are dropped).

use std::collections::HashMap;
use std::rc::Rc;

use eleven_dom::{Dom, NodeId, Selector};

use crate::css::{parse_declarations, parse_stylesheet, split_selectors, split_values, Decl};
use crate::values::{num, parse_color, parse_length, Length, RawLen, Rgba};

/// Most elements styled in one document.
pub const MAX_ELEMENTS: usize = 200_000;

macro_rules! keyword_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident = $kw:literal),+ $(,)? } default $def:ident) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($var),+ }
        impl $name {
            pub fn css(self) -> &'static str {
                match self { $(Self::$var => $kw),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($kw => Some(Self::$var),)+ _ => None }
            }
        }
        impl Default for $name {
            fn default() -> Self { Self::$def }
        }
    };
}

keyword_enum!(Display {
    None = "none", Block = "block", Inline = "inline", InlineBlock = "inline-block",
    Flex = "flex", InlineFlex = "inline-flex", Grid = "grid", ListItem = "list-item",
    Table = "table", TableRowGroup = "table-row-group", TableRow = "table-row",
    TableCell = "table-cell",
} default Inline);
keyword_enum!(Position {
    Static = "static", Relative = "relative", Absolute = "absolute", Fixed = "fixed",
    Sticky = "sticky",
} default Static);
keyword_enum!(Clear { None = "none", Left = "left", Right = "right", Both = "both" } default None);
keyword_enum!(Float { None = "none", Left = "left", Right = "right" } default None);
keyword_enum!(Visibility { Visible = "visible", Hidden = "hidden", Collapse = "collapse" } default Visible);
keyword_enum!(TextAlign {
    Start = "start", End = "end", Left = "left", Right = "right", Center = "center",
    Justify = "justify",
} default Start);
keyword_enum!(WhiteSpace {
    Normal = "normal", Nowrap = "nowrap", Pre = "pre", PreWrap = "pre-wrap",
    PreLine = "pre-line",
} default Normal);
keyword_enum!(BorderStyle {
    None = "none", Hidden = "hidden", Dotted = "dotted", Dashed = "dashed", Solid = "solid",
    Double = "double", Groove = "groove", Ridge = "ridge", Inset = "inset", Outset = "outset",
} default None);

keyword_enum!(FlexDirection {
    Row = "row", RowReverse = "row-reverse", Column = "column", ColumnReverse = "column-reverse",
} default Row);
keyword_enum!(FlexWrap { Nowrap = "nowrap", Wrap = "wrap", WrapReverse = "wrap-reverse" } default Nowrap);
keyword_enum!(Justify {
    Normal = "normal", FlexStart = "flex-start", FlexEnd = "flex-end", Start = "start",
    End = "end", Center = "center", SpaceBetween = "space-between",
    SpaceAround = "space-around", SpaceEvenly = "space-evenly", Stretch = "stretch",
} default Normal);
keyword_enum!(Align {
    Normal = "normal", FlexStart = "flex-start", FlexEnd = "flex-end", Start = "start",
    End = "end", Center = "center", Baseline = "baseline", Stretch = "stretch",
} default Normal);

/// One grid track size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    Px(f32),
    Percent(f32),
    Fr(f32),
    Auto,
}

impl Track {
    fn css(self) -> String {
        match self {
            Track::Px(v) => format!("{}px", num(v)),
            Track::Percent(v) => format!("{}%", num(v)),
            Track::Fr(v) => format!("{}fr", num(v)),
            Track::Auto => "auto".to_owned(),
        }
    }
}

/// Most grid tracks kept from one declaration.
const MAX_TRACKS: usize = 256;

/// Parse `100px 1fr 20%`, `auto`, `repeat(3, 1fr)`. `None` if any part is
/// unsupported (`minmax()`, `auto-fill`, named lines, ...).
fn parse_tracks(s: &str, root_px: f32, font: f32) -> Option<Vec<Track>> {
    let one = |t: &str| -> Option<Track> {
        let t = t.trim().to_ascii_lowercase();
        if let Some(f) = t.strip_suffix("fr") {
            return f.parse::<f32>().ok().filter(|v| *v >= 0.0).map(Track::Fr);
        }
        match parse_length(&t)?.resolve(font, root_px) {
            Length::Px(v) if v >= 0.0 => Some(Track::Px(v)),
            Length::Percent(v) if v >= 0.0 => Some(Track::Percent(v)),
            Length::Auto => Some(Track::Auto),
            _ => None,
        }
    };
    let mut out = Vec::new();
    for part in split_values(s) {
        let lower = part.to_ascii_lowercase();
        if let Some(args) = lower
            .strip_prefix("repeat(")
            .and_then(|a| a.strip_suffix(')'))
        {
            let (n, rest) = args.split_once(',')?;
            let n: usize = n
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=MAX_TRACKS).contains(n))?;
            let inner: Vec<Track> = split_values(rest)
                .into_iter()
                .map(one)
                .collect::<Option<_>>()?;
            for _ in 0..n {
                out.extend_from_slice(&inner);
            }
        } else {
            out.push(one(&lower)?);
        }
        if out.len() > MAX_TRACKS {
            return None;
        }
    }
    Some(out)
}

fn tracks_css(t: &[Track]) -> String {
    if t.is_empty() {
        "none".to_owned()
    } else {
        t.iter().map(|t| t.css()).collect::<Vec<_>>().join(" ")
    }
}

/// Sum the `translate*()` functions of a `transform` value. Other functions
/// (rotate, scale, ...) are skipped; `None` if the value has no functions.
fn parse_translate(s: &str, font: f32, root_px: f32) -> Option<[Length; 2]> {
    let (mut x, mut y) = (Length::Px(0.0), Length::Px(0.0));
    let add = |a: Length, b: Length| match (a, b) {
        (Length::Px(p), Length::Px(q)) => Some(Length::Px(p + q)),
        (Length::Percent(p), Length::Percent(q)) => Some(Length::Percent(p + q)),
        (Length::Px(0.0), o) | (o, Length::Px(0.0)) => Some(o),
        _ => None, // mixed px and % cannot be summed here
    };
    let mut any = false;
    for f in split_values(s) {
        let (name, rest) = f.split_once('(')?;
        let args: Vec<&str> = rest.strip_suffix(')')?.split(',').map(str::trim).collect();
        let l = |a: &str| parse_length(a).map(|r| r.resolve(font, root_px));
        match (name.trim(), args.as_slice()) {
            ("translate", [a]) => x = add(x, l(a)?)?,
            ("translate", [a, b]) => {
                x = add(x, l(a)?)?;
                y = add(y, l(b)?)?;
            }
            ("translatex", [a]) => x = add(x, l(a)?)?,
            ("translatey", [a]) => y = add(y, l(a)?)?,
            _ => continue,
        }
        any = true;
    }
    any.then_some([x, y])
}

/// `line-height`: `normal`, a unitless multiple of the font size (kept as a
/// number so children recompute it), or a length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

/// `line-height: normal` as a multiple of the font size: the (ascent + descent)
/// of the bundled DejaVu fonts, 2384 / 2048 units.
pub const NORMAL_LINE_HEIGHT: f32 = 1.1641;

/// Sides are always in the order top, right, bottom, left.
pub const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
/// An outer `box-shadow` (blur is ignored; the shadow is drawn sharp).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    pub dx: f32,
    pub dy: f32,
    pub spread: f32,
    pub color: Rgba,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub visibility: Visibility,
    pub color: Rgba,
    pub background_color: Rgba,
    pub opacity: f32,
    /// `overflow` other than `visible`: content is clipped to the padding box.
    pub overflow_clip: bool,
    /// Uniform `border-radius`, px.
    pub border_radius: f32,
    pub box_shadow: Option<Shadow>,
    pub font_size: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub font_family: String,
    pub line_height: LineHeight,
    pub text_align: TextAlign,
    pub white_space: WhiteSpace,
    pub margin: [Length; 4],
    pub padding: [Length; 4],
    pub border_width: [f32; 4],
    pub border_style: [BorderStyle; 4],
    pub border_color: [Rgba; 4],
    pub width: Length,
    pub height: Length,
    pub border_box: bool,
    pub min_width: Length,
    pub min_height: Length,
    /// `Auto` means no maximum.
    pub max_width: Length,
    pub max_height: Length,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub justify_content: Justify,
    pub align_items: Align,
    pub row_gap: Length,
    pub column_gap: Length,
    pub grid_columns: Vec<Track>,
    pub grid_rows: Vec<Track>,
    /// `top`, `right`, `bottom`, `left` offsets (`Auto` when unset).
    pub inset: [Length; 4],
    pub clear: Clear,
    /// `translate` part of `transform` (other transform functions are ignored).
    pub translate: [Length; 2],
    pub border_collapse: bool,
    /// Horizontal and vertical `border-spacing`, px.
    pub border_spacing: [f32; 2],
}

impl Default for ComputedStyle {
    fn default() -> Self {
        ComputedStyle {
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            visibility: Visibility::Visible,
            color: Rgba::BLACK,
            background_color: Rgba::TRANSPARENT,
            opacity: 1.0,
            overflow_clip: false,
            border_radius: 0.0,
            box_shadow: None,
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            font_family: "serif".to_owned(),
            line_height: LineHeight::Normal,
            text_align: TextAlign::Start,
            white_space: WhiteSpace::Normal,
            margin: [Length::Px(0.0); 4],
            padding: [Length::Px(0.0); 4],
            border_width: [3.0; 4],
            border_style: [BorderStyle::None; 4],
            border_color: [Rgba::BLACK; 4],
            width: Length::Auto,
            height: Length::Auto,
            border_box: false,
            min_width: Length::Auto,
            min_height: Length::Auto,
            max_width: Length::Auto,
            max_height: Length::Auto,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Nowrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            justify_content: Justify::Normal,
            align_items: Align::Normal,
            row_gap: Length::Px(0.0),
            column_gap: Length::Px(0.0),
            grid_columns: Vec::new(),
            grid_rows: Vec::new(),
            inset: [Length::Auto; 4],
            clear: Clear::None,
            translate: [Length::Px(0.0); 2],
            border_collapse: false,
            border_spacing: [0.0; 2],
        }
    }
}

/// Every property computed, as `getComputedStyle` names them.
pub const PROPERTIES: &[&str] = &[
    "display",
    "position",
    "float",
    "visibility",
    "color",
    "background-color",
    "opacity",
    "overflow",
    "border-radius",
    "box-shadow",
    "font-size",
    "font-weight",
    "font-style",
    "font-family",
    "line-height",
    "text-align",
    "white-space",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-top-style",
    "border-right-style",
    "border-bottom-style",
    "border-left-style",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "width",
    "height",
    "box-sizing",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "flex-direction",
    "flex-wrap",
    "flex-grow",
    "flex-shrink",
    "justify-content",
    "align-items",
    "row-gap",
    "column-gap",
    "grid-template-columns",
    "grid-template-rows",
    "top",
    "right",
    "bottom",
    "left",
    "clear",
    "transform",
    "border-collapse",
    "border-spacing",
];

const INHERITED: &[&str] = &[
    "color",
    "font-size",
    "font-weight",
    "font-style",
    "font-family",
    "line-height",
    "text-align",
    "white-space",
    "visibility",
];

fn side_of(name: &str, prefix: &str, suffix: &str) -> Option<usize> {
    let mid = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
    SIDES.iter().position(|s| *s == mid)
}

impl ComputedStyle {
    /// The computed value as text, or `None` for an unknown property.
    pub fn value_of(&self, name: &str) -> Option<String> {
        let side = |p: &str, s: &str| side_of(name, p, s);
        Some(match name {
            "display" => self.display.css().to_owned(),
            "position" => self.position.css().to_owned(),
            "float" => self.float.css().to_owned(),
            "visibility" => self.visibility.css().to_owned(),
            "color" => self.color.css(),
            "background-color" => self.background_color.css(),
            "opacity" => num(self.opacity),
            "overflow" => if self.overflow_clip {
                "hidden"
            } else {
                "visible"
            }
            .to_owned(),
            "border-radius" => format!("{}px", num(self.border_radius)),
            "box-shadow" => match self.box_shadow {
                None => "none".to_owned(),
                Some(s) => format!(
                    "{} {}px {}px 0px {}px",
                    s.color.css(),
                    num(s.dx),
                    num(s.dy),
                    num(s.spread)
                ),
            },
            "font-size" => format!("{}px", num(self.font_size)),
            "font-weight" => self.font_weight.to_string(),
            "font-style" => if self.italic { "italic" } else { "normal" }.to_owned(),
            "font-family" => self.font_family.clone(),
            "line-height" => match self.line_height {
                LineHeight::Normal => "normal".to_owned(),
                LineHeight::Number(n) => format!("{}px", num(n * self.font_size)),
                LineHeight::Px(v) => format!("{}px", num(v)),
            },
            "text-align" => self.text_align.css().to_owned(),
            "white-space" => self.white_space.css().to_owned(),
            "width" => self.width.css(),
            "height" => self.height.css(),
            "min-width" => self.min_width.css(),
            "min-height" => self.min_height.css(),
            "max-width" => match self.max_width {
                Length::Auto => "none".to_owned(),
                l => l.css(),
            },
            "max-height" => match self.max_height {
                Length::Auto => "none".to_owned(),
                l => l.css(),
            },
            "flex-direction" => self.flex_direction.css().to_owned(),
            "flex-wrap" => self.flex_wrap.css().to_owned(),
            "flex-grow" => num(self.flex_grow),
            "flex-shrink" => num(self.flex_shrink),
            "justify-content" => self.justify_content.css().to_owned(),
            "align-items" => self.align_items.css().to_owned(),
            "row-gap" => self.row_gap.css(),
            "column-gap" => self.column_gap.css(),
            "grid-template-columns" => tracks_css(&self.grid_columns),
            "grid-template-rows" => tracks_css(&self.grid_rows),
            "top" | "right" | "bottom" | "left" => {
                let i = SIDES.iter().position(|s| *s == name).unwrap_or(0);
                self.inset[i].css()
            }
            "clear" => self.clear.css().to_owned(),
            "transform" => match self.translate {
                [Length::Px(x), Length::Px(y)] if x != 0.0 || y != 0.0 => {
                    format!("matrix(1, 0, 0, 1, {}, {})", num(x), num(y))
                }
                _ => "none".to_owned(),
            },
            "border-collapse" => if self.border_collapse {
                "collapse"
            } else {
                "separate"
            }
            .to_owned(),
            "border-spacing" => format!(
                "{}px {}px",
                num(self.border_spacing[0]),
                num(self.border_spacing[1])
            ),
            "box-sizing" => if self.border_box {
                "border-box"
            } else {
                "content-box"
            }
            .to_owned(),
            _ => {
                if let Some(i) = side("margin-", "") {
                    self.margin[i].css()
                } else if let Some(i) = side("padding-", "") {
                    self.padding[i].css()
                } else if let Some(i) = side("border-", "-width") {
                    format!("{}px", num(self.border_width[i]))
                } else if let Some(i) = side("border-", "-style") {
                    self.border_style[i].css().to_owned()
                } else {
                    self.border_color[side("border-", "-color")?].css()
                }
            }
        })
    }

    /// `line-height` in pixels (`normal` is 1.2 times the font size).
    pub fn line_height_px(&self) -> f32 {
        match self.line_height {
            LineHeight::Normal => self.font_size * NORMAL_LINE_HEIGHT,
            LineHeight::Number(n) => n * self.font_size,
            LineHeight::Px(v) => v,
        }
    }
}

// ---- rules -----------------------------------------------------------------

struct Rule {
    selector: Selector,
    specificity: u32,
    decls: Rc<Vec<Decl>>,
    /// Position among all rules; later wins ties.
    order: usize,
    ua: bool,
}

/// Where a declaration sits in the cascade; compared as a tuple.
type Key = (u8, u32, usize);

const UA_NORMAL: u8 = 0;
const AUTHOR_NORMAL: u8 = 1;
const INLINE_NORMAL: u8 = 2;
const AUTHOR_IMPORTANT: u8 = 3;
const INLINE_IMPORTANT: u8 = 4;
const UA_IMPORTANT: u8 = 5;

const UA_CSS: &str = "
html, body, div, p, h1, h2, h3, h4, h5, h6, ul, ol, dl, dt, dd, form, fieldset, legend, pre,
blockquote, address, article, aside, details, figcaption, figure, footer, header, hgroup, main,
nav, section, hr, summary, center, menu { display: block }
head, script, style, title, meta, link, base, template, noscript, area, datalist, param, source,
track, [hidden] { display: none }
li { display: list-item }
input, select, textarea, button, img, svg, canvas { display: inline-block }
input, select, textarea, button { font-size: 13.3333px; line-height: 15px; padding: 1px 2px; border: 2px solid #767676 }
input { width: 153px }
select { width: 60px }
table { display: table }
thead, tbody, tfoot { display: table-row-group }
tr { display: table-row }
td, th { display: table-cell }
body { margin: 8px }
p, dl, pre, fieldset { margin: 1em 0 }
blockquote { margin: 1em 40px }
ul, ol { margin: 1em 0; padding-left: 40px }
dd { margin-left: 40px }
h1 { font-size: 2em; margin: 0.67em 0 }
h2 { font-size: 1.5em; margin: 0.83em 0 }
h3 { font-size: 1.17em; margin: 1em 0 }
h4 { margin: 1.33em 0 }
h5 { font-size: 0.83em; margin: 1.67em 0 }
h6 { font-size: 0.67em; margin: 2.33em 0 }
h1, h2, h3, h4, h5, h6, b, strong, th { font-weight: bold }
i, em, cite, var, dfn, address { font-style: italic }
a[href] { color: #0000ee }
pre, code, kbd, samp, tt { font-family: monospace }
pre { white-space: pre }
small { font-size: smaller }
big { font-size: larger }
center, th { text-align: center }
";

fn collect_rules(css: &str, ua: bool, rules: &mut Vec<Rule>) {
    for raw in parse_stylesheet(css) {
        let parts = split_selectors(&raw.prelude);
        let parsed: Option<Vec<Selector>> = parts.iter().map(|p| Selector::parse(p).ok()).collect();
        let Some(selectors) = parsed else {
            continue; // one bad selector drops the whole rule
        };
        let decls = Rc::new(raw.decls);
        for selector in selectors {
            let order = rules.len();
            rules.push(Rule {
                specificity: selector.specificity(),
                selector,
                decls: decls.clone(),
                order,
                ua,
            });
        }
    }
}

/// Cheap lookup key for the rightmost compound of a selector, so most rules
/// are never matched against most elements. `None` means "try everywhere".
fn index_key(selector: &str) -> Option<String> {
    let b = selector.trim().as_bytes();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b' ' | b'>' | b'+' | b'~' if depth == 0 => start = i + 1,
            _ => {}
        }
    }
    let compound = std::str::from_utf8(&b[start..]).ok()?;
    let first_end = compound[1.min(compound.len())..]
        .find(['.', '#', ':', '[', '*'])
        .map_or(compound.len(), |p| p + 1);
    let head = &compound[..first_end];
    let plain = |s: &str| {
        s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    };
    match head.as_bytes().first()? {
        b'#' | b'.' if plain(&head[1..]) && head.len() > 1 => Some(head.to_ascii_lowercase()),
        c if c.is_ascii_alphabetic() && plain(head) => Some(head.to_ascii_lowercase()),
        _ => None,
    }
}

struct RuleIndex {
    by_key: HashMap<String, Vec<usize>>,
    universal: Vec<usize>,
}

impl RuleIndex {
    fn new(rules: &[Rule], texts: &[String]) -> RuleIndex {
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        let mut universal = Vec::new();
        for (i, _) in rules.iter().enumerate() {
            match index_key(&texts[i]) {
                Some(k) => by_key.entry(k).or_default().push(i),
                None => universal.push(i),
            }
        }
        RuleIndex { by_key, universal }
    }
}

// ---- shorthands ------------------------------------------------------------

fn box4<'a>(values: &[&'a str]) -> Option<[&'a str; 4]> {
    Some(match values {
        [a] => [a, a, a, a],
        [a, b] => [a, b, a, b],
        [a, b, c] => [a, b, c, b],
        [a, b, c, d] => [a, b, c, d],
        _ => return None,
    })
}

fn is_border_style(s: &str) -> bool {
    BorderStyle::parse(s).is_some()
}

fn is_border_width(s: &str) -> bool {
    matches!(s, "thin" | "medium" | "thick")
        || matches!(
            parse_length(s),
            Some(RawLen::Px(_) | RawLen::Em(_) | RawLen::Rem(_))
        )
}

/// Longhands a shorthand stands for, or `None` if `name` is not a shorthand.
fn expand(name: &str, value: &str) -> Option<Vec<(String, String)>> {
    let vals = split_values(value);
    let mut out = Vec::new();
    match name {
        "margin" | "padding" => {
            let b = box4(&vals)?;
            for (i, side) in SIDES.iter().enumerate() {
                out.push((format!("{name}-{side}"), b[i].to_owned()));
            }
        }
        "border-width" | "border-style" | "border-color" => {
            let kind = &name["border-".len()..];
            let b = box4(&vals)?;
            for (i, side) in SIDES.iter().enumerate() {
                out.push((format!("border-{side}-{kind}"), b[i].to_owned()));
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let sides: Vec<&str> = match name.strip_prefix("border-") {
                Some(s) => vec![s],
                None => SIDES.to_vec(),
            };
            // Omitted parts reset to their initial values.
            let (mut w, mut s, mut c) = ("medium", "none", "currentcolor");
            for v in &vals {
                if is_border_style(&v.to_ascii_lowercase()) {
                    s = v;
                } else if is_border_width(&v.to_ascii_lowercase()) {
                    w = v;
                } else {
                    c = v;
                }
            }
            for side in sides {
                out.push((format!("border-{side}-width"), w.to_owned()));
                out.push((format!("border-{side}-style"), s.to_owned()));
                out.push((format!("border-{side}-color"), c.to_owned()));
            }
        }
        "gap" => {
            let (r, c) = match vals.as_slice() {
                [a] => (*a, *a),
                [a, b] => (*a, *b),
                _ => return None,
            };
            out.push(("row-gap".to_owned(), r.to_owned()));
            out.push(("column-gap".to_owned(), c.to_owned()));
        }
        "flex" => {
            let (g, s) = match vals.as_slice() {
                [k] if k.eq_ignore_ascii_case("none") => ("0", "0"),
                [k] if k.eq_ignore_ascii_case("auto") => ("1", "1"),
                [g] => (*g, "1"),
                [g, s, ..] if s.parse::<f32>().is_ok() => (*g, *s),
                [g, ..] => (*g, "1"),
                [] => return None,
            };
            out.push(("flex-grow".to_owned(), g.to_owned()));
            out.push(("flex-shrink".to_owned(), s.to_owned()));
        }
        "background" => {
            let color = vals
                .iter()
                .find(|v| parse_color(v).is_some() || v.eq_ignore_ascii_case("currentcolor"));
            out.push((
                "background-color".to_owned(),
                color.map_or("transparent", |c| c).to_owned(),
            ));
        }
        _ => return None,
    }
    Some(out)
}

// ---- applying declarations -------------------------------------------------

struct Ctx<'a> {
    parent: &'a ComputedStyle,
    root_px: f32,
}

/// Border colors that were not set (they follow `color`).
type PendingColors = [Option<Rgba>; 4];

fn font_keyword(s: &str, parent: f32) -> Option<f32> {
    Some(match s {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        "smaller" => parent / 1.2,
        "larger" => parent * 1.2,
        _ => return None,
    })
}

fn px(l: Length) -> Option<f32> {
    match l {
        Length::Px(v) => Some(v),
        _ => None,
    }
}

/// Copy one property from `src` (for `inherit` and `initial`).
fn copy_prop(dst: &mut ComputedStyle, pend: &mut PendingColors, src: &ComputedStyle, name: &str) {
    match name {
        "display" => dst.display = src.display,
        "position" => dst.position = src.position,
        "float" => dst.float = src.float,
        "visibility" => dst.visibility = src.visibility,
        "color" => dst.color = src.color,
        "background-color" => dst.background_color = src.background_color,
        "opacity" => dst.opacity = src.opacity,
        "overflow" => dst.overflow_clip = src.overflow_clip,
        "border-radius" => dst.border_radius = src.border_radius,
        "box-shadow" => dst.box_shadow = src.box_shadow,
        "font-size" => dst.font_size = src.font_size,
        "font-weight" => dst.font_weight = src.font_weight,
        "font-style" => dst.italic = src.italic,
        "font-family" => dst.font_family.clone_from(&src.font_family),
        "line-height" => dst.line_height = src.line_height,
        "text-align" => dst.text_align = src.text_align,
        "white-space" => dst.white_space = src.white_space,
        "width" => dst.width = src.width,
        "height" => dst.height = src.height,
        "box-sizing" => dst.border_box = src.border_box,
        "min-width" => dst.min_width = src.min_width,
        "min-height" => dst.min_height = src.min_height,
        "max-width" => dst.max_width = src.max_width,
        "max-height" => dst.max_height = src.max_height,
        "flex-direction" => dst.flex_direction = src.flex_direction,
        "flex-wrap" => dst.flex_wrap = src.flex_wrap,
        "flex-grow" => dst.flex_grow = src.flex_grow,
        "flex-shrink" => dst.flex_shrink = src.flex_shrink,
        "justify-content" => dst.justify_content = src.justify_content,
        "align-items" => dst.align_items = src.align_items,
        "row-gap" => dst.row_gap = src.row_gap,
        "column-gap" => dst.column_gap = src.column_gap,
        "grid-template-columns" => dst.grid_columns.clone_from(&src.grid_columns),
        "grid-template-rows" => dst.grid_rows.clone_from(&src.grid_rows),
        "clear" => dst.clear = src.clear,
        "transform" => dst.translate = src.translate,
        "border-collapse" => dst.border_collapse = src.border_collapse,
        "border-spacing" => dst.border_spacing = src.border_spacing,
        "top" | "right" | "bottom" | "left" => {
            if let Some(i) = SIDES.iter().position(|s| *s == name) {
                dst.inset[i] = src.inset[i];
            }
        }
        _ => {
            if let Some(i) = side_of(name, "margin-", "") {
                dst.margin[i] = src.margin[i];
            } else if let Some(i) = side_of(name, "padding-", "") {
                dst.padding[i] = src.padding[i];
            } else if let Some(i) = side_of(name, "border-", "-width") {
                dst.border_width[i] = src.border_width[i];
            } else if let Some(i) = side_of(name, "border-", "-style") {
                dst.border_style[i] = src.border_style[i];
            } else if let Some(i) = side_of(name, "border-", "-color") {
                pend[i] = Some(src.border_color[i]);
            }
        }
    }
}

fn apply(cs: &mut ComputedStyle, pend: &mut PendingColors, ctx: &Ctx, name: &str, raw: &str) {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "inherit" => return copy_prop(cs, pend, ctx.parent, name),
        "initial" => return copy_prop(cs, pend, &ComputedStyle::default(), name),
        "unset" => {
            let src = if INHERITED.contains(&name) {
                ctx.parent
            } else {
                &ComputedStyle::default()
            };
            return copy_prop(cs, pend, src, name);
        }
        _ => {}
    }
    let font = cs.font_size;
    let len = |s: &str| parse_length(s).map(|l| l.resolve(font, ctx.root_px));
    match name {
        "display" => set(&mut cs.display, Display::parse(&lower)),
        "position" => set(&mut cs.position, Position::parse(&lower)),
        "float" => set(&mut cs.float, Float::parse(&lower)),
        "visibility" => set(&mut cs.visibility, Visibility::parse(&lower)),
        "text-align" => set(&mut cs.text_align, TextAlign::parse(&lower)),
        "white-space" => set(&mut cs.white_space, WhiteSpace::parse(&lower)),
        "box-sizing" => match lower.as_str() {
            "border-box" => cs.border_box = true,
            "content-box" => cs.border_box = false,
            _ => {}
        },
        "color" => {
            if lower == "currentcolor" {
                cs.color = ctx.parent.color;
            } else {
                set(&mut cs.color, parse_color(&lower));
            }
        }
        "background-color" => {
            if lower == "currentcolor" {
                cs.background_color = cs.color;
            } else {
                set(&mut cs.background_color, parse_color(&lower));
            }
        }
        "opacity" => {
            let v = match lower.strip_suffix('%') {
                Some(p) => p.parse::<f32>().ok().map(|v| v / 100.0),
                None => lower.parse::<f32>().ok(),
            };
            set(
                &mut cs.opacity,
                v.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0)),
            );
        }
        "font-size" => {
            let parent = ctx.parent.font_size;
            let v = font_keyword(&lower, parent).or_else(|| match parse_length(&lower)? {
                RawLen::Percent(p) => Some(parent * p / 100.0),
                RawLen::Auto => None,
                other => px(other.resolve(parent, ctx.root_px)),
            });
            set(&mut cs.font_size, v.filter(|v| *v >= 0.0));
        }
        "font-weight" => {
            let parent = ctx.parent.font_weight;
            let v = match lower.as_str() {
                "normal" => Some(400),
                "bold" => Some(700),
                "bolder" => Some(if parent < 400 {
                    400
                } else if parent < 600 {
                    700
                } else {
                    900
                }),
                "lighter" => Some(if parent > 700 {
                    700
                } else if parent > 500 {
                    400
                } else {
                    100
                }),
                n => n.parse::<u16>().ok().filter(|w| (1..=1000).contains(w)),
            };
            set(&mut cs.font_weight, v);
        }
        "font-style" => match lower.as_str() {
            "normal" => cs.italic = false,
            "italic" | "oblique" => cs.italic = true,
            _ => {}
        },
        "font-family" => {
            if !raw.trim().is_empty() {
                cs.font_family = raw.trim().to_owned();
            }
        }
        "line-height" => {
            if lower == "normal" {
                cs.line_height = LineHeight::Normal;
            } else if let Ok(n) = lower.parse::<f32>() {
                if n >= 0.0 && n.is_finite() {
                    cs.line_height = LineHeight::Number(n);
                }
            } else if let Some(l) = parse_length(&lower) {
                let v = match l {
                    RawLen::Percent(p) => Some(font * p / 100.0),
                    RawLen::Auto => None,
                    other => px(other.resolve(font, ctx.root_px)),
                };
                if let Some(v) = v.filter(|v| *v >= 0.0) {
                    cs.line_height = LineHeight::Px(v);
                }
            }
        }
        "top" | "right" | "bottom" | "left" => {
            if let (Some(i), Some(l)) = (SIDES.iter().position(|s| *s == name), len(&lower)) {
                cs.inset[i] = l;
            }
        }
        "clear" => set(&mut cs.clear, Clear::parse(&lower)),
        "border-collapse" => match lower.as_str() {
            "collapse" => cs.border_collapse = true,
            "separate" => cs.border_collapse = false,
            _ => {}
        },
        "border-spacing" => {
            let px_of = |s: &str| len(s).and_then(px).filter(|v| *v >= 0.0);
            let parts = split_values(&lower);
            match parts.as_slice() {
                [a] => {
                    if let Some(v) = px_of(a) {
                        cs.border_spacing = [v, v];
                    }
                }
                [a, b] => {
                    if let (Some(h), Some(v)) = (px_of(a), px_of(b)) {
                        cs.border_spacing = [h, v];
                    }
                }
                _ => {}
            }
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            cs.overflow_clip = !matches!(lower.as_str(), "visible");
        }
        "border-radius" => {
            if let Some(RawLen::Px(v)) = split_values(&lower)
                .first()
                .and_then(|t| parse_length(t))
                .map(|l| match l {
                    RawLen::Em(v) => RawLen::Px(v * font),
                    RawLen::Rem(v) => RawLen::Px(v * ctx.root_px),
                    other => other,
                })
            {
                cs.border_radius = v.max(0.0);
            }
        }
        "box-shadow" => {
            if lower == "none" {
                cs.box_shadow = None;
            } else if !lower.contains("inset") {
                let mut nums = Vec::new();
                let mut color = None;
                for tok in split_values(&lower.replace(',', " ")) {
                    match parse_length(tok) {
                        Some(RawLen::Px(v)) => nums.push(v),
                        Some(RawLen::Em(v)) => nums.push(v * font),
                        _ => color = color.or_else(|| parse_color(tok)),
                    }
                }
                if nums.len() >= 2 {
                    cs.box_shadow = Some(Shadow {
                        dx: nums[0],
                        dy: nums[1],
                        spread: nums.get(3).copied().unwrap_or(0.0),
                        color: color.unwrap_or(Rgba::BLACK),
                    });
                }
            }
        }
        "transform" => {
            if lower == "none" {
                cs.translate = [Length::Px(0.0); 2];
            } else if let Some(t) = parse_translate(&lower, font, ctx.root_px) {
                cs.translate = t;
            }
        }
        "flex-direction" => set(&mut cs.flex_direction, FlexDirection::parse(&lower)),
        "flex-wrap" => set(&mut cs.flex_wrap, FlexWrap::parse(&lower)),
        "justify-content" => set(&mut cs.justify_content, Justify::parse(&lower)),
        "align-items" => set(&mut cs.align_items, Align::parse(&lower)),
        "flex-grow" | "flex-shrink" => {
            if let Some(v) = lower
                .parse::<f32>()
                .ok()
                .filter(|v| *v >= 0.0 && v.is_finite())
            {
                if name == "flex-grow" {
                    cs.flex_grow = v;
                } else {
                    cs.flex_shrink = v;
                }
            }
        }
        "row-gap" | "column-gap" => {
            let v = if lower == "normal" {
                Some(Length::Px(0.0))
            } else {
                len(&lower).filter(|l| matches!(l, Length::Px(v) | Length::Percent(v) if *v >= 0.0))
            };
            if let Some(v) = v {
                if name == "row-gap" {
                    cs.row_gap = v;
                } else {
                    cs.column_gap = v;
                }
            }
        }
        "grid-template-columns" | "grid-template-rows" => {
            let t = if lower == "none" {
                Some(Vec::new())
            } else {
                parse_tracks(&lower, ctx.root_px, font)
            };
            if let Some(t) = t {
                if name == "grid-template-columns" {
                    cs.grid_columns = t;
                } else {
                    cs.grid_rows = t;
                }
            }
        }
        "max-width" | "max-height" if lower == "none" => {
            if name == "max-width" {
                cs.max_width = Length::Auto;
            } else {
                cs.max_height = Length::Auto;
            }
        }
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" => {
            if let Some(l) = len(&lower) {
                let ok = !matches!(l, Length::Px(v) | Length::Percent(v) if v < 0.0);
                if ok {
                    match name {
                        "width" => cs.width = l,
                        "height" => cs.height = l,
                        "min-width" => cs.min_width = l,
                        "min-height" => cs.min_height = l,
                        "max-width" => cs.max_width = l,
                        _ => cs.max_height = l,
                    }
                }
            }
        }
        _ => {
            if let Some(i) = side_of(name, "margin-", "") {
                set(&mut cs.margin[i], len(&lower));
            } else if let Some(i) = side_of(name, "padding-", "") {
                let ok = len(&lower).filter(|l| {
                    !matches!(l, Length::Auto)
                        && !matches!(l, Length::Px(v) | Length::Percent(v) if *v < 0.0)
                });
                set(&mut cs.padding[i], ok);
            } else if let Some(i) = side_of(name, "border-", "-width") {
                let v = match lower.as_str() {
                    "thin" => Some(1.0),
                    "medium" => Some(3.0),
                    "thick" => Some(5.0),
                    _ => len(&lower).and_then(px).filter(|v| *v >= 0.0),
                };
                set(&mut cs.border_width[i], v);
            } else if let Some(i) = side_of(name, "border-", "-style") {
                set(&mut cs.border_style[i], BorderStyle::parse(&lower));
            } else if let Some(i) = side_of(name, "border-", "-color") {
                if lower == "currentcolor" {
                    pend[i] = None;
                } else if let Some(c) = parse_color(&lower) {
                    pend[i] = Some(c);
                }
            }
        }
    }
}

/// Assign when the value parsed; an invalid value leaves the property alone.
fn set<T>(slot: &mut T, v: Option<T>) {
    if let Some(v) = v {
        *slot = v;
    }
}

// ---- the cascade -----------------------------------------------------------

/// Computed style for every element of a document.
#[derive(Debug, Default)]
pub struct Styles {
    map: HashMap<u32, ComputedStyle>,
}

impl Styles {
    pub fn get(&self, id: NodeId) -> Option<&ComputedStyle> {
        self.map.get(&id.index())
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// The text of every applicable `<style>` element, in document order.
fn style_texts(dom: &Dom) -> Vec<String> {
    let mut out = Vec::new();
    for id in dom.descendants_capped(dom.document(), MAX_ELEMENTS) {
        let Some(el) = dom.element(id) else { continue };
        if el.local_name() != "style" {
            continue;
        }
        let ty = el.attr("type").unwrap_or("").trim().to_ascii_lowercase();
        let media = el.attr("media").unwrap_or("").trim().to_ascii_lowercase();
        if !(ty.is_empty() || ty == "text/css")
            || !(media.is_empty() || media == "all" || media == "screen")
        {
            continue;
        }
        out.push(dom.text_content(id));
    }
    out
}

/// Compute the style of every element. `extra_sheets` are author sheets the
/// host fetched (linked stylesheets); they apply after the `<style>` elements.
pub fn compute_styles(dom: &Dom, extra_sheets: &[&str]) -> Styles {
    let mut rules: Vec<Rule> = Vec::new();
    collect_rules(UA_CSS, true, &mut rules);
    for css in style_texts(dom) {
        collect_rules(&css, false, &mut rules);
    }
    for css in extra_sheets {
        collect_rules(css, false, &mut rules);
    }
    // Selector text per rule, for the index (rebuilt from the sheets in order).
    let texts = rule_texts(dom, extra_sheets);
    let index = RuleIndex::new(&rules, &texts);

    let initial = ComputedStyle::default();
    let mut styles = Styles::default();
    let mut root_px = 16.0;
    let doc = dom.document();
    for id in dom.descendants_capped(doc, MAX_ELEMENTS) {
        let Some(el) = dom.element(id) else { continue };
        let parent_id = dom.parent(id);
        let parent = parent_id
            .and_then(|p| styles.map.get(&p.index()))
            .unwrap_or(&initial);

        // Candidate rules: by id, class, tag, plus the unindexed ones.
        let mut cand: Vec<usize> = index.universal.clone();
        let mut keys = vec![el.local_name().to_ascii_lowercase()];
        if let Some(i) = el.attr("id") {
            keys.push(format!("#{}", i.to_ascii_lowercase()));
        }
        for c in el.attr("class").unwrap_or("").split_ascii_whitespace() {
            keys.push(format!(".{}", c.to_ascii_lowercase()));
        }
        for k in &keys {
            if let Some(v) = index.by_key.get(k) {
                cand.extend_from_slice(v);
            }
        }
        cand.sort_unstable();
        cand.dedup();

        let mut found: Vec<(Key, String, String)> = Vec::new();
        let mut push = |key: Key, d: &Decl| match expand(&d.name, &d.value) {
            Some(list) => {
                for (n, v) in list {
                    found.push((key, n, v));
                }
            }
            None => found.push((key, d.name.clone(), d.value.clone())),
        };
        for &ri in &cand {
            let r = &rules[ri];
            if !r.selector.matches(dom, id) {
                continue;
            }
            for d in r.decls.iter() {
                let level = match (r.ua, d.important) {
                    (true, false) => UA_NORMAL,
                    (false, false) => AUTHOR_NORMAL,
                    (false, true) => AUTHOR_IMPORTANT,
                    (true, true) => UA_IMPORTANT,
                };
                push((level, r.specificity, r.order), d);
            }
        }
        if let Some(style) = el.attr("style") {
            for (n, d) in parse_declarations(style).iter().enumerate() {
                let level = if d.important {
                    INLINE_IMPORTANT
                } else {
                    INLINE_NORMAL
                };
                push((level, 0, n), d);
            }
        }
        found.sort_by_key(|(k, _, _)| *k);

        // Inherit, then apply every declaration from lowest to highest
        // priority, so an invalid value never hides a valid lower one. The
        // font-size declarations go first (em units depend on it).
        let mut cs = ComputedStyle::default();
        let mut pend: PendingColors = [None; 4];
        for name in INHERITED {
            copy_prop(&mut cs, &mut pend, parent, name);
        }
        let ctx = Ctx { parent, root_px };
        for (_, n, v) in found.iter().filter(|(_, n, _)| n == "font-size") {
            apply(&mut cs, &mut pend, &ctx, n, v);
        }
        for (_, n, v) in found.iter().filter(|(_, n, _)| n != "font-size") {
            apply(&mut cs, &mut pend, &ctx, n, v);
        }
        // Borders: no style means no width; unset colors follow `color`.
        for (i, p) in pend.iter().enumerate() {
            if matches!(cs.border_style[i], BorderStyle::None | BorderStyle::Hidden) {
                cs.border_width[i] = 0.0;
            }
            cs.border_color[i] = p.unwrap_or(cs.color);
        }
        if parent_id == Some(doc) {
            root_px = cs.font_size;
        }
        styles.map.insert(id.index(), cs);
    }
    styles
}

/// Selector text of every rule, in the order `collect_rules` produced them.
fn rule_texts(dom: &Dom, extra_sheets: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |css: &str| {
        for raw in parse_stylesheet(css) {
            let parts = split_selectors(&raw.prelude);
            if parts.iter().all(|p| Selector::parse(p).is_ok()) {
                out.extend(parts.iter().map(|p| (*p).to_owned()));
            }
        }
    };
    add(UA_CSS);
    for css in style_texts(dom) {
        add(&css);
    }
    for css in extra_sheets {
        add(css);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use eleven_dom::parse_html;

    fn style_of(html: &str, selector: &str) -> ComputedStyle {
        let dom = parse_html(html);
        let styles = compute_styles(&dom, &[]);
        let sel = Selector::parse(selector).unwrap();
        let id = dom
            .descendants(dom.document())
            .find(|&i| sel.matches(&dom, i))
            .unwrap();
        styles.get(id).unwrap().clone()
    }

    fn val(html: &str, selector: &str, prop: &str) -> String {
        style_of(html, selector).value_of(prop).unwrap()
    }

    #[test]
    fn user_agent_defaults() {
        let h = "<body><h1 id=a>x</h1><p id=b>y</p><a id=c href=/>z</a><span id=d>s</span><script id=e></script>";
        assert_eq!(val(h, "#a", "font-size"), "32px");
        assert_eq!(val(h, "#a", "font-weight"), "700");
        assert_eq!(val(h, "#a", "margin-top"), "21.44px");
        assert_eq!(val(h, "#a", "display"), "block");
        assert_eq!(val(h, "#b", "margin-bottom"), "16px");
        assert_eq!(val(h, "body", "margin-left"), "8px");
        assert_eq!(val(h, "#c", "color"), "rgb(0, 0, 238)");
        assert_eq!(val(h, "#d", "display"), "inline");
        assert_eq!(val(h, "#e", "display"), "none");
    }

    #[test]
    fn specificity_order_and_important() {
        let h = "<style>p { color: red } #x { color: blue } .k { color: green } p { color: gray !important }\
                 .j { color: navy } .j { color: teal }</style>\
                 <p id=x class=k>a</p><p id=y class='j'>b</p><p id=z class=k style='color: lime'>c</p>\
                 <p id=w style='color: lime !important'>d</p><p id=v class=k style='color: lime'>e</p>";
        // `!important` on the element rule beats everything but important inline.
        assert_eq!(val(h, "#x", "color"), "rgb(128, 128, 128)");
        assert_eq!(val(h, "#w", "color"), "rgb(0, 255, 0)");
        let h2 = "<style>p { color: red } #x { color: blue } .k { color: green } .j { color: navy } .j { color: teal }</style>\
                  <p id=x class=k>a</p><p id=y class=j>b</p><p id=z class=k style='color: lime'>c</p>";
        assert_eq!(val(h2, "#x", "color"), "rgb(0, 0, 255)"); // id beats class and type
        assert_eq!(val(h2, "#y", "color"), "rgb(0, 128, 128)"); // later wins a tie
        assert_eq!(val(h2, "#z", "color"), "rgb(0, 255, 0)"); // inline beats author
    }

    #[test]
    fn inheritance_and_relative_units() {
        let h = "<style>div { font-size: 20px; color: red; border: 2px solid } span { font-size: 1.5em; margin-left: 2em }\
                 .r { font-size: 2rem } p { font-size: 50% }</style>\
                 <div id=a><span id=b>x</span><i id=c class=r>y</i><p id=d>z</p></div>";
        assert_eq!(val(h, "#b", "color"), "rgb(255, 0, 0)"); // inherited
        assert_eq!(val(h, "#b", "font-size"), "30px");
        assert_eq!(val(h, "#b", "margin-left"), "60px"); // em of its own font-size
        assert_eq!(val(h, "#c", "font-size"), "32px"); // rem of the root's 16px
        assert_eq!(val(h, "#d", "font-size"), "10px");
        assert_eq!(val(h, "#b", "border-top-width"), "0px"); // border is not inherited
        assert_eq!(val(h, "#a", "border-top-width"), "2px");
        assert_eq!(val(h, "#a", "border-top-color"), "rgb(255, 0, 0)"); // follows color
    }

    #[test]
    fn shorthands_and_keywords() {
        let h = "<style>.a { margin: 1px 2px 3px 4px; padding: 5px 6px; background: url(x.png) #00f no-repeat }\
                 .b { border-bottom: thick dashed green; width: 50%; height: auto; box-sizing: border-box; opacity: 50% }\
                 .c { color: inherit; display: nonsense; margin-top: oops; font-weight: bolder; line-height: 1.5 }\
                 .d { all: unset; color: initial; display: INHERIT }</style>\
                 <div class=a id=a>x</div><div class=b id=b>y</div><div class=c id=c>z</div>";
        assert_eq!(val(h, "#a", "margin-right"), "2px");
        assert_eq!(val(h, "#a", "margin-left"), "4px");
        assert_eq!(val(h, "#a", "padding-top"), "5px");
        assert_eq!(val(h, "#a", "padding-left"), "6px");
        assert_eq!(val(h, "#a", "background-color"), "rgb(0, 0, 255)");
        assert_eq!(val(h, "#b", "border-bottom-width"), "5px");
        assert_eq!(val(h, "#b", "border-bottom-style"), "dashed");
        assert_eq!(val(h, "#b", "border-bottom-color"), "rgb(0, 128, 0)");
        assert_eq!(val(h, "#b", "border-top-width"), "0px");
        assert_eq!(val(h, "#b", "width"), "50%");
        assert_eq!(val(h, "#b", "box-sizing"), "border-box");
        assert_eq!(val(h, "#b", "opacity"), "0.5");
        assert_eq!(val(h, "#c", "display"), "block"); // invalid value ignored
        assert_eq!(val(h, "#c", "margin-top"), "0px");
        assert_eq!(val(h, "#c", "font-weight"), "700");
        assert_eq!(val(h, "#c", "line-height"), "24px");
    }

    #[test]
    fn selectors_combinators_and_dropped_rules() {
        let h = "<style>ul > li { color: red } div p { color: blue } h1 + p { color: green } \
                 a:hover { color: pink } p::first-line { color: pink } li:first-child { margin-top: 9px } \
                 @media screen { p { color: black } } .a, ??? { color: gold }</style>\
                 <ul><li id=a>1</li><li id=b>2</li></ul><div><span><p id=c>x</p></span></div><h1>h</h1><p id=d>y</p>";
        assert_eq!(val(h, "#a", "color"), "rgb(255, 0, 0)");
        assert_eq!(val(h, "#c", "color"), "rgb(0, 0, 255)");
        assert_eq!(val(h, "#d", "color"), "rgb(0, 128, 0)");
        assert_eq!(val(h, "#a", "margin-top"), "9px");
        assert_eq!(val(h, "#b", "margin-top"), "0px");
        assert!(!val(h, "#a", "color").contains("255, 215")); // bad list dropped
    }

    #[test]
    fn style_element_filters_and_extra_sheets() {
        let dom = parse_html(
            "<style media=print>p{color:red}</style><style type='text/plain'>p{color:red}</style>\
             <style>p{color:blue}</style><p id=a>x</p>",
        );
        let id = dom
            .descendants(dom.document())
            .find(|&i| Selector::parse("p").unwrap().matches(&dom, i))
            .unwrap();
        let s = compute_styles(&dom, &["p { margin-left: 7px } p { color: green }"]);
        let cs = s.get(id).unwrap();
        assert_eq!(cs.color, Rgba::rgb(0, 128, 0)); // extra sheets come after <style>
        assert_eq!(cs.value_of("margin-left").unwrap(), "7px");
    }

    #[test]
    fn index_keys_are_conservative() {
        assert_eq!(index_key("div > p.x"), Some("p".into()));
        assert_eq!(index_key("a .K"), Some(".k".into()));
        assert_eq!(index_key("#Main"), Some("#main".into()));
        assert_eq!(index_key("*"), None);
        assert_eq!(index_key(":root"), None);
        assert_eq!(index_key("[hidden]"), None);
        assert_eq!(index_key("li:not(.x)"), Some("li".into()));
    }

    #[test]
    fn many_rules_and_elements_stay_fast() {
        let mut css = String::new();
        for i in 0..5000 {
            css.push_str(&format!(".c{i} {{ color: red }}\n"));
        }
        let body: String = (0..5000).map(|i| format!("<p class=c{i}>x</p>")).collect();
        let dom = parse_html(&format!("<style>{css}</style>{body}"));
        let t = std::time::Instant::now();
        let s = compute_styles(&dom, &[]);
        assert!(s.len() > 5000);
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }
}
