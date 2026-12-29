//! How the dashboard shows an alert (`fleetd/dashboard.md`, "Alerts"):
//! its text a prose value ([`text`]), wherever an alert is shown.
//!
//! - Fleet page (`fleet_page`): [`open_table`], the open alerts folded
//!   by path and code ([`fold`]), newest first, with a descendant's budget
//!   alert folded into its ancestor's row (daffy-aaf7d5) and an Ack button
//!   each (`forms::ack_ids`); on a phone (`phone`) the codes' counts
//!   ([`by_code`]). While a fleet outage alert is open, each agent's
//!   `agent_down`, `replication_lag` and `channel_down` fold under it
//!   (daffy-3666cd).
//! - Alerts page (`lists`): its rows take [`agent_cell`] and [`cell_text`].
//!
//! Both tables write a row alike: red (`bad`) while open, its time as
//! `lists::when_html`, its code bold red, a URL in its text a link.
//! - Agent page (`agent`): [`boxes`], one compact box per open alert; a
//!   poisoned step's has "Clear poisoned step".

use std::cmp::Reverse;

use daffy_core::fleet::supervision::acks::Open;
use daffy_core::fleet::supervision::alerts::{FLEET_SILENT, FOLDED, OUTAGE};
use daffy_core::fleet::supervision::folding;
use daffy_core::fleet::supervision::poisoned::PoisonedStep;
use daffy_core::timefmt::{self, Zone};
use daffy_core::{Seq, Timestamp};

use super::forms;
use super::lists::when_html;
use super::ui::inline::{self, Tone, link};
use super::ui::table::{Row, RowState, Table};
use super::ui::{self, Html, Kind, linked, notice::Line};

/// An alert's text as HTML, a prose value: its line breaks kept, clamped
/// past `dashboard.clamp_lines` with the whole behind `details.more`; a
/// provider's JSON answer in it (`Body: [...]`) a JSON view; each URL in
/// it a link.
pub(super) fn text(t: &str) -> Html {
    linked(&Kind::Prose.render(t.trim()))
}

/// An alert's text in a table's Text cell: [`text`], clamped as a cell is.
pub(super) fn cell_text(t: &str) -> Html {
    linked(&Kind::Prose.cell(t.trim()))
}

/// An alert's code in a table: bold red while open, else gray.
pub(super) fn code_cell(code: &str, open: bool) -> Html {
    inline::tone(code, if open { Tone::RedBold } else { Tone::Gray })
}

/// The open alerts of one path (an agent or a child) with one code, and a
/// descendant path's budget alert of that code folded in (daffy-aaf7d5):
/// one row of the Fleet page's table.
pub(super) struct Fold<'a> {
    /// The newest alert of the path itself: its time, its text and its
    /// row's id.
    pub newest: &'a Open,
    /// Every one folded in, the path's own first: what its Ack
    /// acknowledges, and the alerts folded under it (its `folded`) too.
    pub seqs: Vec<Seq>,
    /// How many have this agent and code; the alerts folded under it are
    /// counted in `folded`, not here.
    pub count: usize,
    /// The agent alerts folded under it, by code and count, the most first
    /// (daffy-3666cd).
    pub folded: Vec<(&'a str, usize)>,
}

impl<'a> Fold<'a> {
    /// One alert's fold.
    fn of(o: &'a Open) -> Self {
        Self { newest: o, seqs: vec![o.seq], count: 1, folded: Vec::new() }
    }

    /// How many alerts are folded under it.
    #[must_use]
    pub fn folded_count(&self) -> usize {
        self.folded.iter().map(|(_, n)| n).sum()
    }
}

/// `open` folded by path and code, the newest fold first; a descendant
/// path's budget alert folds into its ancestor's fold of the same code
/// ([`merge`]; daffy-aaf7d5), and while a fleet outage alert is open, each
/// agent's `agent_down`, `replication_lag` and `channel_down` fold under it
/// ([`under_outage`]; daffy-3666cd).
pub(super) fn fold(open: &[Open]) -> Vec<Fold<'_>> {
    let mut by: Vec<&Open> = open.iter().collect();
    by.sort_by_key(|o| Reverse((o.ts, o.seq)));
    let mut folds: Vec<Fold<'_>> = Vec::new();
    for o in by {
        let same =
            |f: &&mut Fold<'_>| f.newest.agent == o.agent && f.newest.alert.code == o.alert.code;
        match folds.iter_mut().find(same) {
            Some(f) => f.seqs.push(o.seq),
            None => folds.push(Fold::of(o)),
        }
    }
    let mut folds = merge(folds);
    for f in &mut folds {
        f.count = f.seqs.len();
    }
    under_outage(folds)
}

/// One fold per path and code in `folds`, with each descendant path's
/// budget alert folded into the topmost ancestor's fold of the same code:
/// one cap shows as one row, its Agent the ancestor's (daffy-aaf7d5).
fn merge(folds: Vec<Fold<'_>>) -> Vec<Fold<'_>> {
    let roots: Vec<usize> = {
        let keys: Vec<(&str, &str)> = folds
            .iter()
            .map(|f| (f.newest.agent.as_deref().unwrap_or_default(), f.newest.alert.code.as_str()))
            .collect();
        (0..keys.len()).map(|i| root(&keys, i)).collect()
    };
    let mut out: Vec<Fold<'_>> = Vec::new();
    let mut at: Vec<Option<usize>> = vec![None; folds.len()];
    let mut waiting: Vec<Vec<Seq>> = vec![Vec::new(); folds.len()];
    for (i, mut group) in folds.into_iter().enumerate() {
        let target = roots[i];
        if target != i {
            match at[target] {
                Some(seen) => out[seen].seqs.extend(group.seqs),
                None => waiting[target].extend(group.seqs),
            }
            continue;
        }
        at[i] = Some(out.len());
        group.seqs.append(&mut waiting[i]);
        out.push(group);
    }
    out
}

/// The fold of `keys` that the `i`th one belongs to: the topmost ancestor's
/// fold of the same budget code, or its own.
fn root(keys: &[(&str, &str)], i: usize) -> usize {
    let (path, code) = keys[i];
    if !folding::folds(code) {
        return i;
    }
    let has = |ancestor: &str| keys.contains(&(ancestor, code));
    folding::topmost(path, has)
        .and_then(|ancestor| keys.iter().position(|entry| *entry == (ancestor, code)))
        .unwrap_or(i)
}

/// Folds each agent's outage codes under an open fleet outage alert: one
/// row for one outage, its Ack acknowledging them all (daffy-3666cd).
fn under_outage<'a>(mut folds: Vec<Fold<'a>>) -> Vec<Fold<'a>> {
    let Some(at) = folds.iter().position(is_outage) else { return folds };
    let mut gone = vec![false; folds.len()];
    let (mut seqs, mut beneath) = (Vec::new(), Vec::new());
    for (i, f) in folds.iter().enumerate() {
        let code = f.newest.alert.code.as_str();
        if i == at || f.newest.agent.is_none() || !FOLDED.contains(&code) {
            continue;
        }
        gone[i] = true;
        seqs.extend(f.seqs.iter().copied());
        match beneath.iter_mut().find(|(c, _)| *c == code) {
            Some((_, n)) => *n += f.count,
            None => beneath.push((code, f.count)),
        }
    }
    if beneath.is_empty() {
        return folds;
    }
    beneath.sort_by_key(|(_, n)| Reverse(*n));
    let fleet = &mut folds[at];
    fleet.seqs.extend(seqs);
    fleet.seqs.sort_by_key(|s| Reverse(*s));
    fleet.folded = beneath;
    folds.into_iter().zip(gone).filter(|(_, gone)| !gone).map(|(f, _)| f).collect()
}

/// The codes of `open` with how many of each are open, the most first
/// (then the first raised).
pub(super) fn by_code(open: &[Open]) -> Vec<(&str, usize)> {
    let mut by: Vec<(&str, usize)> = Vec::new();
    for o in open {
        match by.iter_mut().find(|(c, _)| *c == o.alert.code) {
            Some((_, n)) => *n += 1,
            None => by.push((&o.alert.code, 1)),
        }
    }
    by.sort_by_key(|(_, n)| Reverse(*n));
    by
}

/// Whether `f` is an open fleet outage alert: `exe_api_down`, or
/// `fleet_silent` (daffy-3666cd).
fn is_outage(f: &Fold<'_>) -> bool {
    f.newest.agent.is_none()
        && (f.newest.alert.code == OUTAGE || f.newest.alert.code == FLEET_SILENT)
}

/// `16 folded: agent_down ×4, replication_lag ×8, channel_down ×4.` under a
/// fleet outage alert's text.
fn folded_note(f: &Fold<'_>) -> String {
    let codes: Vec<String> = f
        .folded
        .iter()
        .map(|(code, n)| if *n > 1 { format!("{code} \u{d7}{n}") } else { (*code).to_owned() })
        .collect();
    format!("{} folded: {}.", f.folded_count(), codes.join(", "))
}

/// The agent an alert is about, linked to its page; `fleet` for none. A
/// child's path (`pm/verifier`, daffy-8771) links to the child's page.
pub(super) fn agent_cell(agent: Option<&str>) -> Html {
    agent.map_or_else(|| Html::text("fleet"), |a| link(&alert_href(a), a))
}

/// The page of an alert's agent: `/agents/<a>`, or
/// `/agents/<a>/children/<c>` for a child's path `<a>/<c>`.
fn alert_href(agent: &str) -> String {
    match agent.split_once('/') {
        Some((root, child)) => format!("/agents/{root}/children/{child}"),
        None => format!("/agents/{agent}"),
    }
}

/// `2h ago`, with the time as its title: when an agent page's box was raised.
fn raised(ts: Timestamp, now: Timestamp) -> Html {
    inline::titled(&timefmt::relative(ts, now), &timefmt::absolute(ts, &Zone::utc()))
}

/// The Fleet page's open alerts (`open-alerts`), folded ([`fold`]),
/// newest first: a table of Raised (the newest's), Agent, Code (`×3` for
/// three, `+16` for sixteen folded under it), Text (the newest's) and an
/// Ack button for them all that comes `back`; `None.` with none. A
/// read-only operator has no Ack column (`fleetd/auth.md`, "Writes").
pub(super) fn open_table(open: &[Open], now: Timestamp, back: &str) -> Html {
    let rows = fold(open).into_iter().map(|f| {
        let o = f.newest;
        let more = f.folded_count();
        let mut code = code_cell(&o.alert.code, true);
        if f.count > 1 {
            code.push(&inline::tone(&format!(" \u{d7}{}", f.count), Tone::Gray));
        }
        let mut text = cell_text(&o.alert.text);
        if more > 0 {
            code.push(&inline::tone(&format!(" +{more}"), Tone::Gray));
            text.push(&inline::tone(&format!(" {}", folded_note(&f)), Tone::Gray));
        }
        Row::new()
            .id(format!("alert-{}", o.seq))
            .state(Some(RowState::Bad))
            .cell(when_html(o.ts, now))
            .cell(agent_cell(o.agent.as_deref()))
            .cell(code)
            .cell(text)
            .cell(forms::ack_ids(&f.seqs, back))
    });
    let mut table = Table::new(Some("open-alerts"))
        .col("Raised", Kind::Time)
        .col("Agent", Kind::Ident)
        .col("Code", Kind::Ident)
        .col("Text", Kind::Prose);
    if ui::limits::writes() {
        table = table.col("Ack", Kind::Status);
    }
    table.rows(rows).render()
}

/// The agent page's open alerts (`alert-boxes`), each in a compact box:
/// code, text, when raised. The box of a `poisoned` step's alert
/// (`poisoned`: each step with its alert's replica seq) shows the step's
/// tool, attempts and last error, links to its `step_started` event (its
/// seq is the step id) and has the clear.
pub(super) fn boxes(
    agent: &str,
    open: &[Open],
    poisoned: &[PoisonedStep],
    now: Timestamp,
    back: &str,
) -> String {
    let mut out = Html::default();
    for o in open {
        let own = o.agent.as_deref() == Some(agent);
        let step = poisoned.iter().find(|p| own && o.alert.seq == Some(p.alert));
        let mut line = Line::new()
            .lead(&o.alert.code)
            .text(" ")
            .markup(&text(&o.alert.text))
            .text(" ")
            .gray(&Line::new().text("Raised ").markup(&raised(o.ts, now)).text("."));
        if let Some(p) = step {
            let error = p.last_error.as_deref().unwrap_or("none recorded");
            line = line
                .small(
                    &Line::new()
                        .text(&format!("{}: attempts {}, last error: {error}", p.tool, p.attempts)),
                )
                .bar(
                    &Line::new()
                        .link(&format!("/agents/{agent}/events/{}", p.step), "View step")
                        .markup(&forms::clear_poisoned(agent, p.step, back)),
                );
        }
        out.push(&ui::notice::alert(Some(&format!("alert-{}", o.seq)), &line));
    }
    ui::block::section(Some("alert-boxes"), ui::block::Show::All, &out).into_string()
}

#[cfg(test)]
mod tests {
    use daffy_core::Seq;
    use daffy_core::fleet::Alert;

    use super::*;

    fn open(seq: u64, agent: Option<&str>, code: &str, text: &str, alert: Option<u64>) -> Open {
        Open {
            seq: Seq(seq),
            ts: Timestamp(0),
            actor: "fleetd".into(),
            agent: agent.map(str::to_owned),
            alert: Alert { code: code.into(), text: text.into(), seq: alert.map(Seq) },
        }
    }

    #[test]
    fn a_text_keeps_its_lines_is_clamped_and_its_json_is_a_json_view() {
        assert_eq!(text(" disk <full>\nsee df ").as_str(), "disk &lt;full&gt;\nsee df");
        let long = (0..20).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let t = text(&long).into_string();
        assert!(t.starts_with("line 0\n") && t.contains("<details class=\"more\">"), "{t}");
        assert!(t.contains("line 19</details>"), "the whole is behind details: {t}");
        let t = text("upstream 529. Body: {\"error\": \"<overloaded>\"}").into_string();
        assert!(t.starts_with("upstream 529. Body:<div class=\"json\">"), "{t}");
        assert!(t.contains("&quot;&lt;overloaded&gt;&quot;"), "{t}");
    }

    #[test]
    fn the_open_table_has_a_row_per_alert_with_its_ack() {
        assert_eq!(
            open_table(&[], Timestamp(0), "/").into_string(),
            "<p id=\"open-alerts\" class=\"gray\">None.</p>\n"
        );
        let now = Timestamp(7_200_000);
        let t = open_table(&[open(5, Some("pm"), "budget", "over", None)], now, "/").into_string();
        let row = "<tr id=\"alert-5\" class=\"bad\"><td class=\"time\"><span title=\"1970-01-01 00:00 +00:00\">01-01 00:00:00</span>\
                   </td><td class=\"id\"><a href=\"/agents/pm\">pm</a></td><td class=\"id\"><span class=\"redb\">budget</span></td>\
                   <td class=\"prose\">over</td><td class=\"st\"><form class=\"action\" method=\"post\" \
                   action=\"/alerts/ack\"><input type=\"hidden\" name=\"ids\" value=\"5\">";
        assert!(
            t.starts_with("<div class=\"tbox\"><table class=\"g full\" id=\"open-alerts\">")
                && t.contains(row),
            "{t}"
        );
        let t = open_table(&[open(6, None, "disk_low", "full", None)], now, "/").into_string();
        assert!(t.contains("<td class=\"id\">fleet</td>"), "{t}");
        // daffy-8771: a child's alert links to the child's page.
        let t = open_table(&[open(7, Some("pm/lead/sub-3"), "budget", "over", None)], now, "/")
            .into_string();
        let cell = "<a href=\"/agents/pm/children/lead/sub-3\">pm/lead/sub-3</a>";
        assert!(t.contains(cell), "{t}");
    }

    #[test]
    fn repeats_of_a_code_from_one_agent_fold_into_one_row_newest_first() {
        let at = |seq, ts, agent, code: &str, text: &str| Open {
            ts: Timestamp(ts),
            ..open(seq, agent, code, text, None)
        };
        let alerts = [
            at(1, 1_000, Some("pm"), "budget", "first"),
            at(2, 2_000, None, "disk_low", "see https://grafana.example.com/d/1."),
            at(3, 3_000, Some("pm"), "budget", "third"),
            at(4, 4_000, Some("ci"), "budget", "other agent"),
            at(5, 5_000, Some("pm"), "budget", "newest"),
        ];
        let folds = fold(&alerts);
        let shape: Vec<(u64, Vec<u64>)> = folds
            .iter()
            .map(|f| (f.newest.seq.get(), f.seqs.iter().map(|s| s.get()).collect()))
            .collect();
        assert_eq!(shape, [(5, vec![5, 3, 1]), (4, vec![4]), (2, vec![2])]);
        assert_eq!(by_code(&alerts), [("budget", 4), ("disk_low", 1)]);
        let t = open_table(&alerts, Timestamp(6_000), "/").into_string();
        assert_eq!(t.matches("<tr id=").count(), 3, "{t}");
        let pm = "<tr id=\"alert-5\" class=\"bad\">";
        assert!(
            t.find(pm) < t.find("id=\"alert-4\"")
                && t.find("id=\"alert-4\"") < t.find("id=\"alert-2\"")
        );
        assert!(
            t.contains(
                "<span class=\"redb\">budget</span><span class=\"gray\"> \u{d7}3</span></td>\
                        <td class=\"prose\">newest</td>"
            ),
            "{t}"
        );
        assert!(t.contains(">Ack 3</button>") && t.contains("name=\"ids\" value=\"1\""), "{t}");
        let link =
            "see <a href=\"https://grafana.example.com/d/1\">https://grafana.example.com/d/1</a>.";
        assert!(t.contains(link), "a URL is a link: {t}");
    }

    #[test]
    fn a_descendants_budget_alert_folds_into_its_ancestors_fold() {
        let at = |seq, ts, agent, code: &str, text: &str| Open {
            ts: Timestamp(ts),
            ..open(seq, agent, code, text, None)
        };
        let alerts = [
            at(1, 1_000, Some("pm"), "budget", "the agent cap"),
            at(2, 3_000, Some("pm/lead"), "budget", "the subagent cap"),
            at(3, 5_000, Some("pm/lead/sub-7"), "budget", "the grandchild cap"),
            at(4, 6_000, Some("pm/lead"), "channel_down", "its own alert"),
            at(5, 7_000, Some("pm-2"), "budget", "another agent"),
        ];
        let folds = fold(&alerts);
        let shape: Vec<(u64, Vec<u64>)> = folds
            .iter()
            .map(|f| (f.newest.seq.get(), f.seqs.iter().map(|s| s.get()).collect()))
            .collect();
        assert_eq!(shape, [(5, vec![5]), (4, vec![4]), (1, vec![1, 3, 2])]);
        let t = open_table(&alerts, Timestamp(8_000), "/").into_string();
        assert_eq!(t.matches("<tr id=").count(), 3, "one row per cap: {t}");
        let cap = "<a href=\"/agents/pm\">pm</a></td><td class=\"id\">\
                   <span class=\"redb\">budget</span><span class=\"gray\"> \u{d7}3</span>";
        assert!(t.contains(cap), "the agent's row holds both children: {t}");
        assert!(t.contains(">Ack 3</button>") && !t.contains("sub-7"), "{t}");
        assert!(t.contains("<a href=\"/agents/pm-2\">pm-2</a>"), "not a child of pm: {t}");
        assert!(t.contains("the agent cap") && !t.contains("the subagent cap"), "{t}");
    }

    #[test]
    fn a_descendants_alert_folds_into_an_ancestors_newer_fold() {
        let at = |seq, ts, agent, code: &str, text: &str| Open {
            ts: Timestamp(ts),
            ..open(seq, agent, code, text, None)
        };
        let alerts = [
            at(1, 1_000, Some("pm/lead"), "budget", "the child cap"),
            at(2, 2_000, Some("pm"), "budget", "the agent cap"),
        ];
        let folds = fold(&alerts);
        let shape: Vec<(u64, Vec<u64>)> = folds
            .iter()
            .map(|f| (f.newest.seq.get(), f.seqs.iter().map(|s| s.get()).collect()))
            .collect();
        assert_eq!(shape, [(2, vec![2, 1])], "the ancestor's fold, wherever it sorts");
    }

    #[test]
    fn a_poisoned_steps_box_has_its_clear() {
        let alerts =
            [open(5, Some("pm"), "poisoned", "step 9", Some(12)), open(6, None, "x", "y", None)];
        let step = |last_error: Option<&str>| PoisonedStep {
            step: Seq(9),
            alert: Seq(12),
            tool: "<bash>".into(),
            attempts: 3,
            last_error: last_error.map(str::to_owned),
        };
        let b = boxes("pm", &alerts, &[step(Some("signal 9"))], Timestamp(60_000), "/agents/pm");
        let first = b.lines().nth(1).unwrap();
        assert!(
            first.starts_with("<div id=\"alert-5\" class=\"box alert\" role=\"alert\">"),
            "{first}"
        );
        assert!(first.contains("<b class=\"red\">poisoned</b> step 9 "), "{first}");
        let bar = ">1m ago</span>.</span>\
                   <div class=\"small\">&lt;bash&gt;: attempts 3, last error: signal 9</div>\
                   <div class=\"bar\"><a href=\"/agents/pm/events/9\">View step</a><form";
        assert!(first.contains(bar), "{first}");
        assert!(first.contains("action=\"/agents/pm/poisoned/9/clear\""), "{first}");
        assert!(!b.lines().nth(2).unwrap().contains("/clear"), "{b}");
        let b = boxes("pm", &alerts, &[step(None)], Timestamp(60_000), "/agents/pm");
        assert!(b.contains("attempts 3, last error: none recorded</div>"), "{b}");
        // A child's alert with the same replica seq is not the agent's step.
        let child = [open(8, Some("pm/lead"), "poisoned", "x", Some(12))];
        let b = boxes("pm", &child, &[step(None)], Timestamp(60_000), "/agents/pm");
        assert!(b.contains("id=\"alert-8\"") && !b.contains("/clear"), "{b}");
    }

    /// The audit's group A: one exe.dev outage, one `exe_api_down`, and an
    /// `agent_down`, a `replication_lag` and a `channel_down` per agent.
    fn outage() -> Vec<Open> {
        let at = |seq, ts, agent: Option<&str>, code: &str, text: &str| Open {
            ts: Timestamp(ts),
            ..open(seq, agent, code, text, None)
        };
        vec![
            at(1, 1_000, None, "exe_api_down", "fleetd cannot reach daffy-exe-api"),
            at(2, 2_000, Some("pm"), "agent_down", "ssh pm systemctl status agentd"),
            at(3, 3_000, Some("ci"), "replication_lag", "no contact with fleetd"),
            at(4, 4_000, Some("ci"), "channel_down", "channel slack is down"),
            at(5, 5_000, Some("pm"), "budget", "over"),
        ]
    }

    #[test]
    fn a_fleet_outage_alert_folds_its_agents_own_under_it() {
        let alerts = outage();
        let folds = fold(&alerts);
        let shape: Vec<(u64, usize, usize)> =
            folds.iter().map(|f| (f.newest.seq.get(), f.count, f.folded_count())).collect();
        assert_eq!(shape, [(5, 1, 0), (1, 1, 3)], "the budget stays its own row");
        let fleet = &folds[1];
        assert_eq!(fleet.seqs.len(), 4, "its Ack acknowledges the folded rows too");
        let note = folded_note(fleet);
        assert!(note.starts_with("3 folded: "), "{note}");
        for code in ["agent_down", "replication_lag", "channel_down"] {
            assert!(note.contains(code), "{note}");
        }
        let t = open_table(&alerts, Timestamp(6_000), "/").into_string();
        assert_eq!(t.matches("<tr id=").count(), 2, "{t}");
        assert!(t.contains(" +3</span>"), "{t}");
        assert!(t.contains(">Ack 4</button>"), "{t}");
        assert!(!t.contains("systemctl status agentd"), "the wrong step is folded: {t}");
    }

    #[test]
    fn without_a_fleet_outage_alert_each_agents_alert_keeps_its_row() {
        let alerts: Vec<Open> = outage().into_iter().filter(|o| o.seq != Seq(1)).collect();
        let folds = fold(&alerts);
        assert_eq!(folds.len(), 4);
        assert!(folds.iter().all(|f| f.folded.is_empty()));
        let t = open_table(&alerts, Timestamp(6_000), "/").into_string();
        assert_eq!(t.matches("<tr id=").count(), 4, "{t}");
        assert!(t.contains("systemctl status agentd"), "{t}");
    }
}
