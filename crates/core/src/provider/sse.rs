//! Joins an Anthropic-shape SSE stream into one [`Response`].
//!
//! Bytes go in with [`Joiner::push`] in any chunking; [`Joiner::finish`] gives
//! the response once the stream ends. Nothing partial ever comes out: a
//! stream without `message_stop` is a `Transport` error.

use std::collections::BTreeMap;

use serde_json::{Map, Value as Json};

use super::{ProviderError, Response, StopReason, Usage};

/// One content block while it streams.
struct Block {
    /// The `content_block` of `content_block_start`, with deltas applied.
    json: Map<String, Json>,
    /// The `input_json_delta` text so far, if any came.
    input: Option<String>,
    /// A `content_block_stop` came.
    stopped: bool,
}

/// SSE parser and message joiner.
#[derive(Default)]
pub(crate) struct Joiner {
    line: Vec<u8>,
    data: String,
    id: String,
    upstream: Option<String>,
    usage: Usage,
    stop_reason: Option<String>,
    blocks: BTreeMap<u64, Block>,
    done: bool,
}

impl Joiner {
    /// Feed the next bytes of the stream.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<(), ProviderError> {
        for &b in bytes {
            if b != b'\n' {
                self.line.push(b);
                continue;
            }
            let mut line = std::mem::take(&mut self.line);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.line(&line)?;
        }
        Ok(())
    }

    fn line(&mut self, line: &[u8]) -> Result<(), ProviderError> {
        if line.is_empty() {
            let data = std::mem::take(&mut self.data);
            return if data.is_empty() { Ok(()) } else { self.event(&data) };
        }
        let line = std::str::from_utf8(line).map_err(|_| protocol("a stream line is not UTF-8"))?;
        if let Some(rest) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
        // `event:`, `id:`, `retry:` and `:` comments carry nothing agentd needs:
        // the type is in the data.
        Ok(())
    }

    fn event(&mut self, data: &str) -> Result<(), ProviderError> {
        let ev: Json =
            serde_json::from_str(data).map_err(|e| protocol(&format!("bad event JSON ({e})")))?;
        match ev["type"].as_str().unwrap_or_default() {
            "message_start" => {
                let m = &ev["message"];
                m["id"].as_str().unwrap_or_default().clone_into(&mut self.id);
                self.upstream = m["provider"].as_str().map(str::to_owned);
                merge_usage(&mut self.usage, &m["usage"]);
            }
            "content_block_start" => {
                let Json::Object(json) = ev["content_block"].clone() else {
                    return Err(protocol("content_block_start without a content_block object"));
                };
                self.blocks.insert(index(&ev)?, Block { json, input: None, stopped: false });
            }
            "content_block_delta" => self.delta(index(&ev)?, &ev["delta"])?,
            "content_block_stop" => self.block(index(&ev)?)?.stopped = true,
            "message_delta" => {
                if let Some(r) = ev["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(r.to_owned());
                }
                merge_usage(&mut self.usage, &ev["usage"]);
            }
            "message_stop" => self.done = true,
            "error" => {
                // Whatever the status, an `error` event is the upstream
                // overloaded or failing (O26): the step retries, never pauses.
                return Err(ProviderError::UpstreamDown {
                    status: 200,
                    retry_after: None,
                    body: ev["error"].to_string(),
                });
            }
            // `ping` and event types added later carry no content.
            _ => {}
        }
        Ok(())
    }

    fn delta(&mut self, i: u64, delta: &Json) -> Result<(), ProviderError> {
        let block = self.block(i)?;
        let kind = delta["type"].as_str().unwrap_or_default();
        let (field, text) = match kind {
            "text_delta" => ("text", &delta["text"]),
            "thinking_delta" => ("thinking", &delta["thinking"]),
            "signature_delta" => ("signature", &delta["signature"]),
            "input_json_delta" => {
                let part = delta["partial_json"].as_str().unwrap_or_default();
                block.input.get_or_insert_with(String::new).push_str(part);
                return Ok(());
            }
            _ => {
                return Err(ProviderError::Rejected {
                    status: 200,
                    body: format!(
                        "unknown delta type {kind:?}: agentd joins text_delta, input_json_delta, thinking_delta and signature_delta. Update agentd to a version that knows it"
                    ),
                });
            }
        };
        let text = text.as_str().unwrap_or_default();
        match block.json.get_mut(field) {
            Some(Json::String(s)) => s.push_str(text),
            _ => {
                block.json.insert(field.into(), text.into());
            }
        }
        Ok(())
    }

    fn block(&mut self, i: u64) -> Result<&mut Block, ProviderError> {
        self.blocks
            .get_mut(&i)
            .ok_or_else(|| protocol(&format!("event for block {i} before its start")))
    }

    /// The joined response, once the stream has ended.
    /// An event with no closing blank line is incomplete, and SSE drops it.
    pub(crate) fn finish(mut self) -> Result<Response, ProviderError> {
        if !self.done {
            return Err(ProviderError::Transport("the stream ended before message_stop".into()));
        }
        let stop_reason = StopReason::parse(self.stop_reason.as_deref().unwrap_or_default());
        if stop_reason == StopReason::MaxTokens {
            drop_cut_tool_use(&mut self.blocks);
        }
        let mut content = Vec::with_capacity(self.blocks.len());
        for (i, mut b) in self.blocks {
            if let Some(input) = b.input {
                let input = if input.trim().is_empty() {
                    Json::Object(Map::new())
                } else {
                    serde_json::from_str(&input)
                        .map_err(|e| protocol(&format!("block {i} input is not JSON ({e})")))?
                };
                b.json.insert("input".into(), input);
            }
            content.push(Json::Object(b.json));
        }
        Ok(Response {
            id: self.id,
            content: Json::Array(content),
            stop_reason,
            usage: self.usage,
            upstream: self.upstream,
        })
    }
}

/// Remove the last block if it is a `tool_use` that `max_tokens` cut: no
/// `content_block_stop`, or input that does not parse.
fn drop_cut_tool_use(blocks: &mut BTreeMap<u64, Block>) {
    let Some(entry) = blocks.last_entry() else { return };
    let b = entry.get();
    let cut = !b.stopped
        || b.input
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty() && serde_json::from_str::<Json>(s).is_err());
    if b.json.get("type").and_then(Json::as_str) == Some("tool_use") && cut {
        entry.remove();
    }
}

pub(crate) fn merge_usage(usage: &mut Usage, u: &Json) {
    let set = |field: &mut u64, v: &Json| {
        if let Some(n) = v.as_u64() {
            *field = n;
        }
    };
    set(&mut usage.input_tokens, &u["input_tokens"]);
    set(&mut usage.output_tokens, &u["output_tokens"]);
    set(&mut usage.cache_read_tokens, &u["cache_read_input_tokens"]);
    if let Some(n) = u["cache_creation_input_tokens"].as_u64() {
        usage.cache_write_tokens = n;
    } else if let Json::Object(c) = &u["cache_creation"] {
        usage.cache_write_tokens = c.values().filter_map(Json::as_u64).sum();
    }
    if let Some(c) = u["cost"].as_f64() {
        usage.cost = Some(c);
    }
}

fn index(ev: &Json) -> Result<u64, ProviderError> {
    ev["index"].as_u64().ok_or_else(|| protocol("a block event has no index"))
}

/// A stream agentd cannot read: the upstream sent something malformed.
fn protocol(what: &str) -> ProviderError {
    ProviderError::Upstream {
        status: 200,
        retry_after: None,
        body: format!("malformed stream: {what}"),
    }
}

/// Join a whole stream held in memory.
pub(crate) fn join(bytes: &[u8]) -> Result<Response, ProviderError> {
    let mut j = Joiner::default();
    j.push(bytes)?;
    j.finish()
}
