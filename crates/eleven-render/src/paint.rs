//! Paint: backgrounds, borders and text into a tiny-skia pixmap.
//!
//! Scope: axis-aligned boxes snapped to whole pixels, uniform border-radius
//! backgrounds, sharp box-shadow, rectangular overflow clipping, solid borders
//! (every non-`none` style draws solid), opacity multiplied down the tree per
//! element (not as a group), no images and no
//! stacking contexts: elements paint in document order, backgrounds and
//! borders first, then all text. Paint never fetches anything.

use std::collections::HashMap;

use eleven_dom::{Dom, NodeId};
use tiny_skia::{Paint, Pixmap, Rect, Transform};

use crate::images::Images;
use crate::layout::LayoutTree;
use crate::style::{BorderStyle, Styles, Visibility};
use crate::text::TextEngine;
use crate::values::Rgba;

type Clip = Option<[f32; 4]>;

#[allow(clippy::too_many_arguments)]
fn fill(pm: &mut Pixmap, l: f32, t: f32, r: f32, b: f32, c: Rgba, opacity: f32, clip: Clip) {
    let alpha = (f32::from(c.a) * opacity).round().clamp(0.0, 255.0) as u8;
    if alpha == 0 {
        return;
    }
    let (mut l, mut t, mut r, mut b) = (l.round(), t.round(), r.round(), b.round());
    if let Some([cl, ct, cr, cb]) = clip {
        (l, t, r, b) = (
            l.max(cl.round()),
            t.max(ct.round()),
            r.min(cr.round()),
            b.min(cb.round()),
        );
    }
    // An empty rectangle would be drawn as a hairline by tiny-skia.
    if r <= l || b <= t {
        return;
    }
    let Some(rect) = Rect::from_ltrb(l, t, r, b) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(c.r, c.g, c.b, alpha);
    paint.anti_alias = false;
    pm.fill_rect(rect, &paint, Transform::identity(), None);
}

/// Source-over blend of one straight-alpha color onto the opaque pixmap.
#[allow(clippy::too_many_arguments)]
fn blend(pm: &mut Pixmap, x: i32, y: i32, w: u32, h: u32, rgba: [u8; 4], opacity: f32, clip: Clip) {
    let a = (f32::from(rgba[3]) * opacity).round().clamp(0.0, 255.0) as u32;
    if a == 0 {
        return;
    }
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let (cl, ct, cr, cb) = match clip {
        Some([l, t, r, b]) => (
            l.round() as i32,
            t.round() as i32,
            r.round() as i32,
            b.round() as i32,
        ),
        None => (0, 0, pw, ph),
    };
    let x0 = x.max(0).max(cl);
    let y0 = y.max(0).max(ct);
    let x1 = x.saturating_add(w as i32).min(pw).min(cr);
    let y1 = y.saturating_add(h as i32).min(ph).min(cb);
    let data = pm.data_mut();
    for yy in y0..y1 {
        for xx in x0..x1 {
            let i = (yy as usize * pw as usize + xx as usize) * 4;
            for k in 0..3 {
                let src = u32::from(rgba[k]);
                let dst = u32::from(data[i + k]);
                data[i + k] = ((src * a + dst * (255 - a) + 127) / 255) as u8;
            }
            let da = u32::from(data[i + 3]);
            data[i + 3] = (a + da * (255 - a) / 255).min(255) as u8;
        }
    }
}

/// Paint the document onto a white pixmap of the given size.
pub fn paint(
    dom: &Dom,
    styles: &Styles,
    layout: &LayoutTree,
    images: &Images,
    engine: &mut TextEngine,
    width: u32,
    height: u32,
) -> Option<Pixmap> {
    let mut pm = Pixmap::new(width, height)?;
    pm.fill(tiny_skia::Color::WHITE);

    // Effective opacity per element: its own times its ancestors'.
    let mut opacity: HashMap<u32, f32> = HashMap::new();
    for id in dom.descendants(dom.document()) {
        let Some(cs) = styles.get(id) else { continue };
        let parent = dom
            .parent(id)
            .and_then(|p| opacity.get(&p.index()).copied())
            .unwrap_or(1.0);
        opacity.insert(id.index(), parent * cs.opacity);
    }
    let op = |id: NodeId| opacity.get(&id.index()).copied().unwrap_or(1.0);

    // Clip rectangle each element paints under: the padding boxes of its
    // `overflow: hidden` ancestors. `inner` adds the element's own box.
    let mut outer_clip: HashMap<u32, Clip> = HashMap::new();
    let mut inner_clip: HashMap<u32, Clip> = HashMap::new();
    for id in dom.descendants(dom.document()) {
        let parent = dom
            .parent(id)
            .and_then(|p| inner_clip.get(&p.index()).copied())
            .unwrap_or(None);
        outer_clip.insert(id.index(), parent);
        let mut mine = parent;
        if let (Some(cs), Some(r)) = (styles.get(id), layout.get(id)) {
            if cs.overflow_clip {
                let b = cs.border_width;
                let rect = [
                    r.x + b[3],
                    r.y + b[0],
                    r.x + r.width - b[1],
                    r.y + r.height - b[2],
                ];
                mine = Some(match parent {
                    Some(p) => [
                        p[0].max(rect[0]),
                        p[1].max(rect[1]),
                        p[2].min(rect[2]),
                        p[3].min(rect[3]),
                    ],
                    None => rect,
                });
            }
        }
        inner_clip.insert(id.index(), mine);
    }

    for id in dom.descendants(dom.document()) {
        let (Some(cs), Some(r)) = (styles.get(id), layout.get(id)) else {
            continue;
        };
        if cs.visibility != Visibility::Visible {
            continue;
        }
        let o = op(id);
        let clip = outer_clip.get(&id.index()).copied().unwrap_or(None);
        let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.width, r.y + r.height);
        if let Some(s) = cs.box_shadow {
            fill(
                &mut pm,
                x0 + s.dx - s.spread,
                y0 + s.dy - s.spread,
                x1 + s.dx + s.spread,
                y1 + s.dy + s.spread,
                s.color,
                o,
                clip,
            );
        }
        if cs.border_radius > 0.5 && cs.background_color.a > 0 {
            rounded_fill(
                &mut pm,
                (x0, y0, x1, y1),
                cs.border_radius,
                cs.background_color,
                o,
            );
        } else {
            fill(&mut pm, x0, y0, x1, y1, cs.background_color, o, clip);
        }
        let bw: Vec<f32> = (0..4)
            .map(|i| {
                let w = cs.border_width[i];
                let drawn = !matches!(cs.border_style[i], BorderStyle::None | BorderStyle::Hidden);
                if drawn && w > 0.0 {
                    w.round().max(1.0)
                } else {
                    0.0
                }
            })
            .collect();
        let col = &cs.border_color;
        fill(&mut pm, x0, y0, x1, y0 + bw[0], col[0], o, clip);
        fill(&mut pm, x0, y1 - bw[2], x1, y1, col[2], o, clip);
        fill(
            &mut pm,
            x0,
            y0 + bw[0],
            x0 + bw[3],
            y1 - bw[2],
            col[3],
            o,
            clip,
        );
        fill(
            &mut pm,
            x1 - bw[1],
            y0 + bw[0],
            x1,
            y1 - bw[2],
            col[1],
            o,
            clip,
        );
        if let Some(img) = images.by_node.get(&id.index()) {
            let b = cs.border_width;
            draw_image(
                &mut pm,
                img,
                (x0 + b[3], y0 + b[0], x1 - b[1], y1 - b[2]),
                o,
                clip,
            );
        }
    }

    for tb in layout.text_boxes() {
        let Some(run) = layout.run(tb.run) else {
            continue;
        };
        let visible = styles
            .get(tb.owner)
            .is_some_and(|s| s.visibility == Visibility::Visible);
        if !visible {
            continue;
        }
        let o = op(tb.owner);
        let tclip = inner_clip.get(&tb.owner.index()).copied().unwrap_or(None);
        let (ox, oy) = (tb.rect.x.round() as i32, tb.rect.y.round() as i32);
        engine.draw(run, Some(tb.rect.width), |x, y, w, h, c| {
            blend(&mut pm, ox + x, oy + y, w, h, c, o, tclip);
        });
    }
    Some(pm)
}

/// Anti-aliased rounded rectangle (uniform radius, no clipping).
fn rounded_fill(pm: &mut Pixmap, r: (f32, f32, f32, f32), radius: f32, c: Rgba, opacity: f32) {
    let (l, t, rr, b) = r;
    let (w, h) = (rr - l, b - t);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let rad = radius.min(w / 2.0).min(h / 2.0);
    let k = rad * 0.552_285;
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(l + rad, t);
    pb.line_to(rr - rad, t);
    pb.cubic_to(rr - rad + k, t, rr, t + rad - k, rr, t + rad);
    pb.line_to(rr, b - rad);
    pb.cubic_to(rr, b - rad + k, rr - rad + k, b, rr - rad, b);
    pb.line_to(l + rad, b);
    pb.cubic_to(l + rad - k, b, l, b - rad + k, l, b - rad);
    pb.line_to(l, t + rad);
    pb.cubic_to(l, t + rad - k, l + rad - k, t, l + rad, t);
    pb.close();
    let Some(path) = pb.finish() else { return };
    let alpha = (f32::from(c.a) * opacity).round().clamp(0.0, 255.0) as u8;
    let mut paint = Paint::default();
    paint.set_color_rgba8(c.r, c.g, c.b, alpha);
    paint.anti_alias = true;
    pm.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// Draw a decoded image scaled into the given box, clipped to `clip`.
fn draw_image(
    pm: &mut Pixmap,
    img: &Pixmap,
    (l, t, r, b): (f32, f32, f32, f32),
    opacity: f32,
    clip: Clip,
) {
    let (w, h) = (r - l, b - t);
    if w <= 0.0 || h <= 0.0 || img.width() == 0 || img.height() == 0 {
        return;
    }
    let mut mask = None;
    if let Some([cl, ct, cr, cb]) = clip {
        let Some(rect) = Rect::from_ltrb(cl, ct, cr.max(cl + 0.01), cb.max(ct + 0.01)) else {
            return;
        };
        let mut m = tiny_skia::Mask::new(pm.width(), pm.height());
        if let Some(m) = m.as_mut() {
            m.fill_path(
                &tiny_skia::PathBuilder::from_rect(rect),
                tiny_skia::FillRule::Winding,
                false,
                Transform::identity(),
            );
        }
        mask = m;
    }
    let paint = tiny_skia::PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0),
        quality: tiny_skia::FilterQuality::Bilinear,
        ..tiny_skia::PixmapPaint::default()
    };
    let sx = w / img.width() as f32;
    let sy = h / img.height() as f32;
    pm.draw_pixmap(
        0,
        0,
        img.as_ref(),
        &paint,
        Transform::from_row(sx, 0.0, 0.0, sy, l, t),
        mask.as_ref(),
    );
}
