//! `fleetd/auth.md`, "Edge secret", "Tests" (unit part): the verdict on a
//! request's `Authorization` values, and that no line holds a secret.

use super::super::{Headers, Refusal, edge_check};
use super::*;

const CUR: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OLD: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const GUESS: &[u8] = b"Bearer guess";

fn bearer_of(secret: &str) -> Vec<u8> {
    format!("Bearer {secret}").into_bytes()
}

fn verdict(secrets: &EdgeSecrets, values: &[&[u8]]) -> Result<Matched, EdgeReason> {
    secrets.check(values).verdict
}

#[test]
fn missing_wrong_duplicate_and_right() {
    let s = EdgeSecrets::new(Some(format!("{CUR}\n").as_str()), None);
    let right = bearer_of(CUR);
    let right = right.as_slice();
    assert_eq!(verdict(&s, &[]), Err(EdgeReason::Missing));
    assert_eq!(verdict(&s, &[GUESS]), Err(EdgeReason::Wrong));
    assert_eq!(verdict(&s, &[CUR.as_bytes()]), Err(EdgeReason::Wrong), "no scheme");
    assert_eq!(verdict(&s, &[b"Basic abc".as_slice()]), Err(EdgeReason::Wrong));
    assert_eq!(verdict(&s, &[b"Bearer ".as_slice()]), Err(EdgeReason::Wrong));
    assert_eq!(verdict(&s, &[right, GUESS]), Err(EdgeReason::Duplicate));
    assert_eq!(verdict(&s, &[right, right]), Err(EdgeReason::Duplicate), "two values");
    assert_eq!(verdict(&s, &[right]), Ok(Matched::Current));
    let lower = format!("bearer  {CUR} ").into_bytes();
    let lower = lower.as_slice();
    assert_eq!(verdict(&s, &[lower]), Ok(Matched::Current), "the scheme in any case");
    assert_eq!(s.check(&[right, right]).values, 2);
}

#[test]
fn the_previous_one_passes_during_a_rotation_and_not_after_retire() {
    let rotating = EdgeSecrets::new(Some(CUR), Some(OLD));
    assert!(rotating.has_previous(), "a rotation is under way");
    assert_eq!(verdict(&rotating, &[bearer_of(OLD).as_slice()]), Ok(Matched::Previous));
    assert_eq!(verdict(&rotating, &[bearer_of(CUR).as_slice()]), Ok(Matched::Current));
    let retired = EdgeSecrets::new(Some(CUR), Some(""));
    assert!(!retired.has_previous(), "an empty file is no secret");
    assert_eq!(verdict(&retired, &[bearer_of(OLD).as_slice()]), Err(EdgeReason::Wrong));
}

#[test]
fn no_secret_loaded_refuses_every_value() {
    let none = EdgeSecrets::new(None, Some("  \n"));
    assert!(none.is_empty(), "blank texts are no secret");
    assert_eq!(verdict(&none, &[bearer_of(CUR).as_slice()]), Err(EdgeReason::NoSecret));
    assert_eq!(verdict(&none, &[]), Err(EdgeReason::NoSecret));
    assert!(none.check(&[]).refuses(true), "fail closed under enforce");
    assert!(!none.check(&[]).refuses(false), "answered with enforce off");
}

#[test]
fn only_a_request_with_a_source_vm_is_checked() {
    let s = EdgeSecrets::new(Some(CUR), None);
    let person = Headers::new([("x-exedev-userid", b"usr-op".as_slice())]);
    assert_eq!(edge_check(&person, &s), None, "no X-Exedev-Source-Vm: not checked");
    let forged = Headers::new([("X-Exedev-Source-Vm", b"pm".as_slice())]);
    let c = edge_check(&forged, &s).unwrap();
    assert_eq!(c.verdict, Err(EdgeReason::Missing));
    assert!(c.refuses(true), "401 under enforce");
    let right = bearer_of(CUR);
    let right = right.as_slice();
    let agent = Headers::new([("x-exedev-source-vm", b"pm".as_slice()), ("Authorization", right)]);
    assert_eq!(edge_check(&agent, &s).unwrap().verdict, Ok(Matched::Current));
}

#[test]
fn the_refusal_is_a_401_with_the_spec_s_text() {
    let r = Refusal::EdgeSecret(EdgeReason::Wrong);
    assert_eq!(r.status(), 401);
    assert_eq!(r.code(), "edge_secret");
    assert_eq!(
        r.to_string(),
        "edge secret missing or wrong: see docs/runbooks (daffy fleet edge-secret)"
    );
    assert!(!r.is_page(), "an agent gets JSON");
    assert_eq!(r.login(), None);
}

#[test]
fn the_lines_name_the_vm_the_peer_and_the_count_never_a_secret() {
    let s = EdgeSecrets::new(Some(CUR), Some(OLD));
    let peer = "127.0.0.1:4711";
    let right = bearer_of(CUR);
    let right = right.as_slice();
    let old = bearer_of(OLD);
    let old = old.as_slice();
    let cases: [&[&[u8]]; 4] = [&[], &[GUESS], &[right, old], &[right]];
    let mut lines = Vec::new();
    for values in cases {
        for enforce in [false, true] {
            lines.extend(s.check(values).line("pm", peer, enforce, 0));
        }
    }
    assert_eq!(
        lines[0],
        "edge_secret_refused vm=pm peer=127.0.0.1:4711 reason=missing values=0 enforce=false\n"
    );
    assert_eq!(
        lines[5],
        "edge_secret_refused vm=pm peer=127.0.0.1:4711 reason=duplicate values=2 enforce=true\n"
    );
    assert_eq!(
        lines[6],
        "edge_secret_ok vm=pm peer=127.0.0.1:4711 matched=current values=1 enforce=false\n"
    );
    assert_eq!(lines.len(), 7, "no line for a good request under enforce: {lines:?}");
    for line in &lines {
        assert!(!line.contains(CUR) && !line.contains(OLD), "a secret in {line}");
    }
    let shown = format!("{s:?}");
    assert!(!shown.contains(CUR) && !shown.contains(OLD), "a secret in {shown}");
    assert_eq!(shown, "EdgeSecrets { current: \"<redacted>\", previous: \"<redacted>\" }");
}

#[test]
fn the_compare_is_exact() {
    assert!(same(b"abc", b"abc"), "equal");
    assert!(!same(b"abc", b"abd"), "one byte differs");
    assert!(!same(b"abc", b"abcd"), "lengths differ");
    assert!(same(b"", b""), "both empty");
}

#[test]
fn a_comma_joined_header_is_a_duplicate() {
    let s = EdgeSecrets::new(Some(CUR), None);
    let joined = format!("Bearer guess, Bearer {CUR}").into_bytes();
    let c = s.check(&[joined.as_slice()]);
    assert_eq!(c.verdict, Err(EdgeReason::Duplicate), "fail closed, as two headers");
    assert_eq!(c.values, 2, "each comma-joined part counts");
    let right = bearer_of(CUR);
    assert_eq!(s.check(&[right.as_slice(), joined.as_slice()]).values, 3);
}

#[test]
fn under_enforce_a_match_of_the_previous_one_has_a_line() {
    let s = EdgeSecrets::new(Some(CUR), Some(OLD));
    let old = bearer_of(OLD);
    let c = s.check(&[old.as_slice()]);
    assert!(c.logged(true), "a rotation shows who still sends the old one");
    assert_eq!(
        c.line("pm", "127.0.0.1:1", true, 41).unwrap(),
        "edge_secret_ok vm=pm peer=127.0.0.1:1 matched=previous values=1 enforce=true repeats=41\n"
    );
    let right = bearer_of(CUR);
    assert!(!s.check(&[right.as_slice()]).logged(true), "no line per good request");
    assert_eq!(s.check(&[]).outcome(), "missing");
    assert_eq!(matched_file(Matched::Previous), MATCHED_PREVIOUS_FILE);
}

#[test]
fn a_secret_is_64_lowercase_hex_digits() {
    assert!(is_secret(CUR), "the test secret");
    assert!(!is_secret(&CUR.to_uppercase()), "uppercase");
    assert!(!is_secret(&CUR[1..]), "63 digits");
    assert!(!is_secret(""), "empty");
    assert!(!is_secret(&format!("{CUR}\n")), "a newline");
}
