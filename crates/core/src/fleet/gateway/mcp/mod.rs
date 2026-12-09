//! MCP over Streamable HTTP, the pure half (`fleetd/gateway.md`, "Call",
//! "Refresh"): the JSON-RPC requests fleetd sends, the answer to one
//! request among the messages a backend sends back (a JSON body or
//! [`Sse`] events), a `tools/list` page, and the mapping of a
//! `tools/call` result to a [`Reply`]. fleetd's MCP client does the HTTP
//! and keeps the sessions.

mod sse;
#[cfg(test)]
mod tests;

use serde_json::{Value, json};

use super::Reply;
use super::catalog::Tool;

pub use sse::Sse;

/// The MCP version fleetd asks for in `initialize`.
pub const PROTOCOL: &str = "2025-06-18";
/// The session header, both ways.
pub const SESSION: &str = "mcp-session-id";
/// The header that names the version `initialize` agreed on.
pub const VERSION: &str = "mcp-protocol-version";
/// Every POST accepts both answer forms.
pub const ACCEPT: &str = "application/json, text/event-stream";

/// `initialize` as request `id`, from `client` at `version`.
#[must_use]
pub fn initialize(id: u64, client: &str, version: &str) -> Value {
    let info = json!({"name": client, "version": version});
    let params = json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": info});
    request(id, "initialize", &params)
}

/// The notification that ends the handshake.
#[must_use]
pub fn initialized() -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
}

/// `tools/list` as request `id`, from `cursor` (none: the first page).
#[must_use]
pub fn list(id: u64, cursor: Option<&str>) -> Value {
    let params = cursor.map_or_else(|| json!({}), |c| json!({"cursor": c}));
    request(id, "tools/list", &params)
}

/// `tools/call` of tool `name` with `args` as request `id`.
#[must_use]
pub fn call(id: u64, name: &str, args: &Value) -> Value {
    request(id, "tools/call", &json!({"name": name, "arguments": args}))
}

fn request(id: u64, method: &str, params: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// The version `initialize`'s `result` agreed on, else [`PROTOCOL`].
#[must_use]
pub fn agreed(result: &Value) -> String {
    result.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL).to_owned()
}

/// The answer to request `id` in `message` (one message or a batch):
/// its `result`, or its `error` as text. `None`: not in it (a
/// notification, a request of the server's, another id).
#[must_use]
pub fn answer(message: &Value, id: u64) -> Option<Result<Value, String>> {
    if let Some(all) = message.as_array() {
        return all.iter().find_map(|m| answer(m, id));
    }
    if message.get("id").and_then(Value::as_u64) != Some(id) {
        return None;
    }
    if let Some(result) = message.get("result") {
        return Some(Ok(result.clone()));
    }
    let error = message.get("error")?;
    let text = error.get("message").and_then(Value::as_str).unwrap_or("no message");
    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
    Some(Err(format!("{text} (JSON-RPC error {code})")))
}

/// One `tools/list` page: its tools and the next page's cursor. A tool
/// is read-only only if its `annotations.readOnlyHint` is `true` (MCP's
/// default is `false`: it may write).
///
/// # Errors
///
/// The text of a page that is not a `tools/list` result.
pub fn page(result: &Value) -> Result<(Vec<Tool>, Option<String>), String> {
    let tools = result.get("tools").and_then(Value::as_array).ok_or("tools/list: no tools")?;
    let tools = tools
        .iter()
        .map(|t| {
            let name =
                t.get("name").and_then(Value::as_str).ok_or("tools/list: a tool has no name")?;
            Ok(Tool {
                name: name.to_owned(),
                description: t.get("description").and_then(Value::as_str).unwrap_or("").to_owned(),
                input_schema: t.get("inputSchema").cloned().unwrap_or_else(|| json!({})),
                read_only: t.pointer("/annotations/readOnlyHint").and_then(Value::as_bool)
                    == Some(true),
            })
        })
        .collect::<Result<_, String>>()?;
    let next = result.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
    Ok((tools, next))
}

/// A `tools/call` result as `fleetd/gateway.md`, "Call" maps it: with
/// `isError` its text is a [`Reply::ToolError`]; else
/// `structuredContent` if present, else the text.
#[must_use]
pub fn reply(result: &Value) -> Reply {
    let structured = result.get("structuredContent").filter(|v| !v.is_null());
    let text = text(result);
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Reply::ToolError(match structured {
            Some(v) if text.is_empty() => v.to_string(),
            _ => text,
        });
    }
    Reply::Ok(structured.cloned().unwrap_or(Value::String(text)))
}

/// The content blocks joined by newlines: a `text` block's text, a
/// `resource` block's `text`, and a placeholder for anything else.
fn text(result: &Value) -> String {
    let blocks = result.get("content").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    blocks.iter().map(block).collect::<Vec<_>>().join("\n")
}

fn block(b: &Value) -> String {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    match b.get("type").and_then(Value::as_str) {
        Some("text") => s(b, "text").unwrap_or_default(),
        Some("resource") => {
            let r = b.get("resource").unwrap_or(&Value::Null);
            s(r, "text").unwrap_or_else(|| {
                let bytes = s(r, "blob").map(|d| decoded(&d));
                placeholder(s(r, "mimeType"), s(r, "uri"), bytes)
            })
        }
        Some("image" | "audio") => {
            placeholder(s(b, "mimeType"), None, Some(s(b, "data").map_or(0, |d| decoded(&d))))
        }
        Some("resource_link") => placeholder(s(b, "mimeType"), s(b, "uri"), None),
        other => format!("[{} block not shown]", other.unwrap_or("untyped")),
    }
}

/// `[<mimeType> <uri>, <n> bytes not shown]`.
fn placeholder(mime: Option<String>, uri: Option<String>, bytes: Option<usize>) -> String {
    let what = [mime.unwrap_or_else(|| "application/octet-stream".into())]
        .into_iter()
        .chain(uri)
        .collect::<Vec<_>>()
        .join(" ");
    match bytes {
        Some(n) => format!("[{what}, {n} bytes not shown]"),
        None => format!("[{what}, not shown]"),
    }
}

/// The bytes that base64 `data` holds.
fn decoded(data: &str) -> usize {
    data.trim_end_matches('=').len() * 3 / 4
}
