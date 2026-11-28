//! Rendering (feature `render` of the CLI). Slice 1 of M5: the image type,
//! the entry point and a placeholder painter that draws the same synthetic
//! one-box-per-element layout as the CDP stand-in (ADR-009). Style, real
//! layout, text and paint replace it in later slices; the harness in
//! `render-repros/` is what they are held to.

use eleven_dom::parse_html;

mod canvas;
mod css;
mod images;
mod layout;
mod paint;
mod pdf;
mod style;
mod svg;
mod text;
mod values;

pub use images::Images;
pub use layout::{
    layout_document, layout_document_images, layout_document_with, BoxRect, LayoutTree, TextBox,
};
pub use pdf::render_pdf;
pub use style::{compute_styles, ComputedStyle, Display, Shadow, Styles, PROPERTIES};
pub use text::{set_font_dir, FontKind, Span, TextEngine, TextRun};
pub use values::Rgba;

/// Which M5 slice the renderer has reached. Layout checks in
/// `render-repros/checks.json` carry the stage that makes them testable.
pub const STAGE: u32 = 8;

/// Largest image the renderer will allocate, in pixels.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RenderError {
    #[error("viewport {0}x{1} is empty or larger than {MAX_PIXELS} pixels")]
    BadViewport(u32, u32),
    #[error("png encoding failed: {0}")]
    Encode(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

impl Viewport {
    pub const DEFAULT: Viewport = Viewport {
        width: 800,
        height: 600,
    };
}

/// A raster image: 8-bit RGBA, row-major, no padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    #[cfg(test)]
    fn filled(width: u32, height: u32, px: [u8; 4]) -> Image {
        let n = width as usize * height as usize;
        let mut rgba = Vec::with_capacity(n * 4);
        for _ in 0..n {
            rgba.extend_from_slice(&px);
        }
        Image {
            width,
            height,
            rgba,
        }
    }

    #[cfg(test)]
    fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, px: [u8; 4]) {
        let x1 = x.saturating_add(w).min(self.width);
        let y1 = y.saturating_add(h).min(self.height);
        for yy in y..y1 {
            for xx in x..x1 {
                let i = (yy as usize * self.width as usize + xx as usize) * 4;
                self.rgba[i..i + 4].copy_from_slice(&px);
            }
        }
    }

    /// Encode as PNG.
    pub fn to_png(&self) -> Result<Vec<u8>, RenderError> {
        let size = tiny_skia::IntSize::from_wh(self.width, self.height)
            .ok_or(RenderError::BadViewport(self.width, self.height))?;
        let pm = tiny_skia::Pixmap::from_vec(self.rgba.clone(), size)
            .ok_or(RenderError::BadViewport(self.width, self.height))?;
        pm.encode_png()
            .map_err(|e| RenderError::Encode(e.to_string()))
    }

    /// True when every pixel has the same colour (nothing was drawn).
    pub fn is_blank(&self) -> bool {
        match self.rgba.get(..4) {
            Some(first) => self.rgba.chunks_exact(4).all(|p| p == first),
            None => true,
        }
    }

    /// FNV-1a over the size and pixels: equal images give equal values on
    /// every platform, so it is the determinism check.
    pub fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |b: u8| {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        };
        for b in self
            .width
            .to_le_bytes()
            .into_iter()
            .chain(self.height.to_le_bytes())
        {
            feed(b);
        }
        for &b in &self.rgba {
            feed(b);
        }
        h
    }
}

/// What to render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderOptions {
    pub viewport: Viewport,
    /// Render the whole document height instead of just the viewport.
    pub full_page: bool,
}

/// Render an HTML document into a viewport-sized image.
pub fn render_html(html: &str, viewport: Viewport) -> Result<Image, RenderError> {
    render_html_with(
        html,
        &RenderOptions {
            viewport,
            full_page: false,
        },
    )
}

/// Render with options. Styles come from the document's `<style>` elements.
pub fn render_html_with(html: &str, opts: &RenderOptions) -> Result<Image, RenderError> {
    render_html_with_images(html, opts, &std::collections::HashMap::new())
}

/// Like [`render_html_with`]. `resources` maps an `<img src>` value to the
/// PNG bytes the host fetched for it; `data:` URIs need no entry.
pub fn render_html_with_images(
    html: &str,
    opts: &RenderOptions,
    resources: &std::collections::HashMap<String, Vec<u8>>,
) -> Result<Image, RenderError> {
    render_document(html, opts, &[], resources)
}

/// Like [`render_html_with_images`], with extra stylesheets (fetched by the
/// host from `<link>` elements) applied after the document's own `<style>`.
pub fn render_document(
    html: &str,
    opts: &RenderOptions,
    sheets: &[&str],
    resources: &std::collections::HashMap<String, Vec<u8>>,
) -> Result<Image, RenderError> {
    let vp = opts.viewport;
    let pixels = u64::from(vp.width) * u64::from(vp.height);
    if vp.width == 0 || vp.height == 0 || pixels > MAX_PIXELS {
        return Err(RenderError::BadViewport(vp.width, vp.height));
    }
    let dom = parse_html(html);
    let styles = compute_styles(&dom, sheets);
    let mut engine = TextEngine::new();
    let images = Images::load(&dom, resources, &mut engine);
    let layout = layout_document_images(&dom, &styles, vp.width as f32, &mut engine, &images);
    let mut height = vp.height;
    if opts.full_page {
        let full = layout.content_height.ceil().max(0.0) as u64;
        let cap = (MAX_PIXELS / u64::from(vp.width)).max(1);
        height = u32::try_from(full.min(cap))
            .unwrap_or(u32::MAX)
            .max(vp.height);
    }
    let pm = paint::paint(
        &dom,
        &styles,
        &layout,
        &images,
        &mut engine,
        vp.width,
        height,
    )
    .ok_or(RenderError::BadViewport(vp.width, height))?;
    Ok(Image {
        width: vp.width,
        height,
        rgba: pm.data().to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(img: &Image, x: u32, y: u32) -> [u8; 3] {
        let i = (y as usize * img.width as usize + x as usize) * 4;
        [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2]]
    }

    #[test]
    fn overflow_clips_shadow_draws_and_radius_rounds() {
        let h = "<style>body{margin:0}\
#c{width:50px;height:50px;overflow:hidden}\
#in{width:100px;height:100px;background:#f00}\
#s{margin:20px 0 0 20px;width:10px;height:10px;background:#00f;box-shadow:6px 6px #0f0}\
#r{width:40px;height:40px;background:#000;border-radius:20px}</style>\
<div id=c><div id=in></div></div><div id=s></div><div id=r></div>";
        let img = render_html(
            h,
            Viewport {
                width: 120,
                height: 200,
            },
        )
        .unwrap();
        assert_eq!(rgb(&img, 25, 25), [255, 0, 0]); // inside the clip
        assert_eq!(rgb(&img, 75, 25), [255, 255, 255]); // clipped away
        assert_eq!(rgb(&img, 5, 60), [255, 255, 255]);
        assert_eq!(rgb(&img, 33, 83), [0, 255, 0]); // shadow below the box
        assert_eq!(rgb(&img, 22, 72), [0, 0, 255]); // the box itself
                                                    // rounded corner stays white, centre is black
        let ry = 80;
        assert_eq!(rgb(&img, 0, ry), [255, 255, 255]);
        assert_eq!(rgb(&img, 20, ry + 20), [0, 0, 0]);
    }

    #[test]
    fn png_data_uri_images_size_and_paint() {
        // Encode a 2x2 PNG (red, green / blue, white) and embed it as base64.
        let size = tiny_skia::IntSize::from_wh(2, 2).unwrap();
        let px: Vec<u8> = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let png = tiny_skia::Pixmap::from_vec(px, size)
            .unwrap()
            .encode_png()
            .unwrap();
        let b64 = {
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::new();
            for c in png.chunks(3) {
                let n = (u32::from(c[0]) << 16)
                    | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                    | u32::from(*c.get(2).unwrap_or(&0));
                for i in 0..4 {
                    if i <= c.len() {
                        s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                    } else {
                        s.push('=');
                    }
                }
            }
            s
        };
        let h = format!(
            "<style>body{{margin:0}}img{{display:block;width:20px}}</style>\
<img id=i src='data:image/png;base64,{b64}'><div id=after style='height:5px;background:#000'></div>"
        );
        let img = render_html(
            &h,
            Viewport {
                width: 40,
                height: 40,
            },
        )
        .unwrap();
        // width 20 keeps the 1:1 aspect ratio, so the image is 20x20.
        assert_eq!(rgb(&img, 2, 2), [255, 0, 0]);
        assert_eq!(rgb(&img, 18, 2), [0, 255, 0]);
        assert_eq!(rgb(&img, 2, 18), [0, 0, 255]);
        assert_eq!(rgb(&img, 18, 18), [255, 255, 255]);
        assert_eq!(rgb(&img, 5, 22), [0, 0, 0]); // next box starts after the 20px image
    }

    #[test]
    fn extra_stylesheets_apply_after_style_elements() {
        let h = "<style>body{margin:0}p{margin:0;background:#f00;height:10px}</style><p>x</p>";
        let o = RenderOptions {
            viewport: Viewport {
                width: 20,
                height: 20,
            },
            full_page: false,
        };
        let plain = render_document(h, &o, &[], &std::collections::HashMap::new()).unwrap();
        let sheeted = render_document(
            h,
            &o,
            &["p{background:#0f0}"],
            &std::collections::HashMap::new(),
        )
        .unwrap();
        assert_eq!(rgb(&plain, 15, 8), [255, 0, 0]);
        assert_eq!(rgb(&sheeted, 15, 8), [0, 255, 0]);
    }

    #[test]
    fn blank_detection_and_fingerprint() {
        let a = Image::filled(4, 4, [1, 2, 3, 4]);
        assert!(a.is_blank());
        let mut b = a.clone();
        b.fill_rect(1, 1, 1, 1, [9, 9, 9, 9]);
        assert!(!b.is_blank());
        assert_ne!(a.fingerprint(), b.fingerprint());
        assert_eq!(a.fingerprint(), a.clone().fingerprint());
    }

    #[test]
    fn rendering_is_deterministic_and_draws_elements() {
        let html = "<title>t</title><p>a</p><p>b</p>";
        let one = render_html(html, Viewport::DEFAULT).unwrap();
        let two = render_html(html, Viewport::DEFAULT).unwrap();
        assert_eq!(one, two);
        assert!(!one.is_blank());
        assert_eq!((one.width, one.height), (800, 600));
    }

    #[test]
    fn bad_viewports_are_rejected() {
        for (w, h) in [(0, 10), (10, 0), (100_000, 100_000)] {
            assert_eq!(
                render_html(
                    "",
                    Viewport {
                        width: w,
                        height: h
                    }
                ),
                Err(RenderError::BadViewport(w, h))
            );
        }
    }

    #[test]
    fn many_elements_are_clipped_to_the_viewport() {
        let html = "<p>x</p>".repeat(5000);
        let img = render_html(
            &html,
            Viewport {
                width: 100,
                height: 50,
            },
        )
        .unwrap();
        assert_eq!(img.rgba.len(), 100 * 50 * 4);
    }

    fn px(img: &Image, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * img.width as usize + x as usize) * 4;
        [
            img.rgba[i],
            img.rgba[i + 1],
            img.rgba[i + 2],
            img.rgba[i + 3],
        ]
    }

    #[test]
    fn backgrounds_borders_and_opacity_paint_exact_pixels() {
        let html = r#"<style>body{margin:0}
            #a{width:20px;height:10px;background:#ff0000}
            #b{width:20px;height:10px;border:2px solid #0000ff;background:#00ff00}
            #c{width:20px;height:10px;background:#000;opacity:0.5}
            #d{width:20px;height:10px;background:#f00;visibility:hidden}</style>
            <div id=a></div><div id=b></div><div id=c></div><div id=d></div>"#;
        let img = render_html(
            html,
            Viewport {
                width: 40,
                height: 60,
            },
        )
        .unwrap();
        assert_eq!(px(&img, 5, 5), [255, 0, 0, 255]);
        assert_eq!(px(&img, 30, 5), [255, 255, 255, 255]);
        // #b spans y 10..(10+14): 2px border, then the green background.
        assert_eq!(px(&img, 0, 10), [0, 0, 255, 255]);
        assert_eq!(px(&img, 1, 15), [0, 0, 255, 255]);
        assert_eq!(px(&img, 5, 15), [0, 255, 0, 255]);
        let c = px(&img, 5, 30);
        assert!(
            c[0].abs_diff(127) <= 1 && c[0] == c[1] && c[1] == c[2],
            "{c:?}"
        );
        assert_eq!(px(&img, 5, 45), [255, 255, 255, 255]);
    }

    #[test]
    fn text_is_drawn_and_png_encodes() {
        let html = "<style>body{margin:0}</style><p style='margin:0;font-size:24px'>Hello</p>";
        let img = render_html(
            html,
            Viewport {
                width: 120,
                height: 40,
            },
        )
        .unwrap();
        let dark = img.rgba.chunks_exact(4).filter(|p| p[0] < 128).count();
        assert!(dark > 40, "only {dark} dark pixels");
        let png = img.to_png().unwrap();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 13, 10, 26, 10]);
        let again = render_html(
            html,
            Viewport {
                width: 120,
                height: 40,
            },
        )
        .unwrap();
        assert_eq!(img.fingerprint(), again.fingerprint());
    }

    #[test]
    fn full_page_grows_to_the_content() {
        let html = "<style>body{margin:0}div{height:500px}</style><div></div>";
        let vp = Viewport {
            width: 50,
            height: 100,
        };
        let short = render_html(html, vp).unwrap();
        let full = render_html_with(
            html,
            &RenderOptions {
                viewport: vp,
                full_page: true,
            },
        )
        .unwrap();
        assert_eq!(short.height, 100);
        assert_eq!(full.height, 500);
    }

    #[test]
    fn inline_svg_is_a_sized_box_and_paints_its_shapes() {
        let html = "<style>body{margin:0}svg{display:block}</style>\
<svg id=s width='40' height='20' viewBox='0 0 4 2'><rect width='2' height='2' fill='#f00'/>\
<circle cx='3' cy='1' r='0.9' fill='#00f'/></svg><div id=after style='height:5px'></div>";
        let dom = parse_html(html);
        let styles = compute_styles(&dom, &[]);
        let mut engine = TextEngine::new();
        let images = Images::load(&dom, &Default::default(), &mut engine);
        let tree = layout_document_images(&dom, &styles, 200.0, &mut engine, &images);
        let svg = dom
            .descendants(dom.document())
            .into_iter()
            .find(|i| dom.element(*i).is_some_and(|e| e.local_name() == "svg"))
            .unwrap();
        let b = tree.get(svg).unwrap();
        assert_eq!((b.width, b.height), (40.0, 20.0));
        let img = render_html_with(
            html,
            &RenderOptions {
                viewport: Viewport {
                    width: 100,
                    height: 40,
                },
                full_page: false,
            },
        )
        .unwrap();
        assert_eq!(rgb(&img, 10, 10), [255, 0, 0]);
        assert_eq!(rgb(&img, 30, 10), [0, 0, 255]);
        assert_eq!(rgb(&img, 60, 10), [255, 255, 255]);
    }

    #[test]
    fn canvas_recordings_replay_into_the_element_box() {
        let ops = r##"{"w":20,"h":10,"ops":[
            ["f","#00ff00",1,[["M",0,0],["L",10,0],["L",10,10],["L",0,10],["Z"]],false],
            ["s","#ff0000",1,2,[["M",10,5],["L",20,5]],"butt","miter",[],0],
            ["c",[["M",0,0],["L",4,0],["L",4,4],["L",0,4],["Z"]]]
        ]}"##;
        let mut res = std::collections::HashMap::new();
        res.insert("canvas:0".to_owned(), ops.as_bytes().to_vec());
        let html = "<style>body{margin:0}canvas{display:block}</style><canvas width=20 height=10></canvas>";
        let img = render_html_with_images(
            html,
            &RenderOptions {
                viewport: Viewport {
                    width: 40,
                    height: 20,
                },
                full_page: false,
            },
            &res,
        )
        .unwrap();
        assert_eq!(rgb(&img, 7, 7), [0, 255, 0]);
        assert_eq!(rgb(&img, 15, 5), [255, 0, 0]);
        // Cleared corner shows the page background again.
        assert_eq!(rgb(&img, 1, 1), [255, 255, 255]);
        // Without a recording the canvas is still a default-sized empty box.
        assert_eq!(rgb(&img, 30, 15), [255, 255, 255]);
    }
}
