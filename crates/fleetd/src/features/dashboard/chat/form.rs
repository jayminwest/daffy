//! A `/chat/*` form's body (`fleetd/chat.md`, "Callers and routes"): the
//! composer's `multipart/form-data` form with files, or a plain
//! `application/x-www-form-urlencoded` post (also when the post names no
//! `Content-Type`). The fields stay a list, so a repeated `blob` or
//! `members` keeps every value.

use axum::http::HeaderMap;
use axum::http::header::CONTENT_TYPE;
use daffy_core::control::ErrorBody;

use crate::features::chat::wire;

/// One uploaded file of a composer's multipart form.
#[derive(Debug, Clone)]
pub(super) struct Upload {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// What a `/chat/*` form posted: its fields in order, and its files.
#[derive(Debug, Clone, Default)]
pub(super) struct Posted {
    fields: Vec<(String, String)>,
    pub files: Vec<Upload>,
}

impl Posted {
    /// The first value of field `name` as sent; `""` if none.
    pub(super) fn field(&self, name: &str) -> &str {
        self.fields.iter().find(|(n, _)| n == name).map_or("", |(_, v)| v.as_str())
    }

    /// The first value of field `name`, trimmed; `""` if none.
    pub(super) fn trimmed(&self, name: &str) -> &str {
        self.field(name).trim()
    }

    /// Every value of field `name`, in order (a repeated `members` or
    /// `blob`).
    pub(super) fn all(&self, name: &str) -> Vec<String> {
        self.fields
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// Adds `name` = `value`.
    fn push(&mut self, name: &str, value: &str) {
        self.fields.push((name.to_owned(), value.to_owned()));
    }
}

/// The form `headers` and `body` hold: multipart with its files, else
/// URL-encoded fields.
///
/// # Errors
///
/// `attachment_refused` for a multipart body whose boundary is unreadable.
pub(super) fn parse(headers: &HeaderMap, body: &[u8]) -> Result<Posted, ErrorBody> {
    match boundary(headers) {
        Some(boundary) => multipart(&boundary, body),
        None => Ok(urlencoded(body)),
    }
}

/// The boundary of a `multipart/form-data` body.
fn boundary(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    let mut parts = raw.split(';').map(str::trim);
    if !parts.next()?.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    let found = parts.find_map(|p| p.strip_prefix("boundary="))?;
    let found = found.trim_matches('"');
    (!found.is_empty()).then(|| found.to_owned())
}

/// The parts of a `multipart/form-data` body: each a field or a file.
fn multipart(boundary: &str, body: &[u8]) -> Result<Posted, ErrorBody> {
    let marker = format!("--{boundary}").into_bytes();
    let mut posted = Posted::default();
    let mut from = 0;
    while let Some(found) = find(body, &marker, from) {
        let start = found + marker.len();
        if body[start..].starts_with(b"--") {
            break;
        }
        let Some(head) = find(body, b"\r\n\r\n", start) else { break };
        let data = head + 4;
        let Some(end) = find(body, &marker, data) else { break };
        let headers = String::from_utf8_lossy(&body[start..head]);
        let stop = end.saturating_sub(2).max(data);
        part(&headers, &body[data..stop], &mut posted);
        from = end;
    }
    if posted.fields.is_empty() && posted.files.is_empty() && !body.is_empty() {
        return Err(ErrorBody::new("attachment_refused", "the upload cannot be read.", None));
    }
    Ok(posted)
}

/// One part of a multipart body: a file when it names one, else a field.
fn part(headers: &str, bytes: &[u8], posted: &mut Posted) {
    let Some(disposition) = header(headers, "content-disposition") else { return };
    let Some(name) = parameter(&disposition, "name") else { return };
    if let Some(filename) = parameter(&disposition, "filename") {
        let mime = header(headers, "content-type")
            .and_then(|t| t.split(';').next().map(str::trim).map(str::to_owned))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| wire::guess(&filename));
        posted.files.push(Upload { name: filename, mime, data: bytes.to_vec() });
        return;
    }
    let value = String::from_utf8_lossy(bytes);
    posted.push(&name, &value);
}

/// A URL-encoded body as fields.
fn urlencoded(body: &[u8]) -> Posted {
    let mut posted = Posted::default();
    let text = String::from_utf8_lossy(body);
    for pair in text.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        posted.push(&decode(name), &decode(value));
    }
    posted
}

/// `s` as a form value: `+` a space, `%XX` a byte, UTF-8 lossy.
fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                match hex(bytes[i + 1]).zip(hex(bytes[i + 2])) {
                    Some((hi, lo)) => {
                        out.push(hi * 16 + lo);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The value of one hex digit.
fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The first place `needle` is in `haystack` at or after `from`.
fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let last = haystack.len().checked_sub(needle.len())?;
    (from..=last).find(|&at| haystack[at..].starts_with(needle))
}

/// The value of header `name` in a part's headers.
fn header(headers: &str, name: &str) -> Option<String> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
    })
}

/// The value of parameter `name` of a part's `Content-Disposition`.
fn parameter(headers: &str, name: &str) -> Option<String> {
    let line = header(headers, "content-disposition")?;
    let found = line.split(';').map(str::trim).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim().trim_matches('"').to_owned())
    })?;
    (!found.is_empty()).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_map(content_type: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, content_type.parse().unwrap());
        h
    }

    #[test]
    fn a_urlencoded_post_keeps_repeated_fields_and_decodes_them() {
        let posted = parse(
            &HeaderMap::new(),
            b"msg_id=ab%2Bc&text=hi+there%0A&blob=x&blob=y&x=%ZZ",
        )
        .unwrap();
        assert_eq!(posted.trimmed("msg_id"), "ab+c");
        assert_eq!(posted.field("text"), "hi there\n");
        assert_eq!(posted.all("blob"), ["x", "y"]);
        assert_eq!(posted.field("x"), "%ZZ");
        assert!(posted.files.is_empty());
    }

    #[test]
    fn a_multipart_post_keeps_its_fields_and_its_files() {
        let boundary = "daffyboundary";
        let mut body = Vec::new();
        for (name, value) in [("msg_id", "abc"), ("text", "look <x>"), ("blob", "h1")] {
            body.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                    .as_bytes(),
            );
            body.extend_from_slice(value.as_bytes());
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
                 filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(b"\x89PNG");
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let headers = header_map(&format!("multipart/form-data; boundary={boundary}"));
        let posted = parse(&headers, &body).unwrap();
        assert_eq!(posted.trimmed("msg_id"), "abc");
        assert_eq!(posted.field("text"), "look <x>");
        assert_eq!(posted.all("blob"), ["h1"]);
        assert_eq!(posted.files.len(), 1);
        assert_eq!(posted.files[0].name, "a.png");
        assert_eq!(posted.files[0].mime, "image/png");
        assert_eq!(posted.files[0].data, b"\x89PNG");
    }

    #[test]
    fn a_file_with_no_type_takes_the_one_its_name_names() {
        let boundary = "b";
        let mut body = Vec::new();
        body.extend_from_slice(
            b"--b\r\nContent-Disposition: form-data; name=\"file\"; \
              filename=\"doc.pdf\"\r\n\r\n%PDF\r\n--b--\r\n",
        );
        let posted = parse(&header_map("multipart/form-data; boundary=b"), &body).unwrap();
        assert_eq!(posted.files[0].mime, "application/pdf");
        assert_eq!(posted.files[0].data, b"%PDF");
        assert!(parse(&header_map("multipart/form-data; boundary=other"), b"x").is_err());
    }
}
