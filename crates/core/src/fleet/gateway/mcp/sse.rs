//! A `text/event-stream` read as it arrives: bytes in, the `data` of each
//! complete event out. An MCP answer stream holds one JSON-RPC message per
//! event; fleetd stops reading at the answer it waits for.

/// The parser of one stream.
#[derive(Debug, Default)]
pub struct Sse {
    /// Bytes after the last complete line.
    line: Vec<u8>,
    /// The `data` lines of the event so far.
    data: Option<String>,
}

impl Sse {
    /// Feeds `bytes`; returns the data of each event they complete, in order.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.line.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(end) = self.line.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.line.drain(..=end).collect();
            let text = String::from_utf8_lossy(&raw);
            let line = text.trim_end_matches('\n').trim_end_matches('\r');
            if line.is_empty() {
                out.extend(self.data.take());
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            if field == "data" {
                let value = value.strip_prefix(' ').unwrap_or(value);
                match &mut self.data {
                    Some(d) => {
                        d.push('\n');
                        d.push_str(value);
                    }
                    None => self.data = Some(value.to_owned()),
                }
            }
        }
        out
    }
}
