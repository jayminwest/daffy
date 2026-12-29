//! `git_access`, `receive_pack_commands` and the `git_grants` rows on a
//! real `fleet.db` (`fleetd/github-app.md`, "Tests", Unit).

use std::sync::Arc;

use tempfile::TempDir;

use super::*;
use crate::fleet::{Actor, BASE, FleetDb};
use crate::relay::Service::{ReceivePack, UploadPack};
use crate::{FakeClock, Timestamp};

const ZERO: &str = "0000000000000000000000000000000000000000";
const A: &str = "0123456789abcdef0123456789abcdef01234567";
const B: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// `payload` as one pkt-line.
fn pkt(payload: &[u8]) -> Vec<u8> {
    let mut out = format!("{:04x}", payload.len() + 4).into_bytes();
    out.extend_from_slice(payload);
    out
}

/// A push body as git 2.x sends it: the updates, the first with its
/// capabilities, a flush, then the pack.
fn push(updates: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, (old, new, name)) in updates.iter().enumerate() {
        let mut line = format!("{old} {new} {name}").into_bytes();
        if i == 0 {
            line.extend_from_slice(
                b"\0 report-status-v2 side-band-64k quiet object-format=sha1 agent=git/2.56.0",
            );
        }
        line.push(b'\n');
        out.extend(pkt(&line));
    }
    out.extend_from_slice(b"0000PACK\0\0\0\x02\0\0\0\x03");
    out
}

fn update(name: &str, old: &str, new: &str) -> RefUpdate {
    RefUpdate { name: name.into(), old: old.into(), new: new.into() }
}

#[test]
fn a_push_s_ref_updates_are_read_up_to_the_flush() {
    let body = push(&[(ZERO, A, "refs/heads/agent/pm/x"), (A, B, "refs/heads/agent/pm/y")]);
    let want =
        vec![update("refs/heads/agent/pm/x", ZERO, A), update("refs/heads/agent/pm/y", A, B)];
    assert_eq!(receive_pack_commands(&body), Ok(Some(want)));
    let delete = push(&[(B, ZERO, "refs/heads/old")]);
    assert_eq!(receive_pack_commands(&delete), Ok(Some(vec![update("refs/heads/old", B, ZERO)])));
    let mut shallow = pkt(format!("shallow {A}\n").as_bytes());
    shallow.extend(push(&[(A, B, "refs/heads/main")]));
    assert_eq!(receive_pack_commands(&shallow).unwrap().unwrap().len(), 1);
    let sha256 = "a".repeat(64);
    let long = push(&[(ZERO, &sha256, "refs/heads/s")]);
    assert_eq!(receive_pack_commands(&long).unwrap().unwrap()[0].new, sha256);
    assert_eq!(receive_pack_commands(b"0000"), Ok(Some(vec![])), "a flush only");
}

#[test]
fn a_cut_prefix_asks_for_more_and_a_long_one_is_refused() {
    let body = push(&[(ZERO, A, "refs/heads/x"), (A, B, "refs/heads/y")]);
    let flush = body.len() - 16; // the flush, then 12 bytes of pack
    for end in [0, 2, 4, 10, flush - 1, flush, flush + 2] {
        assert_eq!(receive_pack_commands(&body[..end]), Ok(None), "cut at {end}");
    }
    assert!(receive_pack_commands(&body[..flush + 4]).unwrap().is_some());
    let line = pkt(format!("{A} {B} refs/heads/{}\n", "x".repeat(900)).as_bytes());
    let many: Vec<u8> = line.iter().copied().cycle().take(line.len() * 80).collect();
    assert!(many.len() > COMMANDS_MAX, "{}", many.len());
    assert_eq!(receive_pack_commands(&many), Err(PackError::TooLong));
    assert_eq!(receive_pack_commands(&many[..COMMANDS_MAX]), Err(PackError::TooLong));
    assert!(PackError::TooLong.to_string().contains("65536"));
}

#[test]
fn anything_but_ref_updates_is_invalid() {
    for bad in [
        b"zzzz".to_vec(),
        b"0001".to_vec(),
        pkt(b"hello world\n"),
        pkt(format!("{A} {B}\n").as_bytes()),
        pkt(format!("{A} {} refs/heads/x\n", &B[..39]).as_bytes()),
        pkt(format!("{} {B} refs/heads/x\n", A.to_uppercase()).as_bytes()),
        pkt(b"push-cert\0 report-status\n"),
        pkt(&[0xff, 0xfe, b'\n']),
    ] {
        let got = receive_pack_commands(&bad);
        assert!(matches!(got, Err(PackError::Invalid(_))), "{bad:?}: {got:?}");
    }
}

#[test]
fn a_pkt_line_length_is_four_hex_digits_with_no_sign() {
    // `usize::from_str_radix` alone reads `+000` as 0: a flush, not an
    // error. The length is exactly four hex digits.
    for bad in [&b"+000"[..], &b"+004"[..], &b"-004"[..]] {
        let got = receive_pack_commands(bad);
        assert!(matches!(got, Err(PackError::Invalid(_))), "{bad:?}: {got:?}");
    }
}

fn grant_row(access: Access, revoked: bool) -> GrantRow {
    GrantRow {
        agent: "pm".into(),
        repo: "o/r".into(),
        access,
        granted_at: Timestamp(1),
        granted_by: "operator".into(),
        revoked: revoked.then(|| Revoked {
            at: Timestamp(2),
            by: "operator".into(),
            reason: "done".into(),
        }),
    }
}

#[test]
fn git_access_follows_each_row_state() {
    let read = [grant_row(Access::Read, false)];
    let write = [grant_row(Access::Write, false)];
    let gone = [grant_row(Access::Write, true)];
    assert_eq!(git_access(&[], "pm", "o/r", UploadPack), GitAccess::NotGranted);
    assert_eq!(git_access(&read, "qa", "o/r", UploadPack), GitAccess::NotGranted);
    assert_eq!(git_access(&read, "pm", "o/s", UploadPack), GitAccess::NotGranted);
    assert_eq!(git_access(&read, "pm", "O/R", UploadPack), GitAccess::Allowed(Access::Read));
    assert_eq!(git_access(&read, "pm", "o/r", ReceivePack), GitAccess::ReadOnly);
    assert_eq!(git_access(&write, "pm", "o/r", UploadPack), GitAccess::Allowed(Access::Read));
    assert_eq!(git_access(&write, "pm", "o/r", ReceivePack), GitAccess::Allowed(Access::Write));
    assert!(matches!(git_access(&gone, "pm", "o/r", UploadPack), GitAccess::Revoked(_)));
}

#[test]
fn each_refusal_names_daffy_git_grant() {
    let fix = "On the fleet VM: daffy git grant pm o/r\n";
    assert_eq!(
        GitAccess::NotGranted.refusal("pm", "o/r").unwrap(),
        format!("daffy: pm has no git grant for o/r. {fix}")
    );
    let revoked = git_access(&[grant_row(Access::Read, true)], "pm", "o/r", UploadPack);
    let text = revoked.refusal("pm", "o/r").unwrap();
    assert!(text.contains("revoked by operator (done)") && text.ends_with(fix), "{text}");
    let text = GitAccess::ReadOnly.refusal("pm", "o/r").unwrap();
    assert!(text.contains("read-only") && text.ends_with(fix), "{text}");
    assert_eq!(GitAccess::Allowed(Access::Read).refusal("pm", "o/r"), None);
}

struct Fx {
    _dir: TempDir,
    db: FleetDb,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.path().join("fleet.db"), clock).unwrap();
    db.migrate(&[BASE, crate::fleet::definitions::SCHEMA, SCHEMA]).unwrap();
    db.db().execute_batch("INSERT INTO agents (name, created_at) VALUES ('pm', 0)").unwrap();
    Fx { _dir: dir, db }
}

impl Fx {
    fn kinds(&self) -> Vec<String> {
        let mut stmt = self.db.db().prepare("SELECT kind FROM fleet_events ORDER BY seq").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }
}

#[test]
fn a_grant_and_a_revoke_are_rows_with_their_events() {
    let mut fx = fx();
    let op = Actor::Operator;
    assert!(grant(&mut fx.db, "pm", "O/R", Access::Read, &op).unwrap());
    assert!(!grant(&mut fx.db, "pm", "o/r", Access::Read, &op).unwrap(), "no change");
    assert!(grant(&mut fx.db, "pm", "o/r", Access::Write, &op).unwrap(), "a new access");
    let rows = grants(fx.db.db(), Some("pm")).unwrap();
    assert_eq!((rows.len(), rows[0].repo.as_str(), rows[0].access), (1, "o/r", Access::Write));
    assert!(revoke(&mut fx.db, "pm", "o/r", &op, "done").unwrap());
    assert!(!revoke(&mut fx.db, "pm", "o/r", &op, "again").unwrap(), "revoked already");
    assert!(!revoke(&mut fx.db, "pm", "o/s", &op, "never").unwrap(), "no row");
    let gone = row(fx.db.db(), "pm", "O/R").unwrap().unwrap();
    assert_eq!(gone.revoked.unwrap().reason, "done");
    assert!(grant(&mut fx.db, "pm", "o/r", Access::Write, &op).unwrap(), "live again");
    assert_eq!(row(fx.db.db(), "pm", "o/r").unwrap().unwrap().revoked, None);
    assert_eq!(fx.kinds(), ["git_granted", "git_granted", "git_revoked", "git_granted"]);
    assert_eq!(grants(fx.db.db(), None).unwrap().len(), 1);
}

#[test]
fn a_grant_needs_a_known_agent_a_repo_and_a_revoke_a_reason() {
    let mut fx = fx();
    let op = Actor::Operator;
    let e = grant(&mut fx.db, "qa", "o/r", Access::Read, &op).unwrap_err();
    assert_eq!((e.code(), e.to_string().as_str()), ("not_found", "no agent qa. Agents: pm."));
    assert!(e.hint().unwrap().contains("daffy def add qa"), "{e:?}");
    for bad in ["o", "https://github.com/o/r", "o/r.git/x", "../r"] {
        let e = grant(&mut fx.db, "pm", bad, Access::Read, &op).unwrap_err();
        assert_eq!(e.code(), "invalid", "{bad}");
    }
    let e = revoke(&mut fx.db, "pm", "o/r", &op, " ").unwrap_err();
    assert_eq!((e.code(), e.hint().unwrap().as_str()), ("invalid", "give --reason <text>"));
    assert_eq!(fx.kinds().len(), 0, "nothing written");
    assert_eq!(names(&[]), "none");
}

#[test]
fn a_pushed_row_names_each_ref_as_ref() {
    let pushed = GitPushed {
        agent: "pm".into(),
        repo: "o/r".into(),
        refs: vec![update("refs/heads/x", ZERO, A)],
        status: 200,
    };
    let v = serde_json::to_value(&pushed).unwrap();
    assert_eq!(v["refs"][0]["ref"], "refs/heads/x");
    assert_eq!(Access::of(ReceivePack).to_string(), "write");
}
