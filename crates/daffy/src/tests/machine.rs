//! `daffy machine` against a real fleetd (`fleetd/self-hosted.md`,
//! "Machine registry schema"): invite, ls and revoke over the control
//! socket.

use super::def::Fleet;
use super::json;
use crate::output::exit;

#[test]
fn invite_prints_a_one_time_token() {
    let f = Fleet::start();
    let r = f.daffy(&["machine", "ls"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(r.out.starts_with("no machines."), "{}", r.out);
    // An agent's default TTL is 24 h: the fake clock starts at 2026-01-01 00:00.
    let r = f.daffy(&["machine", "invite", "agent-a"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(r.out.contains("name: agent-a"), "{}", r.out);
    assert!(r.out.contains("kind: agent"), "{}", r.out);
    assert!(r.out.contains("expires_at: 2026-01-02 00:00 +00:00"), "{}", r.out);
    let token = r.out.lines().find_map(|l| l.strip_prefix("join_token: ")).unwrap().to_owned();
    assert_eq!(token.len(), 43, "{token}");
    // A pass with --ttl 60 expires at 00:01.
    let args = ["--json", "machine", "invite", "fleet-r7-pass1", "--kind", "pass", "--ttl", "60"];
    let r = f.daffy(&args);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let doc = json(&r);
    assert_eq!(doc["command"], "machine invite");
    assert_eq!(doc["name"], "fleet-r7-pass1");
    assert_eq!(doc["kind"], "pass");
    assert_eq!(doc["expires_at"], 1_767_225_660);
    assert!(doc["join_token"].is_string());
}

#[test]
fn ls_prints_the_table_and_filters() {
    let f = Fleet::start();
    let r = f.daffy(&["machine", "invite", "agent-a"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let token = r.out.lines().find_map(|l| l.strip_prefix("join_token: ")).unwrap().to_owned();
    let args = ["machine", "invite", "fleet-r7-pass1", "--kind", "pass", "--ttl", "60"];
    assert_eq!(f.daffy(&args).code, exit::OK);
    let r = f.daffy(&["machine", "ls"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert_eq!(
        r.out,
        "agent-a  agent  invited  expires_at 2026-01-02 00:00 +00:00\n\
         fleet-r7-pass1  pass  invited  expires_at 2026-01-01 00:01 +00:00\n"
    );
    let r = f.daffy(&["--json", "machine", "ls"]);
    let doc = json(&r);
    assert_eq!(doc["command"], "machine ls");
    let all = doc["machines"].as_array().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0]["name"], "agent-a");
    assert!(!r.out.contains("join_hash") && !r.out.contains(&token), "{}", r.out);
    // Filters.
    let r = f.daffy(&["machine", "ls", "--kind", "pass"]);
    assert!(r.out.starts_with("fleet-r7-pass1  pass  invited"), "{}", r.out);
    assert_eq!(r.out.lines().count(), 1);
    let r = f.daffy(&["machine", "ls", "--standing", "enrolled"]);
    assert!(r.out.starts_with("no machines."), "{}", r.out);
}

#[test]
fn revoke_confirms_and_refusals_map_to_exit_codes() {
    let f = Fleet::start();
    let r = f.daffy(&["machine", "invite", "agent-a"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let r = f.daffy(&["machine", "revoke", "agent-a"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, "revoked agent-a\n"), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "machine", "revoke", "agent-a"]));
    assert_eq!((doc["revoked"].as_bool(), doc["name"].as_str()), (Some(true), Some("agent-a")));
    let r = f.daffy(&["machine", "ls", "--standing", "revoked"]);
    assert!(r.out.starts_with("agent-a  agent  revoked  revoked_at 20"), "{}", r.out);
    // A revoked machine cannot be invited again: conflict (exit 4).
    let r = f.daffy(&["machine", "invite", "agent-a"]);
    assert_eq!(r.code, exit::CONFLICT, "{}", r.err);
    // Unknown machine: not_found (exit 3).
    let r = f.daffy(&["machine", "revoke", "ghost"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("no machine named ghost"), "{}", r.err);
    // A bad name, kind or ttl: invalid (exit 5).
    let cases: [&[&str]; 3] = [
        &["machine", "invite", "Bad_Name"],
        &["machine", "invite", "x", "--kind", "robot"],
        &["machine", "invite", "x", "--ttl", "0"],
    ];
    for args in cases {
        let r = f.daffy(args);
        assert_eq!(r.code, exit::INVALID, "{args:?}: {}", r.err);
    }
    let r = f.daffy(&["machine", "ls", "--standing", "lost"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
}
