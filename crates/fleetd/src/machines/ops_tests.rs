//! The `machine_invite`, `machine_ls` and `machine_revoke` ops through a
//! real fleetd's control socket (`fleetd/self-hosted.md`, "Machine registry
//! schema").

use std::sync::Arc;

use daffy_core::FakeClock;
use daffy_core::fleet::machines::{
    EnrollRequest, enroll_machine, get_machine, sha256_bytes, sha256_hex,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::tests::options;
use crate::tests::socket::ask;
use crate::{Feature, Fleetd, features};

const FEATURES: &[Feature] = &[features::base::FEATURE, crate::machines::FEATURE];
const NOW: i64 = 1_767_225_600;
const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct World {
    _dir: TempDir,
    fleetd: Fleetd,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let o = options(dir.path(), &clock, FEATURES);
    let fleetd = crate::start(o).await.unwrap();
    World { _dir: dir, fleetd }
}

impl World {
    async fn op(&self, op: &str, args: Value) -> Value {
        let mut line = args;
        line["op"] = json!(op);
        ask(self.fleetd.socket(), &[&line.to_string()]).await.remove(0)
    }

    async fn invite(&self, name: &str, kind: &str) -> Value {
        self.op("machine_invite", json!({ "name": name, "kind": kind })).await
    }

    async fn ls(&self, args: Value) -> Value {
        self.op("machine_ls", args).await
    }

    /// Enrolls `name` with `token`, as `POST /v1/enroll` would.
    fn enroll(&self, name: &str, token: &str) {
        let req = EnrollRequest {
            machine: name.to_owned(),
            join_token: token.to_owned(),
            public_key: KEY.to_owned(),
        };
        let out = self.fleetd.fleet().write(|db| Ok(enroll_machine(db, &req, NOW)));
        assert!(matches!(out, Ok(Ok(_))), "{out:?}");
    }

    async fn stop(self) {
        self.fleetd.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_returns_a_one_time_token_and_stores_only_its_hash() {
    let w = world().await;
    assert_eq!(w.ls(json!({})).await, json!({ "machines": [] }));
    assert_eq!(w.ls(json!({"kind": null, "standing": null})).await, json!({ "machines": [] }));
    // An agent's default TTL is 24 h; a pass's is 10 min.
    let agent = w.invite("agent-a", "agent").await;
    assert_eq!((agent["name"].as_str(), agent["kind"].as_str()), (Some("agent-a"), Some("agent")));
    assert_eq!(agent["expires_at"], NOW + 86_400);
    let token = agent["join_token"].as_str().unwrap().to_owned();
    assert_eq!(token.len(), 43, "32 random bytes in base64url: {token}");
    // Only the hash is stored.
    let m = w.fleetd.fleet().write(|db| get_machine(db, "agent-a")).unwrap().unwrap();
    assert_eq!(m.join_hash, Some(sha256_bytes(token.as_bytes()).to_vec()));
    let pass = w.invite("fleet-r7-pass1", "pass").await;
    assert_eq!(
        (pass["kind"].as_str(), pass["expires_at"].as_i64()),
        (Some("pass"), Some(NOW + 600))
    );
    // `ttl_seconds` overrides the default.
    let args = json!({"name": "agent-b", "kind": "agent", "ttl_seconds": 30});
    assert_eq!(w.op("machine_invite", args).await["expires_at"], NOW + 30);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ls_orders_by_name_and_never_shows_the_token() {
    let w = world().await;
    let agent = w.invite("agent-a", "agent").await;
    let token = agent["join_token"].as_str().unwrap().to_owned();
    w.invite("fleet-r7-pass1", "pass").await;
    let args = json!({"name": "agent-b", "kind": "agent", "ttl_seconds": 30});
    w.op("machine_invite", args).await;
    let listed = w.ls(json!({})).await;
    let text = listed.to_string();
    assert!(!text.contains("join_hash") && !text.contains(&token), "{text}");
    assert!(!text.contains(&sha256_hex(token.as_bytes())), "{text}");
    let all = listed["machines"].as_array().unwrap();
    let names: Vec<&str> = all.iter().map(|m| m["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["agent-a", "agent-b", "fleet-r7-pass1"]);
    let first = &all[0];
    assert_eq!(
        (first["kind"].as_str(), first["standing"].as_str()),
        (Some("agent"), Some("invited"))
    );
    assert_eq!(first["public_key"], Value::Null);
    assert_eq!(
        (first["created_at"].as_i64(), first["expires_at"].as_i64()),
        (Some(NOW), Some(NOW + 86_400))
    );
    assert_eq!((&first["consumed_at"], &first["revoked_at"]), (&Value::Null, &Value::Null));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reinvite_replaces_the_token_and_bad_requests_are_invalid() {
    let w = world().await;
    let first = w.invite("agent-a", "agent").await;
    let second = w.invite("agent-a", "agent").await;
    assert_ne!(first["join_token"], second["join_token"]);
    assert_eq!(w.ls(json!({})).await["machines"].as_array().unwrap().len(), 1);
    // Only the second token enrolls the machine.
    let old = first["join_token"].as_str().unwrap().to_owned();
    let new = second["join_token"].as_str().unwrap().to_owned();
    let req = EnrollRequest { machine: "agent-a".into(), join_token: old, public_key: KEY.into() };
    let out = w.fleetd.fleet().write(|db| Ok(enroll_machine(db, &req, NOW)));
    assert!(matches!(out, Ok(Err(_))), "{out:?}");
    w.enroll("agent-a", &new);
    // An enrolled machine cannot be invited again: conflict.
    assert_eq!(w.invite("agent-a", "agent").await["code"], "conflict");
    // Bad name, bad kind, bad ttl, missing fields: invalid.
    let cases = [
        json!({"name": "", "kind": "agent"}),
        json!({"name": "Bad_Name", "kind": "agent"}),
        json!({"name": "x", "kind": "robot"}),
        json!({"name": "x", "kind": "agent", "ttl_seconds": 0}),
        json!({"name": "x", "kind": "agent", "ttl_seconds": -5}),
        json!({"kind": "agent"}),
        json!({"name": "x"}),
    ];
    for args in cases {
        let answer = w.op("machine_invite", args.clone()).await;
        assert_eq!(answer["code"], "invalid", "{args}: {answer}");
    }
    // A bad `machine_ls` filter is invalid too.
    assert_eq!(w.ls(json!({"standing": "lost"})).await["code"], "invalid");
    assert_eq!(w.ls(json!({"kind": "robot"})).await["code"], "invalid");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ls_filters_and_revoke_refuses_unknown_names() {
    let w = world().await;
    let agent = w.invite("agent-a", "agent").await;
    let token = agent["join_token"].as_str().unwrap().to_owned();
    w.enroll("agent-a", &token);
    let pass = w.invite("fleet-r7-pass1", "pass").await;
    let token = pass["join_token"].as_str().unwrap().to_owned();
    w.enroll("fleet-r7-pass1", &token);
    w.invite("agent-b", "agent").await;
    // Filters.
    let pass_only = w.ls(json!({"kind": "pass"})).await;
    assert_eq!(pass_only["machines"].as_array().unwrap().len(), 1);
    assert_eq!(pass_only["machines"][0]["name"], "fleet-r7-pass1");
    let enrolled = w.ls(json!({"standing": "enrolled"})).await;
    let all = enrolled["machines"].as_array().unwrap();
    let names: Vec<&str> = all.iter().map(|m| m["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["agent-a", "fleet-r7-pass1"]);
    let one = &all[0];
    assert_eq!(one["public_key"], KEY);
    assert_eq!(one["consumed_at"], NOW);
    assert_eq!(one["expires_at"], Value::Null);
    // Revoke: an enrolled machine, then an unknown one.
    let revoked = w.op("machine_revoke", json!({"name": "agent-a"})).await;
    assert_eq!(revoked, json!({"name": "agent-a", "revoked": true}));
    let listed = w.ls(json!({"standing": "revoked"})).await;
    assert_eq!(
        (listed["machines"][0]["standing"].as_str(), listed["machines"][0]["revoked_at"].as_i64()),
        (Some("revoked"), Some(NOW))
    );
    let missing = w.op("machine_revoke", json!({"name": "ghost"})).await;
    assert_eq!(missing["code"], "not_found");
    assert_eq!(w.op("machine_revoke", json!({})).await["code"], "invalid");
    // A revoked machine cannot be invited again.
    assert_eq!(w.invite("agent-a", "agent").await["code"], "conflict");
    w.stop().await;
}
