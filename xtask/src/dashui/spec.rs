//! The spec half of `check:dash-ui`: the classes of
//! `spec/fleetd/dashboard-design.md`, "Class vocabulary".

use std::collections::BTreeSet;

/// The classes in the first column of the "Class vocabulary" table; `h0` to
/// `h5` names six.
pub fn vocabulary(spec: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(start) = spec.find("### Class vocabulary") else { return out };
    let section = &spec[start + 1..];
    let section = section.find("\n#").map_or(section, |end| &section[..end]);
    for row in section.lines().filter(|l| l.starts_with("| `")) {
        let cell = row.split('|').nth(1).unwrap_or_default();
        let names: Vec<&str> = cell.split('`').skip(1).step_by(2).collect();
        out.extend(names.iter().map(|n| (*n).to_owned()));
        if cell.contains("` to `") {
            for pair in names.windows(2) {
                out.extend(range(pair[0], pair[1]));
            }
        }
    }
    out
}

/// `h0` to `h5`: h0, h1, ..., h5; nothing unless both share their letters.
fn range(from: &str, to: &str) -> Vec<String> {
    let split = |s: &str| {
        let at = s.find(|c: char| c.is_ascii_digit())?;
        Some((s[..at].to_owned(), s[at..].parse::<u32>().ok()?))
    };
    match (split(from), split(to)) {
        (Some((a, lo)), Some((b, hi))) if a == b && lo <= hi && hi - lo < 50 => {
            (lo..=hi).map(|n| format!("{a}{n}")).collect()
        }
        _ => Vec::new(),
    }
}
