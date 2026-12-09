//! The filter bar (`fleetd/dashboard-design.md`, "Components"): a choice
//! among many values in a `GET` form. One checkbox a group of values in
//! the row, its `title` the values; the text field and the button; then
//! `details` with every value under its group, open while one is checked.
//! The row wraps between groups.

use std::fmt::Write as _;

use super::Html;
use crate::html::escape;

/// One group of values: its query value and title, whether its checkbox
/// is checked, and its values with theirs.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct Group<'a> {
    pub value: &'a str,
    pub title: &'a str,
    pub on: bool,
    pub values: Vec<(&'a str, bool)>,
}

/// A filter bar: `groups` checkboxes named `group_key`, single values
/// named `value_key` behind `details` whose summary is `values_label`,
/// and the text field `q` holding `text`. `note` is one gray line after
/// the button; `follow` adds the place of dash.js's "Stop following".
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct Bar<'a> {
    pub action: &'a str,
    pub group_key: &'a str,
    pub value_key: &'a str,
    pub values_label: &'a str,
    pub groups: Vec<Group<'a>>,
    pub text: &'a str,
    pub note: &'a str,
    pub follow: bool,
}

fn checkbox(out: &mut String, key: &str, value: &str, label: &str, on: bool, title: &str) {
    let on = if on { " checked" } else { "" };
    let title =
        if title.is_empty() { String::new() } else { format!(" title=\"{}\"", escape(title)) };
    let _ = write!(
        out,
        "<label{title}><input type=\"checkbox\" name=\"{}\" value=\"{}\"{on}> {}</label>",
        escape(key),
        escape(value),
        escape(label)
    );
}

/// The bar as a form.
pub(in crate::features::dashboard) fn bar(b: &Bar<'_>) -> Html {
    let mut out =
        format!("<form class=\"filters\" method=\"get\" action=\"{}\">", escape(b.action));
    for g in &b.groups {
        let names: Vec<&str> = g.values.iter().map(|(v, _)| *v).collect();
        checkbox(&mut out, b.group_key, g.value, g.title, g.on, &names.join(", "));
    }
    let _ = write!(
        out,
        "<label for=\"q\">Find:</label><input id=\"q\" type=\"search\" name=\"q\" value=\"{}\" size=\"22\">\
         <button>Search</button>",
        escape(b.text)
    );
    if b.follow {
        out.push_str("<span data-follow-button></span>");
    }
    if !b.note.is_empty() {
        let _ = write!(out, "<span class=\"gray\">{}</span>", escape(b.note));
    }
    let open = b.groups.iter().flat_map(|g| &g.values).any(|(_, on)| *on);
    let _ = write!(
        out,
        "<details{}><summary>{}</summary>",
        if open { " open" } else { "" },
        escape(b.values_label)
    );
    for g in &b.groups {
        let _ = write!(out, "<div><b>{}</b>", escape(g.title));
        for (v, on) in &g.values {
            checkbox(&mut out, b.value_key, v, v, *on, "");
        }
        out.push_str("</div>");
    }
    out.push_str("</details></form>\n");
    Html(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar_of(groups: Vec<Group<'static>>) -> String {
        let b = Bar {
            action: "/agents/pm/log",
            group_key: "group",
            value_key: "kind",
            values_label: "single kinds",
            groups,
            text: "a \"b\"",
            note: "Newest first.",
            follow: true,
        };
        bar(&b).into_string()
    }

    #[test]
    fn a_group_is_one_checkbox_titled_by_its_values_and_every_value_is_under_details() {
        let html = bar_of(vec![
            Group {
                value: "steps",
                title: "Steps",
                on: true,
                values: vec![("step_started", false), ("step_completed", false)],
            },
            Group {
                value: "gateway",
                title: "Gateway",
                on: false,
                values: vec![("gateway_call_started", false)],
            },
        ]);
        assert!(
            html.starts_with("<form class=\"filters\" method=\"get\" action=\"/agents/pm/log\">"),
            "{html}"
        );
        assert!(html.contains(
            "<label title=\"step_started, step_completed\"><input type=\"checkbox\" name=\"group\" value=\"steps\" checked> Steps</label>\
             <label title=\"gateway_call_started\"><input type=\"checkbox\" name=\"group\" value=\"gateway\"> Gateway</label>\
             <label for=\"q\">"
        ), "{html}");
        assert!(html.contains("value=\"a &quot;b&quot;\""), "{html}");
        assert!(
            html.contains(
                "<span data-follow-button></span><span class=\"gray\">Newest first.</span>"
            ),
            "{html}"
        );
        // No single value checked: closed.
        assert!(
            html.contains("<details><summary>single kinds</summary><div><b>Steps</b><label>"),
            "{html}"
        );
        assert_eq!(html.matches("name=\"kind\"").count(), 3, "{html}");
        // The groups come before the text field, the single values after the button.
        let (row, rest) = html.split_once("<button>").unwrap();
        assert!(!row.contains("name=\"kind\"") && rest.contains("name=\"kind\""), "{html}");
    }

    #[test]
    fn a_checked_single_value_opens_the_details() {
        let html = bar_of(vec![Group {
            value: "trigger",
            title: "Trigger",
            on: false,
            values: vec![("inbox_received", true), ("timer_set", false)],
        }]);
        assert!(html.contains("<details open><summary>"), "{html}");
        assert!(
            html.contains("name=\"kind\" value=\"inbox_received\" checked> inbox_received"),
            "{html}"
        );
        assert!(html.contains("name=\"kind\" value=\"timer_set\"> timer_set"), "{html}");
    }
}
