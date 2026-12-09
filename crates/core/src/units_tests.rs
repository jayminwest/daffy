use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::*;

#[test]
fn parses_durations_with_one_or_more_units() {
    let cases = [
        ("10s", 10_000),
        ("1h30m", 5_400_000),
        ("1d", 86_400_000),
        ("250ms", 250),
        ("1m30s500ms", 90_500),
        ("0s", 0),
    ];
    for (s, ms) in cases {
        assert_eq!(parse_duration(s).unwrap(), Duration::from_millis(ms), "{s}");
    }
}

#[test]
fn a_duration_with_no_unit_shows_the_value_and_an_example() {
    let e = parse_duration("10").unwrap_err();
    let msg = e.to_string();
    assert!(msg.contains("\"10\""), "{msg}");
    assert!(msg.contains("no unit"), "{msg}");
    assert!(msg.contains("\"10s\""), "{msg}");
}

#[test]
fn rejects_bad_durations() {
    for bad in ["", "s", "1h30", "10x", "10S", "-5s", "1.5h", " 10s", "99999999999999999999s"] {
        let e = parse_duration(bad).unwrap_err();
        assert_eq!(e.kind, "duration");
        assert_eq!(e.value, bad);
    }
    let unknown = parse_duration("10x").unwrap_err().to_string();
    assert!(unknown.contains("ms, s, m, h, d") || unknown.contains("d, h, m, s, ms"), "{unknown}");
    assert!(parse_duration("213503982334601d").is_err(), "overflow");
}

#[test]
fn formats_durations_round_trip() {
    for ms in [0, 1, 1_000, 90_500, 5_400_000, 86_400_000 + 1] {
        let d = Duration::from_millis(ms);
        assert_eq!(parse_duration(&format_duration(d)).unwrap(), d);
    }
    assert_eq!(format_duration(Duration::from_mins(90)), "1h30m");
}

#[test]
fn parses_sizes_with_1024_byte_kilobytes() {
    assert_eq!(Size::parse("50KB").unwrap(), Size(51_200));
    assert_eq!(Size::parse("1MB").unwrap().bytes(), 1 << 20);
    assert_eq!(Size::parse("2GB").unwrap().bytes(), 2 << 30);
    for bad in ["51200", "50kb", "50B", "", "1KB1KB", "KB"] {
        assert_eq!(Size::parse(bad).unwrap_err().kind, "size", "{bad}");
    }
    let msg = Size::parse("51200").unwrap_err().to_string();
    assert!(msg.contains("\"51200\"") && msg.contains("\"50KB\""), "{msg}");
}

#[test]
fn parses_percents() {
    assert_eq!(Percent::parse("10%").unwrap(), Percent(10));
    assert_eq!(Percent::parse("0%").unwrap().get(), 0);
    assert_eq!(Percent::parse("100%").unwrap().to_string(), "100%");
    for bad in ["10", "101%", "%", "-1%", "1.5%"] {
        assert_eq!(Percent::parse(bad).unwrap_err().kind, "percent", "{bad}");
    }
    let msg = Percent::parse("10").unwrap_err().to_string();
    assert!(msg.contains("\"10\"") && msg.contains("\"10%\""), "{msg}");
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Limits {
    #[serde(with = "duration")]
    timeout: Duration,
    bytes: Size,
    disk: Percent,
}

#[test]
fn definition_fields_deserialize_from_their_forms() {
    let a: Limits =
        serde_json::from_str(r#"{"timeout":"1h30m","bytes":"50KB","disk":"10%"}"#).unwrap();
    assert_eq!(
        a,
        Limits { timeout: Duration::from_mins(90), bytes: Size(51_200), disk: Percent(10) }
    );
    let b: Limits = serde_json::from_str(r#"{"timeout":"10s","bytes":51200,"disk":"0%"}"#).unwrap();
    assert_eq!(b.bytes, Size(51_200));
    let back = serde_json::to_value(&a).unwrap();
    assert_eq!(back, serde_json::json!({"timeout":"1h30m","bytes":51200,"disk":"10%"}));
}

#[test]
fn definition_fields_with_no_unit_fail_with_the_value() {
    let e =
        serde_json::from_str::<Limits>(r#"{"timeout":"10","bytes":1,"disk":"1%"}"#).unwrap_err();
    assert!(e.to_string().contains("invalid duration \"10\""), "{e}");
    let e =
        serde_json::from_str::<Limits>(r#"{"timeout":"1s","bytes":-1,"disk":"1%"}"#).unwrap_err();
    assert!(e.to_string().contains("invalid size \"-1\""), "{e}");
    let e = serde_json::from_str::<Limits>(r#"{"timeout":"1s","bytes":1,"disk":10}"#).unwrap_err();
    assert!(e.to_string().contains("invalid percent \"10\""), "{e}");
    let e =
        serde_json::from_str::<Limits>(r#"{"timeout":"1s","bytes":true,"disk":"1%"}"#).unwrap_err();
    assert!(e.to_string().contains("50KB"), "{e}");
}

#[test]
fn unit_errors_become_invalid_with_a_hint() {
    let e: crate::Error = parse_duration("10").unwrap_err().into();
    assert_eq!(e.code(), "invalid");
    assert!(e.hint().unwrap().contains("10s"));
}

#[test]
fn parses_usd_with_at_most_two_decimals() {
    assert_eq!(Usd::parse("5").unwrap(), Usd(5_000_000));
    assert_eq!(Usd::parse("12.5").unwrap(), Usd(12_500_000));
    assert_eq!(Usd::parse("0.07").unwrap().to_string(), "0.07");
    for bad in ["", "5.", ".5", "1.234", "-1", "$5", "5 USD"] {
        let e = Usd::parse(bad).unwrap_err();
        assert_eq!(e.kind, "usd", "{bad}");
        assert!(e.to_string().contains("12.50"), "{e}");
    }
}
