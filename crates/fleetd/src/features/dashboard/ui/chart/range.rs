//! The range line (`fleetd/dashboard-design.md`, "Charts"; L14): one
//! a page with charts, under its tabs or its heading, `Charts: last 14 d
//! | all`. The range shown is bold and not a link; each other one links
//! to the page's path with its `?days=`.

use daffy_core::fleet::dashboard::charts::Range;

use crate::features::dashboard::ui::Html;
use crate::html::escape;

/// The range line of the page at `path` (`/alerts`) showing `range`.
pub(in crate::features::dashboard) fn range_line(path: &str, range: Range) -> Html {
    let mut choices = vec![Range::default(), Range::All];
    if !choices.contains(&range) {
        choices.insert(0, range);
    }
    let parts: Vec<String> = choices
        .into_iter()
        .map(|r| {
            let name = match r {
                Range::Days(n) => format!("last {n} d"),
                Range::All => "all".to_owned(),
            };
            if r == range {
                format!("<b>{}</b>", escape(&name))
            } else {
                format!("<a href=\"{}?days={}\">{}</a>", escape(path), r.query(), escape(&name))
            }
        })
        .collect();
    Html::trusted(format!("<p class=\"range\">Charts: {}</p>\n", parts.join(" | ")))
}

#[cfg(test)]
mod tests {
    use daffy_core::fleet::dashboard::charts::DEFAULT_DAYS;

    use super::*;

    #[test]
    fn the_range_shown_is_bold_and_the_others_link_to_the_page() {
        assert_eq!(
            range_line("/alerts", Range::default()).as_str(),
            "<p class=\"range\">Charts: <b>last 14 d</b> | <a href=\"/alerts?days=all\">all</a></p>\n"
        );
        assert_eq!(
            range_line("/", Range::All).as_str(),
            "<p class=\"range\">Charts: <a href=\"/?days=14\">last 14 d</a> | <b>all</b></p>\n"
        );
        let seven = range_line("/", Range::Days(7));
        assert!(
            seven
                .as_str()
                .starts_with("<p class=\"range\">Charts: <b>last 7 d</b> | <a href=\"/?days=14\">")
        );
        assert_eq!(DEFAULT_DAYS, 14);
    }
}
