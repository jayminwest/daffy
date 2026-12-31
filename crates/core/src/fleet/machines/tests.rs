//! `fleetd/self-hosted.md`, "Machine registry schema", "One-time
//! enrollment" and "Tests" (unit part): the helpers, the canonical string,
//! and the invite, enroll, revoke and nonce operations on a real `fleet.db`.

use std::sync::Arc;

use rusqlite::params;
use tempfile::TempDir;

use super::*;
use crate::fleet::{DB, FleetDb};
use crate::{Clock, FakeClock};

const NOW: i64 = 1_767_225_600;
const TOKEN: &str = "join-token-for-tests";
const KEY_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const KEY_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn open() -> (TempDir, FleetDb) {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.path().join(DB), clock).unwrap();
    db.migrate(&[SCHEMA]).unwrap();
    (dir, db)
}

fn request(machine: &str, token: &str, public_key: &str) -> EnrollRequest {
    EnrollRequest {
        machine: machine.to_owned(),
        join_token: token.to_owned(),
        public_key: public_key.to_owned(),
    }
}

fn invite(
    db: &mut FleetDb,
    name: &str,
    token: &str,
    expires_at: i64,
) -> std::result::Result<(), EnrollError> {
    invite_machine(db, name, MachineKind::Agent, token, expires_at, NOW)
}

#[test]
fn the_schema_adds_only_and_enforces_its_checks() {
    assert_eq!(SCHEMA.non_additive(), None);
    let (_dir, db) = open();
    let sql = "INSERT INTO machines (name, kind, standing, created_at) VALUES (?1, ?2, ?3, ?4)";
    assert!(db.db().execute(sql, params!["a", "robot", "invited", NOW]).is_err());
    assert!(db.db().execute(sql, params!["a", "agent", "lost", NOW]).is_err());
    assert!(db.db().execute(sql, params!["a", "pass", "invited", NOW]).is_ok());
    let sql = "INSERT INTO machine_nonces (machine, nonce, expires_at) VALUES (?1, ?2, ?3)";
    let nonce = [1_u8; 16];
    assert!(db.db().execute(sql, params!["a", nonce.as_slice(), NOW]).is_ok());
    assert!(db.db().execute(sql, params!["a", nonce.as_slice(), NOW + 1]).is_err());
}

#[test]
fn hex_and_sha256_helpers() {
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    assert_eq!(sha256_hex(b""), empty);
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(sha256_bytes(b"abc").len(), 32);
    assert_eq!(hex_encode(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
    assert_eq!(hex_decode("000fa5ff").unwrap(), vec![0x00, 0x0f, 0xa5, 0xff]);
    assert_eq!(hex_decode(""), Some(Vec::new()));
    assert_eq!(hex_decode("000"), None);
    assert_eq!(hex_decode("000A"), None, "lowercase only");
    assert_eq!(hex_decode("00zz"), None);
    let bytes: Vec<u8> = (0..=255).collect();
    assert_eq!(hex_decode(&hex_encode(&bytes)).unwrap(), bytes);
}

#[test]
fn the_canonical_string_has_seven_lines_and_no_trailing_newline() {
    let s = canonical_string(
        "POST",
        "/v1/commands?wait=25",
        "fleet-r42-pass1",
        1_735_600_000,
        "00ff",
        "abc",
    );
    assert_eq!(s, "daffy-v1\nPOST\n/v1/commands?wait=25\nfleet-r42-pass1\n1735600000\n00ff\nabc");
    assert!(!s.ends_with('\n'));
    assert_eq!(s.lines().count(), 7);
}

#[test]
fn constant_time_eq_compares_bytes() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"ab"));
    assert!(constant_time_eq(b"", b""));
}

#[test]
fn invite_stores_only_the_hash_of_the_token() {
    let (dir, mut db) = open();
    invite(&mut db, "agent-a", TOKEN, NOW + 600).unwrap();
    let m = get_machine(&db, "agent-a").unwrap().unwrap();
    assert_eq!(
        (m.kind, m.standing, m.public_key, m.join_expires),
        (MachineKind::Agent, MachineStanding::Invited, None, Some(NOW + 600))
    );
    assert_eq!((m.consumed_at, m.created_at, m.revoked_at), (None, NOW, None));
    assert_eq!(m.join_hash, Some(sha256_bytes(TOKEN.as_bytes()).to_vec()));
    assert_ne!(m.join_hash.as_deref(), Some(TOKEN.as_bytes()), "never the raw token");
    // The raw token is nowhere in the DB file.
    let bytes = std::fs::read(dir.path().join(DB)).unwrap();
    assert!(!bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
}

#[test]
fn reinvite_replaces_token_and_rejects_blank_fields() {
    let (_dir, mut db) = open();
    invite(&mut db, "agent-a", TOKEN, NOW + 600).unwrap();
    let pass = "fleet-r42-pass1";
    invite_machine(&mut db, pass, MachineKind::Pass, "other", NOW + 600, NOW).unwrap();
    assert_eq!(get_machine(&db, pass).unwrap().unwrap().kind, MachineKind::Pass);
    invite(&mut db, "agent-a", "second", NOW + 900).unwrap();
    let m = get_machine(&db, "agent-a").unwrap().unwrap();
    assert_eq!(
        (m.join_hash, m.join_expires, m.created_at),
        (Some(sha256_bytes(b"second").to_vec()), Some(NOW + 900), NOW)
    );
    assert_eq!(get_machine(&db, "nobody").unwrap(), None);
    let err = invite(&mut db, "", TOKEN, NOW + 600).unwrap_err();
    assert_eq!((err.status(), err.code()), (400, "invalid_request"));
    let err = invite(&mut db, "agent-b", "", NOW + 600).unwrap_err();
    assert_eq!((err.status(), err.code()), (400, "invalid_request"));
}

#[test]
fn enroll_consumes_the_token_once_and_clears_it() {
    let (_dir, mut db) = open();
    invite(&mut db, "agent-a", TOKEN, NOW + 600).unwrap();
    let enrolled = enroll_machine(&mut db, &request("agent-a", TOKEN, KEY_A), NOW + 5).unwrap();
    assert_eq!(
        enrolled,
        Enrolled { machine: "agent-a".into(), kind: MachineKind::Agent, enrolled_at: NOW + 5 }
    );
    let m = get_machine(&db, "agent-a").unwrap().unwrap();
    assert_eq!(m.standing, MachineStanding::Enrolled);
    assert_eq!(m.public_key, Some(hex_decode(KEY_A).unwrap()));
    assert_eq!(m.consumed_at, Some(NOW + 5));
    assert_eq!(m.join_hash, None);
    assert_eq!(m.join_expires, None);
    // A second enroll is 409 already_enrolled, with the right token or not.
    for req in [request("agent-a", TOKEN, KEY_A), request("agent-a", "wrong", KEY_B)] {
        let err = enroll_machine(&mut db, &req, NOW + 6).unwrap_err();
        assert!(matches!(err, EnrollError::AlreadyEnrolled), "{err}");
        assert_eq!((err.status(), err.code()), (409, "already_enrolled"));
    }
    // Re-inviting an enrolled machine is refused too.
    let err = invite(&mut db, "agent-a", TOKEN, NOW + 900).unwrap_err();
    assert_eq!((err.status(), err.code()), (409, "already_enrolled"));
}

#[test]
fn enroll_refuses_unknown_wrong_token_bad_key_and_expired() {
    let (_dir, mut db) = open();
    // Unknown machine: 401 invalid_token, not saying whether it exists.
    let err = enroll_machine(&mut db, &request("ghost", TOKEN, KEY_A), NOW).unwrap_err();
    assert_eq!((err.status(), err.code()), (401, "invalid_token"));
    // Wrong token: 401 invalid_token.
    invite(&mut db, "agent-a", TOKEN, NOW + 600).unwrap();
    let err = enroll_machine(&mut db, &request("agent-a", "wrong", KEY_A), NOW).unwrap_err();
    assert_eq!((err.status(), err.code()), (401, "invalid_token"));
    // Bad key: 400 invalid_key (empty, short, not hex, uppercase, 31 bytes).
    let upper = KEY_A.to_uppercase();
    for key in ["", "00", "zz", upper.as_str(), &KEY_A[..62]] {
        let err = enroll_machine(&mut db, &request("agent-a", TOKEN, key), NOW).unwrap_err();
        assert_eq!((err.status(), err.code()), (400, "invalid_key"), "{key}");
        assert!(err.hint().is_some());
    }
    // Expired token: 401 expired_token (`expires_at == now` is over).
    invite(&mut db, "agent-b", TOKEN, NOW).unwrap();
    let err = enroll_machine(&mut db, &request("agent-b", TOKEN, KEY_A), NOW).unwrap_err();
    assert_eq!((err.status(), err.code()), (401, "expired_token"));
    // None of the refusals consumed the good machine's token.
    let enrolled = enroll_machine(&mut db, &request("agent-a", TOKEN, KEY_A), NOW).unwrap();
    assert_eq!(enrolled.machine, "agent-a");
}

#[test]
fn revoking_refuses_requests_and_re_enrollment() {
    let (_dir, mut db) = open();
    invite(&mut db, "agent-a", TOKEN, NOW + 600).unwrap();
    enroll_machine(&mut db, &request("agent-a", TOKEN, KEY_A), NOW).unwrap();
    assert!(revoke_machine(&mut db, "agent-a", NOW + 10).unwrap());
    let m = get_machine(&db, "agent-a").unwrap().unwrap();
    assert_eq!(m.standing, MachineStanding::Revoked);
    assert_eq!(m.revoked_at, Some(NOW + 10));
    assert_eq!(m.join_hash, None);
    assert_eq!(m.join_expires, None);
    // A second revoke keeps the first revoke time.
    assert!(revoke_machine(&mut db, "agent-a", NOW + 20).unwrap());
    assert_eq!(get_machine(&db, "agent-a").unwrap().unwrap().revoked_at, Some(NOW + 10));
    // Re-enrollment and a new invite are 409 revoked.
    let err = enroll_machine(&mut db, &request("agent-a", TOKEN, KEY_A), NOW + 30).unwrap_err();
    assert_eq!((err.status(), err.code()), (409, "revoked"));
    let err = invite(&mut db, "agent-a", TOKEN, NOW + 600).unwrap_err();
    assert_eq!((err.status(), err.code()), (409, "revoked"));
    // An invited machine revoked before enrolling clears its token.
    invite(&mut db, "agent-b", TOKEN, NOW + 600).unwrap();
    assert!(revoke_machine(&mut db, "agent-b", NOW + 40).unwrap());
    let m = get_machine(&db, "agent-b").unwrap().unwrap();
    assert_eq!((m.standing, m.join_hash, m.join_expires), (MachineStanding::Revoked, None, None));
    assert!(!revoke_machine(&mut db, "ghost", NOW).unwrap());
}

#[test]
fn a_nonce_is_accepted_once_inside_the_replay_window() {
    let (_dir, mut db) = open();
    let nonce = [7_u8; 16];
    let skew = DEFAULT_SKEW_SECONDS;
    assert!(check_and_record_nonce(&mut db, "agent-a", &nonce, NOW, skew).unwrap());
    assert!(!check_and_record_nonce(&mut db, "agent-a", &nonce, NOW + 1, skew).unwrap());
    // The same nonce of another machine is its own.
    assert!(check_and_record_nonce(&mut db, "agent-b", &nonce, NOW, skew).unwrap());
    // Still inside the window of 2 * 300 s: a replay.
    assert!(!check_and_record_nonce(&mut db, "agent-a", &nonce, NOW + 599, skew).unwrap());
    // At expires_at the old rows are pruned, and the nonce is fresh again.
    assert!(check_and_record_nonce(&mut db, "agent-a", &nonce, NOW + 600, skew).unwrap());
    let count: i64 =
        db.db().query_row("SELECT COUNT(*) FROM machine_nonces", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn error_codes_and_statuses_are_stable() {
    let cases: [(EnrollError, u16, &str); 6] = [
        (EnrollError::InvalidRequest("bad".into()), 400, "invalid_request"),
        (EnrollError::InvalidKey, 400, "invalid_key"),
        (EnrollError::InvalidToken, 401, "invalid_token"),
        (EnrollError::ExpiredToken, 401, "expired_token"),
        (EnrollError::AlreadyEnrolled, 409, "already_enrolled"),
        (EnrollError::Revoked, 409, "revoked"),
    ];
    for (e, status, code) in cases {
        assert_eq!((e.status(), e.code()), (status, code), "{e}");
    }
    assert!(EnrollError::InvalidKey.hint().is_some());
    assert_eq!(EnrollError::Revoked.hint(), None);
    let cases: [(AuthReject, &str); 8] = [
        (AuthReject::MissingHeader(HDR_MACHINE), "missing_header"),
        (AuthReject::InvalidHeader(HDR_NONCE), "invalid_header"),
        (AuthReject::UnknownMachine, "unknown_machine"),
        (AuthReject::Revoked, "revoked"),
        (AuthReject::Stale { server_time: NOW }, "stale"),
        (AuthReject::Replayed, "replayed"),
        (AuthReject::BodyHashMismatch, "bad_signature"),
        (AuthReject::BadSignature, "bad_signature"),
    ];
    for (e, code) in cases {
        assert_eq!((e.status(), e.code()), (401, code), "{e}");
    }
    let stale = AuthReject::Stale { server_time: NOW };
    let now = NOW.to_string();
    assert!(stale.to_string().contains(&now));
    assert!(stale.hint().unwrap().contains(&now));
    assert_eq!(AuthReject::Replayed.hint(), None);
}

#[test]
fn kinds_and_standings_serialize_lowercase() {
    assert_eq!(serde_json::to_string(&MachineKind::Agent).unwrap(), "\"agent\"");
    assert_eq!(serde_json::to_string(&MachineKind::Pass).unwrap(), "\"pass\"");
    assert_eq!(MachineKind::Agent.as_str(), "agent");
    assert_eq!(MachineStanding::Invited.as_str(), "invited");
    assert_eq!(MachineStanding::Enrolled.as_str(), "enrolled");
    assert_eq!(MachineStanding::Revoked.as_str(), "revoked");
    let e = Enrolled { machine: "m".into(), kind: MachineKind::Pass, enrolled_at: NOW };
    let json = serde_json::to_string(&e).unwrap();
    assert_eq!(json, format!("{{\"machine\":\"m\",\"kind\":\"pass\",\"enrolled_at\":{NOW}}}"));
    assert_eq!(serde_json::from_str::<Enrolled>(&json).unwrap(), e);
    let text = r#"{"machine":"m","join_token":"t","public_key":"00"}"#;
    let req: EnrollRequest = serde_json::from_str(text).unwrap();
    assert_eq!(req.machine, "m");
    assert_eq!(req.join_token, "t");
    assert_eq!(req.public_key, "00");
}

#[test]
fn list_machines_orders_by_name_and_hides_join_hashes() {
    let (_dir, mut db) = open();
    assert!(list_machines(&db).unwrap().is_empty());
    invite(&mut db, "agent-b", TOKEN, NOW + 600).unwrap();
    invite(&mut db, "agent-a", "other", NOW + 600).unwrap();
    invite_machine(&mut db, "fleet-r7-pass1", MachineKind::Pass, "pass-token", NOW + 60, NOW)
        .unwrap();
    let listed = list_machines(&db).unwrap();
    let names: Vec<&str> = listed.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["agent-a", "agent-b", "fleet-r7-pass1"]);
    assert_eq!(
        (listed[0].kind, listed[0].standing, listed[0].join_expires, listed[0].created_at),
        (MachineKind::Agent, MachineStanding::Invited, Some(NOW + 600), NOW)
    );
    assert_eq!(listed[2].kind, MachineKind::Pass);
    assert!(listed.iter().all(|m| m.join_hash.is_none()), "never the hash");
    // Enroll and revoke change the standing the list shows.
    enroll_machine(&mut db, &request("agent-a", "other", KEY_A), NOW + 1).unwrap();
    assert!(revoke_machine(&mut db, "agent-b", NOW + 2).unwrap());
    let listed = list_machines(&db).unwrap();
    assert_eq!(listed[0].standing, MachineStanding::Enrolled);
    assert_eq!(listed[0].consumed_at, Some(NOW + 1));
    assert_eq!(listed[0].public_key, Some(hex_decode(KEY_A).unwrap()));
    assert_eq!(
        (listed[1].standing, listed[1].revoked_at),
        (MachineStanding::Revoked, Some(NOW + 2))
    );
    assert_eq!(listed[1].join_expires, None);
    // The names of kinds and standings parse back.
    assert_eq!(MachineKind::parse("pass"), Some(MachineKind::Pass));
    assert_eq!(MachineKind::parse("robot"), None);
    assert_eq!(MachineStanding::parse("revoked"), Some(MachineStanding::Revoked));
    assert_eq!(MachineStanding::parse("lost"), None);
}
