//! The forms of the dashboard's actions (`fleetd/dashboard.md`,
//! "Actions"): plain HTML forms that post with no script. A page puts the
//! forms of its actions in its `<main>`; `actions` serves the posts. Each
//! form carries `back`, the path of the page it is on: a success answers
//! 303 to it.
//!
//! - Fleet page (`fleet_page`): [`kill_switch`], [`budget`], [`bulk`]
//!   with a [`bulk_box`] in each agent's row, and [`ack_ids`] in each
//!   open alert's row (`alerts`).
//! - Agent page (`agent`): [`agent_controls`] (one form, a button per
//!   action), and [`clear_poisoned`] in
//!   the alert box of a poisoned step.
//! - Alerts page (`lists`): [`ack`] with an [`ack_box`] and an
//!   [`ack_ids`] in each open alert's row.
//! - Tools page (`tools`): [`backend_buttons`] in each backend's row and
//!   [`add_backend`]; the agent's tools page: [`revoke`] in each granted
//!   row and [`grant`].
//!
//! Each is pure: the page reads the state its forms show.

use daffy_core::Seq;
use daffy_core::units::Usd;

use super::ui::Html;
use super::ui::control::{Button, Input, label_for, picker};
use super::ui::fields::{self, Form};
use super::ui::limits;
use super::ui::notice::{Line, Look, para, phrase};

/// The id of the bulk form: each agent's checkbox names it.
const BULK: &str = "bulk";
/// The id of the acknowledge form: each alert's checkbox names it.
const ACK: &str = "ack";

/// Whether the operator may write (`fleetd/auth.md`, "Writes"): a
/// read-only operator's page has none of these forms, checkboxes or write
/// buttons.
fn writes() -> bool {
    limits::writes()
}

/// One form: `controls`, the hidden `back`, and a button.
fn form(id: Option<&str>, action: &str, back: &str, controls: &Html, button: &str) -> Html {
    let body = controls.clone().then(&hidden_back(back)).then(&Button::new(button).html());
    fields::post(id, Form::Action, action, &body)
}

/// The hidden `back` of a form.
fn hidden_back(back: &str) -> Html {
    Input::hidden("back", back).html()
}

/// One form in a row (`.bar`): `controls` and `buttons` around the
/// hidden `back`.
fn bar(id: Option<&str>, action: &str, back: &str, controls: &Html, buttons: &Html) -> Html {
    let body = controls.clone().then(&hidden_back(back)).then(buttons);
    fields::post(id, Form::Bar, action, &body)
}

/// A text field `name` with a label as its placeholder; `required` when
/// the action refuses it empty.
fn text(name: &str, label: &str, required: bool) -> Html {
    let field = Input::text(name).placeholder(label).aria_label(label);
    if required { field.required() } else { field }.html()
}

/// A labelled field: `label`, then `input` with the id `id`.
fn field(id: &str, label: &str, input: Input) -> Html {
    label_for(id, label).then(&input.id(id).html())
}

/// `/agents/<a>/<what>`: `agent` escaped as one path segment is the name
/// itself, which [`daffy_core::fleet::AgentName`] keeps to `a-z 0-9 -`.
fn agent_path(agent: &str, what: &str) -> String {
    format!("/agents/{agent}/{what}")
}

/// The kill switch: off gives the form that turns it on (a reason is
/// required), on gives the one that turns it off.
pub(super) fn kill_switch(on: bool, back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    if on {
        let off = Button::new("Kill switch off").html();
        bar(None, "/fleet/unkill", back, &Html::default(), &off)
    } else {
        let reason = field("kill-reason", "Reason:", Input::text("reason").size(28).required());
        bar(None, "/fleet/kill", back, &reason, &Button::new("Kill switch on").danger().html())
    }
}

/// The fleet budget: USD, or `off`.
pub(super) fn budget(current: Option<Usd>, back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let now = current.map_or_else(|| "off".to_owned(), |u| u.to_string());
    let usd = field("fleet-usd", "USD or off:", Input::text("usd").value(now).size(8));
    bar(None, "/fleet/budget", back, &usd, &Button::new("Set fleet budget").html())
}

/// What an agent's controls show: from `holds`, `stops` and the replica.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct AgentState {
    pub held: bool,
    pub stopped: bool,
    /// The replica's pause projection.
    pub paused: bool,
}

/// One agent's controls: one Control fieldset, one form with one reason
/// for all of its buttons, each of which posts to its own action
/// (`formaction`): pause or resume, hold or release, compact, kill or
/// start. Enter in the reason submits nothing: the form's default button
/// is [`Button::no_default`], not Pause or Resume.
pub(super) fn agent_controls(agent: &str, s: AgentState, back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let mut buttons: Vec<(&str, &str)> = Vec::new();
    buttons.push(if s.paused { ("resume", "Resume") } else { ("pause", "Pause") });
    buttons.push(if s.held { ("release", "Release") } else { ("hold", "Hold") });
    if !s.paused {
        buttons.push(("compact", "Compact now"));
    }
    buttons.push(if s.stopped { ("start", "Start agent") } else { ("stop", "Kill agent") });
    let first = agent_path(agent, buttons[0].0);
    let reason = field(&format!("reason-{agent}"), "Reason:", Input::text("reason").size(24));
    let mut row = Button::no_default().html();
    for (what, label) in buttons {
        let button = Button::new(label).formaction(&agent_path(agent, what));
        row.push(&if what == "stop" { button.danger() } else { button }.html());
    }
    let body = fields::bar(None, &reason).then(&hidden_back(back)).then(&fields::bar(None, &row));
    let hint = Line::new().text(
        "Pause stops at the next step boundary. Hold also refuses model calls at fleetd. \
         Kill stops agentd and needs a reason; the log stays.",
    );
    let hint = para(None, Look::Hint, &hint);
    let out = fields::post(None, Form::Plain, &first, &body).then(&hint.trim_end());
    fields::fieldset(Some(&format!("controls-{agent}")), "Control", &out)
}

/// "Clear poisoned step" for step `step` of `agent`.
pub(super) fn clear_poisoned(agent: &str, step: Seq, back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let action = agent_path(agent, &format!("poisoned/{step}/clear"));
    form(None, &action, back, &Html::default(), &format!("Clear poisoned step {step}"))
}

/// The acknowledge form: a note, and the button. Each alert's
/// [`ack_box`] belongs to it.
pub(super) fn ack(back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    form(Some(ACK), "/alerts/ack", back, &text("note", "note", false), "Acknowledge")
}

/// The bar under the Alerts page's table: the acknowledge form for the
/// alerts selected.
pub(super) fn ack_bar(back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let lead = phrase(None, Look::Plain, &Line::new().text("With selected:"));
    fields::bar(None, &lead.then(&ack(back)))
}

/// "Ack" for the alerts `ids` (one row: an alert, or the repeats of one
/// code folded on the Fleet page), with no note: `Ack 3` for three.
pub(super) fn ack_ids(ids: &[Seq], back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let mut hidden = Html::default();
    for id in ids {
        hidden.push(&Input::hidden("ids", id).html());
    }
    let label = if ids.len() > 1 { format!("Ack {}", ids.len()) } else { "Ack".to_owned() };
    form(None, "/alerts/ack", back, &hidden, &label)
}

/// The checkbox of alert row `seq`, for [`ack`].
pub(super) fn ack_box(seq: Seq) -> Html {
    if !writes() {
        return Html::default();
    }
    Input::checkbox("ids", seq).form(ACK).aria_label(&format!("select alert {seq}")).html()
}

/// The bulk form: a button per op and a reason. Each agent's
/// [`bulk_box`] belongs to it. Enter in the reason submits nothing: the
/// form's default button (its first) is [`Button::no_default`], not Pause.
pub(super) fn bulk(back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let mut controls = phrase(None, Look::Plain, &Line::new().text("With selected:"));
    controls.push(&Button::no_default().html());
    for (op, label) in
        [("pause", "Pause"), ("resume", "Resume"), ("hold", "Hold"), ("release", "Release")]
    {
        controls.push(&Button::new(label).op("op", op).html());
    }
    controls.push(&field("bulk-reason", "Reason:", Input::text("reason").size(24)));
    bar(Some(BULK), "/fleet/bulk", back, &controls, &Html::default())
}

/// The checkbox of `agent`, for [`bulk`].
pub(super) fn bulk_box(agent: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    Input::checkbox("agents", agent).form(BULK).aria_label(&format!("select {agent}")).html()
}

/// The add-backend form: a name and a URL, and what to make first.
pub(super) fn add_backend(back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let controls = field("backend-name", "Name:", Input::text("name").size(12).required())
        .then(&field("backend-url", "URL:", Input::text("url").size(36).required()));
    let hint = Line::new().text(
        "Make the http-proxy integration with the credential first, with the exe.dev CLI, \
         and attach it to the fleet VM; its URL is https://<name>.int.exe.xyz/...",
    );
    let add = Button::new("Add backend").html();
    bar(Some("add-backend"), "/tools/backends", back, &controls, &add)
        .then(&Html::text("\n"))
        .then(&para(None, Look::Hint, &hint))
}

/// Refresh and Remove of backend `name`: one form, a button each.
pub(super) fn backend_buttons(name: &str, back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let mut buttons = Button::new("Refresh").html();
    // The built-in backend cannot be removed (`fleetd/fleet-tools.md`).
    if name != daffy_core::fleet::gateway::builtin::NAME {
        let remove = format!("/tools/backends/{name}/remove");
        buttons.push(&Button::new("Remove").danger().formaction(&remove).html());
    }
    bar(None, &format!("/tools/backends/{name}/refresh"), back, &Html::default(), &buttons)
}

/// The grant form of `agent`: a pattern, with `picks` (each a pattern
/// and what it grants) as its picker.
pub(super) fn grant(
    agent: &str,
    picks: impl IntoIterator<Item = (String, String)>,
    back: &str,
) -> Html {
    if !writes() {
        return Html::default();
    }
    let pattern = Input::text("pattern")
        .list("picks")
        .size(32)
        .placeholder("backend.tool or backend.*")
        .required();
    let controls = field("grant-pattern", "Pattern:", pattern).then(&picker("picks", picks));
    let action = agent_path(agent, "tools/grant");
    bar(Some("grant-form"), &action, back, &controls, &Button::new("Grant").html())
}

/// Revoke of `pattern` from `agent`; the reason is required.
pub(super) fn revoke(agent: &str, pattern: &str, back: &str) -> Html {
    if !writes() {
        return Html::default();
    }
    let controls = Input::hidden("pattern", pattern).html().then(&text("reason", "reason", true));
    let action = agent_path(agent, "tools/revoke");
    bar(None, &action, back, &controls, &Button::new("Revoke").danger().html())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every form of this module, for an operator who may write.
    fn every_form() -> Vec<Html> {
        vec![
            kill_switch(false, "/"),
            kill_switch(true, "/"),
            budget(None, "/"),
            agent_controls("pm", AgentState::default(), "/agents/pm"),
            clear_poisoned("pm", Seq(42), "/agents/pm"),
            ack("/alerts"),
            ack_bar("/alerts"),
            ack_ids(&[Seq(7)], "/alerts"),
            ack_box(Seq(7)),
            bulk("/"),
            bulk_box("pm"),
            add_backend("/tools"),
            backend_buttons("github", "/tools"),
            grant("pm", [("github.*".to_owned(), "every tool".to_owned())], "/agents/pm/tools"),
            revoke("pm", "github.bash", "/agents/pm/tools"),
        ]
    }

    #[tokio::test]
    async fn a_read_only_operator_gets_none_of_the_forms_or_checkboxes() {
        use crate::features::dashboard::ui::limits::{Limits, scope};

        let read_only = scope(Limits::default().read_only(true), async { every_form() }).await;
        for html in read_only {
            assert!(html.is_empty(), "{html}");
        }
        // An operator who may write gets them all, unchanged.
        for html in every_form() {
            assert!(!html.is_empty(), "{html}");
        }
    }

    #[test]
    fn each_form_posts_to_its_action_with_its_way_back() {
        let k = kill_switch(false, "/?x=<1>").into_string();
        assert!(k.contains("action=\"/fleet/kill\""), "{k}");
        assert!(k.contains("name=\"reason\"") && k.contains(" required>"), "{k}");
        assert!(k.contains("name=\"back\" value=\"/?x=&lt;1&gt;\""), "{k}");
        assert!(kill_switch(true, "/").into_string().contains("action=\"/fleet/unkill\""));
        let b = budget(Some(Usd::parse("12.5").unwrap()), "/").into_string();
        assert!(b.contains("value=\"12.50\""), "{b}");
        assert!(budget(None, "/").into_string().contains("value=\"off\""));
    }

    #[test]
    fn an_agents_controls_follow_its_state() {
        let c = agent_controls("pm", AgentState::default(), "/agents/pm?q=<x>").into_string();
        // One form, one reason, its way back, and a button per action.
        assert_eq!(c.matches("<form").count(), 1, "{c}");
        assert_eq!(c.matches("name=\"reason\"").count(), 1, "{c}");
        assert!(c.contains(
            "<legend>Control</legend><form method=\"post\" action=\"/agents/pm/pause\">"
        ));
        assert!(c.contains("name=\"back\" value=\"/agents/pm?q=&lt;x&gt;\""), "{c}");
        let buttons: Vec<&str> =
            c.split("<button").skip(1).map(|b| &b[..b.find('>').unwrap()]).collect();
        // Enter in the reason clicks the first button: a disabled one, so no action.
        assert_eq!(
            buttons,
            [
                " hidden disabled",
                " formaction=\"/agents/pm/pause\"",
                " formaction=\"/agents/pm/hold\"",
                " formaction=\"/agents/pm/compact\"",
                " class=\"danger\" formaction=\"/agents/pm/stop\"",
            ]
        );
        let all = AgentState { held: true, stopped: true, paused: true };
        let c = agent_controls("pm", all, "/agents/pm").into_string();
        for part in ["/agents/pm/resume", "/agents/pm/release", "/agents/pm/start"] {
            assert!(c.contains(&format!("formaction=\"{part}\"")), "{part}: {c}");
        }
        assert!(!c.contains("/compact"), "no compact while paused: {c}");
    }

    #[test]
    fn the_checkboxes_belong_to_their_form() {
        let p = clear_poisoned("pm", Seq(42), "/agents/pm").into_string();
        assert!(p.contains("action=\"/agents/pm/poisoned/42/clear\"") && p.contains("step 42"));
        assert!(ack("/alerts").as_str().contains("id=\"ack\""));
        assert!(ack_box(Seq(7)).as_str().contains("name=\"ids\" value=\"7\" form=\"ack\""));
        let one = ack_ids(&[Seq(7)], "/").into_string();
        assert!(
            one.contains("action=\"/alerts/ack\"") && one.contains("name=\"ids\" value=\"7\">")
        );
        assert!(one.contains(">Ack</button>"), "{one}");
        let three = ack_ids(&[Seq(7), Seq(5), Seq(2)], "/").into_string();
        assert_eq!(three.matches("name=\"ids\"").count(), 3, "{three}");
        assert!(three.contains("value=\"2\"><input type=\"hidden\" name=\"back\""), "{three}");
        assert!(three.contains(">Ack 3</button>"), "{three}");
        let b = bulk("/").into_string();
        assert!(b.starts_with("<form id=\"bulk\" class=\"bar\""), "{b}");
        assert!(b.contains("<button name=\"op\" value=\"release\">Release</button>"), "{b}");
        let first = b.find("<button").unwrap();
        assert!(b[first..].starts_with("<button hidden disabled>"), "Enter clicks no op: {b}");
        assert!(bulk_box("pm").as_str().contains("name=\"agents\" value=\"pm\" form=\"bulk\""));
    }

    #[test]
    fn the_tools_forms_post_to_their_actions() {
        let a = add_backend("/tools").into_string();
        assert!(a.contains("action=\"/tools/backends\"") && a.contains("name=\"url\""), "{a}");
        assert!(a.contains("http-proxy integration"), "{a}");
        let b = backend_buttons("github", "/tools?q=x").into_string();
        assert!(b.contains("action=\"/tools/backends/github/refresh\""), "{b}");
        assert!(b.contains("formaction=\"/tools/backends/github/remove\""), "{b}");
        let picks = [("github.*".to_owned(), "every <tool>".to_owned())];
        let g = grant("pm", picks, "/agents/pm/tools").into_string();
        assert!(g.contains("action=\"/agents/pm/tools/grant\"") && g.contains("list=\"picks\""));
        assert!(
            g.contains("<datalist id=\"picks\"><option value=\"github.*\">every &lt;tool&gt;</option></datalist>"),
            "{g}"
        );
        let r = revoke("pm", "github.<x>", "/agents/pm/tools").into_string();
        assert!(r.contains("action=\"/agents/pm/tools/revoke\""), "{r}");
        assert!(r.contains("name=\"pattern\" value=\"github.&lt;x&gt;\""), "{r}");
        assert!(r.contains("name=\"reason\"") && r.contains(" required>"), "{r}");
    }
}
