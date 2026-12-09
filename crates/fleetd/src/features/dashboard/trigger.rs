//! The Trigger page's own parts (`fleetd/dashboard.md`, "Trigger page";
//! M9), around the M4 inbox page that `inbox` renders at
//! `/agents/<a>/trigger`: the "Woke on" line, the timers, the channels and
//! the "Definition fields" of Trigger. The reads are
//! `daffy_core::fleet::dashboard::trigger_view`'s; each part has its id,
//! so the page's stream replaces it.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::{self as core, Primitive, Subject, TriggerView};
use daffy_core::replica::read::Timer;
use daffy_core::timefmt::{self, Zone};
use daffy_core::{Seq, Timestamp};

use super::ui::block::{Show, h2, section};
use super::ui::inline::{Tone, link, titled, tone};
use super::ui::notice::{Line, Look, para};
use super::ui::table::{Row, Table};
use super::ui::{Html, Kind};
use super::{primitives, ui, who};
use crate::Fleet;

/// The parts of the Trigger page that `inbox` places.
pub(super) struct Parts {
    /// The "Woke on" status line (`woke`), at the top.
    pub woke: String,
    /// "Channels" (`channels`).
    pub channels: Html,
    /// "Definition fields" (`fields`).
    pub fields: Html,
    /// A subsession's task, its first item in full (`task`); empty for
    /// an agent and a subagent.
    pub task: Html,
}

/// The parts of `s`'s Trigger page, from its replica and `db`. No
/// definition loaded: say so; a failed read: its error box in the box.
pub(super) fn read(fleet: &Fleet, db: &FleetDb, s: &Subject) -> Result<Parts, ErrorBody> {
    let opened = primitives::open(fleet, s.clone())?;
    let fields = primitives::fields(db, opened.as_ref(), Primitive::Trigger)?;
    let Some(o) = &opened else {
        return Ok(Parts {
            woke: ui::notice::status(Some("woke"), &Line::new().text("No definition loaded yet."))
                .into_string(),
            channels: channels(&[]),
            fields,
            task: Html::default(),
        });
    };
    match core::trigger_view(&o.store, db.db(), &o.subject, &o.effective.def) {
        Ok(v) => Ok(Parts {
            woke: woke(s, &v, fleet.clock().now()),
            channels: channels(&v.channels),
            fields,
            task: v.task.as_ref().map(|t| task(s, t)).unwrap_or_default(),
        }),
        Err(e) => Ok(Parts {
            woke: ui::notice::refusal(Some("woke"), &primitives::view_body(&e)).into_string(),
            channels: channels(&[]),
            fields,
            task: Html::default(),
        }),
    }
}

/// "Task" (`task`): a subsession's first item, in full, with its event.
fn task(s: &Subject, t: &daffy_core::replica::read::InboxRow) -> Html {
    let hint = Line::new().text("Item ").markup(&who::event(s, t.seq)).text(&format!(
        ", received {}. A subsession has no other trigger: no timers, no channels.",
        timefmt::absolute(t.ts, &Zone::utc())
    ));
    let body = para(None, Look::Hint, &hint).then(&ui::text::code(&t.item.body));
    h2("Task").then(&section(Some("task"), Show::All, &body))
}

/// "Woke on", a status line: the items the last `inbox_delivered`
/// delivered and the turn's state; an idle agent with nothing pending,
/// what wakes it next.
pub(super) fn woke(s: &Subject, v: &TriggerView, now: Timestamp) -> String {
    let base = who::base(s);
    let event = |line: Line, seq: Seq| line.link(&format!("{base}/events/{seq}"), &seq.to_string());
    let mut line = Line::new();
    match &v.woke {
        Some(w) => {
            line = line.bold("Woke on").text(" ");
            if let Some(i) = w.items.first() {
                let from =
                    i.item.sender.as_deref().map(|s| format!(" from {s}")).unwrap_or_default();
                let first = i.item.body.lines().next().unwrap_or_default();
                line = event(line.text("item "), i.seq)
                    .text(", ")
                    .code(i.item.source.as_str())
                    .text(&format!(
                        "{from}, received {}: \"{first}\"",
                        timefmt::clock(i.ts, &Zone::utc())
                    ));
                if w.items.len() > 1 {
                    line = line.text(&format!(" and {} more", w.items.len() - 1));
                }
                line = line.text(". ");
            }
            line = event(line.text("Delivered at seq "), w.seq).text(". ");
            if v.working {
                line = line.bold("Working on it").text(".");
            } else if let Some(last) = v.last_event {
                line = line.text(&format!("Done {}.", timefmt::relative(last, now)));
            }
        }
        None => line = line.text(&format!("Nothing has woken {} yet.", who::name(s))),
    }
    if !v.working && v.waiting.is_empty() {
        let since = v.last_event.map(|t| format!(" since {}", timefmt::absolute(t, &Zone::utc())));
        let next = v.timers.first().map_or_else(String::new, |t| {
            format!("the timer at {}, or ", timefmt::absolute(t.fire_at, &Zone::utc()))
        });
        line = line.text(&format!(
            " Idle{}. Next: {next}any item that wakes it.",
            since.unwrap_or_default()
        ));
    }
    ui::notice::status(Some("woke"), &line).into_string()
}

/// "Channels": one row per enabled family, its state, allowed senders and
/// send addresses.
pub(super) fn channels(rows: &[core::ChannelRow]) -> Html {
    let list = |v: &[String]| (!v.is_empty()).then(|| v.join(", "));
    let rows = rows.iter().map(|c| {
        let state = c.down_since.map_or_else(
            || tone("up", Tone::Green),
            |t| tone(&format!("down since {}", timefmt::absolute(t, &Zone::utc())), Tone::Red),
        );
        Row::new()
            .cell(c.family.as_str())
            .cell(state)
            .cell(c.allow_from.as_deref().and_then(list))
            .cell(list(&c.send_to))
    });
    let table = Table::new(Some("channels"))
        .stack()
        .col("Family", Kind::Ident)
        .col("State", Kind::Status)
        .col("Allowed senders", Kind::Code)
        .col("Sends to", Kind::Code)
        .empty("No channel enabled.")
        .rows(rows);
    h2("Channels").then(&table.render())
}

/// The pending timers (`timers`), with their count: when each fires and
/// in how long, its repeat, its reason, and its `timer_set` event under
/// `href` (the agent's or the child's pages). On a phone: In (the time
/// in its title) and Reason.
pub(super) fn timers(href: &str, timers: &[Timer], now: Timestamp) -> Html {
    let timers_block =
        |head: &str, body: &Html| section(Some("timers"), Show::All, &h2(head).then(body));
    if timers.is_empty() {
        return timers_block("Timers", &ui::empty(None, "None pending."));
    }
    let rows = timers.iter().map(|t| {
        // A late timer says how late.
        let left = if t.fire_at > now {
            timefmt::span(t.fire_at.saturating_since(now))
        } else {
            timefmt::relative(t.fire_at, now)
        };
        Row::new()
            .cell(timefmt::absolute(t.fire_at, &Zone::utc()))
            .cell(titled(&left, &timefmt::absolute(t.fire_at, &Zone::utc())))
            .cell(t.repeat.as_deref().unwrap_or("once"))
            .cell(t.reason.as_str())
            .cell(link(&format!("{href}/events/{}", t.seq), &format!("seq {}", t.seq)))
    });
    let table = Table::new(None)
        .wide_col("Fires", Kind::Time)
        .col("In", Kind::Num)
        .wide_col("Repeat", Kind::Status)
        .col("Reason", Kind::Prose)
        .wide_col("Set", Kind::Ident)
        .rows(rows)
        .render();
    timers_block(&format!("Timers ({} pending)", timers.len()), &table)
}

#[cfg(test)]
mod tests {
    use daffy_core::fleet::dashboard::ChannelRow;

    use super::*;

    fn pm() -> Subject {
        Subject { agent: daffy_core::fleet::AgentName::parse("pm").unwrap(), child: None }
    }

    fn idle(timers: Vec<Timer>) -> TriggerView {
        TriggerView {
            woke: None,
            working: false,
            last_event: Some(Timestamp(1_793_122_860_000)),
            waiting: Vec::new(),
            deferred: 0,
            timers,
            channels: Vec::new(),
            task: None,
        }
    }

    #[test]
    fn an_idle_agent_with_nothing_pending_says_what_wakes_it_next() {
        let now = Timestamp(1_793_122_860_000 + 60_000);
        assert_eq!(
            woke(&pm(), &idle(Vec::new()), now),
            "<p id=\"woke\" class=\"status\">Nothing has woken pm yet. Idle since \
             2026-10-27 17:41 +00:00. Next: any item that wakes it.</p>\n"
        );
        let t = Timer {
            seq: Seq(4),
            fire_at: Timestamp(1_793_122_860_000 + 3_600_000),
            repeat: None,
            reason: "standup".into(),
        };
        let page = woke(&pm(), &idle(vec![t]), now);
        assert!(
            page.contains("Next: the timer at 2026-10-27 18:41 +00:00, or any item that wakes it."),
            "{page}"
        );
    }

    #[test]
    fn a_channel_is_up_or_down_since_its_alert_with_its_senders_and_addresses() {
        let rows = [ChannelRow {
            family: "slack".into(),
            down_since: Some(Timestamp(1_793_122_860_000)),
            allow_from: None,
            send_to: vec!["slack:C1".into()],
        }];
        let html = channels(&rows).into_string();
        assert!(
            html.contains(
                "<tr><td class=\"id\">slack</td><td class=\"st\" data-head=\"State\"><span class=\"red\">down \
                 since 2026-10-27 17:41 +00:00</span></td><td class=\"code\" data-head=\"Allowed senders\">\
                 <span class=\"gray\">-</span></td><td class=\"code\" data-head=\"Sends to\">slack:C1</td></tr>"
            ),
            "{html}"
        );
        assert_eq!(
            channels(&[]).as_str(),
            "<h2>Channels</h2>\n<p id=\"channels\" class=\"gray\">No channel enabled.</p>\n"
        );
    }
}
