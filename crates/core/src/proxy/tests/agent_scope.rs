//! A path's roll-up covers exactly its descendants (daffy-b3ed7b): the
//! `OF` range `[?2 || '/', ?2 || '0')` reads the rows a `substr()` prefix
//! match read, so a name that only starts with the same letters is out.

use super::*;

#[test]
fn a_path_sums_its_descendants_and_no_agent_that_shares_its_letters() {
    let mut fx = fx();
    // "pm" is an ancestor of "pm/a" and "pm/a/b" only; "pmx", "pm-2" and
    // "p" share letters with it but are other agents.
    let cases =
        [("pm", 1.0), ("pm/a", 2.0), ("pm/a/b", 4.0), ("pmx", 8.0), ("pm-2", 16.0), ("p", 32.0)];
    for (path, cost) in cases {
        fx.spend(path, cost);
    }
    let now = fx.clock.now();
    let sum = |path: Option<&str>| calls::spent(fx.fleet.db(), path, now).unwrap();
    assert_eq!(sum(Some("pm")), 7_000_000, "pm, pm/a and pm/a/b: not pmx, pm-2 or p");
    assert_eq!(sum(Some("pm/a")), 6_000_000, "pm/a and pm/a/b");
    assert_eq!(sum(Some("pm/a/b")), 4_000_000, "the leaf alone");
    assert_eq!(sum(Some("pmx")), 8_000_000, "pmx is not under pm");
    assert_eq!(sum(Some("pm-2")), 16_000_000, "pm-2 is not under pm");
    assert_eq!(sum(Some("p")), 32_000_000, "p is not an ancestor of pm");
    assert_eq!(sum(None), 63_000_000, "NULL sums every agent");
}
