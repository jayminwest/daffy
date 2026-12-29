//! `fleetd/auth.md`, "Edge secret", "Tests", through the real port 8000 on
//! loopback: the peer address the edge comes from too, so no exemption.

use std::path::Path;
use std::sync::Arc;

use daffy_core::fleet::auth::edge::{self, EdgeSecrets};

use super::{OPERATOR, TEST_FEATURES, add_agent, options};
use crate::Fleetd;

const CUR: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OLD: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

async fn fleetd(dir: &Path, secrets: EdgeSecrets, enforce: bool) -> Fleetd {
    let mut o = options(dir, &Arc::default(), TEST_FEATURES);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    o.settings.edge_secrets = secrets;
    o.settings.edge_enforce = enforce;
    let f = crate::start(o).await.unwrap();
    add_agent(&f, "pm").await;
    f
}

/// `GET /v1/whoami` with `headers`: the status and the body.
async fn whoami(f: &Fleetd, headers: &[(&str, &str)]) -> (u16, String) {
    whoami_path(f, "/v1/whoami", headers).await
}

const VM: (&str, &str) = ("X-Exedev-Source-Vm", "pm");

#[tokio::test(flavor = "multi_thread")]
async fn under_enforce_only_one_right_secret_passes() {
    let dir = tempfile::tempdir().unwrap();
    let f = fleetd(dir.path(), EdgeSecrets::new(Some(CUR), Some(OLD)), true).await;
    let right = format!("Bearer {CUR}");
    let right = right.as_str();
    let old = format!("Bearer {OLD}");
    let old = old.as_str();
    assert_eq!(whoami(&f, &[VM, ("Authorization", right)]).await, (200, "pm".into()));
    assert_eq!(whoami(&f, &[VM, ("Authorization", old)]).await.0, 200, "the previous one");
    // fleetd's records of the last match of each, for `retire`'s gate.
    for name in [edge::MATCHED_CURRENT_FILE, edge::MATCHED_PREVIOUS_FILE] {
        let text = std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(text.trim().parse::<i64>().is_ok(), "{name}: {text}");
        assert!(!text.contains(CUR) && !text.contains(OLD), "{name}: no secret");
    }
    let joined = format!("Bearer guess, {right}");
    for bad in [
        vec![VM],
        vec![VM, ("Authorization", "Bearer guess")],
        vec![VM, ("Authorization", right), ("Authorization", "Bearer guess")],
        vec![VM, ("Authorization", right), ("Authorization", right)],
        vec![VM, ("Authorization", joined.as_str())],
    ] {
        let (status, body) = whoami(&f, &bad).await;
        assert_eq!(status, 401, "{bad:?}: {body}");
        assert!(body.contains("edge secret missing or wrong"), "{body}");
        assert!(body.contains("\"edge_secret\"") && !body.contains(CUR), "{body}");
    }
    // A dashboard path with a source VM is refused by the edge check first.
    let (status, body) = whoami_path(&f, "/", &[VM, ("X-Exedev-Userid", OPERATOR)]).await;
    assert_eq!(status, 401, "{body}");
    // A person sends no X-Exedev-Source-Vm: not checked.
    let (status, _) = whoami_path(&f, "/", &[("X-Exedev-Userid", OPERATOR)]).await;
    assert_eq!(status, 200);
    assert_eq!(whoami(&f, &[("X-Exedev-Userid", OPERATOR)]).await.0, 401, "no_caller as before");
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_removes_the_match_records_of_the_fleetd_before() {
    let dir = tempfile::tempdir().unwrap();
    // An older fleetd's records: its "current" may be the previous secret now.
    for name in [edge::MATCHED_CURRENT_FILE, edge::MATCHED_PREVIOUS_FILE] {
        std::fs::write(dir.path().join(name), "1764600000\n").unwrap();
    }
    let f = fleetd(dir.path(), EdgeSecrets::new(Some(CUR), Some(OLD)), true).await;
    for name in [edge::MATCHED_CURRENT_FILE, edge::MATCHED_PREVIOUS_FILE] {
        assert!(!dir.path().join(name).exists(), "{name}: removed at start");
    }
    let old = format!("Bearer {OLD}");
    assert_eq!(whoami(&f, &[VM, ("Authorization", old.as_str())]).await.0, 200);
    let current = dir.path().join(edge::MATCHED_CURRENT_FILE);
    assert!(!current.exists(), "only the previous one matched: no record of the current");
    assert!(dir.path().join(edge::MATCHED_PREVIOUS_FILE).exists(), "this fleetd's record");
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_retire_the_previous_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = fleetd(dir.path(), EdgeSecrets::new(Some(CUR), None), true).await;
    let old = format!("Bearer {OLD}");
    let old = old.as_str();
    assert_eq!(whoami(&f, &[VM, ("Authorization", old)]).await.0, 401);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn under_enforce_with_no_secret_loaded_every_agent_request_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = fleetd(dir.path(), EdgeSecrets::default(), true).await;
    let any = format!("Bearer {CUR}");
    let any = any.as_str();
    assert_eq!(whoami(&f, &[VM, ("Authorization", any)]).await.0, 401, "fail closed");
    let (status, _) = whoami_path(&f, "/", &[("X-Exedev-Userid", OPERATOR)]).await;
    assert_eq!(status, 200, "the dashboard still answers");
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_enforce_a_wrong_or_missing_secret_is_answered() {
    for secrets in [EdgeSecrets::new(Some(CUR), None), EdgeSecrets::default()] {
        let dir = tempfile::tempdir().unwrap();
        let f = fleetd(dir.path(), secrets, false).await;
        assert_eq!(whoami(&f, &[VM]).await, (200, "pm".into()));
        assert_eq!(whoami(&f, &[VM, ("Authorization", "Bearer guess")]).await.0, 200);
        f.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forged_source_vm_is_answered_and_is_no_name() {
    let dir = tempfile::tempdir().unwrap();
    let f = fleetd(dir.path(), EdgeSecrets::new(Some(CUR), None), false).await;
    // Values that are no VM's name: answered as any other VM that is no
    // agent (404), and journaled as `vm=-` (the unit tests check the line),
    // never as fleetd's own `vm=*`.
    for name in ["*", "PM", "pm peer=127.0.0.1:1"] {
        let (status, body) = whoami(&f, &[("X-Exedev-Source-Vm", name)]).await;
        assert_eq!(status, 404, "{name:?}: {body}");
    }
    let long = "a".repeat(200);
    assert_eq!(whoami(&f, &[("X-Exedev-Source-Vm", long.as_str())]).await, (200, long));
    assert_eq!(whoami(&f, &[VM]).await, (200, "pm".into()), "an agent's name as before");
    f.stop().await;
}

async fn whoami_path(f: &Fleetd, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut req = reqwest::Client::new().get(format!("http://{}{path}", f.agent_addr()));
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = req.send().await.unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}
