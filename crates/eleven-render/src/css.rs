//! A small CSS scanner: stylesheet text to rules and declarations. It is
//! forgiving (bad input drops the rule or declaration, never fails) and
//! bounded. At-rules (`@media`, `@import`, `@font-face`, ...) are skipped.

/// Longest stylesheet text scanned, in bytes.
pub const MAX_CSS_BYTES: usize = 2 * 1024 * 1024;
/// Most rules kept from one stylesheet.
pub const MAX_RULES: usize = 50_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decl {
    /// Lower-case property name.
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRule {
    /// Selector list text, as written.
    pub prelude: String,
    pub decls: Vec<Decl>,
}

fn strip_comments(css: &str) -> String {
    let b = css.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'') => {
                out.push(q);
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        out.push(b[i]);
                        i += 1;
                    }
                    out.push(b[i]);
                    i += 1;
                }
                if i < b.len() {
                    out.push(q);
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(b.len());
                out.push(b' ');
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Index of the first of `stops` at nesting depth 0 (outside strings,
/// parentheses and brackets) at or after `from`.
fn find_top(s: &str, from: usize, stops: &[u8]) -> Option<usize> {
    let b = s.as_bytes();
    let (mut i, mut depth) = (from, 0usize);
    while i < b.len() {
        let c = b[i];
        match c {
            b'"' | b'\'' => {
                i += 1;
                while i < b.len() && b[i] != c {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\\' => i += 1,
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            _ if depth == 0 && stops.contains(&c) => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Index just past the `}` matching the `{` at `open`.
fn block_end(s: &str, open: usize) -> usize {
    let b = s.as_bytes();
    let (mut i, mut depth) = (open, 0usize);
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\\' => i += 1,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    b.len()
}

/// Parse a declaration block body (`a: b; c: d !important`).
pub fn parse_declarations(body: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        let end = find_top(body, pos, b";{").unwrap_or(body.len());
        if body.as_bytes().get(end) == Some(&b'{') {
            // A nested rule: not supported, skip it whole.
            pos = block_end(body, end);
            continue;
        }
        let piece = &body[pos..end];
        pos = end + 1;
        let Some(colon) = find_top(piece, 0, b":") else {
            continue;
        };
        let name = piece[..colon].trim().to_ascii_lowercase();
        let mut value = piece[colon + 1..].trim();
        if name.is_empty() || name.starts_with("--") || value.is_empty() {
            continue; // custom properties are not supported
        }
        let mut important = false;
        if let Some(bang) = value.rfind('!') {
            if value[bang + 1..].trim().eq_ignore_ascii_case("important") {
                important = true;
                value = value[..bang].trim_end();
            }
        }
        if !value.is_empty() {
            out.push(Decl {
                name,
                value: value.to_owned(),
                important,
            });
        }
    }
    out
}

/// Parse a stylesheet into rules with their selector text.
pub fn parse_stylesheet(css: &str) -> Vec<RawRule> {
    let css = if css.len() > MAX_CSS_BYTES {
        let mut end = MAX_CSS_BYTES;
        while !css.is_char_boundary(end) {
            end -= 1;
        }
        &css[..end]
    } else {
        css
    };
    let text = strip_comments(css);
    let mut rules = Vec::new();
    let mut pos = 0;
    while pos < text.len() && rules.len() < MAX_RULES {
        let rest = &text[pos..];
        let trimmed = rest.trim_start();
        pos += rest.len() - trimmed.len();
        if let Some(r) = trimmed
            .strip_prefix("<!--")
            .or_else(|| trimmed.strip_prefix("-->"))
        {
            pos += trimmed.len() - r.len();
            continue;
        }
        if trimmed.is_empty() {
            break;
        }
        let Some(stop) = find_top(&text, pos, b"{;") else {
            break;
        };
        if text.as_bytes()[stop] == b';' {
            pos = stop + 1; // a statement at-rule such as @import
            continue;
        }
        let end = block_end(&text, stop);
        let prelude = text[pos..stop].trim();
        if !prelude.starts_with('@') && !prelude.is_empty() {
            let body_end = end.saturating_sub(1).max(stop + 1);
            rules.push(RawRule {
                prelude: prelude.to_owned(),
                decls: parse_declarations(&text[stop + 1..body_end.min(text.len())]),
            });
        }
        pos = end;
    }
    rules
}

/// Split a selector list at top-level commas.
pub fn split_selectors(prelude: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        match find_top(prelude, pos, b",") {
            Some(i) => {
                out.push(prelude[pos..i].trim());
                pos = i + 1;
            }
            None => {
                out.push(prelude[pos..].trim());
                return out;
            }
        }
    }
}

/// Split a value at top-level whitespace (`1px solid rgb(0, 0, 0)`).
pub fn split_values(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut pos = 0;
    let b = value.as_bytes();
    while pos < b.len() {
        while pos < b.len() && b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= b.len() {
            break;
        }
        let end = find_top(value, pos, b" \t\r\n\x0c").unwrap_or(b.len());
        out.push(&value[pos..end]);
        pos = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_comments_strings_and_at_rules() {
        let css = "/* c */ @import 'x.css'; a, b > c { color: red; margin: 1px 2px !important }\
                   @media (min-width: 1px) { p { color: blue } } p::after { content: \"}{\" }\
                   .x { background: url(a;b.png) }";
        let r = parse_stylesheet(css);
        assert_eq!(r.len(), 3, "{r:?}");
        assert_eq!(r[0].prelude, "a, b > c");
        assert_eq!(
            r[0].decls[0],
            Decl {
                name: "color".into(),
                value: "red".into(),
                important: false
            }
        );
        assert!(r[0].decls[1].important && r[0].decls[1].value == "1px 2px");
        assert_eq!(r[1].decls[0].value, "\"}{\"");
        assert_eq!(r[2].decls[0].value, "url(a;b.png)");
    }

    #[test]
    fn declarations_drop_junk_and_custom_properties() {
        let d = parse_declarations("color red; --x: 1; Color: Blue; : x; a:; b: c");
        let names: Vec<_> = d.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["color", "b"]);
        assert_eq!(d[0].value, "Blue");
    }

    #[test]
    fn unterminated_input_does_not_panic() {
        for css in [
            "a { color: red",
            "a {",
            "{",
            "a",
            "@media {",
            "a { b: \"x",
            "}}}",
        ] {
            let _ = parse_stylesheet(css);
        }
    }

    #[test]
    fn splitting_respects_nesting() {
        assert_eq!(split_selectors("a, :is(b, c), d"), ["a", ":is(b, c)", "d"]);
        assert_eq!(
            split_values("1px solid rgb(0, 0, 0)"),
            ["1px", "solid", "rgb(0, 0, 0)"]
        );
    }
}
