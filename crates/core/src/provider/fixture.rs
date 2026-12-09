//! Test providers: `Faux` (scripted), `Record` (live, writes fixtures),
//! `Replay` (reads fixtures, checks each request) and `Script` (scripted, in
//! an order that survives a restart).
//!
//! A fixture directory holds `<n>.request.json` (the exact body) and
//! `<n>.response.sse` for each model step `n`, counted from 1. The test's root
//! directory is written as `$ROOT`, so a fixture works in any temp directory.

#![expect(
    clippy::panic,
    reason = "Faux and Replay are test doubles: a mismatch must fail the test"
)]

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value as Json, json};

use super::openrouter::check_upstream;
use super::sse::join;
use super::{CallFuture, OpenRouter, Provider, ProviderError, Request, Response, serialize};
use crate::Seq;

const ROOT: &str = "$ROOT";

/// Returns scripted results in order. Running out fails the test.
pub struct Faux {
    script: Mutex<VecDeque<Result<Response, ProviderError>>>,
}

impl Faux {
    #[must_use]
    pub fn new(script: impl IntoIterator<Item = Result<Response, ProviderError>>) -> Self {
        Self { script: Mutex::new(script.into_iter().collect()) }
    }
}

impl Provider for Faux {
    fn call<'a>(&'a self, _req: &'a Request, step_id: Seq, _attempt: u32) -> CallFuture<'a> {
        let next =
            self.script.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pop_front();
        let next = next.unwrap_or_else(|| {
            panic!("Faux has no scripted response left for step {}", step_id.get())
        });
        Box::pin(std::future::ready(next))
    }
}

/// Counts model steps: a retry of the same step keeps its number.
#[derive(Default)]
struct Ordinal(Mutex<Option<(Seq, u64)>>);

impl Ordinal {
    fn of(&self, step_id: Seq) -> u64 {
        let mut cur = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = match *cur {
            Some((id, n)) if id == step_id => n,
            Some((_, n)) => n + 1,
            None => 1,
        };
        *cur = Some((step_id, n));
        n
    }
}

/// Runs `OpenRouter` and writes each successful call to the fixture directory.
pub struct Record {
    live: OpenRouter,
    dir: PathBuf,
    root: String,
    ordinal: Ordinal,
}

impl Record {
    /// Record into `dir`, writing `root` as `$ROOT`.
    #[must_use]
    pub fn new(live: OpenRouter, dir: impl Into<PathBuf>, root: &Path) -> Self {
        Self { live, dir: dir.into(), root: json_text(root), ordinal: Ordinal::default() }
    }

    async fn record(
        &self,
        req: &Request,
        step_id: Seq,
        attempt: u32,
    ) -> Result<Response, ProviderError> {
        let body = serialize(req, self.live.config());
        let resp =
            self.live.send(body.clone(), req.pinned(self.live.config()), step_id, attempt).await?;
        let n = self.ordinal.of(step_id);
        let write = |name: String, text: String| {
            let path = self.dir.join(name);
            std::fs::create_dir_all(&self.dir)
                .and_then(|()| std::fs::write(&path, text.replace(&self.root, ROOT)))
                .unwrap_or_else(|e| panic!("cannot write fixture {}: {e}", path.display()));
        };
        write(format!("{n}.request.json"), String::from_utf8_lossy(&body).into_owned());
        write(format!("{n}.response.sse"), encode_sse(&resp));
        Ok(resp)
    }
}

impl Provider for Record {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a> {
        Box::pin(self.record(req, step_id, attempt))
    }
}

/// Returns recorded response `n` for model step `n`, after it checks the
/// request against `<n>.request.json`. A mismatch panics with a diff, except
/// one only in the identity text (system block 1, rendered from the
/// definition): that prints a note and replays.
pub struct Replay {
    cfg: super::ProviderConfig,
    dir: PathBuf,
    root: String,
    ordinal: Ordinal,
}

impl Replay {
    /// Replay `dir` with `cfg`, reading `$ROOT` as `root`.
    #[must_use]
    pub fn new(cfg: super::ProviderConfig, dir: impl Into<PathBuf>, root: &Path) -> Self {
        Self { cfg, dir: dir.into(), root: json_text(root), ordinal: Ordinal::default() }
    }

    #[expect(clippy::print_stderr, reason = "a test double's note to the test's output")]
    fn replay(&self, req: &Request, step_id: Seq) -> Result<Response, ProviderError> {
        let n = self.ordinal.of(step_id);
        let read = |name: String| {
            let path = self.dir.join(name);
            std::fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!(
                    "no recording for model step {n} ({}: {e}). Re-record the fixture with Record",
                    path.display()
                )
            })
        };
        let want = read(format!("{n}.request.json"));
        let got = String::from_utf8_lossy(&serialize(req, &self.cfg)).replace(&self.root, ROOT);
        if got != want {
            let only_definition = matches!(
                (mask_definition(&want), mask_definition(&got)),
                (Some(w), Some(g)) if w == g
            );
            assert!(
                only_definition,
                "model step {n}: the request differs from {}\n{}",
                self.dir.join(format!("{n}.request.json")).display(),
                diff(&want, &got)
            );
            eprintln!(
                "model step {n}: definition text differs from recording; replay continues \
                 (re-record when convenient)"
            );
        }
        let sse = read(format!("{n}.response.sse")).replace(ROOT, &self.root);
        check_upstream(req.pinned(&self.cfg), join(sse.as_bytes())?)
    }
}

impl Provider for Replay {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, _attempt: u32) -> CallFuture<'a> {
        Box::pin(std::future::ready(self.replay(req, step_id)))
    }
}

/// Returns scripted responses by model-step order, and keeps that order
/// across restarts: the kill harness's model. Each call appends one JSON line
/// `{step_id, index, tool_results}` to the state file, so a rerun of a step
/// (same `step_id`, in this process or a later one) gets the same response.
/// After the last response every new step ends its turn with `done`. It does
/// not check the request; `tool_results` lists the `tool_use_id` of each
/// `tool_result` the request shows the model.
pub struct Script {
    responses: Vec<Response>,
    state: PathBuf,
    lock: Mutex<()>,
}

impl Script {
    /// `responses` in order, with the step order in `state`.
    #[must_use]
    pub fn new(responses: Vec<Response>, state: impl Into<PathBuf>) -> Self {
        Self { responses, state: state.into(), lock: Mutex::new(()) }
    }

    fn next(&self, req: &Request, step_id: Seq) -> Response {
        let _one = self.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let text = std::fs::read_to_string(&self.state).unwrap_or_default();
        let mut steps: Vec<u64> = Vec::new();
        for line in text.lines() {
            let Ok(j) = serde_json::from_str::<Json>(line) else { continue };
            let id = j["step_id"].as_u64().unwrap_or(0);
            if !steps.contains(&id) {
                steps.push(id);
            }
        }
        let index = steps.iter().position(|s| *s == step_id.get()).unwrap_or(steps.len());
        let results: Vec<&str> = req
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| b["type"] == "tool_result")
            .filter_map(|b| b["tool_use_id"].as_str())
            .collect();
        let line = json!({"step_id": step_id.get(), "index": index, "tool_results": results});
        let append =
            std::fs::OpenOptions::new().create(true).append(true).open(&self.state).and_then(
                |mut f| std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes()),
            );
        append.unwrap_or_else(|e| panic!("cannot append to {}: {e}", self.state.display()));
        self.responses.get(index).cloned().unwrap_or_else(|| Response {
            id: "script-done".into(),
            content: json!([{"type": "text", "text": "done"}]),
            stop_reason: super::StopReason::EndTurn,
            usage: super::Usage::default(),
            upstream: None,
        })
    }
}

impl Provider for Script {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, _attempt: u32) -> CallFuture<'a> {
        Box::pin(std::future::ready(Ok(self.next(req, step_id))))
    }
}

/// The start of system block 1 in a serialized body, up to its text.
const IDENTITY_AT: &str = r#""system":[{"type":"text","text":"#;

/// `body` with the text of system block 1 (the identity, rendered from the
/// definition) replaced by a fixed placeholder, every other byte as it was;
/// `None` if `body` has no such block. Replay compares two masked bodies
/// when the whole bodies differ (`core/provider.md`, "Provider trait").
fn mask_definition(body: &str) -> Option<String> {
    let parsed: Json = serde_json::from_str(body).ok()?;
    let text = parsed.get("system")?.get(0)?.get("text")?.as_str()?;
    let block = format!("{IDENTITY_AT}{}", Json::from(text));
    let at = body.find(&block)?;
    let rest = &body[at + block.len()..];
    Some(format!("{}{IDENTITY_AT}\"<definition>\"{rest}", &body[..at]))
}

/// `path` as it appears inside a JSON string.
fn json_text(path: &Path) -> String {
    let quoted = Json::String(path.display().to_string()).to_string();
    quoted[1..quoted.len() - 1].to_owned()
}

/// A canonical stream for `r`: each block whole in its `content_block_start`.
/// Whole strings keep `$ROOT` substitution exact, which split deltas would not.
pub(crate) fn encode_sse(r: &Response) -> String {
    let mut out = String::new();
    let mut event = |ev: Json| {
        let kind = ev["type"].as_str().unwrap_or_default().to_owned();
        let _ = write!(out, "event: {kind}\ndata: {ev}\n\n");
    };
    let usage = |u: &super::Usage| {
        let mut j = json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
            "cache_read_input_tokens": u.cache_read_tokens,
            "cache_creation_input_tokens": u.cache_write_tokens,
        });
        if let Some(c) = u.cost {
            j["cost"] = json!(c);
        }
        j
    };
    let mut message = json!({"id": r.id, "type": "message", "role": "assistant", "content": [], "usage": usage(&r.usage)});
    if let Some(u) = &r.upstream {
        message["provider"] = json!(u);
    }
    event(json!({"type": "message_start", "message": message}));
    for (i, block) in r.content.as_array().into_iter().flatten().enumerate() {
        event(json!({"type": "content_block_start", "index": i, "content_block": block}));
        event(json!({"type": "content_block_stop", "index": i}));
    }
    let stop = r.stop_reason.as_str();
    event(
        json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": usage(&r.usage)}),
    );
    event(json!({"type": "message_stop"}));
    out
}

/// A line diff of two JSON bodies, pretty-printed so a change is easy to see.
fn diff(want: &str, got: &str) -> String {
    let pretty = |s: &str| {
        serde_json::from_str::<Json>(s)
            .ok()
            .and_then(|j| serde_json::to_string_pretty(&j).ok())
            .unwrap_or_else(|| s.to_owned())
    };
    let (w, g) = (pretty(want), pretty(got));
    if w == g {
        let at = want
            .bytes()
            .zip(got.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or(want.len().min(got.len()));
        return format!("the bodies differ only in formatting, first at byte {at}");
    }
    let (w, g): (Vec<&str>, Vec<&str>) = (w.lines().collect(), g.lines().collect());
    let head = w.iter().zip(&g).take_while(|(a, b)| a == b).count();
    let tail =
        w[head..].iter().rev().zip(g[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let mut out = format!("@@ line {} @@\n", head + 1);
    for l in &w[head..w.len() - tail] {
        let _ = writeln!(out, "- {l}");
    }
    for l in &g[head..g.len() - tail] {
        let _ = writeln!(out, "+ {l}");
    }
    out
}
