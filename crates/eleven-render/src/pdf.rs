//! Raster PDF: the page is rendered as one image and cut into fixed-size
//! pages, each stored as a Flate-compressed RGB image. Text is not
//! selectable; this is the "raster printToPDF" of the plan.

use crate::{render_document, Image, RenderError, RenderOptions, Viewport};
use std::collections::HashMap;

/// CSS pixels per page: US Letter at 96 dpi.
pub const PAGE_W: u32 = 816;
pub const PAGE_H: u32 = 1056;
/// Most pages written; the rest of a very long document is dropped.
const MAX_PAGES: u32 = 200;

/// Render an HTML document to PDF bytes.
pub fn render_pdf(
    html: &str,
    sheets: &[&str],
    resources: &HashMap<String, Vec<u8>>,
) -> Result<Vec<u8>, RenderError> {
    let img = render_document(
        html,
        &RenderOptions {
            viewport: Viewport {
                width: PAGE_W,
                height: PAGE_H,
            },
            full_page: true,
        },
        sheets,
        resources,
    )?;
    Ok(pdf_from_image(&img))
}

fn rgb_rows(img: &Image, y0: u32, y1: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((y1 - y0) as usize * img.width as usize * 3);
    for y in y0..y1 {
        for x in 0..img.width {
            let i = (y as usize * img.width as usize + x as usize) * 4;
            out.extend_from_slice(&img.rgba[i..i + 3]);
        }
    }
    out
}

fn pdf_from_image(img: &Image) -> Vec<u8> {
    let pages = img.height.div_ceil(PAGE_H).clamp(1, MAX_PAGES);
    // Object ids: 1 catalog, 2 pages, then per page: page, content, image.
    let mut objs: Vec<Vec<u8>> = Vec::new();
    objs.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids: Vec<String> = (0..pages).map(|p| format!("{} 0 R", 3 + p * 3)).collect();
    objs.push(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages
        )
        .into_bytes(),
    );
    // 0.75 points per CSS pixel.
    let (pw, ph) = (f64::from(PAGE_W) * 0.75, f64::from(PAGE_H) * 0.75);
    for p in 0..pages {
        let y0 = p * PAGE_H;
        let y1 = ((p + 1) * PAGE_H).min(img.height);
        let rows = y1 - y0;
        let (content, image) = (4 + p * 3, 5 + p * 3);
        objs.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] \
/Contents {content} 0 R /Resources << /XObject << /Im0 {image} 0 R >> >> >>"
            )
            .into_bytes(),
        );
        let h_pt = f64::from(rows) * 0.75;
        let draw = format!("q {pw:.2} 0 0 {h_pt:.2} 0 {:.2} cm /Im0 Do Q", ph - h_pt);
        objs.push(stream("", draw.as_bytes()));
        let data = miniz_oxide::deflate::compress_to_vec_zlib(&rgb_rows(img, y0, y1), 6);
        objs.push(stream(
            &format!(
                "/Type /XObject /Subtype /Image /Width {} /Height {rows} \
/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
                img.width
            ),
            &data,
        ));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_has_one_page_per_page_height_and_valid_framing() {
        let short = render_pdf("<p>hi</p>", &[], &HashMap::new()).unwrap();
        assert!(short.starts_with(b"%PDF-1.4"));
        assert!(short.ends_with(b"%%EOF\n"));
        let s = String::from_utf8_lossy(&short);
        assert!(s.contains("/Count 1"));
        let tall = render_pdf("<div style='height:2500px'></div>", &[], &HashMap::new()).unwrap();
        assert!(String::from_utf8_lossy(&tall).contains("/Count 3"));
    }
}
