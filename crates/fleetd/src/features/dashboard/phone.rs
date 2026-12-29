//! The Fleet page below 700 px (`fleetd/dashboard.md`, "Theme and layout";
//! artboard `PhoneFleet`): the open alerts as one line of their codes'
//! counts and a link to `/alerts`, the agents that need the operator, each
//! with its reason, then a short list of the working ones. The stylesheet shows
//! this part (`narrow`) only on a phone, where it hides the open alerts
//! and the agents table (`wide`) until "All N agents" opens them.

use daffy_core::Timestamp;
use daffy_core::fleet::supervision::Status;
use daffy_core::timefmt;
use daffy_core::units::Usd;

use super::ui::block::{Show, heading, section};
use super::ui::notice::{Line, Look, para};
use super::ui::table::{Row, Table};
use super::ui::{Html, Kind, inline};
use super::views::{AgentRow, FleetView};
use super::{agent_href, alerts, fleet_page};

/// The working agents the list shows; the rest are a count.
const WORKING_SHOWN: usize = 5;

/// The id of the part the page shows wide only: the open alerts and the
/// agents table. The phone's "All N agents" link targets it.
pub(super) const ALL: &str = "all";

/// Why `r` needs the operator: the reason of its mark, the time since
/// its last contact, or its newest open alert (its text a prose value);
/// `None` for none.
fn reason(r: &AgentRow, now: Timestamp) -> Option<Line> {
    let v = &r.view;
    let mark = match v.status {
        Status::Held => v.held.as_ref(),
        Status::Stopped => v.stopped.as_ref(),
        Status::Rejected => v.rejected.as_ref(),
        _ => None,
    };
    if let Some(why) = mark {
        return Some(Line::new().text(why));
    }
    if v.status == Status::Silent {
        let span = timefmt::span(now.saturating_since(v.last_contact));
        return Some(Line::new().text(&format!("no contact {span}")));
    }
    r.alerts.last().map(|o| {
        Line::new().text(&format!("{}: ", o.alert.code)).markup(&alerts::text(&o.alert.text))
    })
}

/// One row of "Need attention": name and reason, status, age of the last
/// event (or contact).
fn attention_row(r: &AgentRow, now: Timestamp) -> Row {
    let v = &r.view;
    let (state, tone) = fleet_page::tone(&v.status);
    let since = r.last.as_ref().map_or(v.last_contact, |(_, ts)| *ts);
    let mut name = Line::new().bold_link(&agent_href(r.name()), r.name());
    if let Some(why) = reason(r, now) {
        name = name.hint(&why);
    }
    Row::new()
        .state(state)
        .cell(Html::from(name))
        .cell(inline::tone(&v.status.to_string().to_uppercase(), tone))
        .cell(timefmt::span(now.saturating_since(since)))
}

/// One row of "Working": name, last event, cost 24 h.
fn working_row(r: &AgentRow) -> Row {
    let kind = r.last.as_ref().map_or("-", |(k, _)| k.as_str());
    Row::new()
        .cell(inline::link(&agent_href(r.name()), r.name()))
        .cell(kind)
        .cell(format!("${}", Usd(r.view.usage.cost_micros)))
}

/// "Open alerts (13)" and one gray line: each code with its count, the
/// most first (`budget ×9, crash_loop ×4`), and a link to `/alerts`;
/// nothing with none.
fn open_alerts(f: &FleetView) -> Html {
    if f.alerts.is_empty() {
        return Html::default();
    }
    let codes: Vec<String> = alerts::by_code(&f.alerts)
        .into_iter()
        .map(|(code, n)| if n > 1 { format!("{code} \u{d7}{n}") } else { code.to_owned() })
        .collect();
    let line =
        Line::new().text(&format!("{}. ", codes.join(", "))).link("/alerts", "All alerts\u{2026}");
    heading(None, Show::All, &Line::new().text(&format!("Open alerts ({})", f.alerts.len())))
        .then(&para(None, Look::Gray, &line))
}

/// The part (`phone-fleet`): the open alerts' line ([`open_alerts`]),
/// "Need attention" (status `vm_<state>` to
/// `paused`, the red and yellow rows of the agents table), "Working" (the
/// first [`WORKING_SHOWN`]), and the counts of the rest with a link to
/// the whole table.
pub(super) fn fleet(f: &FleetView, now: Timestamp) -> String {
    let (attention, rest): (Vec<&AgentRow>, Vec<&AgentRow>) =
        f.agents.iter().partition(|r| fleet_page::needs_operator(&r.view.status));
    let working: Vec<&AgentRow> = rest
        .iter()
        .copied()
        .filter(|r| matches!(r.view.status, Status::Working | Status::Waiting(_)))
        .collect();
    let idle = rest.len() - working.len();
    let title = |s: String| heading(None, Show::All, &Line::new().text(&s));
    let mut out = open_alerts(f);
    out.push(&title(format!("Need attention ({})", attention.len())));
    if !attention.is_empty() {
        let rows = attention.iter().map(|r| attention_row(r, now));
        let t = Table::new(None).col("", Kind::Prose).col("", Kind::Status).col("", Kind::Time);
        out.push(&t.rows(rows).render());
    }
    out.push(&title(format!("Working ({})", working.len())));
    if !working.is_empty() {
        let rows = working.iter().take(WORKING_SHOWN).map(|r| working_row(r));
        let t = Table::new(None).col("", Kind::Ident).col("", Kind::Ident).col("", Kind::Num);
        out.push(&t.rows(rows).render());
    }
    let more = working.len().saturating_sub(WORKING_SHOWN);
    let counts: Vec<String> = [(more, "more working", "+"), (idle, "idle", "")]
        .into_iter()
        .filter(|(n, ..)| *n > 0)
        .map(|(n, what, plus)| format!("{plus}{n} {what}"))
        .collect();
    let counts = if counts.is_empty() { String::new() } else { format!("{}. ", counts.join(", ")) };
    let all = Line::new()
        .text(&counts)
        .link(&format!("#{ALL}"), &format!("All {} agents\u{2026}", f.agents.len()));
    out.push(&para(None, Look::Gray, &all));
    section(Some("phone-fleet"), Show::Narrow, &out).into_string()
}

#[cfg(test)]
mod tests {
    use daffy_core::Seq;
    use daffy_core::fleet::Alert;
    use daffy_core::fleet::supervision::Waiting;
    use daffy_core::fleet::supervision::acks::Open;

    use super::*;
    use crate::features::supervision::View;

    fn agent(name: &str, status: Status) -> AgentRow {
        let view = View {
            agent: name.into(),
            status,
            held: None,
            stopped: None,
            rejected: None,
            vm: None,
            unit: None,
            last_contact: Timestamp(0),
            replicated_seq: Seq(0),
            agent_seq: Seq(0),
            lag: 0,
            running: None,
            latest: None,
            started: None,
            usage: daffy_core::fleet::supervision::status::Usage::default(),
            upstream: None,
            alerts: Vec::new(),
        };
        AgentRow { view, last: None, inbox: 0, daily_cost: None, alerts: Vec::new() }
    }

    fn fleet_of(agents: Vec<AgentRow>) -> FleetView {
        FleetView {
            kill_switch: false,
            budget: None,
            alerts: Vec::new(),
            outages: Vec::new(),
            agents,
        }
    }

    #[test]
    fn the_lists_give_each_reason_and_count_the_working_past_the_first_five() {
        let mut crash = agent("code-4", Status::CrashLoop);
        for (code, text) in [("old", "older"), ("crash_loop", "exit 70: <locked>")] {
            let alert = Alert { code: code.into(), text: text.into(), seq: None };
            let open =
                Open { seq: Seq(1), ts: Timestamp(0), actor: "fleetd".into(), agent: None, alert };
            crash.alerts.push(open);
        }
        crash.last = Some(("step_failed".into(), Timestamp(40_000)));
        let mut stopped = agent("sandbox", Status::Stopped);
        stopped.view.stopped = Some("parked".into());
        let mut agents = vec![crash, stopped, agent("paused", Status::Paused)];
        agents.extend((0..7).map(|i| agent(&format!("w{i}"), Status::Working)));
        agents.push(agent("idle", Status::Idle));
        let mut f = fleet_of(agents);
        f.alerts = [("budget", "pm"), ("crash_loop", "code-4"), ("budget", "ci")]
            .into_iter()
            .zip(1..)
            .map(|((code, agent), seq)| Open {
                seq: Seq(seq),
                ts: Timestamp(0),
                actor: "fleetd".into(),
                agent: Some(agent.into()),
                alert: Alert { code: code.into(), text: "x".into(), seq: None },
            })
            .collect();
        let page = fleet(&f, Timestamp(80_000));
        assert!(
            page.contains("<h2>Open alerts (3)</h2>\n<p class=\"gray\">budget \u{d7}2, crash_loop. \
                           <a href=\"/alerts\">All alerts\u{2026}</a></p>\n<h2>Need attention (3)</h2>"),
            "{page}"
        );
        for part in [
            "<h2>Need attention (3)</h2>",
            "<b>code-4</b></a><div class=\"small gray\">crash_loop: exit 70: &lt;locked&gt;</div></td>\
             <td class=\"st\"><span class=\"redb\">CRASH_LOOP</span></td><td class=\"time\">&lt;1m</td>",
            "<b>sandbox</b></a><div class=\"small gray\">parked</div></td><td class=\"st\"><span class=\"amb\">STOPPED</span></td>",
            "<tr class=\"warn\"><td class=\"prose\"><a href=\"/agents/paused\"><b>paused</b></a></td>",
            "<h2>Working (7)</h2>",
            "<tr><td class=\"id\"><a href=\"/agents/w1\">w1</a></td><td class=\"id\"><span class=\"gray\">-</span></td>",
            "<p class=\"gray\">+2 more working, 1 idle. <a href=\"#all\">All 11 agents\u{2026}</a></p>",
        ] {
            assert!(page.contains(part), "{part}\n{page}");
        }
        assert!(page.contains("/agents/w4\"") && !page.contains("/agents/w5\""), "{page}");
        let empty = fleet(&fleet_of(Vec::new()), Timestamp(0));
        assert!(!empty.contains("<table") && !empty.contains("Open alerts"), "{empty}");
        assert!(empty.contains("<p class=\"gray\"><a href=\"#all\">All 0 agents\u{2026}</a></p>"));
    }

    #[test]
    fn a_wait_on_a_down_upstream_is_working_on_a_phone_not_idle() {
        let wait = Waiting { upstream: "anthropic".into(), since: Timestamp(0), tries: 2 };
        let page = fleet(&fleet_of(vec![agent("pm", Status::Waiting(wait))]), Timestamp(0));
        assert!(page.contains("<h2>Need attention (0)</h2>"), "{page}");
        assert!(page.contains("<h2>Working (1)</h2>"), "{page}");
        assert!(page.contains("<a href=\"/agents/pm\">pm</a>"), "{page}");
        assert!(!page.contains("idle"), "a wait is not idle\n{page}");
    }
}
