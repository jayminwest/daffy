//! The live tests that post (`--write`): a notify push, model calls that
//! cost money. They leave the fleet as it was.

use std::time::Duration;

use serde_json::json;

use super::parse::{self, Event, clip, curl_status};
use super::read::curl;
use super::remote::quote;
use super::{Check, Ctx, Fail};

const NOTIFY: &str = "https://notify.int.exe.xyz/";
const EVERY: Duration = Duration::from_secs(3);
const LOG_KINDS: &str = "inbox_received,step_started,step_completed";

pub fn notify(c: &Ctx) -> Check {
    let title = format!("daffy vm-live {}", c.nonce);
    let push = json!({
        "title": title,
        "body": "vm-live posts this as fleetd posts an alert: JSON {title, body}.",
    });
    let script = format!(
        "printf '%s' {} | {}",
        quote(&push.to_string()),
        curl("-X POST -H 'content-type: application/json' --data-binary @-", NOTIFY)
    );
    let out = c.on(c.fleet(), &script)?;
    let (answer, code) = curl_status(&out.stdout);
    if !(200..300).contains(&code) {
        return Err(Fail::new(format!("notify answered {code}: {}", clip(answer, 300)))
            .hint("attach the notify integration to the fleet VM; if it wants another body, change crates/fleetd/src/notify.rs"));
    }
    Ok(format!("notify took JSON {{title, body}}: HTTP {code}; check your devices for '{title}'"))
}

/// The last seq of `agent`'s log.
fn last(c: &Ctx, agent: &str) -> Result<u64, Fail> {
    let s = c.daffy(agent, "status")?;
    s["last"].as_u64().ok_or_else(|| Fail::new(format!("{agent}: daffy status has no last seq")))
}

/// `agent`'s events after `since` of the kinds the model tests read.
fn log(c: &Ctx, agent: &str, since: u64) -> Result<Vec<Event>, Fail> {
    Ok(parse::events(&c.daffy(agent, &format!("log --since {since} --kinds {LOG_KINDS}"))?))
}

/// Waits until `agent` is idle with nothing pending and has completed a
/// model step after `after`.
fn settle(c: &Ctx, agent: &str, after: u64) -> Result<u64, Fail> {
    c.poll(EVERY, || {
        let s = c.daffy(agent, "status")?;
        let last = s["last"].as_u64().unwrap_or(0);
        let idle = s["activity"] == "idle" && s["pending_items"].as_u64() == Some(0);
        if !idle || last <= after {
            return Ok(None);
        }
        Ok((parse::model_cache(&log(c, agent, after)?).0 > 0).then_some(last))
    })?
    .ok_or_else(|| Fail::new(format!("{agent} did not go idle within {}s", c.opts.wait.as_secs())))
}

/// `usage` of `agent` in fleetd's view (calls, `cache_read`).
fn usage(c: &Ctx, agent: &str) -> Result<(u64, u64), Fail> {
    let v = c.daffy(c.fleet(), &format!("fleet status {}", quote(agent)))?;
    Ok((v["usage"]["calls"].as_u64().unwrap_or(0), v["usage"]["cache_read"].as_u64().unwrap_or(0)))
}

pub fn llm_cache(c: &Ctx) -> Check {
    let agent = c.agents()[0];
    let start = last(c, agent)?;
    let before = usage(c, agent)?;
    let mut at = start;
    for i in 1..=2 {
        let text = format!("{} cache check {i}: reply to the operator with one word.", c.nonce);
        c.on(agent, &format!("daffy send {}", quote(&text)))?;
        at = settle(c, agent, at)?;
    }
    let (steps, read) = parse::model_cache(&log(c, agent, start)?);
    let after = usage(c, agent)?;
    let (calls, fleet_read) = (after.0.saturating_sub(before.0), after.1.saturating_sub(before.1));
    if steps < 2 || calls < 2 {
        return Err(Fail::new(format!(
            "{steps} model step(s) in the log, {calls} call(s) in fleetd's model_calls; want 2 or more"
        )));
    }
    if read == 0 || fleet_read == 0 {
        return Err(Fail::new(format!("no cache read: log {read} tokens, fleetd {fleet_read}"))
            .hint("the second call has the first one's prefix; check cache_control in core/provider.md and the upstream pin"));
    }
    Ok(format!(
        "{steps} model steps; cache_read {read} tokens in the log, {fleet_read} in model_calls ({calls} calls)"
    ))
}
