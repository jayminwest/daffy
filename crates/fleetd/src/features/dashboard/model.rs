//! The agent's Model page (`fleetd/dashboard.md`, "Model page"),
//! `GET /agents/<a>/model` (artboard `Model`): which model answers, on
//! which upstream, and what it costs. The running model beside the
//! budget, then the last 24 h by path (the agent and each child that
//! called), the agent's own last calls and the "Definition fields" of
//! Model. The reads are `daffy_core::fleet::dashboard::model_view`;
//! each table is a part of the page's stream.

use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::{
    self as core, Budget, Call, ModelView, PathUsage, Primitive, Subject,
};
use daffy_core::fleet::supervision::status::Usage;
use daffy_core::fleet::supervision::{Status, Waiting};
use daffy_core::units::{Usd, format_duration};
use serde_json::Value as Json;

use super::charts;
use super::fleet_page::{self, cache_cell};
use super::heads::{self, Tab};
use super::lists::when_html;
use super::pages::{AgentPage, Pairs};
use super::ui::Kind as Content;
use super::ui::block::h2;
use super::ui::inline::{Tone, link, tone};
use super::ui::kv::{Item, KeyValues};
use super::ui::notice::{Line, Look, para};
use super::ui::table::{Row, RowState, Table};
use super::ui::{self, Html, Value};
use super::{primitives, views, who};
use crate::Fleet;

/// The Model page.
pub(super) const PAGE: AgentPage = AgentPage {
    tab: Tab::Model,
    main,
    parts: &["model-running", "model-usage", "model-calls", "model-budget", "fields"],
    controls: false,
    follow: None,
};

fn main(fleet: &Fleet, db: &FleetDb, s: &Subject, q: &Pairs) -> Result<Option<String>, ErrorBody> {
    let Some(mut main) = who::head(fleet, db, s, Tab::Model)? else { return Ok(None) };
    let opened = primitives::open(fleet, s.clone())?;
    let now = fleet.clock().now();
    // A wait on a down upstream is the agent's, not a child's: the child's
    // own page reads the same fleet state its parent's does.
    let mut waiting: Option<Waiting> = None;
    if s.child.is_none()
        && let Status::Waiting(w) = views::agent_status(fleet, db, &s.agent)
    {
        waiting = Some(w);
    }
    let view = match &opened {
        Some(o) => Some(
            core::model_view(&o.store, db.db(), &o.subject, &o.effective.def, now)
                .map_err(|e| primitives::view_body(&e))?,
        ),
        None => None,
    };
    if let (Some(o), Some(v)) = (&opened, &view) {
        let path = s.path().to_string();
        let range = (Tab::Model, charts::range_of(q));
        main.push_str(&charts::primitive(fleet, db, s, o.store.db(), range, |r| {
            charts::model::rows(db, &path, &v.calls, r)
        })?);
    }
    // Running beside Budget, both short; the tables under them as wide as
    // the page, so Budget is above the 50 calls on a phone too.
    let mut left = h2("Running");
    match &view {
        Some(v) => {
            left.push(&running(v, waiting.as_ref(), now));
            let side = h2("Budget").then(&budget(&v.budget));
            left = ui::two_pane(&left, &side);
            left.push(&h2("Last 24 h"));
            left.push(&usage(s, v));
            left.push(&h2("Calls"));
            left.push(&calls(s, &v.calls, now));
            let own = format!(
                "{}'s own calls, newest first. A child's calls are on its Model page.",
                who::name(s)
            );
            left.push(&para(None, Look::Hint, &Line::new().text(&own)));
        }
        None => left.push(&ui::empty(Some("model-running"), "No definition loaded yet.")),
    }
    left.push(&primitives::fields(db, opened.as_ref(), Primitive::Model)?);
    main.push_str(left.as_str());
    Ok(Some(main))
}

/// A count with thousands separators: `58,904`.
fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Milliseconds as seconds with a tenth: `4.1s`.
fn seconds(ms: u64) -> String {
    format!("{}.{}s", ms / 1000, ms % 1000 / 100)
}

fn usd(micros: u64) -> String {
    format!("${}", Usd(micros))
}

/// `thinking` as one line of JSON, or `none`.
fn thinking(t: Option<&Json>) -> String {
    t.map_or_else(|| "none".to_owned(), Json::to_string)
}

/// A field's item: the prefix's value, with the definition's under it in
/// amber when they differ (the next compaction changes it); when they
/// agree, no note. No prefix yet: the definition's.
fn running_item(label: &str, prefix: Option<&str>, def: &str) -> Item {
    match prefix {
        Some(p) if p == def => Item::new(label, Content::Ident, p),
        Some(p) => Item::new(label, Content::Ident, p).changed(format!("next compaction: {def}")),
        None => Item::new(label, Content::Ident, def).note("definition; no prefix yet"),
    }
}

/// "Running" (`model-running`): model and thinking of the prefix and of the
/// definition, `max_tokens`, `cache_ttl`, the upstream and those that
/// answered in the last 24 h, and the outage while the agent waits on a
/// down upstream.
fn running(v: &ModelView, waiting: Option<&Waiting>, now: Timestamp) -> Html {
    let prefix_thinking = v.prefix_model.as_ref().map(|_| thinking(v.prefix_thinking.as_ref()));
    let answered = if v.upstreams.is_empty() {
        "; no calls in the last 24 h".to_owned()
    } else {
        format!("; answered by {}", v.upstreams.join(", "))
    };
    let mut items = vec![
        running_item("Model", v.prefix_model.as_deref(), &v.model),
        running_item("Thinking", prefix_thinking.as_deref(), &thinking(v.thinking.as_ref())),
        Item::new("Upstream", Content::Prose, format!("{}{answered}", v.upstream)),
        Item::new("max_tokens", Content::Status, v.max_tokens.to_string()),
        Item::new("cache_ttl", Content::Status, format_duration(v.cache_ttl)),
    ];
    if let Some(w) = waiting {
        let outage = format!(
            "{} ({}); next try {}",
            fleet_page::wait_cell(w, now),
            fleet_page::tries(w),
            fleet_page::next_try()
        );
        items.push(Item::new("Outage", Content::Prose, outage));
    }
    KeyValues::new(Some("model-running")).items(items).render()
}

/// One row of the usage table: its path, then the counts.
fn usage_row(name: impl Into<ui::Value>, u: &Usage) -> Row {
    Row::new()
        .cell(name)
        .cell(count(u.calls))
        .cell(count(u.input_tokens))
        .cell(count(u.cache_read))
        .cell(count(u.cache_write))
        .cell(count(u.output_tokens))
        .cell(cache_cell(u.cache_hit_rate()))
        .cell(usd(u.cost_micros))
}

/// "Last 24 h" (`model-usage`): one row per path that called, the subject
/// first, each child linked to its page; the total is the budget's sum.
/// On a phone: path, calls, cache hit and cost.
fn usage(s: &Subject, v: &ModelView) -> Html {
    let (agent, own) = (s.agent.as_str(), who::name(s));
    let mut rows: Vec<Row> = v
        .usage
        .iter()
        .map(|PathUsage { path, usage }| {
            let child = path.strip_prefix(agent).and_then(|c| c.strip_prefix('/'));
            let name = match child.filter(|_| *path != own) {
                Some(child) => {
                    link(&format!("{}/children/{child}", heads::href(agent, Tab::Overview)), path)
                }
                None => ui::Html::text(path),
            };
            usage_row(name, usage)
        })
        .collect();
    rows.push(usage_row("Total (budget)", &v.total));
    Table::new(Some("model-usage"))
        .col("Path", Content::Ident)
        .col("Calls", Content::Num)
        .wide_col("Input", Content::Num)
        .wide_col("Cache read", Content::Num)
        .wide_col("Cache write", Content::Num)
        .wide_col("Output", Content::Num)
        .col("Cache hit", Content::Num)
        .col("Cost", Content::Num)
        .rows(rows)
        .render()
}

/// "Budget" (`model-budget`): `limits.daily_cost`, the 24 h cost with the
/// children's and its share, `limits.budget_resume`, the hold or `ok`, and
/// the fleet budget.
fn budget(b: &Budget) -> Html {
    let cap = b.daily_cost.map_or_else(|| "none".to_owned(), |d| format!("${d}"));
    let share = b.share.map(|s| format!(" ({:.0}%)", s * 100.0)).unwrap_or_default();
    let state = match &b.hold {
        Some(why) => tone(&format!("held: {why}"), Tone::Red),
        None => tone("ok", Tone::Green),
    };
    let fleet: Value = match b.fleet_budget {
        Some(cap) if b.fleet_cost_micros >= cap => {
            tone(&format!("{} of {}, over", usd(b.fleet_cost_micros), usd(cap)), Tone::Red).into()
        }
        Some(cap) => format!("{} of {}, ok", usd(b.fleet_cost_micros), usd(cap)).into(),
        None => format!("{}, no fleet budget", usd(b.fleet_cost_micros)).into(),
    };
    KeyValues::new(Some("model-budget"))
        .items([
            Item::new("daily_cost", Content::Status, cap),
            Item::new(
                "24 h, with children",
                Content::Status,
                format!("{}{share}", usd(b.cost_micros)),
            ),
            Item::new("budget_resume", Content::Ident, b.resume.as_str()),
            Item::new("State", Content::Status, state),
            Item::new("Fleet budget", Content::Prose, fleet),
        ])
        .render()
}

/// "Calls" (`model-calls`): the subject's own last calls, newest first; a
/// refused or failed one red. On a phone: time, step, status, out, cost.
fn calls(s: &Subject, calls: &[Call], now: Timestamp) -> Html {
    let href = who::base(s);
    let rows = calls.iter().map(|c| {
        let (status, bad) = match (&c.refused, c.status) {
            (Some(code), _) => (format!("refused {code}"), true),
            (None, Some(s)) => (s.to_string(), s >= 400),
            (None, None) => ("running".to_owned(), false),
        };
        let step = c.step_id.to_string();
        Row::new()
            .cell(when_html(c.started_at, now))
            .cell(link(&format!("{href}/events/{step}"), &step))
            .cell(c.model.as_str())
            .cell(c.upstream.as_deref().unwrap_or("-"))
            .cell(status)
            .cell(count(c.input_tokens))
            .cell(count(c.cache_read))
            .cell(count(c.cache_write))
            .cell(count(c.output_tokens))
            .cell(usd(c.cost_micros))
            .cell(c.duration_ms.map_or_else(|| "-".to_owned(), seconds))
            .state(bad.then_some(RowState::Bad))
    });
    let table = Table::new(Some("model-calls"))
        .col("Time", Content::Time)
        .col("Step", Content::Ident)
        .wide_col("Model", Content::Ident)
        .wide_col("Upstream", Content::Ident)
        .col("Status", Content::Status)
        .wide_col("In", Content::Num)
        .wide_col("Cache read", Content::Num)
        .wide_col("Cache write", Content::Num)
        .col("Out", Content::Num)
        .col("Cost", Content::Num)
        .wide_col("Duration", Content::Num)
        .empty("No calls.")
        .rows(rows);
    table.render().then(&Html::text("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_times_are_written_as_the_artboard_writes_them() {
        assert_eq!(
            [count(0), count(999), count(58_904), count(1_020_000)],
            ["0", "999", "58,904", "1,020,000"]
        );
        assert_eq!([seconds(4_130), seconds(90)], ["4.1s", "0.0s"]);
        assert_eq!(thinking(None), "none");
        let item =
            |p, d| KeyValues::new(None).items([running_item("Model", p, d)]).render().into_string();
        assert!(item(Some("a"), "a").contains("<dd class=\"id\">a</dd>\n</dl>"));
        assert!(item(Some("a"), "b").contains("<dd class=\"note amb\">next compaction: b</dd>"));
        assert!(
            item(None, "<b>")
                .contains("&lt;b&gt;</dd><dd class=\"note\">definition; no prefix yet</dd>")
        );
    }

    #[test]
    fn a_call_is_raised_in_the_shared_month_day_and_clock_form() {
        let s = Subject { agent: daffy_core::fleet::AgentName::parse("pm").unwrap(), child: None };
        let call = Call {
            started_at: Timestamp(86_407_000),
            step_id: daffy_core::Seq(7),
            model: "m".to_owned(),
            upstream: None,
            status: Some(200),
            refused: None,
            input_tokens: 1,
            cache_read: 0,
            cache_write: 0,
            output_tokens: 1,
            cost_micros: 0,
            duration_ms: None,
        };
        let html = calls(&s, &[call], Timestamp(86_500_000)).into_string();
        assert!(html.contains(when_html(Timestamp(86_407_000), Timestamp(0)).as_str()), "{html}");
        assert!(html.contains(">01-02 00:00:07<"), "{html}");
    }
}
