//! The read-only check of a child page (`fleetd/dashboard.md`, "Child
//! pages") in `dash-audit`: `vm-live`'s [`crate::live::child_faults`] over
//! the HTML of each child page the audit loads, so it also runs offline on
//! the stress fixture's child pages, not only on a live fleet. No width or
//! theme changes the markup: one theme is enough.

/// The tabs of a child's pages that `vm-live` checks: its Overview (no
/// tab), its primitives and its Log.
pub(super) const TABS: [&str; 7] =
    ["", "/context", "/model", "/trigger", "/tools", "/harness", "/log"];

/// The page's HTML as Chrome holds it: scripts are off, so as served.
pub(super) const HTML: &str = "document.documentElement.outerHTML";

/// The agent and the child's path (`<agent>/<c>`) of a child page
/// `/agents/<agent>/children/<c><tab>`, if `page` is one of [`TABS`].
pub(super) fn child_of(page: &str) -> Option<(&str, String)> {
    let path = page.split(['?', ' ']).next()?;
    let (agent, rest) = path.strip_prefix("/agents/")?.split_once("/children/")?;
    let child = TABS.iter().rev().find_map(|t| rest.strip_suffix(t).filter(|c| !c.is_empty()))?;
    // `<c>` is `<name>`, `sub-<id>` or `<name>/sub-<id>` (no tab left in it).
    let segments = child.split('/').count();
    let plain = segments == 1 || (segments == 2 && child.contains("/sub-"));
    plain.then(|| (agent, format!("{agent}/{child}")))
}

/// What `html` of `page` breaks of a child page's rules; nothing for a page
/// that is not a child page.
pub(super) fn faults(page: &str, html: &str) -> Vec<String> {
    match child_of(page) {
        Some((agent, child)) => crate::live::child_faults(agent, &child, page, html),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_page_names_its_agent_and_child() {
        let pm = |c: &str| Some(("pm", format!("pm/{c}")));
        assert_eq!(child_of("/agents/pm/children/sub-1001"), pm("sub-1001"));
        assert_eq!(child_of("/agents/pm/children/sub-1001/model"), pm("sub-1001"));
        assert_eq!(child_of("/agents/pm/children/lead/sub-3/log"), pm("lead/sub-3"));
        assert_eq!(child_of("/agents/pm/children/lead/trigger?days=all"), pm("lead"));
        assert_eq!(child_of("/agents/pm/children"), None);
        assert_eq!(child_of("/agents/pm/children/sub-1/events/5"), None);
        assert_eq!(child_of("/agents/pm/children/sub-1/context/files"), None);
        assert_eq!(child_of("/agents/pm/model"), None);
    }

    #[test]
    fn a_child_page_may_link_to_its_parent_only_in_its_read_only_lines() {
        let title = "<a href=\"/agents/pm/children\">Children</a> &gt; </span>sub-7 \
                     <span id=\"head-status\">";
        let read_only = "<p class=\"small gray\">Read only: act through \
                         <a href=\"/agents/pm/harness\">pm</a>.</p>";
        let good = format!("{title}{read_only}");
        assert_eq!(faults("/agents/pm/children/sub-7/harness", &good), Vec::<String>::new());
        let bad = format!("{good}<a href=\"/agents/pm/harness\">def</a>");
        let got = faults("/agents/pm/children/sub-7/harness", &bad);
        assert_eq!(got, ["/agents/pm/children/sub-7/harness: a link to pm's /agents/pm/harness"]);
        assert_eq!(faults("/agents/pm/harness", &bad), Vec::<String>::new());
    }
}
