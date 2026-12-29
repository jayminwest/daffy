//! [`Meter`]: what fleetd records from a response stream that it passes
//! through unchanged (`fleetd/model-proxy.md`, "Forwarding").

use serde_json::Value;

use crate::provider::Usage;
use crate::provider::sse::merge_usage;

/// The longest SSE line kept; a longer one (a huge delta) is skipped. Usage
/// and ids are in short lines.
pub(super) const MAX_LINE: usize = 1 << 20;

/// The longest `error.type` kept, in chars. A type is a short token
/// (`overloaded_error`); a longer one is cut, never stored whole.
pub(super) const MAX_ERROR: usize = 64;

/// Reads a copy of the stream. Bytes go in with [`Meter::push`] in any
/// chunking. It never fails: what it cannot read it leaves out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Meter {
    line: Vec<u8>,
    long: bool,
    data: String,
    /// The message id of `message_start`.
    pub id: Option<String>,
    /// The served provider of `message_start` (`message.provider`).
    pub upstream: Option<String>,
    /// The type of a stream `error` event (`overloaded_error`), the row's
    /// `upstream_error` (`fleetd/model-proxy.md`, "Calls table"). Only the
    /// type, never the message: a message can carry a key.
    pub error: Option<String>,
    pub usage: Usage,
    /// A `usage` object came.
    pub has_usage: bool,
}

impl Meter {
    /// Feeds the next bytes of the stream.
    pub fn push(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b != b'\n' {
                if self.line.len() < MAX_LINE {
                    self.line.push(b);
                } else {
                    self.long = true;
                }
                continue;
            }
            let mut line = std::mem::take(&mut self.line);
            if std::mem::take(&mut self.long) {
                continue;
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.line(&line);
        }
    }

    fn line(&mut self, line: &[u8]) {
        if line.is_empty() {
            let data = std::mem::take(&mut self.data);
            if let Ok(ev) = serde_json::from_str::<Value>(&data) {
                self.event(&ev);
            }
            return;
        }
        let Ok(line) = std::str::from_utf8(line) else { return };
        if let Some(rest) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }

    fn event(&mut self, ev: &Value) {
        if ev["type"].as_str() == Some("error") {
            self.error = error_type(&ev["error"]["type"]);
            return;
        }
        let usage = match ev["type"].as_str() {
            Some("message_start") => {
                let m = &ev["message"];
                self.id = m["id"].as_str().map(str::to_owned);
                self.upstream = m["provider"].as_str().map(str::to_owned);
                &m["usage"]
            }
            Some("message_delta") => &ev["usage"],
            _ => return,
        };
        if usage.is_object() {
            self.has_usage = true;
            merge_usage(&mut self.usage, usage);
        }
    }
}

/// The type of a stream `error` event, cut at [`MAX_ERROR`] chars: the
/// `upstream_error` of a failed attempt. Only the type is kept; the event's
/// `message` is not, as it can name a key.
fn error_type(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let s = s.chars().take(MAX_ERROR).collect::<String>();
    (!s.is_empty()).then_some(s)
}
