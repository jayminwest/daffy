//! Form controls (`fleetd/dashboard-design.md`, "Components", forms): a
//! field, a hidden value, a checkbox, a button, a label, a picker's
//! choices and the message box. A page says what a control posts and how
//! it is labelled; the builder writes the element and escapes every value.
//! A control takes no class from a page: its look is its form's (a danger
//! button aside, which the builder names).

use std::fmt::{self, Write as _};

use super::Html;
use crate::html::escape;

/// An `<input>`: its attributes in a fixed order, each value escaped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::features::dashboard) struct Input {
    kind: &'static str,
    name: String,
    id: Option<String>,
    value: Option<String>,
    list: Option<String>,
    size: Option<u32>,
    placeholder: Option<String>,
    form: Option<String>,
    aria: Option<String>,
    required: bool,
    checked: bool,
}

impl Input {
    fn of(kind: &'static str, name: &str) -> Self {
        Self { kind, name: name.to_owned(), ..Self::default() }
    }

    /// A text field posted as `name`.
    pub fn text(name: &str) -> Self {
        Self::of("", name)
    }

    /// A search field posted as `name`.
    pub fn search(name: &str) -> Self {
        Self::of("search", name)
    }

    /// `value` posted as `name`, not shown.
    pub fn hidden(name: &str, value: impl fmt::Display) -> Self {
        Self::of("hidden", name).value(value)
    }

    /// A checkbox that posts `value` as `name` when it is checked.
    pub fn checkbox(name: &str, value: impl fmt::Display) -> Self {
        Self::of("checkbox", name).value(value)
    }

    /// The id a label (`for`) or a test finds it by.
    #[must_use]
    pub fn id(mut self, id: &str) -> Self {
        self.id = Some(id.to_owned());
        self
    }

    /// The value it holds.
    #[must_use]
    pub fn value(mut self, value: impl fmt::Display) -> Self {
        self.value = Some(value.to_string());
        self
    }

    /// The picker (`datalist`, [`picker`]) it offers.
    #[must_use]
    pub fn list(mut self, id: &str) -> Self {
        self.list = Some(id.to_owned());
        self
    }

    /// Its width in characters.
    #[must_use]
    pub fn size(mut self, chars: u32) -> Self {
        self.size = Some(chars);
        self
    }

    /// The gray text it shows while empty.
    #[must_use]
    pub fn placeholder(mut self, s: &str) -> Self {
        self.placeholder = Some(s.to_owned());
        self
    }

    /// The form it belongs to, when it stands outside it (a row's checkbox).
    #[must_use]
    pub fn form(mut self, id: &str) -> Self {
        self.form = Some(id.to_owned());
        self
    }

    /// Its name for a screen reader, when no label names it.
    #[must_use]
    pub fn aria_label(mut self, s: &str) -> Self {
        self.aria = Some(s.to_owned());
        self
    }

    /// Refused empty: the form does not post without it.
    #[must_use]
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// Checked when the form is first drawn.
    #[must_use]
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }

    pub fn html(&self) -> Html {
        let mut out = String::from("<input");
        if !self.kind.is_empty() {
            let _ = write!(out, " type=\"{}\"", self.kind);
        }
        attr(&mut out, "id", self.id.as_deref());
        attr(&mut out, "name", Some(&self.name));
        attr(&mut out, "value", self.value.as_deref());
        attr(&mut out, "list", self.list.as_deref());
        attr(&mut out, "size", self.size.map(|n| n.to_string()).as_deref());
        attr(&mut out, "placeholder", self.placeholder.as_deref());
        attr(&mut out, "form", self.form.as_deref());
        attr(&mut out, "aria-label", self.aria.as_deref());
        if self.required {
            out.push_str(" required");
        }
        if self.checked {
            out.push_str(" checked");
        }
        out.push('>');
        Html(out)
    }
}

impl From<Input> for Html {
    fn from(i: Input) -> Self {
        i.html()
    }
}

/// A `<button>`: it submits its form, or posts to `formaction`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::features::dashboard) struct Button {
    label: Html,
    submit: bool,
    danger: bool,
    op: Option<(String, String)>,
    formaction: Option<String>,
    title: Option<String>,
    usable: Usable,
}

/// Whether a button can be pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Usable {
    #[default]
    Yes,
    /// Shown but not usable.
    Disabled,
    /// Hidden and disabled: [`Button::no_default`].
    NoDefault,
}

impl Button {
    /// A button with the text `label`.
    pub fn new(label: &str) -> Self {
        Self { label: Html::text(label), ..Self::default() }
    }

    /// A hidden, disabled button: first in a form, it makes Enter in a
    /// text field submit nothing (HTML, "Implicit submission").
    pub fn no_default() -> Self {
        Self { usable: Usable::NoDefault, ..Self::default() }
    }

    /// Its text in bold: the form's main action (Save, Run).
    #[must_use]
    pub fn strong(mut self) -> Self {
        self.label = Html(format!("<b>{}</b>", self.label));
        self
    }

    /// Said to be a submit button (`type="submit"`).
    #[must_use]
    pub fn submit(mut self) -> Self {
        self.submit = true;
        self
    }

    /// An action that cannot be undone (kill, remove, revoke).
    #[must_use]
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    /// Posts `value` as `name` with the form: which of its buttons it was.
    #[must_use]
    pub fn op(mut self, name: &str, value: &str) -> Self {
        self.op = Some((name.to_owned(), value.to_owned()));
        self
    }

    /// Posts to `action` instead of its form's action.
    #[must_use]
    pub fn formaction(mut self, action: &str) -> Self {
        self.formaction = Some(action.to_owned());
        self
    }

    /// What it does, on hover.
    #[must_use]
    pub fn title(mut self, s: &str) -> Self {
        self.title = Some(s.to_owned());
        self
    }

    /// Shown but not usable.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.usable = if disabled { Usable::Disabled } else { Usable::Yes };
        self
    }

    pub fn html(&self) -> Html {
        let mut out = String::from("<button");
        if self.submit {
            out.push_str(" type=\"submit\"");
        }
        if self.danger {
            out.push_str(" class=\"danger\"");
        }
        if let Some((name, value)) = &self.op {
            attr(&mut out, "name", Some(name));
            attr(&mut out, "value", Some(value));
        }
        attr(&mut out, "formaction", self.formaction.as_deref());
        attr(&mut out, "title", self.title.as_deref());
        out.push_str(match self.usable {
            Usable::Yes => "",
            Usable::Disabled => " disabled",
            Usable::NoDefault => " hidden disabled",
        });
        let _ = write!(out, ">{}</button>", self.label);
        Html(out)
    }
}

impl From<Button> for Html {
    fn from(b: Button) -> Self {
        b.html()
    }
}

/// The checkbox in the head of a column of checkboxes that belong to
/// the form of id `id` (`data-all`): checked, it checks them all. Only the page's
/// script ("dash.js") makes it work, so it is `hidden` until the script
/// shows it; it posts nothing.
pub(in crate::features::dashboard) fn select_all(id: &str) -> Html {
    Html(format!(
        "<input type=\"checkbox\" data-all=\"{}\" aria-label=\"select all\" hidden>",
        escape(id)
    ))
}

/// ` name="value"`, the value escaped, or nothing.
fn attr(out: &mut String, name: &str, value: Option<&str>) {
    if let Some(v) = value {
        let _ = write!(out, " {name}=\"{}\"", escape(v));
    }
}

/// The label `text` of control `control` (its id), before it.
pub(in crate::features::dashboard) fn label_for(control: &str, text: &str) -> Html {
    Html(format!("<label for=\"{}\">{}</label>", escape(control), escape(text)))
}

/// The label `text` around its `control`.
pub(in crate::features::dashboard) fn labelled(text: &str, control: impl Into<Html>) -> Html {
    Html(format!("<label>{} {}</label>", escape(text), control.into()))
}

/// The choices a field offers (`datalist` `id`, named by
/// [`Input::list`]): each a value and what it is.
pub(in crate::features::dashboard) fn picker(
    id: &str,
    choices: impl IntoIterator<Item = (String, String)>,
) -> Html {
    let mut out = format!("<datalist id=\"{}\">", escape(id));
    for (value, text) in choices {
        let _ = write!(out, "<option value=\"{}\">{}</option>", escape(&value), escape(&text));
    }
    out.push_str("</datalist>");
    Html(out)
}

/// The message box: textarea `id` posted as `name`, `rows` high,
/// holding `text`; `disabled` when the form cannot post.
pub(in crate::features::dashboard) fn message(
    id: &str,
    name: &str,
    rows: u32,
    text: &str,
    disabled: bool,
) -> Html {
    Html(format!(
        "<textarea id=\"{}\" name=\"{}\" rows=\"{rows}\"{}>{}</textarea>",
        escape(id),
        escape(name),
        if disabled { " disabled" } else { "" },
        escape(text)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_input_writes_its_attributes_in_order_and_escapes_them() {
        let i = Input::text("reason").id("r-\"x").size(24).placeholder("a<b").required();
        assert_eq!(
            i.html().as_str(),
            "<input id=\"r-&quot;x\" name=\"reason\" size=\"24\" placeholder=\"a&lt;b\" required>"
        );
        assert_eq!(
            Input::hidden("back", "/?x=<1>").html().as_str(),
            "<input type=\"hidden\" name=\"back\" value=\"/?x=&lt;1&gt;\">"
        );
        assert_eq!(
            Input::checkbox("ids", 7).form("ack").aria_label("select alert 7").html().as_str(),
            "<input type=\"checkbox\" name=\"ids\" value=\"7\" form=\"ack\" aria-label=\"select alert 7\">"
        );
        assert_eq!(
            Input::search("q").value("x").list("picks").html().as_str(),
            "<input type=\"search\" name=\"q\" value=\"x\" list=\"picks\">"
        );
    }

    #[test]
    fn a_button_says_what_it_posts_and_escapes_its_text() {
        assert_eq!(Button::new("Kill <now>").html().as_str(), "<button>Kill &lt;now&gt;</button>");
        assert_eq!(Button::no_default().html().as_str(), "<button hidden disabled></button>");
        assert_eq!(
            Button::new("Remove").danger().formaction("/a?b&c").html().as_str(),
            "<button class=\"danger\" formaction=\"/a?b&amp;c\">Remove</button>"
        );
        assert_eq!(
            Button::new("Save as v2").strong().submit().title("t").html().as_str(),
            "<button type=\"submit\" title=\"t\"><b>Save as v2</b></button>"
        );
        assert_eq!(
            Button::new("Pause").op("op", "pause").disabled(true).html().as_str(),
            "<button name=\"op\" value=\"pause\" disabled>Pause</button>"
        );
    }

    #[test]
    fn labels_pickers_and_the_message_box_escape_their_text() {
        assert_eq!(
            label_for("a\"b", "Reason:").as_str(),
            "<label for=\"a&quot;b\">Reason:</label>"
        );
        assert_eq!(
            labelled("Comment", Input::text("comment").value("<x>")).as_str(),
            "<label>Comment <input name=\"comment\" value=\"&lt;x&gt;\"></label>"
        );
        assert_eq!(
            picker("picks", [("a.*".to_owned(), "every <tool>".to_owned())]).as_str(),
            "<datalist id=\"picks\"><option value=\"a.*\">every &lt;tool&gt;</option></datalist>"
        );
        assert_eq!(
            message("msg", "text", 4, "</textarea>", true).as_str(),
            "<textarea id=\"msg\" name=\"text\" rows=\"4\" disabled>&lt;/textarea&gt;</textarea>"
        );
    }
}
