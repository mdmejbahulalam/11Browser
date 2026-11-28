//! Text shaping and measuring with cosmic-text over the bundled DejaVu fonts.
//!
//! System fonts are never loaded, so shaping is identical on every machine.
//! Fonts and their license are in `fonts/` (see `fonts/PROVENANCE.md`).

use cosmic_text::fontdb;
use cosmic_text::{
    Align as CtAlign, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, Style,
    SwashCache, Weight, Wrap,
};

use crate::style::TextAlign;
use crate::values::Rgba;

const SANS: &[u8] = include_bytes!("../fonts/DejaVuSans.ttf");
const SANS_BOLD: &[u8] = include_bytes!("../fonts/DejaVuSans-Bold.ttf");
const MONO: &[u8] = include_bytes!("../fonts/DejaVuSansMono.ttf");
const SERIF: &[u8] = include_bytes!("../fonts/DejaVuSerif.ttf");

/// Longest text kept in one run, in bytes.
pub const MAX_RUN_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontKind {
    Sans,
    Serif,
    Mono,
}

/// Pick a bundled face from a CSS `font-family` list: the first entry that is
/// a generic or a well-known name wins; unknown names are skipped. With no
/// match the browser default (serif) applies.
pub fn font_kind(family: &str) -> FontKind {
    for part in family.split(',') {
        let p = part
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        match p.as_str() {
            "monospace" | "courier" | "courier new" | "consolas" | "menlo" | "monaco"
            | "dejavu sans mono" => return FontKind::Mono,
            "sans-serif" | "system-ui" | "arial" | "helvetica" | "verdana" | "tahoma"
            | "segoe ui" | "dejavu sans" | "inter" | "roboto" | "open sans" => {
                return FontKind::Sans
            }
            "serif" | "times" | "times new roman" | "georgia" | "dejavu serif" => {
                return FontKind::Serif
            }
            _ => {}
        }
    }
    FontKind::Serif
}

/// A stretch of text with one style.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub size: f32,
    pub line_height: f32,
    pub weight: u16,
    pub italic: bool,
    pub font: FontKind,
    pub color: Rgba,
}

/// One inline formatting context: spans that wrap together.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRun {
    pub spans: Vec<Span>,
    pub base_size: f32,
    pub base_line_height: f32,
    pub align: TextAlign,
    pub nowrap: bool,
}

pub struct TextEngine {
    fonts: FontSystem,
    swash: SwashCache,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

static FONT_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Load the fonts in this directory (ttf, otf, ttc) after the bundled ones, in
/// every `TextEngine` created afterwards. Set once, before rendering; text then
/// depends on those files, so it is no longer identical on every machine.
pub fn set_font_dir(dir: std::path::PathBuf) {
    let _ = FONT_DIR.set(dir);
}

impl TextEngine {
    pub fn new() -> TextEngine {
        let mut db = fontdb::Database::new();
        for data in [SANS, SANS_BOLD, MONO, SERIF] {
            db.load_font_data(data.to_vec());
        }
        if let Some(dir) = FONT_DIR.get() {
            db.load_fonts_dir(dir);
        }
        db.set_sans_serif_family("DejaVu Sans");
        db.set_serif_family("DejaVu Serif");
        db.set_monospace_family("DejaVu Sans Mono");
        TextEngine {
            fonts: FontSystem::new_with_locale_and_db("en-US".to_owned(), db),
            swash: SwashCache::new(),
        }
    }

    /// Shape a run at the given wrap width (`None` = no wrapping).
    pub fn buffer(&mut self, run: &TextRun, width: Option<f32>) -> Buffer {
        let base = run.base_size.max(1.0);
        let mut buf = Buffer::new(
            &mut self.fonts,
            Metrics::new(base, run.base_line_height.max(1.0)),
        );
        let width = if run.nowrap { None } else { width };
        buf.set_size(&mut self.fonts, width, None);
        buf.set_wrap(
            &mut self.fonts,
            if run.nowrap {
                Wrap::None
            } else {
                Wrap::WordOrGlyph
            },
        );
        let attrs_of = |s: &Span| {
            let family = match s.font {
                FontKind::Sans => Family::SansSerif,
                FontKind::Serif => Family::Serif,
                FontKind::Mono => Family::Monospace,
            };
            Attrs::new()
                .family(family)
                .weight(Weight(s.weight))
                .style(if s.italic {
                    Style::Italic
                } else {
                    Style::Normal
                })
                .color(Color::rgba(s.color.r, s.color.g, s.color.b, s.color.a))
                .metrics(Metrics::new(s.size.max(1.0), s.line_height.max(1.0)))
        };
        let align = match run.align {
            TextAlign::Center => Some(CtAlign::Center),
            TextAlign::Right | TextAlign::End => Some(CtAlign::Right),
            TextAlign::Justify => Some(CtAlign::Justified),
            TextAlign::Start | TextAlign::Left => None,
        };
        let spans: Vec<(&str, Attrs)> = run
            .spans
            .iter()
            .map(|s| (s.text.as_str(), attrs_of(s)))
            .collect();
        buf.set_rich_text(
            &mut self.fonts,
            spans,
            &Attrs::new(),
            Shaping::Advanced,
            align,
        );
        buf.shape_until_scroll(&mut self.fonts, false);
        buf
    }

    /// Rasterise a run; `put(x, y, w, h, rgba)` is called for every covered
    /// rectangle, relative to the run origin, with straight (non-premultiplied) color.
    pub fn draw(
        &mut self,
        run: &TextRun,
        width: Option<f32>,
        mut put: impl FnMut(i32, i32, u32, u32, [u8; 4]),
    ) {
        let buf = self.buffer(run, width);
        buf.draw(
            &mut self.fonts,
            &mut self.swash,
            Color::rgb(0, 0, 0),
            |x, y, w, h, c| put(x, y, w, h, [c.r(), c.g(), c.b(), c.a()]),
        );
    }

    /// Width of the widest line and total height of a run.
    pub fn measure(&mut self, run: &TextRun, width: Option<f32>) -> (f32, f32) {
        let buf = self.buffer(run, width);
        let (mut w, mut h) = (0.0_f32, 0.0_f32);
        for line in buf.layout_runs() {
            w = w.max(line.line_w);
            h = h.max(line.line_top + line.line_height);
        }
        (w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, size: f32) -> TextRun {
        TextRun {
            spans: vec![Span {
                text: text.to_owned(),
                size,
                line_height: size * 1.2,
                weight: 400,
                italic: false,
                font: FontKind::Sans,
                color: Rgba::BLACK,
            }],
            base_size: size,
            base_line_height: size * 1.2,
            align: TextAlign::Start,
            nowrap: false,
        }
    }

    #[test]
    fn wrapping_grows_height_and_is_deterministic() {
        let mut e = TextEngine::new();
        let r = run("the quick brown fox jumps over the lazy dog", 16.0);
        let (w1, h1) = e.measure(&r, None);
        let (w2, h2) = e.measure(&r, Some(100.0));
        assert!(w1 > 200.0 && h1 > 15.0 && h1 < 25.0, "{w1} {h1}");
        assert!(w2 <= 100.0 && h2 > h1 * 2.0, "{w2} {h2}");
        assert_eq!(e.measure(&r, Some(100.0)), (w2, h2));
        assert_eq!(TextEngine::new().measure(&r, Some(100.0)), (w2, h2));
    }

    #[test]
    fn bigger_text_is_bigger_and_empty_is_zero() {
        let mut e = TextEngine::new();
        let (a, _) = e.measure(&run("hello", 16.0), None);
        let (b, _) = e.measure(&run("hello", 32.0), None);
        assert!(b > a * 1.8 && b < a * 2.2, "{a} {b}");
        assert!(e.measure(&run("", 16.0), None).1 <= 20.0);
    }

    #[test]
    fn font_choice() {
        assert_eq!(font_kind("Arial, sans-serif"), FontKind::Sans);
        assert_eq!(font_kind("'Fira Code', monospace"), FontKind::Mono);
        assert_eq!(font_kind("Unknown"), FontKind::Serif);
        assert_eq!(font_kind("Georgia, serif"), FontKind::Serif);
    }

    #[test]
    fn unusual_input_does_not_panic() {
        let mut e = TextEngine::new();
        for t in [
            "\n\n",
            "a\u{0}b",
            "مرحبا بالعالم",
            "日本語のテキスト",
            "😀 emoji",
            "\t  ",
        ] {
            let _ = e.measure(&run(t, 16.0), Some(50.0));
        }
        let _ = e.measure(&run("x", 0.0), None);
    }
}
