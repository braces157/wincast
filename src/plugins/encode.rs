//! Base64, URL, HTML and string escaping, plus the JWT viewer.

use super::datetime::{ago, format_local};
use super::json::pretty;
use super::{Ask, Row};
use crate::core::now_epoch_secs;

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub(super) fn base64_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let source = source_name(ask);
    if let Some(decoded) = decode_base64_text(&text) {
        out.push(Row::value(decoded, format!("Decoded {source}")));
    }
    out.push(Row::value(
        encode_base64(text.as_bytes(), STANDARD, true),
        format!("Encoded {source}"),
    ));
    out.push(Row::value(
        encode_base64(text.as_bytes(), URL_SAFE, false),
        format!("Encoded {source}, URL-safe"),
    ));
}

pub(super) fn url_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let source = source_name(ask);
    let encoded = crate::core::url_encode_component(&text);
    match decode_url(&text) {
        Some(decoded) if decoded != text => {
            out.push(Row::value(decoded, format!("Decoded {source}")));
            out.push(Row::value(encoded, format!("Encoded {source}")));
        }
        _ => out.push(Row::value(encoded, format!("Encoded {source}"))),
    }
}

pub(super) fn html_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let source = source_name(ask);
    let decoded = decode_html(&text);
    if decoded != text {
        out.push(Row::value(decoded, format!("Decoded {source}")));
    }
    out.push(Row::value(encode_html(&text), format!("Encoded {source}")));
}

pub(super) fn escape_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    if let Some(plain) = unescape(&text).filter(|plain| *plain != text) {
        out.push(Row::value(plain, "Unescaped"));
    }
    let json = serde_json::to_string(&text).unwrap_or_default();
    out.push(Row::value(json, "JSON, JavaScript or C# string"));
    out.push(Row::value(
        format!("'{}'", text.replace('\'', "''")),
        "SQL or PowerShell literal",
    ));
    out.push(Row::value(
        format!("'{}'", text.replace('\'', r"'\''")),
        "Bash literal",
    ));
    out.push(Row::value(
        escape_regex(&text),
        "Regular expression literal",
    ));
}

pub(super) fn jwt_rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    push_jwt(text.trim(), out);
    if out.is_empty() {
        out.push(Row::hint(
            "That is not a JSON Web Token",
            "A token has three parts separated by dots and starts with eyJ",
            "jwt ",
        ));
    }
}

/// Recognizes a pasted token without the trigger word.
pub(super) fn jwt_root(ask: &Ask, out: &mut Vec<Row>) {
    if ask.text.starts_with("eyJ") && ask.text.bytes().filter(|b| *b == b'.').count() == 2 {
        push_jwt(ask.text, out);
    }
}

fn push_jwt(token: &str, out: &mut Vec<Row>) {
    let token = token.strip_prefix("Bearer ").unwrap_or(token).trim();
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return;
    };
    let section = |part: &str| {
        let bytes = decode_base64(part)?;
        let json = String::from_utf8(bytes).ok()?;
        serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .map(|value| (json, value))
    };
    let (Some((header_json, header)), Some((payload_json, claims))) =
        (section(header), section(payload))
    else {
        return;
    };
    let claim = |name: &str| claims.get(name).and_then(|v| v.as_i64());
    let now = now_epoch_secs();
    let state = match claim("exp") {
        Some(exp) if exp <= now => format!("Expired {}", ago(exp, now)),
        Some(exp) => format!("Expires {}", ago(exp, now)),
        None => "No expiry".to_owned(),
    };
    let payload = pretty(&payload_json).unwrap_or(payload_json);
    let mut row = Row::copy(
        "Token Payload",
        format!("{state} · signature not checked"),
        &payload,
    )
    .code(&payload)
    .meta("Status", state);
    if let Some(alg) = header.get("alg").and_then(|v| v.as_str()) {
        row = row.meta("Algorithm", alg);
    }
    for (name, label) in [("iat", "Issued"), ("nbf", "Valid from"), ("exp", "Expires")] {
        if let Some(at) = claim(name) {
            row = row.meta(label, format_local(at));
        }
    }
    out.push(row);
    let header = pretty(&header_json).unwrap_or(header_json);
    out.push(Row::copy("Token Header", "Algorithm and key details", &header).code(&header));
}

fn source_name(ask: &Ask) -> &'static str {
    if ask.uses_clipboard() {
        "clipboard text"
    } else {
        "text"
    }
}

fn encode_base64(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk
            .iter()
            .fold(0u32, |acc, byte| (acc << 8) | u32::from(*byte))
            << (8 * (3 - chunk.len()));
        for index in 0..4 {
            if index <= chunk.len() {
                let six = (group >> (18 - 6 * index)) & 0x3f;
                out.push(alphabet[six as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// Decodes either alphabet, with or without padding and line breaks.
pub(super) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let (mut buffer, mut bits, mut padding, mut digits) = (0u32, 0u32, 0, 0usize);
    for byte in text.trim().bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            b'\r' | b'\n' => continue,
            _ => return None,
        };
        if padding > 0 {
            return None;
        }
        digits += 1;
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    let complete = digits % 4 != 1 && padding <= 2 && buffer == 0;
    (complete && !out.is_empty()).then_some(out)
}

fn decode_base64_text(text: &str) -> Option<String> {
    let decoded = String::from_utf8(decode_base64(text)?).ok()?;
    let readable = decoded
        .chars()
        .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'));
    readable.then_some(decoded)
}

pub(super) fn decode_url(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = text.get(index + 1..index + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn encode_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn decode_html(text: &str) -> String {
    const LONGEST_ENTITY: usize = 10;
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let entity = rest[1..]
            .find(';')
            .filter(|end| (1..=LONGEST_ENTITY).contains(end))
            .and_then(|end| Some((entity_char(&rest[1..=end])?, end + 2)));
        match entity {
            Some((ch, used)) => {
                out.push(ch);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity_char(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "bull" => '•',
        "middot" => '·',
        "times" => '×',
        "divide" => '÷',
        "deg" => '°',
        "plusmn" => '±',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "sect" => '§',
        "para" => '¶',
        "larr" => '←',
        "rarr" => '→',
        "uarr" => '↑',
        "darr" => '↓',
        _ => return None,
    })
}

fn escape_regex(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if r"\.+*?()|[]{}^$/".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Reads backslash escapes, or returns `None` when the text has none.
fn unescape(text: &str) -> Option<String> {
    if !text.contains('\\') {
        return None;
    }
    let inner = text
        .trim()
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(text);
    serde_json::from_str::<String>(&format!("\"{}\"", inner.replace('\n', "\\n")))
        .ok()
        .or_else(|| {
            // Text with bare quotes is not a valid JSON body; escape just those.
            let quoted = inner.replace("\\\"", "\"").replace('"', "\\\"");
            serde_json::from_str::<String>(&format!("\"{quoted}\"")).ok()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (plain, encoded) in [
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode_base64(plain.as_bytes(), STANDARD, true), encoded);
            assert_eq!(decode_base64(encoded).unwrap(), plain.as_bytes());
            let bare = encoded.trim_end_matches('=');
            assert_eq!(decode_base64(bare).unwrap(), plain.as_bytes());
        }
        assert_eq!(encode_base64(&[0xfb, 0xff], URL_SAFE, false), "-_8");
        assert_eq!(decode_base64("-_8").unwrap(), [0xfb, 0xff]);
        assert_eq!(decode_base64_text("xin chào"), None);
        assert_eq!(decode_base64("Zg==Zg"), None);
        assert_eq!(
            decode_base64_text("4LiK4Li34LmI4Lit").as_deref(),
            Some("ชื่อ")
        );
    }

    #[test]
    fn url_and_html_round_trip() {
        assert_eq!(decode_url("a%20b+c%C3%A9").as_deref(), Some("a b cé"));
        assert_eq!(decode_url("100%"), None);
        assert_eq!(decode_url("%é"), None);
        let html = "<a href=\"x\">R&D's</a>";
        assert_eq!(decode_html(&encode_html(html)), html);
        assert_eq!(decode_html("&#x1F600; &eacut; & &copy;"), "😀 &eacut; & ©");
    }

    #[test]
    fn escapes_and_unescapes_strings() {
        assert_eq!(unescape(r"a\nb\tc").as_deref(), Some("a\nb\tc"));
        assert_eq!(unescape(r#""say \"hi\"""#).as_deref(), Some("say \"hi\""));
        assert_eq!(unescape("plain"), None);
        assert_eq!(escape_regex("a.b(c)"), r"a\.b\(c\)");
    }

    #[test]
    fn jwt_shows_claims_and_rejects_other_text() {
        // The example token from jwt.io.
        let token = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let mut rows = Vec::new();
        push_jwt(token, &mut rows);
        assert_eq!(rows.len(), 2);
        assert!(
            rows.remove(0)
                .into_payload()
                .contains("\"name\": \"John Doe\"")
        );
        for other in ["eyJ.eyJ.x", "a.b.c", "1.2.3", ""] {
            let mut rows = Vec::new();
            push_jwt(other, &mut rows);
            assert!(rows.is_empty(), "{other}");
        }
    }
}
