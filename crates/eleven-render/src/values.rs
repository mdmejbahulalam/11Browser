//! CSS value parsing: colors and lengths.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// 0 transparent, 255 opaque.
    pub a: u8,
}

impl Rgba {
    pub const BLACK: Rgba = Rgba::rgb(0, 0, 0);
    pub const TRANSPARENT: Rgba = Rgba {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba { r, g, b, a: 255 }
    }

    /// As `getComputedStyle` writes it.
    pub fn css(self) -> String {
        if self.a == 255 {
            format!("rgb({}, {}, {})", self.r, self.g, self.b)
        } else {
            let alpha = (f32::from(self.a) / 255.0 * 1000.0).round() / 1000.0;
            format!("rgba({}, {}, {}, {})", self.r, self.g, self.b, num(alpha))
        }
    }
}

/// A number without trailing zeros (`16`, `1.5`).
pub fn num(v: f32) -> String {
    if (v - v.round()).abs() < 0.0005 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// A computed length: pixels, a percentage kept for layout, or `auto`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    Percent(f32),
    Auto,
}

impl Length {
    pub fn css(self) -> String {
        match self {
            Length::Px(v) => format!("{}px", num(v)),
            Length::Percent(v) => format!("{}%", num(v)),
            Length::Auto => "auto".to_owned(),
        }
    }
}

/// A length as written, before font sizes are known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawLen {
    Px(f32),
    Em(f32),
    Rem(f32),
    Percent(f32),
    Auto,
}

impl RawLen {
    /// Resolve relative units. `font_px` is the element's font size (the
    /// parent's when resolving `font-size` itself), `root_px` the root's.
    pub fn resolve(self, font_px: f32, root_px: f32) -> Length {
        match self {
            RawLen::Px(v) => Length::Px(v),
            RawLen::Em(v) => Length::Px(v * font_px),
            RawLen::Rem(v) => Length::Px(v * root_px),
            RawLen::Percent(v) => Length::Percent(v),
            RawLen::Auto => Length::Auto,
        }
    }
}

fn parse_f32(s: &str) -> Option<f32> {
    let v: f32 = s.parse().ok()?;
    v.is_finite().then_some(v)
}

pub fn parse_length(s: &str) -> Option<RawLen> {
    let s = s.trim().to_ascii_lowercase();
    if s == "auto" {
        return Some(RawLen::Auto);
    }
    if s == "0" {
        return Some(RawLen::Px(0.0));
    }
    let b = s.as_bytes();
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let digits = |mut j: usize| {
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        j
    };
    i = digits(i);
    if b.get(i) == Some(&b'.') {
        i = digits(i + 1);
    }
    // An exponent only counts when digits follow (`1e3px`, but `1em` is em).
    if b.get(i) == Some(&b'e') {
        let j = i + 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        if digits(j) > j {
            i = digits(j);
        }
    }
    let (n, unit) = s.split_at(i);
    let v = parse_f32(n)?;
    Some(match unit {
        "px" => RawLen::Px(v),
        "em" => RawLen::Em(v),
        "rem" => RawLen::Rem(v),
        "%" => RawLen::Percent(v),
        "ex" => RawLen::Em(v * 0.5),
        "pt" => RawLen::Px(v * 96.0 / 72.0),
        "pc" => RawLen::Px(v * 16.0),
        "in" => RawLen::Px(v * 96.0),
        "cm" => RawLen::Px(v * 96.0 / 2.54),
        "mm" => RawLen::Px(v * 96.0 / 25.4),
        "q" => RawLen::Px(v * 96.0 / 101.6),
        _ => return None,
    })
}

const NAMED: &[(&str, [u8; 3])] = &[
    ("black", [0, 0, 0]),
    ("silver", [192, 192, 192]),
    ("gray", [128, 128, 128]),
    ("grey", [128, 128, 128]),
    ("white", [255, 255, 255]),
    ("maroon", [128, 0, 0]),
    ("red", [255, 0, 0]),
    ("purple", [128, 0, 128]),
    ("fuchsia", [255, 0, 255]),
    ("magenta", [255, 0, 255]),
    ("green", [0, 128, 0]),
    ("lime", [0, 255, 0]),
    ("olive", [128, 128, 0]),
    ("yellow", [255, 255, 0]),
    ("navy", [0, 0, 128]),
    ("blue", [0, 0, 255]),
    ("teal", [0, 128, 128]),
    ("aqua", [0, 255, 255]),
    ("cyan", [0, 255, 255]),
    ("orange", [255, 165, 0]),
    ("pink", [255, 192, 203]),
    ("brown", [165, 42, 42]),
    ("gold", [255, 215, 0]),
    ("indigo", [75, 0, 130]),
    ("violet", [238, 130, 238]),
    ("crimson", [220, 20, 60]),
    ("coral", [255, 127, 80]),
    ("tomato", [255, 99, 71]),
    ("salmon", [250, 128, 114]),
    ("khaki", [240, 230, 140]),
    ("lightgray", [211, 211, 211]),
    ("lightgrey", [211, 211, 211]),
    ("darkgray", [169, 169, 169]),
    ("darkgrey", [169, 169, 169]),
    ("dimgray", [105, 105, 105]),
    ("darkblue", [0, 0, 139]),
    ("darkgreen", [0, 100, 0]),
    ("darkred", [139, 0, 0]),
    ("lightblue", [173, 216, 230]),
    ("lightgreen", [144, 238, 144]),
    ("whitesmoke", [245, 245, 245]),
    ("rebeccapurple", [102, 51, 153]),
];

fn hex(s: &str) -> Option<Rgba> {
    if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let d = |i: usize| u8::from_str_radix(&s[i..=i], 16).ok().map(|v| v * 17);
    let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    match s.len() {
        3 => Some(Rgba::rgb(d(0)?, d(1)?, d(2)?)),
        4 => Some(Rgba {
            r: d(0)?,
            g: d(1)?,
            b: d(2)?,
            a: d(3)?,
        }),
        6 => Some(Rgba::rgb(p(0)?, p(2)?, p(4)?)),
        8 => Some(Rgba {
            r: p(0)?,
            g: p(2)?,
            b: p(4)?,
            a: p(6)?,
        }),
        _ => None,
    }
}

/// A channel: a number (0..=255) or a percentage.
fn channel(s: &str) -> Option<u8> {
    let v = match s.strip_suffix('%') {
        Some(p) => parse_f32(p)? * 2.55,
        None => parse_f32(s)?,
    };
    Some(v.round().clamp(0.0, 255.0) as u8)
}

fn alpha(s: &str) -> Option<u8> {
    let v = match s.strip_suffix('%') {
        Some(p) => parse_f32(p)? / 100.0,
        None => parse_f32(s)?,
    };
    Some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn hsl(h: f32, s: f32, l: f32) -> [u8; 3] {
    let (s, l) = (s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
    let k = |n: f32| (n + h / 30.0).rem_euclid(12.0);
    let a = s * l.min(1.0 - l);
    let f = |n: f32| {
        let v = l - a * (k(n) - 3.0).min(9.0 - k(n)).clamp(-1.0, 1.0);
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [f(0.0), f(8.0), f(4.0)]
}

/// Parse a color. `currentcolor` is not handled here.
pub fn parse_color(s: &str) -> Option<Rgba> {
    let s = s.trim().to_ascii_lowercase();
    if s == "transparent" {
        return Some(Rgba::TRANSPARENT);
    }
    if let Some(h) = s.strip_prefix('#') {
        return hex(h);
    }
    if let Some((func, rest)) = s.split_once('(') {
        let args = rest.strip_suffix(')')?;
        let parts: Vec<&str> = args
            .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        return match (func.trim(), parts.len()) {
            ("rgb" | "rgba", 3 | 4) => {
                let a = parts.get(3).map_or(Some(255), |p| alpha(p))?;
                Some(Rgba {
                    r: channel(parts[0])?,
                    g: channel(parts[1])?,
                    b: channel(parts[2])?,
                    a,
                })
            }
            ("hsl" | "hsla", 3 | 4) => {
                let h = parse_f32(parts[0].trim_end_matches("deg"))?;
                let sat = parse_f32(parts[1].strip_suffix('%')?)? / 100.0;
                let light = parse_f32(parts[2].strip_suffix('%')?)? / 100.0;
                let a = parts.get(3).map_or(Some(255), |p| alpha(p))?;
                let [r, g, b] = hsl(h, sat, light);
                Some(Rgba { r, g, b, a })
            }
            _ => None,
        };
    }
    NAMED
        .iter()
        .find(|(n, _)| *n == s)
        .map(|(_, [r, g, b])| Rgba::rgb(*r, *g, *b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(parse_color("#fff"), Some(Rgba::rgb(255, 255, 255)));
        assert_eq!(parse_color("#336699"), Some(Rgba::rgb(51, 102, 153)));
        assert_eq!(parse_color("#00000080").unwrap().a, 128);
        assert_eq!(parse_color("RED"), Some(Rgba::rgb(255, 0, 0)));
        assert_eq!(parse_color("rgb(1, 2, 3)"), Some(Rgba::rgb(1, 2, 3)));
        assert_eq!(parse_color("rgb(0 128 255 / 50%)").unwrap().a, 128);
        assert_eq!(
            parse_color("rgba(10,20,30,.5)").unwrap().css(),
            "rgba(10, 20, 30, 0.502)"
        );
        assert_eq!(
            parse_color("hsl(120, 100%, 25%)"),
            Some(Rgba::rgb(0, 128, 0))
        );
        assert_eq!(parse_color("transparent"), Some(Rgba::TRANSPARENT));
        for bad in ["#12", "#ggg", "rgb(1,2)", "nonsense", "rgb(1,2,3", ""] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }

    #[test]
    fn lengths() {
        assert_eq!(parse_length("12px"), Some(RawLen::Px(12.0)));
        assert_eq!(parse_length("1.5em"), Some(RawLen::Em(1.5)));
        assert_eq!(parse_length("-2rem"), Some(RawLen::Rem(-2.0)));
        assert_eq!(parse_length("50%"), Some(RawLen::Percent(50.0)));
        assert_eq!(parse_length("0"), Some(RawLen::Px(0.0)));
        assert_eq!(parse_length("auto"), Some(RawLen::Auto));
        assert_eq!(parse_length("12pt"), Some(RawLen::Px(16.0)));
        assert_eq!(parse_length("2ex"), Some(RawLen::Em(1.0)));
        for bad in ["12", "px", "1foo", "", "calc(1px + 2px)"] {
            assert_eq!(parse_length(bad), None, "{bad}");
        }
        assert_eq!(RawLen::Em(2.0).resolve(10.0, 16.0), Length::Px(20.0));
        assert_eq!(Length::Px(1.5).css(), "1.5px");
    }
}
