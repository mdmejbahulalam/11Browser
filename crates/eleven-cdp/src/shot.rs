//! Screenshots of a loaded page (feature `render`).
//!
//! The page is snapshotted by script (its viewport size and the serialized
//! DOM after scripts ran), then rendered off the page's thread. Linked
//! stylesheets are not fetched; only `<style>` elements and `style`
//! attributes apply (see AGENTS.md).

use serde_json::Value;

/// Expression for `Runtime.evaluate` that returns a JSON string
/// `[innerWidth, innerHeight, html]`.
pub const SNAPSHOT_JS: &str = "JSON.stringify([window.innerWidth, window.innerHeight, \
     document.documentElement ? document.documentElement.outerHTML : ''])";

/// Like [`SNAPSHOT_JS`], but async: it also fetches the page's linked
/// stylesheets and images through the page's own `fetch` (so the SSRF policy,
/// cookies and interception apply). Evaluate with `awaitPromise`. Returns a
/// JSON string `[innerWidth, innerHeight, html, baseURI, [[href, css]...],
/// [[src, base64]...]]`.
pub const SNAPSHOT_FULL_JS: &str = "(async () => {\
const LIMIT = 4 * 1024 * 1024;\
const abs = (u) => { try { return new URL(u, document.baseURI).href; } catch (e) { return null; } };\
const b64 = (bytes) => { let s = ''; for (let i = 0; i < bytes.length; i += 8192) { s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192)); } return btoa(s); };\
const sheets = [];\
for (const l of Array.from(document.querySelectorAll('link[href]')).slice(0, 32)) {\
  if (!(l.getAttribute('rel') || '').toLowerCase().split(' ').includes('stylesheet')) continue;\
  const m = l.getAttribute('media'); if (m && !/^(all|screen)$/i.test(m.trim())) continue;\
  const u = abs(l.getAttribute('href')); if (!u || u.startsWith('data:')) continue;\
  try { const r = await fetch(u); if (r.ok) { const t = await r.text(); if (t.length <= LIMIT) sheets.push([l.getAttribute('href'), t]); } } catch (e) {}\
}\
const images = []; const seen = new Set();\
for (const i of Array.from(document.querySelectorAll('img[src]')).slice(0, 64)) {\
  const s = i.getAttribute('src'); if (seen.has(s) || s.startsWith('data:')) continue; seen.add(s);\
  const u = abs(s); if (!u) continue;\
  try { const r = await fetch(u); if (r.ok) { const b = new Uint8Array(await r.arrayBuffer()); if (b.length <= LIMIT) images.push([s, b64(b)]); } } catch (e) {}\
}\
if (typeof globalThis.__elevenCanvases === 'function') {\
  try { const cs = globalThis.__elevenCanvases(); for (let i = 0; i < cs.length && i < 64; i++) { images.push(['canvas:' + i, btoa(unescape(encodeURIComponent(cs[i])))]); } } catch (e) {}\
}\
return JSON.stringify([window.innerWidth, window.innerHeight, document.documentElement ? document.documentElement.outerHTML : '', document.baseURI, sheets, images]);\
})()";

/// Stylesheets and images carried by a snapshot taken with [`SNAPSHOT_FULL_JS`].
#[cfg(feature = "render")]
fn resources_of(v: &Value) -> (Vec<String>, std::collections::HashMap<String, Vec<u8>>) {
    use base64::Engine as _;
    let sheets = v
        .get(4)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| p.get(1).and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut images = std::collections::HashMap::new();
    for p in v.get(5).and_then(Value::as_array).into_iter().flatten() {
        let (Some(src), Some(data)) = (
            p.get(0).and_then(Value::as_str),
            p.get(1).and_then(Value::as_str),
        ) else {
            continue;
        };
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
            images.insert(src.to_owned(), bytes);
        }
    }
    (sheets, images)
}

/// Pull the string out of a `Runtime.evaluate` result.
pub fn snapshot_from_result(result: &Value) -> Option<&str> {
    result.get("result")?.get("value")?.as_str()
}

/// Render a snapshot (the string from [`SNAPSHOT_JS`]) to PNG bytes.
#[cfg(feature = "render")]
pub fn png_from_snapshot(snapshot: &str, full_page: bool) -> Result<Vec<u8>, String> {
    let v: Value = serde_json::from_str(snapshot).map_err(|e| e.to_string())?;
    let dim = |i: usize, default: u32| {
        v.get(i)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(default)
    };
    let viewport = eleven_render::Viewport {
        width: dim(0, 800),
        height: dim(1, 600),
    };
    let html = v.get(2).and_then(Value::as_str).unwrap_or("");
    let (sheets, images) = resources_of(&v);
    let sheet_refs: Vec<&str> = sheets.iter().map(String::as_str).collect();
    let img = eleven_render::render_document(
        html,
        &eleven_render::RenderOptions {
            viewport,
            full_page,
        },
        &sheet_refs,
        &images,
    )
    .map_err(|e| e.to_string())?;
    img.to_png().map_err(|e| e.to_string())
}

#[cfg(not(feature = "render"))]
pub fn png_from_snapshot(_snapshot: &str, _full_page: bool) -> Result<Vec<u8>, String> {
    Err("this build has no renderer (built without the `render` feature)".to_owned())
}

/// Standard base64, for CDP `data` fields and MCP image content.
pub fn to_base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Render a snapshot to a raster PDF.
#[cfg(feature = "render")]
pub fn pdf_from_snapshot(snapshot: &str) -> Result<Vec<u8>, String> {
    let v: Value = serde_json::from_str(snapshot).map_err(|e| e.to_string())?;
    let html = v.get(2).and_then(Value::as_str).unwrap_or("");
    let (sheets, images) = resources_of(&v);
    let sheet_refs: Vec<&str> = sheets.iter().map(String::as_str).collect();
    eleven_render::render_pdf(html, &sheet_refs, &images).map_err(|e| e.to_string())
}

#[cfg(not(feature = "render"))]
pub fn pdf_from_snapshot(_snapshot: &str) -> Result<Vec<u8>, String> {
    Err("this build has no renderer (built without the `render` feature)".to_owned())
}

/// Layout for the page's geometry APIs (`getBoundingClientRect`, hit testing,
/// CDP quads), computed from the live DOM with the renderer's layout. `None`
/// in a build without the `render` feature, where CDP keeps its synthetic
/// layout. Linked stylesheets are not applied (only `<style>` and `style`).
#[cfg(feature = "render")]
pub fn layout_hook() -> Option<eleven_js::LayoutHook> {
    use std::cell::RefCell;
    thread_local! {
        // Loading fonts is the slow part; keep one engine per page thread.
        static ENGINE: RefCell<Option<eleven_render::TextEngine>> = const { RefCell::new(None) };
    }
    Some(std::sync::Arc::new(|dom, width| {
        let styles = eleven_render::compute_styles(dom, &[]);
        let tree = ENGINE.with(|e| {
            let mut e = e.borrow_mut();
            let engine = e.get_or_insert_with(eleven_render::TextEngine::new);
            eleven_render::layout_document_with(dom, &styles, width, engine)
        });
        let mut boxes = std::collections::HashMap::new();
        for id in dom.descendants(dom.document()) {
            if let Some(b) = tree.get(id) {
                boxes.insert(id.index(), [b.x, b.y, b.width, b.height]);
            }
        }
        eleven_js::GeoLayout {
            boxes,
            height: tree.content_height,
        }
    }))
}

#[cfg(not(feature = "render"))]
pub fn layout_hook() -> Option<eleven_js::LayoutHook> {
    None
}
