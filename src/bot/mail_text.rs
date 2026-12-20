//! A stored mail message read as text for a model (kureha#144).
//!
//! The mail connector stores each message whole (headers, blank line, body) as it came, so a body
//! may be multipart, quoted-printable, base64 or in a charset such as ISO-2022-JP. Every place
//! that hands mail text to a model (the needs-reply pass, the draft executor) reads it through
//! [`read`] alone:
//!
//! - MIME parts are separated by their boundary; `multipart/alternative` hands one alternative
//!   (decoded plain text first, then decoded HTML, then any decoded text), any other multipart
//!   hands its parts in order, joined by a blank line.
//! - `quoted-printable` and `base64` are undone; the part's charset is turned into text (absent,
//!   `us-ascii` and `utf-8` as strict UTF-8, any other WHATWG label through `encoding_rs`, with no
//!   replacement character).
//! - Only `text/plain` and `text/html` (reduced to text) are handed. An attachment (any
//!   disposition other than `inline`, or any file-name parameter) or a part that is not text becomes the line
//!   [`ATTACHMENT`]: never its content, name or type.
//! - A part that cannot be decoded becomes the line [`UNDECODABLE`]: never its bytes, encoded or
//!   not. A part kept as stored in a charset other than UTF-8 is decoded only when it is all
//!   ASCII: the connector stored the message as UTF-8 with replacement characters, so other bytes
//!   were already lost.

use encoding_rs::Encoding;
use std::borrow::Cow;

/// The line that stands for an attachment or a part that is not text.
pub const ATTACHMENT: &str = "[attachment left out]";
/// The line that stands for a part that could not be decoded.
pub const UNDECODABLE: &str = "[undecodable part left out]";

/// The deepest nesting of multipart parts read; a deeper part is undecodable.
const MAX_DEPTH: usize = 8;

/// A message as text for a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailText {
    /// The decoded text, with a marker line in place of each part left out; lines end in LF.
    pub text: String,
    /// At least one text part was decoded.
    pub read_any: bool,
    /// At least one part could not be decoded.
    pub undecodable: bool,
}

/// One piece of a message's text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Plain(String),
    Html(String),
    Attachment,
    Undecodable,
}

/// Reads a stored message (headers, blank line, body) as text; see the module text.
pub fn read(message: &str) -> MailText {
    let message = message.replace("\r\n", "\n");
    let (headers, body) = split(&message);
    let pieces = part(&headers, body, "text/plain", 0);
    let read_any = pieces
        .iter()
        .any(|p| matches!(p, Piece::Plain(_) | Piece::Html(_)));
    let undecodable = pieces.contains(&Piece::Undecodable);
    let text = pieces
        .iter()
        .map(|p| match p {
            Piece::Plain(t) | Piece::Html(t) => t.as_str(),
            Piece::Attachment => ATTACHMENT,
            Piece::Undecodable => UNDECODABLE,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    MailText {
        text,
        read_any,
        undecodable,
    }
}

/// Whether `line` is a header field: a name of printable characters other than `:`, then `:`.
fn is_field(line: &str) -> bool {
    match line.split_once(':') {
        Some((name, _)) => {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic() && b != b':')
        }
        None => false,
    }
}

/// The header block (names in lower case, folded lines unfolded) and the body after it. The
/// block is every line up to the first empty line. When it holds a header field, it is the header
/// block: a line in it that is neither a field nor a folded line (an mbox `From ` line, a broken
/// line) is dropped, never read as body. When it holds no field at all, there is no header block
/// and the whole text is the body.
fn split(text: &str) -> (Vec<(String, String)>, &str) {
    let mut block: Vec<&str> = Vec::new();
    let mut body = "";
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let bare = line.strip_suffix('\n').unwrap_or(line);
        if bare.is_empty() {
            body = &text[at + line.len()..];
            break;
        }
        block.push(bare);
        at += line.len();
    }
    if !block.is_empty() && !block.iter().any(|l| is_field(l)) {
        return (Vec::new(), text);
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut folding = false;
    for bare in block {
        if bare.starts_with([' ', '\t']) {
            if let (true, Some((_, value))) = (folding, headers.last_mut()) {
                value.push(' ');
                value.push_str(bare.trim());
            }
        } else if is_field(bare) {
            let (name, value) = bare.split_once(':').unwrap_or((bare, ""));
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
            folding = true;
        } else {
            folding = false;
        }
    }
    (headers, body)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// A structured header value: its main value in lower case, and its parameters (names in lower
/// case, values without quotes). Comments (`(...)` outside quotes, nested) are dropped.
fn parse(value: &str) -> (String, Vec<(String, String)>) {
    let mut items: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    // How deep inside a comment `( ... )` the scan is; a comment is not part of any value.
    let mut comment = 0usize;
    for c in value.chars() {
        if escaped {
            if comment == 0 {
                current.push(c);
            }
            escaped = false;
        } else if (quoted || comment > 0) && c == '\\' {
            escaped = true;
        } else if !quoted && c == '(' {
            comment += 1;
        } else if comment > 0 {
            if c == ')' {
                comment -= 1;
            }
        } else if c == '"' {
            quoted = !quoted;
        } else if c == ';' && !quoted {
            items.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    items.push(current);
    let main = items[0].trim().to_ascii_lowercase();
    let params = items[1..]
        .iter()
        .filter_map(|p| {
            let (name, value) = p.split_once('=')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    (main, params)
}

/// A parameter that is not given once and plainly: given twice, or in an RFC 2231 extended or
/// continued form (`name*`, `name*0`, `name*0*`), which is not read here.
struct Ambiguous;

/// The value of the parameter `name`, if given once in its plain form.
fn param<'a>(params: &'a [(String, String)], name: &str) -> Result<Option<&'a str>, Ambiguous> {
    let extended = format!("{name}*");
    if params.iter().any(|(n, _)| n.starts_with(&extended)) {
        return Err(Ambiguous);
    }
    let mut found = params.iter().filter(|(n, _)| n == name);
    let first = found.next().map(|(_, v)| v.as_str());
    if found.next().is_some() {
        return Err(Ambiguous);
    }
    Ok(first)
}

/// The MIME headers that decide how a part is read; a part giving one of them twice is
/// undecodable, since which one a mail reader obeys is not known.
const DECIDING: [&str; 3] = [
    "content-type",
    "content-disposition",
    "content-transfer-encoding",
];

/// Whether a parameter names a file, in any form RFC 2231 allows (`filename*0*`, `name*1`, ...).
fn names_a_file(params: &[(String, String)]) -> bool {
    params.iter().any(|(n, _)| {
        n == "filename" || n == "name" || n.starts_with("filename*") || n.starts_with("name*")
    })
}

/// The pieces of one part (or of the message itself, at depth 0). `default` is the type of a part
/// with no `Content-Type`: `text/plain`, but `message/rfc822` inside `multipart/digest`
/// (RFC 2046), which is not handed.
fn part(headers: &[(String, String)], body: &str, default: &str, depth: usize) -> Vec<Piece> {
    if depth > MAX_DEPTH {
        return vec![Piece::Undecodable];
    }
    if DECIDING
        .iter()
        .any(|name| headers.iter().filter(|(n, _)| n == name).count() > 1)
    {
        return vec![Piece::Undecodable];
    }
    let (mime, params) = match header(headers, "content-type") {
        Some(v) => parse(v),
        None => (default.to_string(), Vec::new()),
    };
    let Some((kind, subtype)) = mime.split_once('/') else {
        return vec![Piece::Undecodable];
    };
    if kind.is_empty() || subtype.is_empty() {
        return vec![Piece::Undecodable];
    }
    // A disposition is handed only when it is `inline`: `attachment`, and any value not known
    // here, is an attachment.
    let disposition = header(headers, "content-disposition").map(parse);
    let not_inline = disposition.as_ref().is_some_and(|(d, _)| d != "inline");
    let disposition_params = disposition.map(|(_, p)| p).unwrap_or_default();
    if not_inline || names_a_file(&disposition_params) || names_a_file(&params) {
        return vec![Piece::Attachment];
    }
    match (kind, subtype) {
        ("multipart", _) => multipart(subtype, &params, body, depth),
        ("text", "plain") => match decode(headers, &params, body) {
            Some(t) => vec![Piece::Plain(t.lines().collect::<Vec<_>>().join("\n"))],
            None => vec![Piece::Undecodable],
        },
        ("text", "html") => match decode(headers, &params, body) {
            Some(t) => vec![Piece::Html(html_text(&t))],
            None => vec![Piece::Undecodable],
        },
        _ => vec![Piece::Attachment],
    }
}

/// The pieces of a multipart body.
fn multipart(subtype: &str, params: &[(String, String)], body: &str, depth: usize) -> Vec<Piece> {
    let Ok(Some(boundary)) = param(params, "boundary").map(|b| b.filter(|b| !b.is_empty())) else {
        return vec![Piece::Undecodable];
    };
    let open = format!("--{boundary}");
    let close = format!("--{boundary}--");
    let mut parts: Vec<Vec<&str>> = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in body.split('\n') {
        let bare = line.trim_end_matches([' ', '\t']);
        if bare == close {
            parts.extend(current.take());
            break;
        }
        if bare == open {
            parts.extend(current.take());
            current = Some(Vec::new());
        } else if let Some(lines) = current.as_mut() {
            lines.push(line);
        }
    }
    parts.extend(current);
    if parts.is_empty() {
        return vec![Piece::Undecodable];
    }
    let default = if subtype == "digest" {
        "message/rfc822"
    } else {
        "text/plain"
    };
    let read: Vec<Vec<Piece>> = parts
        .iter()
        .map(|lines| {
            let text = lines.join("\n");
            let (headers, body) = split(&text);
            part(&headers, body, default, depth + 1)
        })
        .collect();
    if subtype == "alternative" {
        let decoded = |p: &Vec<Piece>| !p.contains(&Piece::Undecodable);
        let plain = |p: &Vec<Piece>| p.iter().any(|x| matches!(x, Piece::Plain(_)));
        let html = |p: &Vec<Piece>| p.iter().any(|x| matches!(x, Piece::Html(_)));
        let pick = read
            .iter()
            .find(|p| plain(p) && decoded(p))
            .or_else(|| read.iter().find(|p| html(p) && decoded(p)))
            .or_else(|| read.iter().find(|p| plain(p) || html(p)));
        if let Some(p) = pick {
            return p.clone();
        }
    }
    read.into_iter().flatten().collect()
}

/// A text part's content as text: its transfer encoding undone and its charset decoded. `None`
/// when it cannot be.
fn decode(headers: &[(String, String)], params: &[(String, String)], body: &str) -> Option<String> {
    let encoding = header(headers, "content-transfer-encoding")
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let bytes: Cow<'_, [u8]> = match encoding.as_str() {
        "" | "7bit" | "8bit" | "binary" => Cow::Borrowed(body.as_bytes()),
        "quoted-printable" => Cow::Owned(quoted_printable(body)?),
        "base64" => Cow::Owned(base64(body)?),
        _ => return None,
    };
    let stored = matches!(bytes, Cow::Borrowed(_));
    let label = param(params, "charset")
        .ok()?
        .map(|c| c.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let charset = match label.as_str() {
        "" | "us-ascii" | "ascii" | "utf-8" | "utf8" => encoding_rs::UTF_8,
        other => Encoding::for_label(other.as_bytes())?,
    };
    if charset == encoding_rs::REPLACEMENT {
        return None;
    }
    if charset == encoding_rs::UTF_8 {
        return String::from_utf8(bytes.into_owned()).ok();
    }
    if stored && !bytes.is_ascii() {
        return None;
    }
    charset
        .decode_without_bom_handling_and_without_replacement(&bytes)
        .map(Cow::into_owned)
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// Quoted-printable undone: `=XX` bytes, soft line breaks (`=` at a line's end) joined, blanks at
/// a line's end dropped. `None` on a malformed `=`.
fn quoted_printable(text: &str) -> Option<Vec<u8>> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let line = line.trim_end_matches([' ', '\t', '\r']).as_bytes();
        let (line, soft) = match line.strip_suffix(b"=") {
            Some(rest) => (rest, true),
            None => (line, false),
        };
        let mut j = 0;
        while j < line.len() {
            if line[j] == b'=' {
                let hi = hex(*line.get(j + 1)?)?;
                let lo = hex(*line.get(j + 2)?)?;
                out.push((hi << 4) | lo);
                j += 3;
            } else {
                out.push(line[j]);
                j += 1;
            }
        }
        if !soft && i + 1 < lines.len() {
            out.push(b'\n');
        }
    }
    Some(out)
}

fn base64_value(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some(u32::from(c - b'A')),
        b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Base64 undone, blanks and line ends ignored. `None` on any other character outside the
/// alphabet, on `=` other than the padding at the end, or on a length no encoding gives.
fn base64(text: &str) -> Option<Vec<u8>> {
    let chars: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let data = chars
        .strip_suffix(b"==")
        .or_else(|| chars.strip_suffix(b"="))
        .unwrap_or(&chars);
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in data {
        acc = (acc << 6) | base64_value(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Tags whose content is not text.
const HIDDEN: [&str; 3] = ["script", "style", "head"];
/// Tags whose end (and `br` itself) ends a line.
const BLOCKS: [&str; 13] = [
    "br",
    "p",
    "div",
    "li",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "blockquote",
    "table",
];

/// The position just after the first `needle` (ASCII, any case) at or after `from`.
fn after(text: &str, from: usize, needle: &str) -> Option<usize> {
    let hay = text.as_bytes();
    let n = needle.as_bytes();
    (from..hay.len().saturating_sub(n.len() - 1))
        .find(|&i| hay[i..i + n.len()].eq_ignore_ascii_case(n))
        .map(|i| i + n.len())
}

/// One entity (the text between `&` and `;`) as text, if it is one kept here.
fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// HTML reduced to text: hidden content and comments dropped, tags removed (the end of a block
/// and `br` end a line), entities decoded, blanks collapsed, at most one empty line in a row.
fn html_text(html: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < html.len() {
        let rest = &html[i..];
        if rest.starts_with("<!--") {
            i = after(html, i + 4, "-->").unwrap_or(html.len());
        } else if rest.starts_with('<') {
            // A tag that never ends drops the rest.
            let Some(end) = after(html, i, ">") else {
                break;
            };
            let tag = &html[i + 1..end - 1];
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase();
            i = end;
            if !closing && HIDDEN.contains(&name.as_str()) {
                i = after(html, i, &format!("</{name}"))
                    .and_then(|j| after(html, j, ">"))
                    .unwrap_or(html.len());
            } else if BLOCKS.contains(&name.as_str()) && (closing || name == "br") {
                out.push('\n');
            }
        } else if let Some(tail) = rest.strip_prefix('&') {
            let decoded = tail
                .find(';')
                .filter(|&j| j <= 10)
                .and_then(|j| Some((entity(&tail[..j])?, j + 2)));
            match decoded {
                Some((c, len)) => {
                    out.push(c);
                    i += len;
                }
                None => {
                    out.push('&');
                    i += 1;
                }
            }
        } else {
            let c = rest.chars().next().unwrap_or(' ');
            out.push(if c.is_whitespace() { ' ' } else { c });
            i += c.len_utf8();
        }
    }
    let mut lines: Vec<String> = Vec::new();
    for line in out.split('\n') {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() && lines.last().is_none_or(String::is_empty) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_is_not_a_field_hands_no_header_and_no_attachment() {
        for message in [
            "From: a@example.com\nINVALID\nContent-Disposition: attachment; filename=secret.txt\n\
             \nSECRET",
            "From a@example.com Sat Dec 19 09:00:00 2026\nContent-Type: application/pdf\n\nSECRET",
        ] {
            let read = read(message);
            assert_eq!(read.text, ATTACHMENT, "{message}");
            for absent in ["SECRET", "secret.txt", "Content-", "INVALID", "From"] {
                assert!(!read.text.contains(absent), "{absent} in {:?}", read.text);
            }
        }
        // A text with no header field at all is read as text.
        assert_eq!(read("first of thread one").text, "first of thread one");
    }

    #[test]
    fn a_disposition_other_than_inline_is_an_attachment_comments_or_not() {
        for disposition in [
            "attachment (private)",
            "(note) attachment",
            "Attachment",
            "x-unknown-disposition",
            "attachment(x)",
        ] {
            let message =
                format!("Content-Type: text/plain\nContent-Disposition: {disposition}\n\nSECRET");
            assert_eq!(read(&message).text, ATTACHMENT, "{disposition}");
        }
        // Comments are not part of a value.
        let message = "Content-Type: text/plain (a comment); charset=utf-8 (another)\n\
                       Content-Disposition: inline (shown)\n\nshown text";
        assert_eq!(read(message).text, "shown text");
    }

    #[test]
    fn a_repeated_mime_header_or_parameter_is_undecodable() {
        for message in [
            "Content-Disposition: inline\nContent-Disposition: attachment; filename=secret.txt\n\
             \nSECRET",
            "Content-Type: text/plain\nContent-Type: application/pdf\n\nSECRET",
            "Content-Type: text/plain\nContent-Transfer-Encoding: 7bit\n\
             Content-Transfer-Encoding: base64\n\nSECRET",
            "Content-Type: text/plain; charset=utf-8; charset=iso-2022-jp\n\n\
             \x1b$B2q5D\x1b(B SECRET",
        ] {
            let read = read(message);
            assert!(!read.text.contains("SECRET"), "{message}: {:?}", read.text);
            assert!(!read.text.contains('\x1b'), "{message}: {:?}", read.text);
            // As a thread's newest message it is not asked about.
            assert!(!read.read_any && read.undecodable, "{message}: {read:?}");
        }
    }

    #[test]
    fn an_extended_or_continued_charset_is_undecodable() {
        for charset in [
            "charset*=us-ascii''x-unknown-charset",
            "charset*0=iso-2022; charset*1=-jp",
            "charset*0*=us-ascii''iso-2022-jp",
        ] {
            let message = format!("Content-Type: text/plain; {charset}\n\n\x1b$B2q5D\x1b(B RAW");
            let read = read(&message);
            assert_eq!(read.text, UNDECODABLE, "{charset}");
            assert!(!read.read_any && read.undecodable, "{charset}");
        }
    }

    #[test]
    fn a_digest_part_is_a_message_and_is_not_handed() {
        let message = "Content-Type: multipart/digest; boundary=d\n\n--d\n\n\
                       From: c@example.com\nSubject: INNER-SUBJECT\n\nINNER-BODY\n--d--\n";
        let read = read(message);
        assert_eq!(read.text, ATTACHMENT);
        for absent in ["INNER", "From", "c@example.com"] {
            assert!(!read.text.contains(absent), "{absent} in {:?}", read.text);
        }
    }
}
