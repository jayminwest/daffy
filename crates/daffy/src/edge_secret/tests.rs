//! `daffy fleet edge-secret`'s files, its gate before `retire` and its
//! check of fleetd's unit (`fleetd/auth.md`, "Edge secret").

use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use super::*;

fn secret(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).unwrap().trim().to_owned()
}

#[test]
fn init_makes_one_0600_hex_secret_and_prints_only_the_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = init(dir.path()).unwrap();
    assert_eq!(path, dir.path().join("edge-secret"));
    let s = secret(dir.path(), "edge-secret");
    assert!(edge::is_secret(&s), "32 bytes in lowercase hex: {s}");
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert!(!path.display().to_string().contains(&s), "the name holds no secret");
    let again = init(dir.path()).unwrap_err();
    assert_eq!(again.0.code, "conflict");
    assert!(!again.0.error.contains(&s), "{}", again.0.error);
    assert_eq!(secret(dir.path(), "edge-secret"), s, "init keeps the file");
    assert_eq!(show(dir.path()).unwrap(), s);
    assert!(!dir.path().join(NEXT).exists(), "no temp file left");
}

#[test]
fn a_blank_file_is_no_secret_for_every_command() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("edge-secret"), " \n").unwrap();
    assert_eq!(show(dir.path()).unwrap_err().0.code, "not_found");
    assert_eq!(rotate(dir.path()).unwrap_err().0.code, "not_found");
    init(dir.path()).unwrap();
    let s = show(dir.path()).unwrap();
    assert!(edge::is_secret(&s), "init replaced the blank file");
    let mode = fs::metadata(dir.path().join("edge-secret")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn show_gives_only_64_lowercase_hex_digits() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(show(dir.path()).unwrap_err().0.code, "not_found");
    for bad in ["not-a-secret", "A".repeat(64).as_str(), "a".repeat(63).as_str()] {
        fs::write(dir.path().join("edge-secret"), format!("{bad}\n")).unwrap();
        let e = show(dir.path()).unwrap_err();
        assert_eq!(e.0.code, "invalid", "{bad}");
        assert!(!e.0.error.contains(bad), "the text is not shown: {}", e.0.error);
    }
}

#[test]
fn rotate_keeps_the_old_one_as_previous_and_retire_empties_it() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(rotate(dir.path()).unwrap_err().0.code, "not_found");
    init(dir.path()).unwrap();
    let old = secret(dir.path(), "edge-secret");
    rotate(dir.path()).unwrap();
    let new = secret(dir.path(), "edge-secret");
    assert_ne!(new, old);
    assert_eq!(secret(dir.path(), "edge-secret.previous"), old);
    let mode = fs::metadata(dir.path().join("edge-secret")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let twice = rotate(dir.path()).unwrap_err();
    assert_eq!(twice.0.code, "conflict", "at most two secrets");
    let (cur, prev) = files(dir.path());
    let said = rotated(&cur, &prev);
    for s in [&old, &new] {
        assert!(!said.contains(s.as_str()) && !twice.0.error.contains(s.as_str()), "{said}");
    }
    assert!(retire(dir.path()).unwrap(), "removed");
    assert_eq!(secret(dir.path(), "edge-secret.previous"), "", "emptied, not removed");
    let mode = fs::metadata(dir.path().join("edge-secret.previous")).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o600);
    assert!(!retire(dir.path()).unwrap(), "nothing left to retire");
    rotate(dir.path()).unwrap();
    assert_eq!(secret(dir.path(), "edge-secret.previous"), new, "a blank previous is none");
    assert_ne!(show(dir.path()).unwrap(), new);
}

/// Writes fleetd's record of a match of `m` at unix `at` into `data`.
fn record(data: &Path, m: Matched, at: u64) {
    fs::write(data.join(edge::matched_file(m)), format!("{at}\n")).unwrap();
}

#[test]
fn retire_waits_for_the_new_secret_and_for_the_old_one_to_go_quiet() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    init(dir.path()).unwrap();
    rotate(dir.path()).unwrap();
    let made = unix(modified(&dir.path().join("edge-secret")).unwrap());
    let at = |secs: u64| UNIX_EPOCH + Duration::from_secs(secs);
    let now = at(made + 3600);
    let up = Some(made);
    let e = gate(dir.path(), data.path(), up, now).unwrap_err();
    assert_eq!(e.0.code, "conflict", "no record: exe.dev may not have it");
    assert!(e.0.error.contains("current secret"), "{}", e.0.error);
    record(data.path(), Matched::Current, made - 1);
    assert!(gate(dir.path(), data.path(), up, now).is_err(), "a match before the rotate");
    record(data.path(), Matched::Current, made + 60);
    record(data.path(), Matched::Previous, made + 3500);
    let e = gate(dir.path(), data.path(), up, now).unwrap_err();
    assert!(e.0.error.contains("100s ago"), "the old one still passes: {}", e.0.error);
    record(data.path(), Matched::Previous, made + 3600 - QUIET);
    assert!(gate(dir.path(), data.path(), up, now).is_ok(), "quiet for 10 minutes");
    record(data.path(), Matched::Previous, made - 5);
    assert!(
        gate(dir.path(), data.path(), up, at(made + 61)).is_ok(),
        "before the rotate: no count"
    );
}

#[test]
fn retire_refuses_a_fleetd_older_than_the_current_secret() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    init(dir.path()).unwrap();
    rotate(dir.path()).unwrap();
    let made = unix(modified(&dir.path().join("edge-secret")).unwrap());
    let now = UNIX_EPOCH + Duration::from_secs(made + 3600);
    // A record of "current" by the fleetd that ran before the rotate: its
    // current secret is the old one. Every other record says pass.
    record(data.path(), Matched::Current, made + 60);
    for started in [Some(made - 1), None] {
        let e = gate(dir.path(), data.path(), started, now).unwrap_err();
        assert_eq!(e.0.code, "conflict", "{started:?}: exit 4");
        assert!(e.0.error.contains("before the current secret was made"), "{}", e.0.error);
        let hint = e.0.hint.unwrap_or_default();
        assert!(hint.contains("systemctl restart fleetd"), "a next step: {hint}");
        assert!(!hint.contains("--force"), "no --force in a hint: {hint}");
    }
    assert!(gate(dir.path(), data.path(), Some(made), now).is_ok(), "started with it: passes");
}

#[test]
fn active_since_reads_the_unix_timestamp_of_systemctl_show() {
    assert_eq!(active_since("ActiveEnterTimestamp=@1764600000\n"), Some(1_764_600_000));
    assert_eq!(active_since("ActiveEnterTimestamp=\n"), None, "never active");
    assert_eq!(active_since("ActiveEnterTimestamp=Tue 2026-12-01 14:00:00 PST\n"), None, "no @");
    assert_eq!(active_since(""), None, "no systemctl output");
}

#[test]
fn rotate_and_retire_need_a_running_fleetd() {
    assert!(unit_ready("LoadState=loaded\nActiveState=active\n").is_ok(), "runs");
    assert!(unit_ready("ActiveState=active\nLoadState=loaded\n").is_ok(), "in any order");
    let down = unit_ready("LoadState=loaded\nActiveState=failed\n").unwrap_err();
    assert!(down.0.error.contains("\"failed\""), "{}", down.0.error);
    assert!(down.0.hint.as_deref().unwrap_or_default().contains("systemctl start"), "a next step");
    let none = unit_ready("LoadState=not-found\nActiveState=inactive\n").unwrap_err();
    assert_eq!(none.0.code, "not_found");
    assert_eq!(unit_ready("").unwrap_err().0.code, "not_found", "no systemctl output");
}
