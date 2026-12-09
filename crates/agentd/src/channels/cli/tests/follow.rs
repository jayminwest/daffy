//! `follow`: the backlog, live commits, the kinds filter and slow clients.

use std::io::{BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

use daffy_core::control::{Chat, Line, WireEvent};
use daffy_core::log::EventKind;
use daffy_core::log::payloads::DefinitionLoaded;
use serde_json::json;

use super::{Agent, send_step};

fn loaded(text: &str) -> EventKind {
    EventKind::DefinitionLoaded(DefinitionLoaded { version: "sha256:x".into(), text: text.into() })
}

#[test]
fn follow_streams_events_after_since_with_the_kinds_filter() {
    let a = Agent::new();
    a.request(&json!({"op": "send", "id": "u-1", "text": "one"}));
    a.append(loaded("d"));
    a.request(&json!({"op": "send", "id": "u-2", "text": "two"}));
    let all = a.follow(0, None);
    let kinds: Vec<&str> = all.iter().map(|w| w.kind.as_str()).collect();
    assert_eq!(kinds, a.kinds());
    let wire = serde_json::to_value(&all[0]).unwrap();
    let keys: Vec<&str> = wire.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["kind", "payload", "seq", "source", "ts", "v"]);
    let items = a.follow(all[0].seq.get(), Some(&["inbox_received"]));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].payload["body"], "two");
}

#[test]
fn an_unknown_kind_is_an_error_line() {
    let a = Agent::new();
    let mut s = a.connect();
    writeln!(s, "{}", json!({"op": "follow", "kinds": ["nope"]})).unwrap();
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).unwrap();
    let e: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(e["code"], "invalid");
}

#[test]
fn a_reply_logged_while_no_client_is_connected_is_seen_by_a_later_follow() {
    let a = Agent::new();
    let sent = a.request(&json!({"op": "send", "id": "u-1", "text": "hello"}));
    send_step(&a.store, json!({"to": "operator", "text": "hi there"}), "sent to cli as 2");
    let since = sent["seq"].as_u64().unwrap() - 1;
    let mut chat = Chat::new(false);
    let lines: Vec<Line> =
        a.follow(since, None).iter().flat_map(|w| chat.push(&w.event().unwrap())).collect();
    let texts: Vec<String> = lines
        .into_iter()
        .map(|l| match l {
            Line::Sent { text, .. } => format!("you: {text}"),
            Line::Reply { text, .. } => format!("pm: {text}"),
            Line::Step { .. } => String::new(),
        })
        .collect();
    assert_eq!(texts, ["you: hello", "pm: hi there"]);
}

#[test]
fn a_waiting_follow_gets_each_new_commit() {
    let a = Agent::new();
    let mut s = a.connect();
    writeln!(s, "{}", json!({"op": "follow", "since": 0})).unwrap();
    let mut r = BufReader::new(s);
    for text in ["a", "b"] {
        let seq = a.append(loaded(text));
        a.channel.committed();
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        let w: WireEvent = serde_json::from_str(&line).unwrap();
        assert_eq!((w.seq, w.payload["text"].as_str()), (seq, Some(text)));
    }
}

/// A client that reads nothing fills the socket's buffers, whose size the
/// OS picks (8 KiB on macOS, about 200 KiB on Linux): events are appended
/// until the stream is dropped, never a fixed count tuned to one OS.
#[test]
fn a_follow_client_that_reads_nothing_is_dropped_and_steps_do_not_wait() {
    const MAX: usize = 4_096;
    let a = Agent::with("channels.cli.follow_buffer = 4", |_| {});
    let mut s = a.connect();
    writeln!(s, "{}", json!({"op": "follow", "since": 0})).unwrap();
    let big = "x".repeat(4_096);
    let end = Instant::now() + Duration::from_secs(10);
    let mut appended = 0;
    while a.channel.dropped() == 0 {
        assert!(appended < MAX && Instant::now() < end, "not dropped after {appended} events");
        a.append(loaded(&big));
        a.channel.committed();
        appended += 1;
        if appended % 64 == 0 {
            // Let the stream see that its buffer stays full.
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    // A drop can cut the last line: a client keeps only whole lines.
    let mut raw = String::new();
    let _ = s.read_to_string(&mut raw);
    let whole = &raw[..raw.rfind('\n').map_or(0, |i| i + 1)];
    let got: Vec<WireEvent> = whole.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert!(got.len() < appended, "{} of {appended}", got.len());
    let seqs: Vec<u64> = got.iter().map(|w| w.seq.get()).collect();
    assert_eq!(seqs, (1..=got.len() as u64).collect::<Vec<_>>(), "a gap in the stream");
    let last = seqs.last().copied().unwrap_or(0);
    let rest = a.follow(last, None);
    assert_eq!(got.len() + rest.len(), appended);
}
