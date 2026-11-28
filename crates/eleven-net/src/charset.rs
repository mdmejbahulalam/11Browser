//! Response body decoding: BOM, `Content-Type` charset, `<meta>` sniffing.

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};

/// Decode `bytes` to text. Returns the text and the encoding name used.
///
/// Order: BOM, `charset=` in the Content-Type header, `<meta charset>` in the
/// first 1024 bytes, then UTF-8 if the bytes are valid UTF-8, else
/// windows-1252 (the HTML default).
pub fn decode_body(bytes: &[u8], content_type: Option<&str>) -> (String, &'static str) {
    if let Some((enc, _)) = Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_with_bom_removal(bytes);
        return (text.into_owned(), enc.name());
    }
    let enc = content_type
        .and_then(charset_param)
        .and_then(|l| Encoding::for_label(l.as_bytes()))
        .or_else(|| sniff_meta(bytes))
        .unwrap_or_else(|| {
            if std::str::from_utf8(bytes).is_ok() {
                UTF_8
            } else {
                WINDOWS_1252
            }
        });
    let (text, _) = enc.decode_without_bom_handling(bytes);
    (text.into_owned(), enc.name())
}

fn charset_param(content_type: &str) -> Option<&str> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| v.trim().trim_matches(['"', '\'']))
    })
}

fn sniff_meta(bytes: &[u8]) -> Option<&'static Encoding> {
    let head: String = bytes
        .iter()
        .take(1024)
        .map(|b| b.to_ascii_lowercase() as char)
        .collect();
    let mut rest = head.as_str();
    while let Some(i) = rest.find("charset") {
        let after = rest[i + "charset".len()..].trim_start();
        if let Some(v) = after.strip_prefix('=') {
            let v = v.trim_start().trim_start_matches(['"', '\'']);
            let label: String = v
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
                .collect();
            if let Some(enc) = Encoding::for_label(label.as_bytes()) {
                // A meta that declares UTF-16 cannot be right for ASCII-visible bytes.
                return Some(if enc.name().starts_with("UTF-16") {
                    UTF_8
                } else {
                    enc
                });
            }
        }
        rest = &rest[i + "charset".len()..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_default_and_header() {
        assert_eq!(
            decode_body("héllo".as_bytes(), None),
            ("héllo".to_owned(), "UTF-8")
        );
        assert_eq!(
            decode_body("héllo".as_bytes(), Some("text/html; charset=utf-8")).0,
            "héllo"
        );
    }

    #[test]
    fn header_charset_wins_over_meta() {
        let bytes = b"<meta charset=utf-8>caf\xe9";
        let (t, name) = decode_body(bytes, Some("text/html; charset=ISO-8859-1"));
        assert!(t.ends_with("café"), "{t}");
        assert_eq!(name, "windows-1252");
    }

    #[test]
    fn meta_charset_is_sniffed() {
        let bytes = b"<html><head><meta charset=\"iso-8859-1\"></head>caf\xe9";
        assert!(decode_body(bytes, Some("text/html")).0.ends_with("café"));
        let http_equiv =
            b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=Shift_JIS\">\x82\xa0";
        let (t, name) = decode_body(http_equiv, None);
        assert_eq!(name, "Shift_JIS");
        assert!(t.ends_with('あ'));
    }

    #[test]
    fn invalid_utf8_without_hints_falls_back_to_windows_1252() {
        let (t, name) = decode_body(b"caf\xe9", None);
        assert_eq!((t.as_str(), name), ("café", "windows-1252"));
    }

    #[test]
    fn bom_beats_everything() {
        let mut b = vec![0xEF, 0xBB, 0xBF];
        b.extend_from_slice("é".as_bytes());
        let (t, name) = decode_body(&b, Some("text/html; charset=iso-8859-1"));
        assert_eq!((t.as_str(), name), ("é", "UTF-8"));
    }

    #[test]
    fn unknown_labels_are_ignored() {
        assert_eq!(
            decode_body(b"abc", Some("text/html; charset=bogus")).0,
            "abc"
        );
    }
}
