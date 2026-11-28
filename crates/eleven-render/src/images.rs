//! Image sources: PNG decoding for `<img>`, from `data:` URIs or from bytes
//! the host fetched and passed in. Rendering never fetches anything itself.

use std::collections::HashMap;

use eleven_dom::{Dom, NodeId};
use tiny_skia::Pixmap;

/// Largest image side accepted, in pixels.
const MAX_SIDE: u32 = 16_384;
/// Largest encoded image accepted, in bytes.
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Decoded images by DOM node index.
#[derive(Default)]
pub struct Images {
    pub(crate) by_node: HashMap<u32, Pixmap>,
}

impl Images {
    /// Intrinsic size of the image of a node, in CSS pixels.
    pub fn size(&self, id: NodeId) -> Option<(f32, f32)> {
        self.by_node
            .get(&id.index())
            .map(|p| (p.width() as f32, p.height() as f32))
    }

    /// Decode every `<img>` whose `src` is a `data:` URI or a key of `resources`.
    ///
    /// Inline `<svg>` elements are rasterized and `<canvas>` recordings
    /// (`resources["canvas:N"]`, N = position among the canvases) replayed;
    /// both are then sized and painted like images.
    pub fn load(
        dom: &Dom,
        resources: &HashMap<String, Vec<u8>>,
        engine: &mut crate::text::TextEngine,
    ) -> Images {
        let mut out = Images::default();
        let mut canvases = 0usize;
        for id in dom.descendants(dom.document()) {
            let Some(e) = dom.element(id) else { continue };
            match e.local_name() {
                "svg" => {
                    if let Some(p) = crate::svg::render(dom, id) {
                        out.by_node.insert(id.index(), p);
                    }
                    continue;
                }
                "canvas" => {
                    let key = format!("canvas:{canvases}");
                    canvases += 1;
                    if let Some(p) = resources
                        .get(&key)
                        .and_then(|b| crate::canvas::render(b, engine))
                    {
                        out.by_node.insert(id.index(), p);
                    }
                    continue;
                }
                "img" => {}
                _ => continue,
            }
            let Some(src) = e.attr("src").map(str::trim) else {
                continue;
            };
            let bytes = if let Some(rest) = src.strip_prefix("data:") {
                decode_data_uri(rest)
            } else {
                resources.get(src).cloned()
            };
            if let Some(p) = bytes.and_then(|b| decode_image(&b)) {
                out.by_node.insert(id.index(), p);
            }
        }
        out
    }
}

/// PNG through tiny-skia; JPEG, GIF (first frame) and WebP through `image`,
/// chosen by magic bytes.
fn decode_image(bytes: &[u8]) -> Option<Pixmap> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let p = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Pixmap::decode_png(bytes).ok()?
    } else if bytes.starts_with(&[0xFF, 0xD8]) || bytes.starts_with(b"GIF8") || is_webp(bytes) {
        decode_other(bytes)?
    } else {
        return None;
    };
    (p.width() <= MAX_SIDE && p.height() <= MAX_SIDE).then_some(p)
}

fn is_webp(b: &[u8]) -> bool {
    b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP"
}

fn decode_other(bytes: &[u8]) -> Option<Pixmap> {
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let mut pm = Pixmap::new(w, h)?;
    for (dst, src) in pm.data_mut().chunks_exact_mut(4).zip(rgba.pixels()) {
        let a = u32::from(src[3]);
        for i in 0..3 {
            dst[i] = u8::try_from((u32::from(src[i]) * a + 127) / 255).unwrap_or(255);
        }
        dst[3] = src[3];
    }
    Some(pm)
}

/// The body of a `data:` URI (after `data:`), base64 only.
fn decode_data_uri(rest: &str) -> Option<Vec<u8>> {
    let (meta, data) = rest.split_once(',')?;
    if !meta.to_ascii_lowercase().ends_with(";base64") {
        return None;
    }
    base64(data)
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for ch in s.bytes() {
        let v = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
        if out.len() > MAX_BYTES {
            return None;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes() {
        assert_eq!(base64("aGk=").unwrap(), b"hi");
        assert_eq!(base64("aGVsbG8").unwrap(), b"hello");
        assert!(base64("a$b").is_none());
    }

    #[test]
    fn garbage_is_not_an_image() {
        assert!(decode_image(b"not a png").is_none());
    }

    #[test]
    fn jpeg_gif_and_webp_decode_to_pixmaps() {
        let img = image::RgbImage::from_pixel(5, 3, image::Rgb([200, 30, 30]));
        for (fmt, magic) in [
            (image::ImageFormat::Jpeg, &[0xFF, 0xD8][..]),
            (image::ImageFormat::Gif, &b"GIF8"[..]),
            (image::ImageFormat::WebP, &b"RIFF"[..]),
        ] {
            let mut buf = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image::DynamicImage::ImageRgb8(img.clone()).to_rgba8())
                .write_to(&mut buf, fmt)
                .unwrap();
            let bytes = buf.into_inner();
            assert!(bytes.starts_with(magic));
            let p = decode_image(&bytes).unwrap();
            assert_eq!((p.width(), p.height()), (5, 3));
            assert!(p.data()[0] > 150, "red channel survives {fmt:?}");
        }
    }
}
