//! The key-value list (`fleetd/dashboard-design.md`, "Components"): the
//! fields of one thing in `dl.kv`, a `dt` label, a `dd` value with its
//! kind's class, and its notes (an owner spec, a default mark) small and
//! gray under the value in `dd.note`, never a third column; a value about
//! to change, its new value amber (`dd.note.amb`). Label and
//! value stand side by side when the label column (the widest label) is at
//! most 40% of the box and the value keeps 24ch, else the value goes under
//! its label; a label never breaks. A prose or code value shows
//! `dashboard.clamp_lines` lines (or as many × 100 bytes) before its
//! `show all` and size ("Clamp"): a list often stands in a side pane.
//! `daffy.css` decides from the box's
//! width and `data-label`, the widest label's length in steps
//! ([`label_step`]).

use std::fmt::Write as _;

use super::{Html, Kind, Value, empty, id_attr};
use crate::html::escape;

/// One field: its label, its value of one kind, its notes.
#[derive(Debug, Clone)]
pub(in super::super) struct Item {
    label: String,
    kind: Kind,
    value: Value,
    notes: Vec<Value>,
    changed: Option<Value>,
    wide: bool,
}

impl Item {
    pub fn new(label: &str, kind: Kind, value: impl Into<Value>) -> Self {
        Self {
            label: label.to_owned(),
            kind,
            value: value.into(),
            notes: Vec::new(),
            changed: None,
            wide: false,
        }
    }

    /// Hidden on a phone, label and value: a field the phone's summary
    /// leaves out.
    pub fn wide(mut self) -> Self {
        self.wide = true;
        self
    }

    /// A note under the value.
    pub fn note(mut self, note: impl Into<Value>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// The value that will replace this one (a saved version not loaded
    /// yet): amber, under the notes.
    pub fn changed(mut self, v: impl Into<Value>) -> Self {
        self.changed = Some(v.into());
        self
    }
}

/// A key-value list with the element id `id`, which a live patch targets.
pub(in super::super) struct KeyValues {
    id: Option<String>,
    items: Vec<Item>,
    empty: String,
}

impl KeyValues {
    pub fn new(id: Option<&str>) -> Self {
        Self { id: id.map(str::to_owned), items: Vec::new(), empty: "None.".into() }
    }

    pub fn items(mut self, items: impl IntoIterator<Item = Item>) -> Self {
        self.items.extend(items);
        self
    }

    /// The gray line in place of a list with no items (default `None.`).
    pub fn empty(mut self, text: &str) -> Self {
        text.clone_into(&mut self.empty);
        self
    }

    /// The list, or its gray line when it has no items.
    pub fn render(&self) -> Html {
        if self.items.is_empty() {
            return empty(self.id.as_deref(), &self.empty);
        }
        let widest = self.items.iter().map(|it| it.label.chars().count()).max().unwrap_or(0);
        let mut out = format!(
            "<dl class=\"kv\"{} data-label=\"{}\">\n",
            id_attr(self.id.as_deref()),
            label_step(widest)
        );
        for it in &self.items {
            let (dt, wide) = if it.wide { (" class=\"wide\"", " wide") } else { ("", "") };
            let _ = write!(
                out,
                "<dt{dt}>{}</dt><dd class=\"{}{wide}\">{}</dd>",
                escape(&it.label),
                it.kind.class(),
                it.value.item(it.kind)
            );
            for n in &it.notes {
                let _ = write!(out, "<dd class=\"note\">{}</dd>", n.render(Kind::Prose));
            }
            if let Some(c) = &it.changed {
                let _ = write!(out, "<dd class=\"note amb\">{}</dd>", c.item(Kind::Code));
            }
            out.push('\n');
        }
        out.push_str("</dl>\n");
        Html::trusted(out)
    }
}

/// The step of a widest label of `n` characters: `n` rounded up to one of
/// the widths `daffy.css` has a rule for; past 48, `long`, which has none:
/// its values are always under their labels.
fn label_step(n: usize) -> &'static str {
    match n {
        0..=8 => "8",
        9..=12 => "12",
        13..=16 => "16",
        17..=20 => "20",
        21..=24 => "24",
        25..=32 => "32",
        33..=40 => "40",
        41..=48 => "48",
        _ => "long",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_items_is_one_gray_line_with_the_lists_id() {
        assert_eq!(
            KeyValues::new(Some("fields")).empty("No definition loaded yet.").render().as_str(),
            "<p id=\"fields\" class=\"gray\">No definition loaded yet.</p>\n"
        );
    }

    #[test]
    fn each_item_is_a_label_a_value_of_its_kind_and_its_notes() {
        let kv = KeyValues::new(Some("fields")).items([
            Item::new("model.id", Kind::Code, "\"claude-<x>\"")
                .note("agentd/model.md")
                .changed("v2: \"m\""),
            Item::new("Running", Kind::Status, Html::trusted("<span class=\"grn\">ok</span>")),
            Item::new("Label <1>", Kind::Num, None::<&str>),
        ]);
        assert_eq!(
            kv.render().as_str(),
            "<dl class=\"kv\" id=\"fields\" data-label=\"12\">\n\
             <dt>model.id</dt><dd class=\"code\">&quot;claude-&lt;x&gt;&quot;</dd><dd class=\"note\">agentd/model.md</dd>\
             <dd class=\"note amb\">v2: &quot;m&quot;</dd>\n\
             <dt>Running</dt><dd class=\"st\"><span class=\"grn\">ok</span></dd>\n\
             <dt>Label &lt;1&gt;</dt><dd class=\"num\"><span class=\"gray\">-</span></dd>\n\
             </dl>\n"
        );
    }

    #[test]
    fn a_wide_item_is_hidden_on_a_phone_label_and_value() {
        let html = KeyValues::new(None).items([Item::new("VM", Kind::Ident, "a").wide()]).render();
        assert!(
            html.as_str().contains("<dt class=\"wide\">VM</dt><dd class=\"id wide\">a</dd>"),
            "{html}"
        );
    }

    #[test]
    fn the_widest_label_sets_the_step_and_past_48_characters_there_is_none() {
        let list = |labels: &[&str]| {
            let items = labels.iter().map(|l| Item::new(l, Kind::Num, "1"));
            KeyValues::new(None).items(items).render().into_string()
        };
        assert!(
            list(&["a", "tools.bash.max_timeout"])
                .starts_with("<dl class=\"kv\" data-label=\"24\">")
        );
        assert!(list(&["12345678"]).contains("data-label=\"8\""));
        assert!(list(&["123456789"]).contains("data-label=\"12\""));
        assert!(list(&[&"x".repeat(48)]).contains("data-label=\"48\""));
        assert!(list(&[&"x".repeat(49)]).contains("data-label=\"long\""));
    }

    #[test]
    fn a_code_value_clamps_at_clamp_lines_lines_or_as_many_hundred_bytes_not_a_code_blocks() {
        let lines = super::super::limits::current().clamp_lines;
        let render = |v: &str| {
            KeyValues::new(None)
                .items([Item::new("identity", Kind::Code, v)])
                .render()
                .into_string()
        };
        // Fewer lines and bytes than a code block's clamp, more than a list's.
        let tall = (0..=lines).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n");
        let (shown, all) = render(&tall)
            .split_once("<details class=\"more\">")
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .unwrap();
        assert!(
            shown.contains(&format!("l{}", lines - 1)) && !shown.contains(&format!("l{lines}\n")),
            "{shown}"
        );
        assert!(
            all.starts_with(&format!(
                "<summary>show all ({})</summary>",
                super::super::size(tall.len())
            )),
            "{all}"
        );
        let wide = "w ".repeat(lines * 50 + 1);
        let html = render(&wide);
        let (shown, all) = html.split_once("<details class=\"more\">").unwrap();
        assert!(shown.len() < lines * 100 + 100, "{shown}");
        assert!(all.contains(wide.trim_end()));
        assert!(!render("short").contains("details"));
    }

    #[test]
    fn a_9_kb_value_on_40_lines_is_clamped_and_show_all_holds_every_line() {
        let value =
            (0..40).map(|i| format!("line {i} {}\n", "v".repeat(220))).collect::<Vec<_>>().concat();
        assert!(value.len() > 9000);
        let html = KeyValues::new(None)
            .items([Item::new("tools.bash.max_timeout", Kind::Code, value.as_str())])
            .render();
        let (shown, all) = html.as_str().split_once("<details class=\"more\">").unwrap();
        assert!(!shown.contains("line 39"), "clamped");
        assert!(
            all.starts_with(&format!(
                "<summary>show all ({})</summary>",
                super::super::size(value.len())
            )),
            "{all}"
        );
        for i in 0..40 {
            assert!(all.contains(&format!("line {i} ")), "line {i}");
        }
    }
}
