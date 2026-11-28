//! Inline `<svg>` rasterizer: shapes, paths, groups, transforms and `viewBox`.
//!
//! The subtree of an `<svg>` element is drawn into its own pixmap at the
//! element's intrinsic size; layout then treats the element as a replaced box
//! (like `<img>`) and paint scales the pixmap into it. Supported: `rect`
//! (with `rx`/`ry`), `circle`, `ellipse`, `line`, `polyline`, `polygon`,
//! `path` (all commands, arcs included), `g`/`a`/nested `svg`, `transform`,
//! presentation attributes and the `style` attribute (`fill`, `stroke`,
//! `stroke-width`, `stroke-linecap`, `stroke-linejoin`, `stroke-dasharray`,
//! `stroke-dashoffset`, `fill-rule`, `opacity`, `fill-opacity`,
//! `stroke-opacity`, `color`/`currentColor`, `display`, `visibility`).
//! Not supported (skipped, never fetched): `text`, `use`, `image`,
//! gradients, patterns, clip paths, masks, filters, markers, CSS rules that
//! target SVG elements.

use std::collections::HashMap;

use eleven_dom::{Dom, NodeId};
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, StrokeDash, Transform,
};

use crate::values::{parse_color, Rgba};

const DEFAULT_W: f32 = 300.0;
const DEFAULT_H: f32 = 150.0;
const MAX_SIDE: f32 = 8192.0;
const MAX_AREA: f32 = 16_000_000.0;
const MAX_DEPTH: usize = 64;
const MAX_SHAPES: usize = 20_000;
const MAX_PATH_SEGMENTS: usize = 100_000;

/// Inherited and accumulated drawing state.
#[derive(Clone)]
struct St {
    fill: Option<Rgba>,
    stroke: Option<Rgba>,
    stroke_width: f32,
    opacity: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    color: Rgba,
    cap: LineCap,
    join: LineJoin,
    dash: Vec<f32>,
    dash_offset: f32,
    even_odd: bool,
}

impl St {
    fn new() -> St {
        St {
            fill: Some(Rgba {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            }),
            stroke: None,
            stroke_width: 1.0,
            opacity: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            color: Rgba {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            },
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            dash: Vec::new(),
            dash_offset: 0.0,
            even_odd: false,
        }
    }
}

/// A leading number (optionally followed by `px`); percentages are rejected.
fn number(v: &str) -> Option<f32> {
    let v = v.trim();
    let v = v.strip_suffix("px").unwrap_or(v).trim();
    let n: f32 = v.parse().ok()?;
    (n.is_finite()).then_some(n)
}

fn numbers(v: &str) -> Vec<f32> {
    v.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f32>().ok())
        .collect()
}

/// Intrinsic size of an `<svg>` element in CSS pixels.
pub(crate) fn intrinsic_size(dom: &Dom, id: NodeId) -> Option<(f32, f32)> {
    let e = dom.element(id)?;
    let vb = view_box(e.attr("viewBox").or_else(|| e.attr("viewbox")));
    let w = e.attr("width").and_then(number).filter(|v| *v > 0.0);
    let h = e.attr("height").and_then(number).filter(|v| *v > 0.0);
    let (w, h) = match (w, h, vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some([_, _, vw, vh])) => (w, w * vh / vw),
        (None, Some(h), Some([_, _, vw, vh])) => (h * vw / vh, h),
        (None, None, Some([_, _, vw, vh])) => (vw, vh),
        (Some(w), None, None) => (w, DEFAULT_H),
        (None, Some(h), None) => (DEFAULT_W, h),
        (None, None, None) => (DEFAULT_W, DEFAULT_H),
    };
    (w <= MAX_SIDE && h <= MAX_SIDE && w * h <= MAX_AREA && w >= 1.0 && h >= 1.0).then_some((w, h))
}

fn view_box(v: Option<&str>) -> Option<[f32; 4]> {
    let n = numbers(v?);
    match n.as_slice() {
        [x, y, w, h] if *w > 0.0 && *h > 0.0 => Some([*x, *y, *w, *h]),
        _ => None,
    }
}

/// Rasterize an `<svg>` element.
pub(crate) fn render(dom: &Dom, id: NodeId) -> Option<Pixmap> {
    let (w, h) = intrinsic_size(dom, id)?;
    let e = dom.element(id)?;
    let mut pm = Pixmap::new(w.ceil() as u32, h.ceil() as u32)?;
    let mut ts = Transform::identity();
    if let Some([vx, vy, vw, vh]) = view_box(e.attr("viewBox").or_else(|| e.attr("viewbox"))) {
        let none = e
            .attr("preserveAspectRatio")
            .or_else(|| e.attr("preserveaspectratio"))
            .is_some_and(|v| v.trim().starts_with("none"));
        let (sx, sy) = (w / vw, h / vh);
        if none {
            ts = Transform::from_row(sx, 0.0, 0.0, sy, -vx * sx, -vy * sy);
        } else {
            let s = sx.min(sy);
            ts = Transform::from_row(
                s,
                0.0,
                0.0,
                s,
                (w - vw * s) / 2.0 - vx * s,
                (h - vh * s) / 2.0 - vy * s,
            );
        }
    }
    let mut st = St::new();
    apply_props(&mut st, &props(dom, id));
    let mut count = 0;
    children(dom, id, &mut pm, ts, &st, 0, &mut count);
    Some(pm)
}

/// Presentation attributes, overridden by declarations in `style`.
fn props(dom: &Dom, id: NodeId) -> HashMap<String, String> {
    let mut m = HashMap::new();
    let Some(e) = dom.element(id) else { return m };
    for k in [
        "fill",
        "stroke",
        "stroke-width",
        "opacity",
        "fill-opacity",
        "stroke-opacity",
        "color",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-dasharray",
        "stroke-dashoffset",
        "fill-rule",
        "display",
        "visibility",
    ] {
        if let Some(v) = e.attr(k) {
            m.insert(k.to_owned(), v.trim().to_owned());
        }
    }
    if let Some(style) = e.attr("style") {
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':') {
                m.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
    }
    m
}

fn paint_color(v: &str, st: &St) -> Option<Rgba> {
    let v = v.trim();
    let l = v.to_ascii_lowercase();
    match l.as_str() {
        "none" => None,
        "currentcolor" => Some(st.color),
        _ if l.starts_with("url(") => None,
        _ => parse_color(v),
    }
}

fn apply_props(st: &mut St, p: &HashMap<String, String>) {
    // `color` first so `currentColor` in the same element sees it.
    if let Some(c) = p.get("color").and_then(|v| parse_color(v)) {
        st.color = c;
    }
    if let Some(v) = p.get("fill") {
        st.fill = paint_color(v, st);
    }
    if let Some(v) = p.get("stroke") {
        st.stroke = paint_color(v, st);
    }
    if let Some(v) = p.get("stroke-width").and_then(|v| number(v)) {
        st.stroke_width = v.max(0.0);
    }
    let unit = |v: &String| number(v).map(|n| n.clamp(0.0, 1.0));
    if let Some(v) = p.get("opacity").and_then(unit) {
        st.opacity *= v;
    }
    if let Some(v) = p.get("fill-opacity").and_then(unit) {
        st.fill_opacity = v;
    }
    if let Some(v) = p.get("stroke-opacity").and_then(unit) {
        st.stroke_opacity = v;
    }
    if let Some(v) = p.get("stroke-linecap") {
        st.cap = match v.as_str() {
            "round" => LineCap::Round,
            "square" => LineCap::Square,
            _ => LineCap::Butt,
        };
    }
    if let Some(v) = p.get("stroke-linejoin") {
        st.join = match v.as_str() {
            "round" => LineJoin::Round,
            "bevel" => LineJoin::Bevel,
            _ => LineJoin::Miter,
        };
    }
    if let Some(v) = p.get("stroke-dasharray") {
        st.dash = if v.trim() == "none" {
            Vec::new()
        } else {
            numbers(v)
        };
    }
    if let Some(v) = p.get("stroke-dashoffset").and_then(|v| number(v)) {
        st.dash_offset = v;
    }
    if let Some(v) = p.get("fill-rule") {
        st.even_odd = v == "evenodd";
    }
}

fn children(
    dom: &Dom,
    id: NodeId,
    pm: &mut Pixmap,
    ts: Transform,
    st: &St,
    depth: usize,
    count: &mut usize,
) {
    if depth > MAX_DEPTH {
        return;
    }
    for c in dom.children(id) {
        let Some(e) = dom.element(c) else { continue };
        let tag = e.local_name().to_ascii_lowercase();
        let p = props(dom, c);
        if p.get("display").is_some_and(|v| v == "none")
            || p.get("visibility")
                .is_some_and(|v| v == "hidden" || v == "collapse")
        {
            continue;
        }
        let mut st = st.clone();
        apply_props(&mut st, &p);
        let ts = match e.attr("transform") {
            Some(t) => ts.pre_concat(parse_transform(t)),
            None => ts,
        };
        match tag.as_str() {
            "g" | "a" | "svg" => children(dom, c, pm, ts, &st, depth + 1, count),
            "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path" => {
                *count += 1;
                if *count > MAX_SHAPES {
                    return;
                }
                if let Some(path) = shape(&tag, |k| e.attr(k)) {
                    draw(pm, &path, ts, &st, &tag);
                }
            }
            _ => {}
        }
    }
}

fn draw(pm: &mut Pixmap, path: &Path, ts: Transform, st: &St, tag: &str) {
    // Lines have no interior.
    let fill = if tag == "line" { None } else { st.fill };
    if let Some(c) = fill {
        let mut paint = Paint::default();
        let a = f32::from(c.a) * st.opacity * st.fill_opacity;
        paint.set_color_rgba8(c.r, c.g, c.b, a.round().clamp(0.0, 255.0) as u8);
        paint.anti_alias = true;
        let rule = if st.even_odd {
            FillRule::EvenOdd
        } else {
            FillRule::Winding
        };
        pm.fill_path(path, &paint, rule, ts, None);
    }
    if let (Some(c), true) = (st.stroke, st.stroke_width > 0.0) {
        let mut paint = Paint::default();
        let a = f32::from(c.a) * st.opacity * st.stroke_opacity;
        paint.set_color_rgba8(c.r, c.g, c.b, a.round().clamp(0.0, 255.0) as u8);
        paint.anti_alias = true;
        let mut dash = st.dash.clone();
        if dash.len() % 2 == 1 {
            let again = dash.clone();
            dash.extend(again);
        }
        let stroke = Stroke {
            width: st.stroke_width,
            line_cap: st.cap,
            line_join: st.join,
            dash: StrokeDash::new(dash, st.dash_offset),
            ..Stroke::default()
        };
        pm.stroke_path(path, &paint, &stroke, ts, None);
    }
}

/// Parse a `transform` list into one matrix. Unknown functions are skipped.
pub(crate) fn parse_transform(s: &str) -> Transform {
    let mut out = Transform::identity();
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open]
            .trim_matches(|c: char| c == ',' || c.is_whitespace())
            .to_ascii_lowercase();
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let args = numbers(&rest[open + 1..open + close]);
        rest = &rest[open + close + 1..];
        let t = match (name.as_str(), args.len()) {
            ("translate", 1) => Transform::from_translate(args[0], 0.0),
            ("translate", 2) => Transform::from_translate(args[0], args[1]),
            ("scale", 1) => Transform::from_scale(args[0], args[0]),
            ("scale", 2) => Transform::from_scale(args[0], args[1]),
            ("rotate", 1) => Transform::from_rotate(args[0]),
            ("rotate", 3) => Transform::from_translate(args[1], args[2])
                .pre_concat(Transform::from_rotate(args[0]))
                .pre_concat(Transform::from_translate(-args[1], -args[2])),
            ("matrix", 6) => {
                Transform::from_row(args[0], args[1], args[2], args[3], args[4], args[5])
            }
            ("skewx", 1) => {
                Transform::from_row(1.0, 0.0, args[0].to_radians().tan(), 1.0, 0.0, 0.0)
            }
            ("skewy", 1) => {
                Transform::from_row(1.0, args[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0)
            }
            _ => continue,
        };
        out = out.pre_concat(t);
    }
    out
}

const KAPPA: f32 = 0.552_284_8;

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<Path> {
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    let mut pb = PathBuilder::new();
    pb.move_to(cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    pb.close();
    pb.finish()
}

fn rect_path(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> Option<Path> {
    let (rx, ry) = (rx.min(w / 2.0), ry.min(h / 2.0));
    let mut pb = PathBuilder::new();
    if rx <= 0.0 || ry <= 0.0 {
        pb.move_to(x, y);
        pb.line_to(x + w, y);
        pb.line_to(x + w, y + h);
        pb.line_to(x, y + h);
    } else {
        let (kx, ky) = (rx * KAPPA, ry * KAPPA);
        pb.move_to(x + rx, y);
        pb.line_to(x + w - rx, y);
        pb.cubic_to(x + w - rx + kx, y, x + w, y + ry - ky, x + w, y + ry);
        pb.line_to(x + w, y + h - ry);
        pb.cubic_to(
            x + w,
            y + h - ry + ky,
            x + w - rx + kx,
            y + h,
            x + w - rx,
            y + h,
        );
        pb.line_to(x + rx, y + h);
        pb.cubic_to(x + rx - kx, y + h, x, y + h - ry + ky, x, y + h - ry);
        pb.line_to(x, y + ry);
        pb.cubic_to(x, y + ry - ky, x + rx - kx, y, x + rx, y);
    }
    pb.close();
    pb.finish()
}

fn shape<'a>(tag: &str, attr: impl Fn(&str) -> Option<&'a str>) -> Option<Path> {
    let n = |k: &str| attr(k).and_then(number).unwrap_or(0.0);
    match tag {
        "rect" => {
            let (w, h) = (n("width"), n("height"));
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let rx = attr("rx").and_then(number).filter(|v| *v >= 0.0);
            let ry = attr("ry").and_then(number).filter(|v| *v >= 0.0);
            let (rx, ry) = match (rx, ry) {
                (Some(a), Some(b)) => (a, b),
                (Some(a), None) => (a, a),
                (None, Some(b)) => (b, b),
                (None, None) => (0.0, 0.0),
            };
            rect_path(n("x"), n("y"), w, h, rx, ry)
        }
        "circle" => {
            let r = n("r");
            (r > 0.0).then(|| ellipse_path(n("cx"), n("cy"), r, r))?
        }
        "ellipse" => {
            let (rx, ry) = (n("rx"), n("ry"));
            (rx > 0.0 && ry > 0.0).then(|| ellipse_path(n("cx"), n("cy"), rx, ry))?
        }
        "line" => {
            let mut pb = PathBuilder::new();
            pb.move_to(n("x1"), n("y1"));
            pb.line_to(n("x2"), n("y2"));
            pb.finish()
        }
        "polyline" | "polygon" => {
            let pts = numbers(attr("points")?);
            let mut pb = PathBuilder::new();
            for (i, p) in pts.chunks_exact(2).enumerate() {
                if i == 0 {
                    pb.move_to(p[0], p[1]);
                } else {
                    pb.line_to(p[0], p[1]);
                }
            }
            if tag == "polygon" {
                pb.close();
            }
            pb.finish()
        }
        "path" => path_data(attr("d")?),
        _ => None,
    }
}

struct Scan<'a> {
    s: &'a [u8],
    i: usize,
}

impl Scan<'_> {
    fn skip(&mut self) {
        while self
            .s
            .get(self.i)
            .is_some_and(|c| c.is_ascii_whitespace() || *c == b',')
        {
            self.i += 1;
        }
    }

    fn command(&mut self) -> Option<u8> {
        self.skip();
        let c = *self.s.get(self.i)?;
        if c.is_ascii_alphabetic() {
            self.i += 1;
            Some(c)
        } else {
            None
        }
    }

    fn has_number(&mut self) -> bool {
        self.skip();
        self.s
            .get(self.i)
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.'))
    }

    fn number(&mut self) -> Option<f32> {
        self.skip();
        let start = self.i;
        let mut seen_dot = false;
        let mut seen_digit = false;
        if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        while let Some(&c) = self.s.get(self.i) {
            if c.is_ascii_digit() {
                seen_digit = true;
            } else if c == b'.' && !seen_dot {
                seen_dot = true;
            } else {
                break;
            }
            self.i += 1;
        }
        if seen_digit && matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            let save = self.i;
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
                self.i += 1;
            }
            let digits = self.i;
            while self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
                self.i += 1;
            }
            if self.i == digits {
                self.i = save;
            }
        }
        if !seen_digit {
            return None;
        }
        std::str::from_utf8(self.s.get(start..self.i)?)
            .ok()?
            .parse()
            .ok()
    }

    /// An arc flag: one character, `0` or `1`, possibly with no separator.
    fn flag(&mut self) -> Option<bool> {
        self.skip();
        let c = *self.s.get(self.i)?;
        self.i += 1;
        match c {
            b'0' => Some(false),
            b'1' => Some(true),
            _ => None,
        }
    }
}

/// Parse SVG path data. A syntax error ends the path at that point.
fn path_data(d: &str) -> Option<Path> {
    let mut sc = Scan {
        s: d.as_bytes(),
        i: 0,
    };
    let mut pb = PathBuilder::new();
    let (mut cx, mut cy) = (0.0_f32, 0.0_f32);
    let (mut sx, mut sy) = (0.0_f32, 0.0_f32);
    // Last control point for S/T reflection, and the command that made it.
    let (mut lx, mut ly) = (0.0_f32, 0.0_f32);
    let mut last = b' ';
    let mut cmd = 0u8;
    let mut segs = 0usize;
    'outer: loop {
        if let Some(c) = sc.command() {
            cmd = c;
            if c == b'Z' || c == b'z' {
                pb.close();
                (cx, cy) = (sx, sy);
                last = c;
                continue;
            }
        } else if !sc.has_number() || cmd == 0 {
            break;
        }
        segs += 1;
        if segs > MAX_PATH_SEGMENTS {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
        macro_rules! n {
            () => {
                match sc.number() {
                    Some(v) => v,
                    None => break 'outer,
                }
            };
        }
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let (x, y) = (n!() + ox, n!() + oy);
                pb.move_to(x, y);
                (cx, cy, sx, sy) = (x, y, x, y);
                // Further pairs after a moveto are implicit linetos.
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                let (x, y) = (n!() + ox, n!() + oy);
                pb.line_to(x, y);
                (cx, cy) = (x, y);
            }
            b'H' => {
                let x = n!() + ox;
                pb.line_to(x, cy);
                cx = x;
            }
            b'V' => {
                let y = n!() + oy;
                pb.line_to(cx, y);
                cy = y;
            }
            b'C' => {
                let (x1, y1) = (n!() + ox, n!() + oy);
                let (x2, y2) = (n!() + ox, n!() + oy);
                let (x, y) = (n!() + ox, n!() + oy);
                pb.cubic_to(x1, y1, x2, y2, x, y);
                (lx, ly, cx, cy) = (x2, y2, x, y);
            }
            b'S' => {
                let (x2, y2) = (n!() + ox, n!() + oy);
                let (x, y) = (n!() + ox, n!() + oy);
                let (x1, y1) = if matches!(last, b'C' | b'c' | b'S' | b's') {
                    (2.0 * cx - lx, 2.0 * cy - ly)
                } else {
                    (cx, cy)
                };
                pb.cubic_to(x1, y1, x2, y2, x, y);
                (lx, ly, cx, cy) = (x2, y2, x, y);
            }
            b'Q' => {
                let (x1, y1) = (n!() + ox, n!() + oy);
                let (x, y) = (n!() + ox, n!() + oy);
                pb.quad_to(x1, y1, x, y);
                (lx, ly, cx, cy) = (x1, y1, x, y);
            }
            b'T' => {
                let (x, y) = (n!() + ox, n!() + oy);
                let (x1, y1) = if matches!(last, b'Q' | b'q' | b'T' | b't') {
                    (2.0 * cx - lx, 2.0 * cy - ly)
                } else {
                    (cx, cy)
                };
                pb.quad_to(x1, y1, x, y);
                (lx, ly, cx, cy) = (x1, y1, x, y);
            }
            b'A' => {
                let (rx, ry, rot) = (n!(), n!(), n!());
                let (Some(large), Some(sweep)) = (sc.flag(), sc.flag()) else {
                    break;
                };
                let (x, y) = (n!() + ox, n!() + oy);
                arc(&mut pb, (cx, cy), (x, y), (rx, ry), rot, large, sweep);
                (cx, cy) = (x, y);
            }
            _ => break,
        }
        last = cmd;
    }
    pb.finish()
}

/// Append an SVG elliptical arc as cubic Beziers (endpoint parameterization,
/// SVG 1.1 appendix F.6).
fn arc(
    pb: &mut PathBuilder,
    (x0, y0): (f32, f32),
    (x, y): (f32, f32),
    (rx, ry): (f32, f32),
    rot_deg: f32,
    large: bool,
    sweep: bool,
) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if (x0 - x).abs() < f32::EPSILON && (y0 - y).abs() < f32::EPSILON {
        return;
    }
    if rx < f32::EPSILON || ry < f32::EPSILON {
        pb.line_to(x, y);
        return;
    }
    let phi = rot_deg.to_radians();
    let (sp, cp) = phi.sin_cos();
    let (dx, dy) = ((x0 - x) / 2.0, (y0 - y) / 2.0);
    let (x1p, y1p) = (cp * dx + sp * dy, -sp * dx + cp * dy);
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut co = if den > 0.0 {
        (num / den).max(0.0).sqrt()
    } else {
        0.0
    };
    if large == sweep {
        co = -co;
    }
    let (cxp, cyp) = (co * rx * y1p / ry, -co * ry * x1p / rx);
    let (cx, cy) = (
        cp * cxp - sp * cyp + (x0 + x) / 2.0,
        sp * cxp + cp * cyp + (y0 + y) / 2.0,
    );
    let ang = |ux: f32, uy: f32, vx: f32, vy: f32| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let th1 = ang(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut dth = ang(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    if !sweep && dth > 0.0 {
        dth -= std::f32::consts::TAU;
    } else if sweep && dth < 0.0 {
        dth += std::f32::consts::TAU;
    }
    let n = (dth.abs() / std::f32::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let step = dth / n as f32;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let pt = |t: f32| {
        let (s, c) = t.sin_cos();
        (
            cx + cp * rx * c - sp * ry * s,
            cy + sp * rx * c + cp * ry * s,
        )
    };
    let dv = |t: f32| {
        let (s, c) = t.sin_cos();
        (-cp * rx * s - sp * ry * c, -sp * rx * s + cp * ry * c)
    };
    let mut t = th1;
    for i in 0..n {
        let (p0, d0) = (pt(t), dv(t));
        let t2 = t + step;
        let (mut p1, d1) = (pt(t2), dv(t2));
        if i + 1 == n {
            p1 = (x, y);
        }
        pb.cubic_to(
            p0.0 + k * d0.0,
            p0.1 + k * d0.1,
            p1.0 - k * d1.0,
            p1.1 - k * d1.1,
            p1.0,
            p1.1,
        );
        t = t2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let p = pm.pixel(x, y).map(|c| c.demultiply());
        p.map_or([0; 4], |c| [c.red(), c.green(), c.blue(), c.alpha()])
    }

    fn render_svg(html: &str) -> Pixmap {
        let dom = eleven_dom::parse_html(html);
        let id = dom
            .descendants(dom.document())
            .into_iter()
            .find(|i| dom.element(*i).is_some_and(|e| e.local_name() == "svg"))
            .expect("svg element");
        render(&dom, id).expect("rendered")
    }

    #[test]
    fn shapes_fill_and_stroke_with_viewbox_scaling() {
        let pm = render_svg(
            r##"<svg width="100" height="50" viewBox="0 0 10 5">
              <rect x="0" y="0" width="5" height="5" fill="#ff0000"/>
              <circle cx="7.5" cy="2.5" r="2" fill="blue" stroke="none"/>
            </svg>"##,
        );
        assert_eq!((pm.width(), pm.height()), (100, 50));
        assert_eq!(px(&pm, 20, 25), [255, 0, 0, 255]);
        assert_eq!(px(&pm, 75, 25), [0, 0, 255, 255]);
        assert_eq!(px(&pm, 99, 2)[3], 0);
    }

    #[test]
    fn paths_arcs_and_transforms() {
        let pm = render_svg(
            r##"<svg width="40" height="40">
              <g transform="translate(20 20)" fill="green">
                <path d="M-10-10h20v20h-20z"/>
              </g>
              <path d="M2 38 a4 4 0 0 1 8 0" stroke="#000" fill="none" stroke-width="2"/>
            </svg>"##,
        );
        assert_eq!(px(&pm, 20, 20), [0, 128, 0, 255]);
        assert_eq!(px(&pm, 5, 5)[3], 0);
        // The half circle arch passes over (6, 34).
        assert!(px(&pm, 6, 34)[3] > 200);
    }

    #[test]
    fn style_attribute_and_current_color() {
        let pm = render_svg(
            r##"<svg width="10" height="10" style="color:#00f"><rect width="10" height="10" style="fill:currentColor;opacity:0.5"/></svg>"##,
        );
        let c = px(&pm, 5, 5);
        assert_eq!((c[0], c[1]), (0, 0));
        assert!((120..=135).contains(&c[3]));
    }

    #[test]
    fn default_size_and_unsupported_children_are_skipped() {
        let dom = eleven_dom::parse_html("<svg><text>hi</text><use href='#a'/></svg>");
        let id = dom
            .descendants(dom.document())
            .into_iter()
            .find(|i| dom.element(*i).is_some_and(|e| e.local_name() == "svg"))
            .expect("svg");
        assert_eq!(intrinsic_size(&dom, id), Some((300.0, 150.0)));
        let pm = render(&dom, id).expect("pm");
        assert_eq!(px(&pm, 10, 10)[3], 0);
    }
}
