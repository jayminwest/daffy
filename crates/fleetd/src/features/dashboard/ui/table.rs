//! The data table (`fleetd/dashboard-design.md`, "Components"): rows of
//! one sort in `div.tbox > table.g`, each column of one [`Kind`], whose
//! class is on its `th` and each of its `td`s. Columns of identifiers,
//! numbers, times and statuses keep their width; prose and code share the
//! rest. A `wide` column is hidden on a phone. More than three rows are
//! striped. No rows: one gray line, not an empty grid. A `stack` table's
//! rows are blocks on a phone: the short cells one after another, then
//! the prose or code on its own line, a row's button at the end of the
//! first of those lines; no heads row: each cell after the first says its
//! column's head; for rows whose cells cannot share a phone's width (an
//! action beside a long name and a text).

use std::fmt::Write as _;

use super::{Html, Kind, Value, empty, id_attr};

/// A row's state: its background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum RowState {
    /// Failed, lost, needs the operator: red.
    Bad,
    /// Paused, stale, near a limit: amber.
    Warn,
}

/// One row: a value a column, in the columns' order.
#[derive(Debug, Clone, Default)]
pub(in super::super) struct Row {
    id: Option<String>,
    state: Option<RowState>,
    cells: Vec<Value>,
}

impl Row {
    pub fn new() -> Self {
        Self::default()
    }

    /// The row's element id, which a live patch targets (`tool-<name>`).
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn state(mut self, state: Option<RowState>) -> Self {
        self.state = state;
        self
    }

    /// The next column's value.
    pub fn cell(mut self, v: impl Into<Value>) -> Self {
        self.cells.push(v.into());
        self
    }
}

struct Col {
    head: Html,
    /// The head as plain text, which a stacked row's cell says (`data-head`);
    /// empty when the head is a control.
    label: String,
    kind: Kind,
    wide: bool,
}

/// A data table: `Table::new(Some("tools-recent")).col("Tool", Kind::Ident)
/// .rows([Row::new().cell("bash")]).render()`.
pub(in super::super) struct Table {
    id: Option<String>,
    cols: Vec<Col>,
    rows: Vec<Row>,
    empty: String,
    stack: bool,
}

impl Table {
    /// A table with the element id `id`, which a live patch targets.
    pub fn new(id: Option<&str>) -> Self {
        Self {
            id: id.map(str::to_owned),
            cols: Vec::new(),
            rows: Vec::new(),
            empty: "None.".into(),
            stack: false,
        }
    }

    /// A column: its head (none: `""`) and the kind of its values.
    pub fn col(mut self, head: &str, kind: Kind) -> Self {
        self.cols.push(Col { head: Html::text(head), label: head.to_owned(), kind, wide: false });
        self
    }

    /// A column hidden on a phone.
    pub fn wide_col(mut self, head: &str, kind: Kind) -> Self {
        self.cols.push(Col { head: Html::text(head), label: head.to_owned(), kind, wide: true });
        self
    }

    /// A column of the rows' checkboxes of the form of id `id` (`Input::form`),
    /// its head a checkbox that selects them all (`control::select_all`).
    pub fn select_col(mut self, id: &str) -> Self {
        let head = super::control::select_all(id);
        self.cols.push(Col { head, label: String::new(), kind: Kind::Status, wide: false });
        self
    }

    /// On a phone, each row a block: its short cells one after another,
    /// wrapping between cells, then its prose and code cells each on a line
    /// of its own, the row's button at the end of the first; no heads.
    pub fn stack(mut self) -> Self {
        self.stack = true;
        self
    }

    /// The gray line in place of a table with no rows (default `None.`).
    pub fn empty(mut self, text: &str) -> Self {
        text.clone_into(&mut self.empty);
        self
    }

    pub fn rows(mut self, rows: impl IntoIterator<Item = Row>) -> Self {
        self.rows.extend(rows);
        self
    }

    /// The table, or its gray line when it has no rows. A row with fewer
    /// values than columns ends in empty cells; values past the columns are
    /// left out.
    pub fn render(&self) -> Html {
        if self.rows.is_empty() {
            return empty(self.id.as_deref(), &self.empty);
        }
        let zebra = if self.rows.len() > 3 { " zebra" } else { "" };
        let stack = if self.stack { " stack" } else { "" };
        let mut out = format!(
            "<div class=\"tbox\"><table class=\"g full{zebra}{stack}\"{}>",
            id_attr(self.id.as_deref())
        );
        if self.cols.iter().any(|c| !c.head.is_empty()) {
            out.push_str("<thead><tr>");
            for c in &self.cols {
                let _ = write!(out, "<th{}>{}</th>", class(c), c.head);
            }
            out.push_str("</tr></thead>");
        }
        out.push_str("<tbody>\n");
        for row in &self.rows {
            let state = match row.state {
                Some(RowState::Bad) => " class=\"bad\"",
                Some(RowState::Warn) => " class=\"warn\"",
                None => "",
            };
            let _ = write!(out, "<tr{}{state}>", id_attr(row.id.as_deref()));
            for (i, c) in self.cols.iter().enumerate() {
                let v = row.cells.get(i).map(|v| v.cell(c.kind)).unwrap_or_default();
                let head = self.head(i, c);
                let _ = write!(out, "<td{}{head}>{v}</td>", class(c));
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</tbody></table></div>\n");
        Html::trusted(out)
    }
}

impl Table {
    /// In a stacked table a cell after the row's first says its column's
    /// head (`data-head`), which a phone shows before the value: the
    /// heads row is hidden there.
    fn head(&self, i: usize, c: &Col) -> String {
        if !self.stack || i == 0 || c.label.is_empty() {
            return String::new();
        }
        format!(" data-head=\"{}\"", crate::html::escape(&c.label))
    }
}

/// A column's class attribute: its kind's class, then `wide`.
fn class(c: &Col) -> String {
    let wide = if c.wide { " wide" } else { "" };
    format!(" class=\"{}{wide}\"", c.kind.class())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Table {
        Table::new(Some("tools-enabled")).col("Tool", Kind::Ident).col("About", Kind::Prose)
    }

    #[test]
    fn no_rows_is_one_gray_line_with_the_tables_id() {
        assert_eq!(
            tools().empty("No built-in tools.").render().as_str(),
            "<p id=\"tools-enabled\" class=\"gray\">No built-in tools.</p>\n"
        );
        assert_eq!(Table::new(None).render().as_str(), "<p class=\"gray\">None.</p>\n");
    }

    #[test]
    fn each_cell_has_its_columns_kind_and_the_text_is_escaped() {
        let t = tools().wide_col("", Kind::Code).rows([
            Row::new()
                .id("tool-bash")
                .cell("bash")
                .cell("Run <cmd>")
                .cell(Html::trusted("<a href=\"/x\">x</a>")),
            Row::new().state(Some(RowState::Bad)).cell("spawn_subsession").cell(None::<&str>),
        ]);
        assert_eq!(
            t.render().as_str(),
            "<div class=\"tbox\"><table class=\"g full\" id=\"tools-enabled\"><thead><tr>\
             <th class=\"id\">Tool</th><th class=\"prose\">About</th><th class=\"code wide\"></th>\
             </tr></thead><tbody>\n\
             <tr id=\"tool-bash\"><td class=\"id\">bash</td><td class=\"prose\">Run &lt;cmd&gt;</td>\
             <td class=\"code wide\"><a href=\"/x\">x</a></td></tr>\n\
             <tr class=\"bad\"><td class=\"id\">spawn_subsession</td>\
             <td class=\"prose\"><span class=\"gray\">-</span></td><td class=\"code wide\"></td></tr>\n\
             </tbody></table></div>\n"
        );
    }

    #[test]
    fn more_than_three_rows_are_striped_and_a_table_with_no_heads_has_no_thead() {
        let t = Table::new(None)
            .col("", Kind::Num)
            .rows((0..4).map(|i| Row::new().cell(i.to_string())));
        let html = t.render().into_string();
        assert!(
            html.starts_with("<div class=\"tbox\"><table class=\"g full zebra\"><tbody>"),
            "{html}"
        );
        assert_eq!(html.matches("<td class=\"num\">").count(), 4);
        let t = Table::new(None)
            .col("", Kind::Num)
            .rows((0..3).map(|i| Row::new().state(Some(RowState::Warn)).cell(i.to_string())));
        let html = t.render().into_string();
        assert!(html.contains("class=\"g full\""), "{html}");
        assert!(html.contains("<tr class=\"warn\"><td class=\"num\">2</td></tr>"), "{html}");
    }

    #[test]
    fn a_select_column_heads_its_checkboxes_with_one_that_selects_them_all() {
        let html = Table::new(None)
            .select_col("bulk")
            .col("Agent", Kind::Ident)
            .rows([Row::new().cell(Html::text("x")).cell("pm")])
            .render()
            .into_string();
        assert!(
            html.contains(
                "<thead><tr><th class=\"st\"><input type=\"checkbox\" data-all=\"bulk\" \
                 aria-label=\"select all\" hidden></th><th class=\"id\">Agent</th></tr></thead>"
            ),
            "{html}"
        );
    }

    #[test]
    fn a_stacked_table_says_so_and_a_form_cell_is_put_in_as_it_is() {
        let button = super::super::control::Button::new("Ack");
        let form = super::super::fields::post(
            None,
            super::super::fields::Form::Action,
            "/x",
            &button.html(),
        );
        let html = tools()
            .stack()
            .col("", Kind::Status)
            .rows([Row::new().cell("bash").cell("Run it").cell(Value::from(form.clone()))])
            .render()
            .into_string();
        assert!(html.starts_with("<div class=\"tbox\"><table class=\"g full stack\""), "{html}");
        assert!(html.contains(&format!("<td class=\"st\">{form}</td>")), "{html}");
        assert!(
            html.contains("<td class=\"id\">bash</td>"),
            "the first cell names the row: {html}"
        );
        assert!(html.contains("<td class=\"prose\" data-head=\"About\">Run it</td>"), "{html}");
    }

    #[test]
    fn a_long_prose_cell_is_clamped_and_a_long_identifier_cut() {
        let body = "x\n".repeat(30);
        let name = "n".repeat(60);
        let html = tools()
            .rows([Row::new().cell(name.as_str()).cell(body.as_str())])
            .render()
            .into_string();
        assert!(html.contains(&format!("<span title=\"{name}\">")), "{html}");
        assert!(
            html.contains("<details class=\"more\"><summary>show all (60 B)</summary>"),
            "{html}"
        );
    }
}
