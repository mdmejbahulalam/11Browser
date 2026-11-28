//! Replay of recorded canvas 2D drawing commands.
//!
//! Page script draws through a recording `CanvasRenderingContext2D`
//! (`eleven-js`, `canvas.js`). The screenshot snapshot carries each canvas as
//! JSON `{"w":..,"h":..,"ops":[..]}` and this module replays it with
//! tiny-skia into a transparent pixmap. Ops (paths already carry the
//! transform that was current when they were built):
//!
//! - `["f", color, alpha, path, evenodd]` fill a path
//! - `["s", color, alpha, lineWidth, path, cap, join, dash[], dashOffset]` stroke
//! - `["c", path]` clear (`clearRect`)
//! - `["t", color, alpha, x, y, text, sizePx, family, bold, align]` fill text
//!   (`y` is the top of the line box)
//!
//! A path is a list of `["M",x,y]`, `["L",x,y]`, `["C",x1,y1,x2,y2,x,y]`,
//! `["Z"]`. Not supported: gradients, patterns, clipping, images, pixel access.

use serde_json::Value;
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, StrokeDash, Transform,
};

use crate::style::TextAlign;
use crate::text::{font_kind, Span, TextEngine, TextRun};
use crate::values::{parse_color, Rgba};

const MAX_SIDE: f64 = 8192.0;
const MAX_AREA: f64 = 16_000_000.0;
const MAX_OPS: usize = 100_000;

fn parse(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes).ok()
}

/// Declared bitmap size of a canvas recording.
pub(crate) fn size(bytes: &[u8]) -> Option<(f32, f32)> {
    let v = parse(bytes)?;
    let (w, h) = (v.get("w")?.as_f64()?, v.get("h")?.as_f64()?);
    (w >= 1.0 && h >= 1.0 && w <= MAX_SIDE && h <= MAX_SIDE && w * h <= MAX_AREA)
        .then_some((w as f32, h as f32))
}

fn path_of(v: &Value) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for seg in v.as_array()? {
        let a = seg.as_array()?;
        let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|n| n as f32);
        match a.first()?.as_str()? {
            "M" => pb.move_to(f(1)?, f(2)?),
            "L" => pb.line_to(f(1)?, f(2)?),
            "C" => pb.cubic_to(f(1)?, f(2)?, f(3)?, f(4)?, f(5)?, f(6)?),
            "Z" => pb.close(),
            _ => {}
        }
    }
    pb.finish()
}

fn paint_of(color: &Value, alpha: &Value) -> Option<Paint<'static>> {
    let c = parse_color(color.as_str()?)?;
    let a = (f32::from(c.a) * alpha.as_f64().unwrap_or(1.0).clamp(0.0, 1.0) as f32)
        .round()
        .clamp(0.0, 255.0) as u8;
    let mut p = Paint::default();
    p.set_color_rgba8(c.r, c.g, c.b, a);
    p.anti_alias = true;
    Some(p)
}

/// Replay a recording into a pixmap of its declared size.
pub(crate) fn render(bytes: &[u8], engine: &mut TextEngine) -> Option<Pixmap> {
    let v = parse(bytes)?;
    let (w, h) = size(bytes)?;
    let mut pm = Pixmap::new(w as u32, h as u32)?;
    for op in v.get("ops")?.as_array()?.iter().take(MAX_OPS) {
        let Some(a) = op.as_array() else { continue };
        let at = |i: usize| a.get(i).unwrap_or(&Value::Null);
        match at(0).as_str() {
            Some("f") => {
                if let (Some(paint), Some(path)) = (paint_of(at(1), at(2)), path_of(at(3))) {
                    let rule = if at(4).as_bool().unwrap_or(false) {
                        FillRule::EvenOdd
                    } else {
                        FillRule::Winding
                    };
                    pm.fill_path(&path, &paint, rule, Transform::identity(), None);
                }
            }
            Some("s") => {
                let (Some(paint), Some(path)) = (paint_of(at(1), at(2)), path_of(at(4))) else {
                    continue;
                };
                let width = at(3).as_f64().unwrap_or(1.0) as f32;
                if width <= 0.0 {
                    continue;
                }
                let mut dash: Vec<f32> = at(7)
                    .as_array()
                    .map(|d| {
                        d.iter()
                            .filter_map(|n| n.as_f64().map(|n| n as f32))
                            .collect()
                    })
                    .unwrap_or_default();
                if dash.len() % 2 == 1 {
                    let again = dash.clone();
                    dash.extend(again);
                }
                let stroke = Stroke {
                    width,
                    line_cap: match at(5).as_str() {
                        Some("round") => LineCap::Round,
                        Some("square") => LineCap::Square,
                        _ => LineCap::Butt,
                    },
                    line_join: match at(6).as_str() {
                        Some("round") => LineJoin::Round,
                        Some("bevel") => LineJoin::Bevel,
                        _ => LineJoin::Miter,
                    },
                    dash: StrokeDash::new(dash, at(8).as_f64().unwrap_or(0.0) as f32),
                    ..Stroke::default()
                };
                pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
            Some("c") => {
                if let Some(path) = path_of(at(1)) {
                    let paint = Paint {
                        blend_mode: tiny_skia::BlendMode::Clear,
                        anti_alias: true,
                        ..Paint::default()
                    };
                    pm.fill_path(
                        &path,
                        &paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
            }
            Some("t") => text(&mut pm, a, engine),
            _ => {}
        }
    }
    Some(pm)
}

fn text(pm: &mut Pixmap, a: &[Value], engine: &mut TextEngine) {
    let at = |i: usize| a.get(i).unwrap_or(&Value::Null);
    let Some(color) = at(1).as_str().and_then(parse_color) else {
        return;
    };
    let alpha = at(2).as_f64().unwrap_or(1.0).clamp(0.0, 1.0) as f32;
    let (x, y) = (
        at(3).as_f64().unwrap_or(0.0) as f32,
        at(4).as_f64().unwrap_or(0.0) as f32,
    );
    let Some(s) = at(5).as_str().filter(|s| !s.is_empty() && s.len() < 4096) else {
        return;
    };
    let size = at(6).as_f64().unwrap_or(10.0).clamp(1.0, 512.0) as f32;
    let run = TextRun {
        spans: vec![Span {
            text: s.to_owned(),
            size,
            line_height: size * 1.1641,
            weight: if at(8).as_bool().unwrap_or(false) {
                700
            } else {
                400
            },
            italic: false,
            font: font_kind(at(7).as_str().unwrap_or("")),
            color: Rgba { a: 255, ..color },
        }],
        base_size: size,
        base_line_height: size * 1.1641,
        align: TextAlign::Left,
        nowrap: true,
    };
    let (tw, _) = engine.measure(&run, None);
    let left = match at(9).as_str() {
        Some("center") => x - tw / 2.0,
        Some("right" | "end") => x - tw,
        _ => x,
    };
    let (ox, oy) = (left.round() as i32, y.round() as i32);
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let data = pm.data_mut();
    engine.draw(&run, None, |gx, gy, gw, gh, c| {
        let sa = f32::from(c[3]) / 255.0 * alpha * f32::from(color.a) / 255.0;
        if sa <= 0.0 {
            return;
        }
        for yy in (oy + gy).max(0)..(oy + gy + gh as i32).min(ph) {
            for xx in (ox + gx).max(0)..(ox + gx + gw as i32).min(pw) {
                let i = (yy as usize * pw as usize + xx as usize) * 4;
                let inv = 1.0 - sa;
                // The pixmap is premultiplied: src * sa + dst * (1 - sa).
                let mix = |src: u8, dst: u8| {
                    (f32::from(src) * sa + f32::from(dst) * inv)
                        .round()
                        .min(255.0) as u8
                };
                data[i] = mix(c[0], data[i]);
                data[i + 1] = mix(c[1], data[i + 1]);
                data[i + 2] = mix(c[2], data[i + 2]);
                data[i + 3] = ((sa * 255.0) + f32::from(data[i + 3]) * inv)
                    .round()
                    .min(255.0) as u8;
            }
        }
    });
}
