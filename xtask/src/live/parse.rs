//! Pure readers of what the VMs print: `daffy --json` envelopes, `curl`
//! status lines, `agentd --version`, exe.dev's `ls --json` and ndjson
//! `/exec` answers, and agentd's log events. No IO, so each is unit-tested.

use std::collections::BTreeMap;

use base64::Engine as _;
use serde_json::Value;

/// A failed `daffy --json` call: its `error`, `code` and `hint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaffyError {
    pub error: String,
    pub code: String,
    pub hint: Option<String>,
}

/// The data of a `daffy --json` envelope (`docs/cli.md`, "JSON envelope").
///
/// # Errors
///
/// Output that is not one JSON object, or an envelope with `success: false`.
pub fn envelope(stdout: &str) -> Result<Value, DaffyError> {
    let v: Value = serde_json::from_str(stdout.trim()).map_err(|e| DaffyError {
        error: format!("not a JSON envelope ({e}): {}", clip(stdout.trim(), 200)),
        code: "not_json".into(),
        hint: None,
    })?;
    if v["success"].as_bool() == Some(true) {
        return Ok(v);
    }
    Err(DaffyError {
        error: v["error"].as_str().unwrap_or("daffy failed with no error text").into(),
        code: v["code"].as_str().unwrap_or("error").into(),
        hint: v["hint"].as_str().map(str::to_owned),
    })
}

/// The commit in `agentd 0.1.0 (abc123def456)`.
pub fn version_commit(text: &str) -> Option<&str> {
    let line = text.lines().next()?;
    let inner = line.rsplit_once('(')?.1.strip_suffix(')')?;
    (!inner.is_empty()).then_some(inner)
}

/// `curl ... -w '\n%{http_code}'` output: the body and the status (0 when
/// curl got no answer).
pub fn curl_status(stdout: &str) -> (&str, u16) {
    let text = stdout.trim_end_matches('\n');
    match text.rsplit_once('\n') {
        Some((body, code)) => (body, code.trim().parse().unwrap_or(0)),
        None => ("", text.trim().parse().unwrap_or(0)),
    }
}

/// An `/exec` answer to `Accept: application/x-ndjson`
/// (`crates/fleetd/src/exe_api.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exec {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i64,
}

/// Reads `{"stdout": b64}`, `{"stderr": b64}` lines up to `{"exit_code": n}`.
///
/// # Errors
///
/// A line that is not JSON or base64, an `{"error"}` line, or no exit code.
pub fn exec_ndjson(body: &str) -> Result<Exec, String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    for line in body.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line)
            .map_err(|e| format!("an exec line is not JSON ({e}): {}", clip(line, 200)))?;
        let text = |key| v.get(key).and_then(Value::as_str);
        if let Some(s) = text("stdout") {
            out.extend(b64.decode(s).map_err(|e| format!("stdout is not base64: {e}"))?);
        } else if let Some(s) = text("stderr") {
            err.extend(b64.decode(s).map_err(|e| format!("stderr is not base64: {e}"))?);
        } else if let Some(exit_code) = v.get("exit_code").and_then(Value::as_i64) {
            let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            return Ok(Exec { stdout: text(&out), stderr: text(&err), exit_code });
        } else if let Some(e) = text("error") {
            return Err(format!("exe.dev: {e}"));
        }
    }
    Err("the exec answer has no exit_code line (cut off)".into())
}

/// What `ls --json` looks like: where the list is and which fields name a
/// VM and its state (`fleetd` reads it in `fleet::supervision::status::vms`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LsShape {
    /// The key that holds the list; `None` for a list at the top.
    pub key: Option<String>,
    pub name_field: String,
    pub status_field: String,
    /// Each VM's state.
    pub vms: BTreeMap<String, String>,
}

/// The shape of exe.dev's `ls --json` output.
///
/// # Errors
///
/// Output fleetd cannot read: not JSON, no list of objects, or entries
/// without a name and a status.
pub fn ls_shape(text: &str) -> Result<LsShape, String> {
    let v: Value = serde_json::from_str(text.trim())
        .map_err(|e| format!("ls --json is not JSON ({e}): {}", clip(text.trim(), 200)))?;
    let (key, list) = match &v {
        Value::Array(list) => (None, list),
        Value::Object(map) => map
            .iter()
            .find_map(|(k, v)| v.as_array().map(|l| (Some(k.clone()), l)))
            .ok_or_else(|| format!("ls --json has no list; keys: {}", keys(&v)))?,
        _ => return Err("ls --json is neither a list nor an object".into()),
    };
    let first = list.first().ok_or("ls --json lists no VMs")?;
    let pick = |names: &[&'static str]| names.iter().find(|n| first.get(**n).is_some()).copied();
    let name_field = pick(&["name", "vm_name"])
        .ok_or_else(|| format!("a VM entry has no name or vm_name; keys: {}", keys(first)))?;
    let status_field = pick(&["status", "state"])
        .ok_or_else(|| format!("a VM entry has no status or state; keys: {}", keys(first)))?;
    let vms = list
        .iter()
        .filter_map(|vm| {
            let name = vm.get(name_field)?.as_str()?;
            Some((name.to_owned(), vm.get(status_field)?.as_str()?.to_owned()))
        })
        .collect();
    Ok(LsShape { key, name_field: name_field.into(), status_field: status_field.into(), vms })
}

fn keys(v: &Value) -> String {
    v.as_object().map_or_else(String::new, |m| m.keys().cloned().collect::<Vec<_>>().join(","))
}

/// One event of `daffy --json log` (`{seq, ts, kind, v, source, step_id, payload}`).
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub seq: u64,
    /// Unix ms at append.
    pub ts: i64,
    pub kind: String,
    pub source: String,
    pub step_id: Option<u64>,
    pub payload: Value,
}

/// The events of a `daffy --json log` envelope.
pub fn events(data: &Value) -> Vec<Event> {
    data["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Event {
                seq: e["seq"].as_u64()?,
                ts: e["ts"].as_i64().unwrap_or(0),
                kind: e["kind"].as_str()?.to_owned(),
                source: e["source"].as_str().unwrap_or("").to_owned(),
                step_id: e["step_id"].as_u64(),
                payload: e["payload"].clone(),
            })
        })
        .collect()
}

/// The `inbox_received` items whose body holds `needle`.
pub fn items_with<'a>(events: &'a [Event], needle: &str) -> Vec<&'a Event> {
    events
        .iter()
        .filter(|e| {
            e.kind == "inbox_received"
                && e.payload["body"].as_str().is_some_and(|b| b.contains(needle))
        })
        .collect()
}

/// An item's `source` and `sender`.
pub fn item_source(e: &Event) -> (&str, &str) {
    (e.payload["source"].as_str().unwrap_or(""), e.payload["sender"].as_str().unwrap_or(""))
}

/// An item's `dedupe_key`: one per Slack message (`<conversation>:<ts>`).
pub fn dedupe_key(e: &Event) -> &str {
    e.payload["dedupe_key"].as_str().unwrap_or("")
}

/// How the first `send` step to `to` ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Send {
    /// No `send` step to `to`.
    None,
    /// Started, not completed.
    Running,
    /// Its `step_completed` outcome (`ok`, `error`, ...).
    Done(String),
}

/// The `send` step to `to` in `events`, matched to its `step_completed`.
pub fn send_to(events: &[Event], to: &str) -> Send {
    send_to_any(events, &[to])
}

/// The first `send` step to any address of `to`, matched to its
/// `step_completed`.
pub fn send_to_any(events: &[Event], to: &[&str]) -> Send {
    let started = events.iter().find(|e| {
        e.kind == "step_started"
            && e.payload["kind"]["type"] == "tool"
            && e.payload["kind"]["name"] == "send"
            && e.payload["input"]["to"].as_str().is_some_and(|t| to.contains(&t))
    });
    let Some(started) = started else { return Send::None };
    let id = started.step_id.unwrap_or(started.seq);
    events
        .iter()
        .find(|e| e.kind == "step_completed" && e.step_id == Some(id))
        .map_or(Send::Running, |e| Send::Done(e.payload["outcome"].as_str().unwrap_or("").into()))
}

/// The conversation and thread of `slack:<C>/<ts>`.
pub fn slack_thread(source: &str) -> Option<(&str, &str)> {
    source.strip_prefix("slack:")?.split_once('/')
}

/// Model steps in `events` and their summed `cache_read_tokens`.
pub fn model_cache(events: &[Event]) -> (u64, u64) {
    events
        .iter()
        .filter(|e| e.kind == "step_completed" && e.payload["output"]["type"] == "model")
        .fold((0, 0), |(n, read), e| {
            (n + 1, read + e.payload["output"]["usage"]["cache_read_tokens"].as_u64().unwrap_or(0))
        })
}

/// Each agent's bot user id from `daffy slack status --json`.
pub fn bots(data: &Value) -> BTreeMap<String, String> {
    data["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some((a["agent"].as_str()?.to_owned(), a["bot_user_id"].as_str()?.to_owned()))
        })
        .collect()
}

/// The view of `agent` in `daffy fleet status --json`.
pub fn fleet_agent<'a>(data: &'a Value, agent: &str) -> Option<&'a Value> {
    data["agents"].as_array()?.iter().find(|a| a["agent"] == agent)
}

/// Non-empty trimmed lines.
pub fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// What `tool-exec-caps` saw on an agent VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolExec {
    /// `getcap`'s capabilities of the wrapper (`cap_setgid,cap_setuid=ep`).
    pub caps: String,
    /// The uid the program ran as, and the uid of `/etc/daffy/tool-user`.
    pub uid: u32,
}

/// The output of the `tool-exec-caps` script: `getcap`'s line, `user
/// <uid> <gid>`, then, from the program `daffy-tool-exec` ran, `uid <n>`
/// and its `/proc/self/status`.
///
/// # Errors
///
/// No file capability on the wrapper, another uid, a capability left, or
/// no `NoNewPrivs: 1`.
pub fn tool_exec(text: &str) -> Result<ToolExec, String> {
    let field =
        |key: &str| text.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_owned());
    let caps = field("/run/wrappers/bin/daffy-tool-exec ").unwrap_or_default();
    let raised = caps.contains("=ep") || caps.contains("+ep");
    if !(caps.contains("cap_setuid") && caps.contains("cap_setgid") && raised) {
        return Err(format!(
            "getcap shows no cap_setuid,cap_setgid=ep on the wrapper ('{caps}'): the kernel or the filesystem drops file capabilities"
        ));
    }
    let want = field("user ").and_then(|u| u.split_whitespace().next()?.parse::<u32>().ok());
    let got = field("uid ").and_then(|u| u.parse::<u32>().ok());
    let (Some(want), Some(uid)) = (want, got) else {
        return Err("no tool user or no uid in the output".into());
    };
    if uid != want || uid == 0 {
        return Err(format!("the program ran as uid {uid}, not the tool user {want}"));
    }
    for set in ["CapInh:", "CapPrm:", "CapEff:", "CapAmb:"] {
        let v = field(set).ok_or_else(|| format!("no {set} in /proc/self/status"))?;
        if u64::from_str_radix(&v, 16) != Ok(0) {
            return Err(format!("the program has {set} {v}, not 0"));
        }
    }
    match field("NoNewPrivs:") {
        Some(v) if v == "1" => Ok(ToolExec { caps, uid }),
        v => Err(format!(
            "the program has NoNewPrivs {}, not 1: a setuid program or a file capability gives the tool user privilege (agentd before daffy-e3f4?)",
            v.as_deref().unwrap_or("(missing)")
        )),
    }
}

/// `s` cut to `max` chars.
pub fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::live::remote::quote;

    #[test]
    fn envelope_gives_data_or_the_error() {
        assert_eq!(envelope(r#"{"success":true,"last":3}"#).unwrap()["last"], 3);
        let e =
            envelope(r#"{"success":false,"error":"no agent","code":"not_found","hint":"add it"}"#)
                .unwrap_err();
        assert_eq!((e.code.as_str(), e.hint.as_deref()), ("not_found", Some("add it")));
        assert_eq!(envelope("bash: daffy: not found").unwrap_err().code, "not_json");
    }

    #[test]
    fn small_parsers() {
        assert_eq!(version_commit("agentd 0.1.0 (abc123def456)\n"), Some("abc123def456"));
        assert_eq!(version_commit("agentd 0.1.0"), None);
        assert_eq!(curl_status("{\"a\":1}\n200"), ("{\"a\":1}", 200));
        assert_eq!(curl_status("\n404"), ("", 404));
        assert_eq!(curl_status("line1\nline2\n000\n"), ("line1\nline2", 0));
        assert_eq!(slack_thread("slack:C0AB/1712.33"), Some(("C0AB", "1712.33")));
        assert_eq!(slack_thread("operator"), None);
        assert_eq!(bots(&json!({"apps": [{"agent": "a", "bot_user_id": "B1"}, {"agent": "b", "bot_user_id": null}]})).len(), 1);
        assert_eq!(quote("agent-1"), "agent-1");
        assert_eq!(quote("it's x"), r"'it'\''s x'");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn exec_ndjson_joins_each_stream_up_to_the_exit_code() {
        let body = "{\"stdout\":\"aGVsbG8K\"}\n{\"stderr\":\"b29wcwo=\"}\n{\"exit_code\":3}\n";
        let e = exec_ndjson(body).unwrap();
        assert_eq!((e.stdout.as_str(), e.stderr.as_str(), e.exit_code), ("hello\n", "oops\n", 3));
        assert!(exec_ndjson("{\"error\":\"vm gone\"}").unwrap_err().contains("vm gone"));
        assert!(exec_ndjson("{\"stdout\":\"aGVsbG8K\"}").unwrap_err().contains("cut off"));
    }

    #[test]
    fn ls_shape_finds_the_list_and_its_fields() {
        let s = ls_shape(
            r#"{"vms":[{"name":"f","status":"running"},{"name":"a","status":"stopped"}]}"#,
        )
        .unwrap();
        assert_eq!(
            (s.key.as_deref(), s.name_field.as_str(), s.status_field.as_str()),
            (Some("vms"), "name", "status")
        );
        assert_eq!(s.vms["a"], "stopped");
        let s = ls_shape(r#"[{"vm_name":"f","state":"running"}]"#).unwrap();
        assert_eq!(
            (s.key, s.name_field.as_str(), s.status_field.as_str()),
            (None, "vm_name", "state")
        );
        assert!(ls_shape(r#"{"items":[{"id":"x"}]}"#).unwrap_err().contains("keys: id"));
        assert!(ls_shape(r#"{"count":1}"#).unwrap_err().contains("keys: count"));
        assert!(ls_shape("not json").unwrap_err().contains("not JSON"));
    }
}
