//! The commands that read the log through `follow`: `daffy log` and
//! `daffy chat`. With `--json` a stream writes one JSON object per line and
//! no envelope; a failure ends it with one envelope line.

use std::io::BufRead;
use std::sync::mpsc;
use std::thread;

use daffy_core::Seq;
use daffy_core::control::{Chat, Line, Request, WireEvent};
use daffy_core::logline::Days;
use daffy_core::timefmt::{self, Zone};
use serde_json::json;

use crate::client::{Client, Remote};
use crate::output::{Ctx, Output};

/// The definition's time zone, from `status`.
fn zone(name: &str) -> Zone {
    Zone::named(name).unwrap_or_else(|_| Zone::utc())
}

/// `daffy log`: the events after `since`; with `follow`, then every new one.
/// The text has a date line before each new day's first event.
pub fn log(
    client: &Client,
    since: Seq,
    kinds: Option<Vec<String>>,
    follow: bool,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Option<Output>> {
    let zone = if ctx.json { Zone::utc() } else { zone(&client.status()?.timezone) };
    let mut stream = client.follow(since, kinds, follow);
    let mut days = Days::new(zone.clone());
    if !follow {
        let (mut events, mut lines) = (Vec::new(), Vec::new());
        while let Some(w) = stream.next_event()? {
            lines.extend(days.before(w.ts));
            lines.push(w.line(&zone));
            events.push(w);
        }
        return Ok(Some(Output::new(json!({ "events": events }), lines.join("\n"))));
    }
    while let Some(w) = stream.next_event()? {
        if ctx.json {
            ctx.write_json(&serde_json::to_value(&w)?)?;
        } else {
            if let Some(day) = days.before(w.ts) {
                writeln!(ctx.out, "{day}")?;
            }
            writeln!(ctx.out, "{}", w.line(&zone))?;
        }
        ctx.out.flush()?;
    }
    Ok(None)
}

enum Msg {
    Event(WireEvent),
    /// stdin ended.
    Eof,
    Failed(Remote),
}

/// `daffy chat`: sends each stdin line, and prints each `cli` item and each
/// reply to `cli` in seq order. At the end of stdin it prints up to the last
/// event, then ends.
pub fn chat(
    client: &Client,
    since: Option<Seq>,
    steps: bool,
    input: Box<dyn BufRead + Send>,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<()> {
    let status = client.status()?;
    let (zone, agent) = (zone(&status.timezone), status.agent);
    let start = since.unwrap_or(status.last);
    let (tx, rx) = mpsc::channel();
    let mut follow = client.follow(start, None, true);
    let events = tx.clone();
    thread::spawn(move || {
        loop {
            let msg = match follow.next_event() {
                Ok(Some(w)) => Msg::Event(w),
                Ok(None) => return,
                Err(e) => Msg::Failed(e),
            };
            let failed = matches!(msg, Msg::Failed(_));
            if events.send(msg).is_err() || failed {
                return;
            }
        }
    });
    let sender = client.clone();
    thread::spawn(move || {
        for line in input.lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            let req = Request::Send { id: uuid::Uuid::new_v4().to_string(), text: line };
            if let Err(e) = sender.seq(&req) {
                let _ = tx.send(Msg::Failed(e));
                return;
            }
        }
        let _ = tx.send(Msg::Eof);
    });
    let mut chat = Chat::new(steps);
    let (mut shown, mut end) = (start, None);
    loop {
        match rx.recv() {
            Ok(Msg::Event(w)) => {
                shown = w.seq;
                for line in chat.push(&w.event()?) {
                    print(ctx, &line, &agent, &zone)?;
                }
                ctx.out.flush()?;
            }
            Ok(Msg::Eof) => end = Some(client.status()?.last),
            Ok(Msg::Failed(e)) => return Err(e.into()),
            Err(_) => return Ok(()),
        }
        if end.is_some_and(|end| shown >= end) {
            return Ok(());
        }
    }
}

fn print(ctx: &mut Ctx<'_>, line: &Line, agent: &str, zone: &Zone) -> anyhow::Result<()> {
    let (doc, text) = match line {
        Line::Sent { seq, ts, text } => (
            json!({"seq": seq, "ts": ts, "from": "operator", "text": text}),
            format!("{} you: {text}", timefmt::clock(*ts, zone)),
        ),
        Line::Reply { seq, ts, text } => (
            json!({"seq": seq, "ts": ts, "from": agent, "text": text}),
            format!("{} {agent}: {text}", timefmt::clock(*ts, zone)),
        ),
        Line::Step { seq, ts, name, outcome, duration_ms } => {
            let outcome = serde_json::to_value(outcome)?;
            let shown = outcome.as_str().unwrap_or("?").to_owned();
            (
                json!({"seq": seq, "ts": ts, "step": name, "outcome": outcome, "duration_ms": duration_ms}),
                format!(
                    "{} · {name} {shown} {}",
                    timefmt::clock(*ts, zone),
                    duration(*duration_ms)
                ),
            )
        }
    };
    if ctx.json {
        ctx.write_json(&doc)?;
    } else {
        writeln!(ctx.out, "{text}")?;
    }
    Ok(())
}

/// `850ms`, `2.4s`.
fn duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        let tenths = ms / 100;
        format!("{}.{}s", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations_are_short() {
        assert_eq!(super::duration(850), "850ms");
        assert_eq!(super::duration(2_449), "2.4s");
    }

    #[test]
    fn unknown_zones_fall_back_to_utc() {
        assert_eq!(super::zone("Mars/Base"), super::Zone::utc());
    }
}
