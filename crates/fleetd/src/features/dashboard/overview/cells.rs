//! The Overview's five cells (`fleetd/dashboard.md`, "Overview"): each a
//! small table under its title, which links to its page, with the facts of
//! `daffy_core::fleet::dashboard::overview` and no others, under its small
//! chart (`charts::overview`). A phone shows each cell's first two facts
//! (the others are `wide`).

use std::fmt::Write as _;

use daffy_core::Timestamp;
use daffy_core::fleet::dashboard::{
    ContextCell, HarnessCell, ModelCell, Overview, Primitive, ToolsCell, TriggerCell,
};
use daffy_core::log::payloads::Verdict;
use daffy_core::timefmt::{self, Zone};
use daffy_core::units::Usd;

use super::super::charts::overview::Minis;
use super::super::fleet_page::{cache_cell, cost_cell, def_cell};
use super::super::heads::Tab;
use super::super::ui::block::{Show, heading, section};
use super::super::ui::inline::Tone;
use super::super::ui::kv::{Item, KeyValues};
use super::super::ui::notice::Line;
use super::super::ui::{Html, Kind};

/// One fact: its label and its value.
type Fact = (&'static str, Line);

/// The five cells of the agent or child whose pages are under `base`
/// (escaped already), in the order of the menu, each under its chart of
/// `minis`.
pub(super) fn render(base: &str, o: &Overview, minis: &Minis, now: Timestamp) -> Html {
    [
        cell(base, Primitive::Context, &minis.context, &context(base, &o.context, now)),
        cell(base, Primitive::Model, &minis.model, &model(&o.model, now)),
        cell(base, Primitive::Trigger, &minis.trigger, &trigger(&o.trigger, now)),
        cell(base, Primitive::Tools, &minis.tools, &tools(&o.tools)),
        cell(base, Primitive::Harness, &minis.harness, &harness(&o.harness, now)),
    ]
    .into_iter()
    .collect()
}

/// The five cells with no facts: `why` in each.
pub(super) fn empty(base: &str, why: &str) -> Html {
    Primitive::ALL.iter().map(|p| cell(base, *p, &Html::default(), &[("", gray(why))])).collect()
}

fn tab(p: Primitive) -> Tab {
    match p {
        Primitive::Context => Tab::Context,
        Primitive::Model => Tab::Model,
        Primitive::Trigger => Tab::Trigger,
        Primitive::Tools => Tab::Tools,
        Primitive::Harness => Tab::Harness,
    }
}

/// The cell of `p` (id `cell-<page>`): its title, a link to its page, over
/// its chart and its facts.
fn cell(base: &str, p: Primitive, chart: &Html, facts: &[Fact]) -> Html {
    let title = Line::new().link(&format!("{base}{}", tab(p).path()), p.title());
    let items = facts.iter().enumerate().map(|(i, (label, value))| {
        let item = Item::new(label, Kind::Prose, Html::from(value.clone()));
        if i < 2 { item } else { item.wide() }
    });
    let body = heading(None, Show::All, &title)
        .then(chart)
        .then(&KeyValues::new(None).items(items).render());
    section(Some(&format!("cell-{}", p.as_str())), Show::All, &body)
}

fn gray(text: &str) -> Line {
    Line::new().tone(text, Tone::Gray)
}

fn text(s: &str) -> Line {
    Line::new().text(s)
}

/// Tokens as the artboards write them: `950`, `61.2k`, `100k`.
pub(in super::super) fn tokens(n: u64) -> String {
    match (n / 1000, n % 1000 / 100) {
        (0, _) => n.to_string(),
        (k, 0) => format!("{k}k"),
        (k, tenth) => format!("{k}.{tenth}k"),
    }
}

/// A size: `512 bytes`, `3.1 KB`, `64 MB` (1024 based).
pub(in super::super) fn size(n: u64) -> String {
    if n < 1024 {
        return format!("{n} bytes");
    }
    let (mut whole, mut tenth, mut unit) = (n, 0, "");
    for u in ["KB", "MB", "GB"] {
        if whole < 1024 {
            break;
        }
        (whole, tenth, unit) = (whole / 1024, whole % 1024 * 10 / 1024, u);
    }
    if tenth == 0 { format!("{whole} {unit}") } else { format!("{whole}.{tenth} {unit}") }
}

fn event(base: &str, seq: impl std::fmt::Display) -> Line {
    Line::new().link(&format!("{base}/events/{seq}"), &seq.to_string())
}

fn context(base: &str, c: &ContextCell, now: Timestamp) -> Vec<Fact> {
    let head = c.head.as_ref().map_or_else(
        || gray("none: no compaction yet"),
        |h| {
            let age = timefmt::relative(h.ts, now);
            let moved = h.tokens.map_or_else(String::new, |t| {
                format!(", {} \u{2192} {}", tokens(t.before), tokens(t.after))
            });
            text("compaction ")
                .then(&event(base, h.seq))
                .text(&format!(", {age}, {}{moved}", h.reason))
        },
    );
    let state = c.state.map_or_else(
        || gray("none"),
        |(seq, ts, bytes)| {
            let age = timefmt::relative(ts, now);
            text(&format!("{}, changed {age} (seq ", size(bytes))).then(&event(base, seq)).text(")")
        },
    );
    let next = if c.next.is_empty() {
        gray("none: the prefix is up to date")
    } else {
        Line::new().tone(&c.next.join(", "), Tone::Amber)
    };
    vec![
        (
            "Tokens now",
            text(&format!(
                "{} of compact_at {} ({}%), max {}",
                tokens(c.tokens),
                tokens(c.compact_at),
                c.percent(),
                tokens(c.max_tokens)
            )),
        ),
        ("Head", head),
        ("state.md", state),
        ("Files in view", text(&c.files.to_string())),
        ("Next compaction", next),
    ]
}

fn model(m: &ModelCell, now: Timestamp) -> Vec<Fact> {
    let mut name = Line::new().code(&m.model);
    if let Some(next) = &m.next_model {
        name = name.text(" ").tone(&format!("next compaction: {next}"), Tone::Amber);
    }
    let s = if m.calls == 1 { "" } else { "s" };
    let mut cost = cost_cell(m.cost_micros, m.daily_cost);
    if m.children_cost_micros > 0 {
        let _ = write!(cost, ", children ${}", Usd(m.children_cost_micros));
    }
    let last = m.last_call.as_ref().map_or_else(
        || gray("none"),
        |c| {
            let outcome = match (&c.refused, c.status) {
                (Some(code), _) => format!("refused {code}"),
                (None, Some(status)) => status.to_string(),
                (None, None) => "running".into(),
            };
            let took = c.duration_ms.map(|ms| format!(", {}.{} s", ms / 1000, ms % 1000 / 100));
            let age = timefmt::relative(c.started_at, now);
            text(&format!("{age}, {outcome}{}", took.unwrap_or_default()))
        },
    );
    vec![
        ("Model", name),
        ("Upstream", text(&m.upstream)),
        ("Last 24 h", text(&format!("{} call{s}, cache hit {}", m.calls, cache_cell(m.cache_hit)))),
        ("Cost, 24 h", text(&cost)),
        ("Last call", last),
    ]
}

fn trigger(t: &TriggerCell, now: Timestamp) -> Vec<Fact> {
    let woke = t.woke.as_ref().and_then(|w| w.items.first().map(|i| (w, i))).map_or_else(
        || gray("nothing yet"),
        |(w, i)| {
            let from = i.item.sender.as_deref().map(|s| format!(" from {s}")).unwrap_or_default();
            let line = i.item.body.lines().next().unwrap_or_default();
            let more = match w.items.len() {
                1 => String::new(),
                n => format!(" and {} more", n - 1),
            };
            let age = timefmt::relative(w.ts, now);
            text(&format!("item {}, {}{from}: \"{line}\"{more}, {age}", i.seq, i.item.source))
        },
    );
    let s = if t.waiting == 1 { "" } else { "s" };
    let next = t.next_timer.as_ref().map_or_else(
        || gray("none"),
        |timer| {
            let at = timefmt::absolute(timer.fire_at, &Zone::utc());
            let rel = timefmt::relative(timer.fire_at, now);
            text(&format!("{at}, {rel}: {}", timer.reason))
        },
    );
    let channels = if t.channels.is_empty() {
        gray("none")
    } else {
        let mut line = Line::new();
        for (i, (family, up)) in t.channels.iter().enumerate() {
            let sep = if i == 0 { "" } else { ", " };
            let (word, tone) = if *up { ("up", Tone::Green) } else { ("down", Tone::Red) };
            line = line.text(&format!("{sep}{family} ")).tone(word, tone);
        }
        line
    };
    vec![
        ("Woke on", woke),
        ("Pending", text(&format!("{} item{s} ({} deferred)", t.waiting, t.deferred))),
        ("Next timer", next),
        ("Channels", channels),
    ]
}

fn tools(t: &ToolsCell) -> Vec<Fact> {
    let in_flight = if t.in_flight.is_empty() {
        gray("none")
    } else {
        let each: Vec<&str> = t.in_flight.iter().map(|f| f.detail.as_str()).collect();
        text(&format!("{}: {}", t.in_flight.len(), each.join("; ")))
    };
    let total: u64 = t.day.values().sum();
    let day = if total == 0 {
        gray("none")
    } else {
        let each: Vec<String> = t.day.iter().map(|(outcome, n)| format!("{n} {outcome}")).collect();
        text(&format!("{total} tool steps: {}", each.join(", ")))
    };
    let jobs = if t.background == 1 { "job" } else { "jobs" };
    vec![
        ("In flight", in_flight),
        ("Background", text(&format!("{} {jobs}", t.background))),
        ("Enabled", text(&format!("{} built-in tools, {} gateway grants", t.enabled, t.grants))),
        ("Last 24 h", day),
    ]
}

/// A verdict's name, as in a hook's answer.
fn verdict(v: Verdict) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn harness(h: &HarnessCell, now: Timestamp) -> Vec<Fact> {
    let mut def = def_cell(h.running, h.latest);
    if let Some(at) = h.loaded_at {
        let _ = write!(def, ", loaded {}", timefmt::relative(at, now));
    }
    let agentd = h.agentd.as_ref().map_or_else(
        || gray("not started"),
        |(at, binary)| {
            let s = if h.starts == 1 { "" } else { "s" };
            let age = timefmt::relative(*at, now);
            text(&format!("{binary}, started {age}, {} start{s}", h.starts))
        },
    );
    let status = h.status.as_ref().map_or_else(|| "-".to_owned(), ToString::to_string);
    let limit = h.turn_limit.map_or_else(|| "-".to_owned(), |n| n.to_string());
    let mut looped = format!("{status}, step {} of turn_steps {limit}", h.turn_steps);
    if let Some(p) = &h.pause {
        let _ = write!(looped, "; paused by {}: {}", p.by, p.reason);
    }
    let mut hooks = if h.hooks.is_empty() {
        gray("none")
    } else {
        let each: Vec<String> =
            h.hooks.iter().map(|(p, n)| format!("{} {n}", p.as_str())).collect();
        text(&each.join(", "))
    };
    if let Some(g) = &h.last_gate {
        let age = timefmt::relative(g.ts, now);
        let what = format!("{} {age} ({})", verdict(g.verdict), g.hook);
        hooks = hooks.text("; last ").tone(&what, Tone::Amber);
    }
    let poisoned = match h.poisoned {
        0 => text("0"),
        n => Line::new().tone(&n.to_string(), Tone::Red),
    };
    let lag = h.lag.map_or_else(|| "-".to_owned(), |n| format!("lag {n}"));
    vec![
        ("Definition", text(&def)),
        ("agentd", agentd),
        ("Loop", text(&looped)),
        ("Hooks", hooks),
        ("Poisoned", poisoned),
        ("Replication", text(&lag)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_sizes_are_written_as_the_artboards_write_them() {
        assert_eq!([tokens(950), tokens(61_234), tokens(100_000)], ["950", "61.2k", "100k"]);
        assert_eq!([size(512), size(3_200), size(2_048)], ["512 bytes", "3.1 KB", "2 KB"]);
        assert_eq!([size(64 << 20), size(3 << 29), size(5 << 40)], ["64 MB", "1.5 GB", "5120 GB"]);
        assert_eq!(verdict(Verdict::Block), "block");
    }

    #[test]
    fn a_cell_links_its_page_and_a_phone_shows_its_first_two_facts() {
        let facts = [("A", text("1")), ("B", text("2")), ("C", text("3"))];
        let cell = cell("/agents/pm", Primitive::Trigger, &Html::default(), &facts);
        assert_eq!(
            cell.as_str(),
            "<div id=\"cell-trigger\">\n<h2><a href=\"/agents/pm/trigger\">Trigger</a></h2>\n\
             <dl class=\"kv\" data-label=\"8\">\n\
             <dt>A</dt><dd class=\"prose\">1</dd>\n<dt>B</dt><dd class=\"prose\">2</dd>\n\
             <dt class=\"wide\">C</dt><dd class=\"prose wide\">3</dd>\n</dl>\n</div>\n"
        );
        let none = empty("/agents/pm", "No definition loaded yet.").into_string();
        assert_eq!(none.matches("No definition loaded yet.").count(), 5);
        assert!(none.contains("<h2><a href=\"/agents/pm/harness\">Harness</a></h2>"));
    }
}
