//! The live tests that post (`--write`): a notify push, model calls that
//! cost money, Slack messages. They leave the fleet as it was.

use std::time::Duration;

use serde_json::{Value, json};

use super::parse::{self, Event, Send, clip, curl_status};
use super::read::curl;
use super::remote::{Target, quote};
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
    Ok(format!(
        "notify took JSON {{title, body}}: HTTP {code}; {}; check your devices for '{title}'",
        fleetd_alert(c)?
    ))
}

/// Bad signatures in 10 min that make fleetd raise `slack_bad_signature`
/// (`fleetd/slack.md`, "Failures").
const BAD_ALERT: u64 = 10;

/// Makes fleetd raise one alert of its own, which its pusher sends to
/// notify: the bad signatures that `slack_bad_signature` counts, on
/// agent-1's public Slack endpoint. Says why when it would not push.
fn fleetd_alert(c: &Ctx) -> Result<String, Fail> {
    let (fleet, agent) = (c.fleet(), c.agents()[0]);
    let code = "slack_bad_signature";
    let alerts = |c: &Ctx| -> Result<Vec<Value>, Fail> {
        let v = c.daffy(fleet, "fleet alerts --since 15m")?;
        Ok(v["alerts"].as_array().cloned().unwrap_or_default())
    };
    let ours = |a: &Value| a["agent"] == agent && a["code"] == code;
    let before = alerts(c)?;
    if before.iter().any(ours) {
        return Ok(format!(
            "fleetd's alert path not tried: {agent} had a {code} in 15 min, so alert_quiet holds the next push"
        ));
    }
    let after = before.iter().filter_map(|a| a["seq"].as_u64()).max().unwrap_or(0);
    let status = c.daffy(fleet, "slack status")?;
    let app = status["apps"].as_array().and_then(|l| l.iter().find(|a| a["agent"] == agent));
    let Some(app) = app else {
        return Ok(format!("fleetd's alert path not tried: {agent} has no Slack app"));
    };
    let bad = app["bad_signatures"].as_u64().unwrap_or(0);
    if bad >= BAD_ALERT {
        return Ok(format!(
            "fleetd's alert path not tried: {agent} has {bad} bad signatures in 10 min already"
        ));
    }
    let url = format!("https://{fleet}.exe.xyz/slack/events/{agent}");
    let one = curl("-o /dev/null -X POST -H 'x-slack-signature: v0=vmlive' --data '{}'", &url);
    let script = format!("for i in $(seq {}); do {one}; echo; done", BAD_ALERT - bad);
    let out = c.run(&Target::Local, &script)?;
    let codes = parse::lines(&out.stdout);
    if codes.is_empty() || codes.iter().any(|c| c != "401") {
        return Err(Fail::new(format!("{url} answered {}, not 401 each time", codes.join(" ")))
            .hint("the public port must reach fleetd (see public-port)"));
    }
    let raised = c.poll(EVERY, || {
        Ok(alerts(c)?.into_iter().find(|a| ours(a) && a["seq"].as_u64() > Some(after)))
    })?;
    let alert = raised.ok_or_else(|| {
        Fail::new(format!("fleetd raised no {code} for {agent} within {}s", c.opts.wait.as_secs()))
    })?;
    // A failed push is tried again with backoff: only the last state counts.
    let seq = alert["seq"].as_u64();
    let mut last = Value::Null;
    let pushed = c.poll(EVERY, || {
        let a = alerts(c)?.into_iter().find(|a| a["seq"].as_u64() == seq);
        last = a.map(|a| a["delivery"].clone()).unwrap_or_default();
        Ok((last["state"] == "pushed").then(|| last.clone()))
    })?;
    let d = pushed.ok_or_else(|| {
        let why = match last["state"].as_str() {
            Some("failed") => format!(
                "its push failed {} times: {}",
                last["tries"],
                last["error"].as_str().unwrap_or("no error recorded")
            ),
            state => format!("its delivery is {}", state.unwrap_or("missing")),
        };
        Fail::new(format!(
            "fleetd raised {code} (seq {}) but notify did not take it within {}s; {why}",
            alert["seq"],
            c.opts.wait.as_secs()
        ))
        .hint("'daffy fleet alerts' on the fleet VM shows each alert's delivery; fix the integration or crates/fleetd/src/notify.rs")
    })?;
    Ok(format!(
        "fleetd raised {code} (seq {}) and notify took its push (try {}): check your devices for 'daffy {agent}: {code}' too",
        alert["seq"], d["tries"]
    ))
}

/// The last seq of `agent`'s log.
fn last(c: &Ctx, agent: &str) -> Result<u64, Fail> {
    let s = c.daffy(agent, "status")?;
    s["last"].as_u64().ok_or_else(|| Fail::new(format!("{agent}: daffy status has no last seq")))
}

/// `agent`'s events after `since` of the kinds the Slack and model tests read.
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

/// The Slack conversation of the Slack tests.
fn channel<'a>(c: &'a Ctx) -> Result<&'a str, Fail> {
    c.opts.slack_channel.as_deref().ok_or_else(|| {
        Fail::skip("no Slack conversation").hint("--slack-channel <C…> or DAFFY_LIVE_SLACK_CHANNEL")
    })
}

fn bots(c: &Ctx) -> Result<[String; 2], Fail> {
    let bots = parse::bots(&c.daffy(c.fleet(), "slack status")?);
    let get = |a: &str| {
        bots.get(a).cloned().ok_or_else(|| {
            Fail::new(format!("{a} has no Slack bot")).hint(format!("daffy slack add {a}"))
        })
    };
    Ok([get(c.agents()[0])?, get(c.agents()[1])?])
}

/// Polls `agent`'s log after `since` until `pick` finds something.
fn wait_for<T>(
    c: &Ctx,
    agent: &str,
    since: u64,
    what: &str,
    mut pick: impl FnMut(&[Event]) -> Option<T>,
) -> Result<T, Fail> {
    c.poll(EVERY, || Ok(pick(&log(c, agent, since)?)))?.ok_or_else(|| {
        Fail::new(format!("{agent}: no {what} within {}s", c.opts.wait.as_secs()))
            .hint(format!("ssh {agent}.exe.xyz daffy log --since {since}"))
    })
}

/// The first item that holds `needle` and whose sender passes `keep`.
fn item(events: &[Event], needle: &str, keep: impl Fn(&str) -> bool) -> Option<Event> {
    parse::items_with(events, needle).into_iter().find(|e| keep(parse::item_source(e).1)).cloned()
}

/// What the operator types to mention `agent`'s bot `bot`, then `text`: a
/// pasted `<@U…>` is no mention in Slack, so the operator picks the name.
fn mention(agent: &str, bot: &str, text: &str) -> String {
    format!("type @{agent} (a real mention, <@{bot}>) then: {text}")
}

/// Waits for `agent`'s `send` to `to` to end, and wants `ok`.
fn sent(c: &Ctx, agent: &str, since: u64, to: &str) -> Result<(), Fail> {
    let outcome = wait_for(c, agent, since, &format!("completed send to {to}"), |ev| {
        match parse::send_to(ev, to) {
            Send::Done(o) => Some(o),
            Send::None | Send::Running => None,
        }
    })?;
    if outcome == "ok" {
        Ok(())
    } else {
        Err(Fail::new(format!("{agent}'s send to {to} ended {outcome}")))
    }
}

pub fn slack_mention(c: &Ctx) -> Check {
    let channel = channel(c)?;
    let agent = c.agents()[0];
    let [bot, _] = bots(c)?;
    let since = last(c, agent)?;
    let text = format!("{n}: reply in this thread with the word {n}", n = c.nonce);
    (c.say)(&format!(
        "post in Slack conversation {channel}:\n  {}\n  waiting up to {}s for {agent}",
        mention(agent, &bot, &text),
        c.opts.wait.as_secs(),
    ));
    let first = wait_for(c, agent, since, "item from Slack", |ev| item(ev, &c.nonce, |_| true))?;
    let (source, _) = parse::item_source(&first);
    if parse::slack_thread(source).is_none_or(|(conv, _)| conv != channel) {
        return Err(Fail::new(format!("the item's source is {source}, not slack:{channel}/<ts>")));
    }
    sent(c, agent, since, source)?;
    // One Slack message is one item; a post the operator repeats is another message.
    let key = parse::dedupe_key(&first);
    let ev = log(c, agent, since)?;
    let n = parse::items_with(&ev, &c.nonce).iter().filter(|e| parse::dedupe_key(e) == key).count();
    if n != 1 {
        return Err(Fail::new(format!("{agent} has {n} items for one Slack message ({key})"))
            .hint("the inbox drops a repeated (source, dedupe_key); see core/inbox.md, receive"));
    }
    Ok(format!("{agent}: one item from {source}; its send to that source is ok"))
}

pub fn slack_agents(c: &Ctx) -> Check {
    let channel = channel(c)?;
    let [a, b] = c.agents();
    let [bot_a, bot_b] = bots(c)?;
    let (since_a, since_b) = (last(c, a)?, last(c, b)?);
    // agent-2 by name only: a mention of it in the operator's post addresses it too.
    let text = format!(
        "{n}: in this thread, mention {b} (Slack user {bot_b}) and ask it to reply with the word {n}",
        n = c.nonce
    );
    (c.say)(&format!(
        "post in Slack conversation {channel}:\n  {}\n  waiting up to {}s",
        mention(a, &bot_a, &text),
        c.opts.wait.as_secs(),
    ));
    let (want, reply) = (format!("{bot_a} ({a})"), format!("{bot_b} ({b})"));
    let first =
        wait_for(c, a, since_a, "item from Slack", |ev| item(ev, &c.nonce, |s| s != reply))?;
    let thread = parse::slack_thread(parse::item_source(&first).0).map(|(_, t)| t.to_owned());
    let thread = thread.unwrap_or_default();
    // The operator's post may reach agent-2 too; agent-1's mention is the one to follow.
    let got = wait_for(c, b, since_b, &format!("item from {want}"), |ev| {
        item(ev, &c.nonce, |s| s == want)
    })?;
    let (source_b, _) = parse::item_source(&got);
    sent(c, b, since_b, source_b)?;
    wait_for(c, a, since_a, &format!("reply from {b} in thread {thread}"), |ev| {
        ev.iter()
            .find(|e| {
                let (src, from) = parse::item_source(e);
                e.kind == "inbox_received"
                    && from == reply
                    && parse::slack_thread(src).is_some_and(|(_, t)| t == thread)
            })
            .map(|_| ())
    })?;
    Ok(format!(
        "{b} got {a}'s mention from {want} ({source_b}); {b}'s reply reached {a} in thread {thread}"
    ))
}
