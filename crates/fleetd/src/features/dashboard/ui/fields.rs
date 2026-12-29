//! Forms (`fleetd/dashboard-design.md`, "Components"): a form and its
//! look (an action in a cell, a form bar), a bar of controls, a
//! hint label, a fieldset (a group of actions under its legend), the
//! editor (the textarea a definition or a procedure's source is edited
//! in) and the draft form around it, one for both. Each holds the
//! builders' markup only: its controls come from `control`, its text
//! from [`Line`]. A form that posts is empty for a read-only operator
//! (`fleetd/auth.md`, "Writes"); the draft is then its text alone, read
//! only.

use super::control::{Button, Input, labelled};
use super::inline::{Tone, tone_id};
use super::notice::Line;
use super::{Html, id_attr};
use crate::html::escape;

/// The rows the editor shows.
const EDITOR_ROWS: u32 = 34;

/// How a form stands among the blocks around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::dashboard) enum Form {
    /// A block of its own.
    Plain,
    /// One button in a line or a cell (`form.action`).
    Action,
    /// Its controls in a row that wraps between them (`form.bar`).
    Bar,
    /// A block shown only on a phone.
    Narrow,
}

impl Form {
    fn class(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Action => "action",
            Self::Bar => "bar",
            Self::Narrow => "narrow",
        }
    }
}

/// A form that posts to `action`, with the id `id`, around `body`. A
/// read-only operator's page has no action form (`fleetd/auth.md`,
/// "Writes"): this is empty for one.
pub(in crate::features::dashboard) fn post(
    id: Option<&str>,
    look: Form,
    action: &str,
    body: &Html,
) -> Html {
    if !super::limits::writes() {
        return Html::default();
    }
    form(id, look, "post", action, body)
}

/// A form that gets `action` (a search).
pub(in crate::features::dashboard) fn get(
    id: Option<&str>,
    look: Form,
    action: &str,
    body: &Html,
) -> Html {
    form(id, look, "get", action, body)
}

fn form(id: Option<&str>, look: Form, method: &str, action: &str, body: &Html) -> Html {
    let class = match look.class() {
        "" => String::new(),
        c => format!(" class=\"{c}\""),
    };
    Html(format!(
        "<form{}{class} method=\"{method}\" action=\"{}\">{body}</form>",
        id_attr(id),
        escape(action)
    ))
}

/// A bar of controls that wraps between them (`div.bar`).
pub(in crate::features::dashboard) fn bar(id: Option<&str>, body: &Html) -> Html {
    Html(format!("<div{} class=\"bar\">{body}</div>", id_attr(id)))
}

/// The label of control `control` as a hint over it: small and gray.
pub(in crate::features::dashboard) fn hint_label(control: &str, line: &Line) -> Html {
    Html(format!(
        "<label for=\"{}\" class=\"small gray\">{}</label>",
        escape(control),
        Html::from(line.clone())
    ))
}

/// A fieldset with the id `id`: the legend `legend` (escaped here), then
/// `body`.
pub(in crate::features::dashboard) fn fieldset(
    id: Option<&str>,
    legend: &str,
    body: &Html,
) -> Html {
    Html(format!("<fieldset{}><legend>{}</legend>{body}</fieldset>\n", id_attr(id), escape(legend)))
}

/// The editor: textarea `id` posted as `name`, holding `text` (escaped
/// here), as wide as its form, monospace, with no spelling check. The
/// newline after `<textarea>` is not part of its value: a text that starts
/// with a blank line keeps it.
pub(in crate::features::dashboard) fn editor(id: &str, name: &str, text: &str) -> Html {
    Html(format!(
        "<textarea id=\"{}\" class=\"editor\" name=\"{}\" rows=\"{EDITOR_ROWS}\" spellcheck=\"false\">\n{}</textarea>\n",
        escape(id),
        escape(name),
        escape(text)
    ))
}

/// A draft of a versioned text (an agent's definition, a procedure's
/// source) for [`draft`].
pub(in crate::features::dashboard) struct Draft<'a> {
    /// The editor's id: its textarea, which posts as `text`, and the hint
    /// label over it.
    pub editor: &'a str,
    /// What the hint over the editor says.
    pub hint: Line,
    pub text: &'a str,
    pub comment: &'a str,
    /// The version the draft was made from, posted back as `base`.
    pub base: u64,
    /// The version a save adds.
    pub next: u64,
    /// Where Save and Validate post.
    pub save: &'a str,
    pub validate: &'a str,
    pub valid: Validated,
}

/// What Validate found about a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::dashboard) enum Validated {
    /// Not validated, or refused (the refusal is a notice of its own).
    Not,
    /// Valid: a save adds this version.
    Adds(u64),
    /// Valid and equal to the latest version: a save adds none.
    Same,
}

impl From<Option<u64>> for Validated {
    /// What Validate passed with: the version a save adds, `None` when it
    /// adds none.
    fn from(adds: Option<u64>) -> Self {
        adds.map_or(Self::Same, Self::Adds)
    }
}

/// The draft form (`form#editor`): the hint, the editor, then a bar of the
/// comment, Validate, Save as the next version and what Validate found. A
/// read-only operator's page shows the text in a textarea they cannot edit,
/// with no form (`fleetd/auth.md`, "Writes"): see [`read_only_draft`].
pub(in crate::features::dashboard) fn draft(d: &Draft<'_>) -> Html {
    if !super::limits::writes() {
        return read_only_draft(d);
    }
    let nl = Html::text("\n");
    let valid = match d.valid {
        Validated::Adds(n) => format!("Valid. A save adds v{n}."),
        Validated::Same => {
            "Valid, and equal to the latest version. A save adds no version.".to_owned()
        }
        Validated::Not => String::new(),
    };
    let valid = if valid.is_empty() {
        Html::default()
    } else {
        tone_id("valid", &valid, Tone::Green).then(&nl)
    };
    let save = Button::new(&format!("Save as v{}", d.next)).strong().submit();
    let controls: Html = [
        nl.clone(),
        labelled("Comment", Input::text("comment").value(d.comment).size(48)),
        nl.clone(),
        Button::new("Validate").submit().formaction(d.validate).html(),
        nl.clone(),
        save.html(),
        nl.clone(),
        valid,
    ]
    .into_iter()
    .collect();
    let body: Html = [
        nl.clone(),
        hint_label(d.editor, &d.hint),
        nl.clone(),
        Input::hidden("base", d.base).html(),
        nl.clone(),
        editor(d.editor, "text", d.text),
        bar(None, &controls),
        nl,
    ]
    .into_iter()
    .collect();
    post(Some("editor"), Form::Plain, d.save, &body)
}

/// The draft as a read-only operator sees it: the text in a textarea they
/// cannot edit, and no Save, Validate or comment (`fleetd/auth.md`,
/// "Writes").
fn read_only_draft(d: &Draft<'_>) -> Html {
    let nl = Html::text("\n");
    let hint = hint_label(d.editor, &Line::new().text("Read only: there is no save."));
    [nl.clone(), hint, nl.clone(), editor_read_only(d.editor, d.text), nl].into_iter().collect()
}

/// The editor `id` with `text`, read only: no `name`, so no form takes it.
fn editor_read_only(id: &str, text: &str) -> Html {
    Html(format!(
        "<textarea id=\"{}\" class=\"editor\" rows=\"{EDITOR_ROWS}\" readonly spellcheck=\"false\">\n{}</textarea>\n",
        escape(id),
        escape(text)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fieldset_escapes_its_legend_and_keeps_its_body() {
        let form = post(None, Form::Plain, "/a", &Html::default());
        let html = fieldset(Some("controls-a\"b"), "Control <now>", &form).into_string();
        assert_eq!(
            html,
            "<fieldset id=\"controls-a&quot;b\"><legend>Control &lt;now&gt;</legend>\
             <form method=\"post\" action=\"/a\"></form></fieldset>\n"
        );
        assert!(
            fieldset(None, "x", &Html::default())
                .as_str()
                .starts_with("<fieldset><legend>x</legend>")
        );
    }

    #[test]
    fn a_form_has_its_look_and_escapes_its_action() {
        assert_eq!(
            post(Some("bulk"), Form::Bar, "/a?b&c", &Html::text("x")).as_str(),
            "<form id=\"bulk\" class=\"bar\" method=\"post\" action=\"/a?b&amp;c\">x</form>"
        );
        assert_eq!(
            get(None, Form::Plain, "/tools", &Html::default()).as_str(),
            "<form method=\"get\" action=\"/tools\"></form>"
        );
        assert_eq!(bar(None, &Html::text("<x>")).as_str(), "<div class=\"bar\">&lt;x&gt;</div>");
        assert_eq!(
            hint_label("msg", &Line::new().text("a").code("b")).as_str(),
            "<label for=\"msg\" class=\"small gray\">a<code>b</code></label>"
        );
    }

    #[test]
    fn the_editor_escapes_its_text_and_keeps_a_leading_blank_line() {
        let html = editor("toml", "text", "\n[a]\nb = \"</textarea>\"").into_string();
        assert_eq!(
            html,
            "<textarea id=\"toml\" class=\"editor\" name=\"text\" rows=\"34\" spellcheck=\"false\">\n\
             \n[a]\nb = &quot;&lt;/textarea&gt;&quot;</textarea>\n"
        );
    }

    #[test]
    fn a_draft_posts_its_text_and_base_and_says_what_validate_found() {
        let mut d = Draft {
            editor: "toml",
            hint: Line::new().text("Checked."),
            text: "a <b>",
            comment: "c&d",
            base: 3,
            next: 5,
            save: "/agents/pm/definition",
            validate: "/agents/pm/definition/validate",
            valid: Validated::Not,
        };
        let html = draft(&d).into_string();
        assert!(
            html.starts_with(
                "<form id=\"editor\" method=\"post\" action=\"/agents/pm/definition\">"
            )
        );
        assert!(
            html.contains("<label for=\"toml\" class=\"small gray\">Checked.</label>"),
            "{html}"
        );
        assert!(html.contains("name=\"base\" value=\"3\""), "{html}");
        assert!(html.contains(">\na &lt;b&gt;</textarea>"), "{html}");
        assert!(html.contains("value=\"c&amp;d\""), "{html}");
        assert!(html.contains("formaction=\"/agents/pm/definition/validate\""), "{html}");
        assert!(html.contains("Save as v5"), "{html}");
        assert!(!html.contains("id=\"valid\""), "{html}");
        d.valid = Validated::Adds(5);
        assert!(draft(&d).as_str().contains("Valid. A save adds v5."));
        d.valid = Validated::Same;
        assert!(draft(&d).as_str().contains("A save adds no version."));
    }

    #[tokio::test]
    async fn a_read_only_operator_reads_the_draft_and_gets_no_form() {
        use crate::features::dashboard::ui::limits::{Limits, scope};

        let d = Draft {
            editor: "toml",
            hint: Line::new().text("Checked on Save."),
            text: "name = \"pm\"",
            comment: "c",
            base: 3,
            next: 4,
            save: "/agents/pm/definition",
            validate: "/agents/pm/definition/validate",
            valid: Validated::Not,
        };
        let html =
            scope(Limits::default().read_only(true), async { draft(&d).into_string() }).await;
        assert!(!html.contains("<form"), "{html}");
        assert!(!html.contains("<button") && !html.contains("name=\"text\""), "{html}");
        assert!(!html.contains("Save as") && !html.contains("Validate"), "{html}");
        assert!(html.contains("Read only: there is no save."), "{html}");
        assert!(
            html.contains(
                "<textarea id=\"toml\" class=\"editor\" rows=\"34\" readonly \
                 spellcheck=\"false\">\nname = &quot;pm&quot;</textarea>\n"
            ),
            "{html}"
        );
        // A post from a page that is not read-only still has its form.
        assert!(post(None, Form::Plain, "/a", &Html::default()).as_str().contains("<form"));
    }
}
