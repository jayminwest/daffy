//! `check_output`, the fork prompt and `about` dates.

use crate::Timestamp;
use crate::context::tests::{def_text, parse};
use crate::timefmt::Zone;

use super::{ArchiveItem, DEFAULT_PROMPT, check_output, prompt};

fn check(text: &str, state: u64) -> Result<super::Output, super::Rejected> {
    let def = parse(&def_text(""));
    check_output(text, state, &def.limits, &Zone::utc())
}

fn day(s: &str) -> Timestamp {
    Zone::utc().parse_iso(s).unwrap()
}

#[test]
fn archive_blocks_and_one_handoff_parse_and_text_outside_is_ignored() {
    let text = "Done.\n<archive about=\"2026-10-20\">vendor is Acme</archive>\n\
                <archive>no date</archive>\n<archive about='2026-10-21T09:30'>meeting</archive>\n\
                <handoff>\n  reply to Bo next\n</handoff> bye";
    let out = check(text, 10).unwrap();
    assert_eq!(
        out.archive,
        [
            ArchiveItem { text: "vendor is Acme".into(), about: Some(day("2026-10-20")) },
            ArchiveItem { text: "no date".into(), about: None },
            ArchiveItem { text: "meeting".into(), about: Some(day("2026-10-21 09:30")) },
        ]
    );
    assert_eq!(out.handoff, "reply to Bo next");
}

#[test]
fn a_missing_or_second_handoff_is_a_parse_error() {
    let e = check("<archive>x</archive>", 0).unwrap_err();
    assert!(e.error.contains("no <handoff> block"), "{}", e.error);
    assert_eq!(e.output, None);
    let e = check("<handoff>a</handoff><handoff>b</handoff>", 0).unwrap_err();
    assert!(e.error.contains("2 <handoff> blocks"), "{}", e.error);
    let e = check("<handoff>a", 0).unwrap_err();
    assert!(e.error.contains("no </handoff>"), "{}", e.error);
}

#[test]
fn a_handoff_over_the_cap_and_a_bad_about_name_their_limits() {
    let big = "x".repeat(8 * 1024 + 1);
    let e = check(&format!("<handoff>{big}</handoff>"), 0).unwrap_err();
    assert!(e.error.contains("8193 bytes; limits.handoff_bytes is 8192"), "{}", e.error);
    let e =
        check("<archive about=\"last tuesday\">x</archive><handoff>h</handoff>", 0).unwrap_err();
    assert!(e.error.contains("\"last tuesday\" is not an ISO 8601"), "{}", e.error);
    assert_eq!(e.output, None);
}

#[test]
fn state_over_the_cap_alone_keeps_the_parsed_output() {
    let e = check("<archive>a</archive><handoff>h</handoff>", 30_000).unwrap_err();
    assert!(
        e.error.contains("state.md is 30000 bytes; limits.state_bytes is 24576"),
        "{}",
        e.error
    );
    assert_eq!(e.state_over, Some((30_000, 24_576)));
    let out = e.output.unwrap();
    assert_eq!((out.archive.len(), out.handoff.as_str()), (1, "h"));
    let e = check("<handoff>h</handoff><handoff>i</handoff>", 30_000).unwrap_err();
    assert_eq!(e.output, None, "a parse error and the cap: no output");
}

#[test]
fn a_tag_that_only_starts_like_archive_is_not_a_block() {
    let out = check("<archived>x</archived><handoff>h</handoff>", 0).unwrap();
    assert_eq!(out.archive, []);
}

#[test]
fn the_default_prompt_covers_the_four_points_and_the_output_format() {
    let def = parse(&def_text(""));
    let p = prompt(&def);
    for needle in [
        "Update state.md",
        "prune what is done or stale",
        "the date that it was added or last confirmed",
        "<archive> blocks",
        "about date",
        "smaller than 24576 bytes",
        "<handoff> block of not more than 8192 bytes",
        "what you were in the middle of, and what you do next",
        "Short-term only",
        "Do not repeat what is in state.md",
        "end your turn",
        "<archive about=\"2026-10-20\">one item</archive>",
        "<handoff>",
    ] {
        assert!(p.contains(needle), "the prompt lacks {needle:?}:\n{p}");
    }
    assert!(DEFAULT_PROMPT.contains("{state_bytes}"));
    let custom = parse(&def_text("[compaction]\nprompt = \"Compact now.\""));
    assert_eq!(prompt(&custom), "Compact now.");
}

#[test]
fn about_parses_dates_date_times_and_instants_in_the_zone() {
    let z = Zone::named("America/New_York").unwrap();
    assert_eq!(z.parse_iso("2026-01-01"), Zone::utc().parse_iso("2026-01-01T05:00"));
    assert_eq!(z.parse_iso("2026-01-01T00:00"), z.parse_iso("2026-01-01 00:00"));
    assert_eq!(z.parse_iso("2026-01-01T05:00:00Z"), z.parse_iso("2026-01-01"));
    assert_eq!(z.parse_iso("soon"), None);
}
