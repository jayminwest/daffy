use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::{TEST_FEATURES, options, probe};
use crate::BINARY;

/// Sends each line and reads one answer line per request.
pub(crate) async fn ask(socket: &Path, lines: &[&str]) -> Vec<Value> {
    let stream = UnixStream::connect(socket).await.unwrap();
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read).lines();
    let mut out = Vec::new();
    for line in lines {
        write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        let answer = read.next_line().await.unwrap().unwrap();
        out.push(serde_json::from_str(&answer).unwrap());
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn the_socket_serves_every_features_ops() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let mode = std::fs::metadata(fleetd.socket()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o660);
    let answers = ask(
        fleetd.socket(),
        &[r#"{"op":"version"}"#, r#"{"op":"echo","x":1}"#, r#"{"op":"nope"}"#, "not json"],
    )
    .await;
    assert_eq!(answers[0], json!({"binary": BINARY}));
    assert_eq!(answers[1], json!({"echo": {"op": "echo", "x": 1}}));
    assert_eq!(answers[2]["code"], "invalid");
    assert_eq!(
        answers[2]["hint"],
        "fleetd serves: def_add, def_diff, def_log, def_push, def_revert, def_show, echo, version"
    );
    assert_eq!(answers[3]["code"], "invalid");
    fleetd.stop().await;
    assert!(!dir.path().join("fleetd.sock").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_that_is_not_the_operator_gets_one_not_operator_line_and_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), &Arc::default(), TEST_FEATURES);
    let me = nix::unistd::getuid().as_raw();
    o.operator_uid = me.wrapping_add(1);
    let fleetd = crate::start(o).await.unwrap();
    let stream = UnixStream::connect(fleetd.socket()).await.unwrap();
    let (read, mut write) = stream.into_split();
    let _ = write.write_all(b"{\"op\":\"version\"}\n").await;
    let mut read = BufReader::new(read).lines();
    let line = read.next_line().await.unwrap().unwrap();
    let answer: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(answer["code"], "not_operator");
    assert!(
        answer["error"].as_str().unwrap().starts_with(&format!("uid {me} is not the operator"))
    );
    assert!(answer["hint"].as_str().unwrap().ends_with(", without sudo"), "{answer}");
    assert_eq!(read.next_line().await.ok().flatten(), None);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_socket_file_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleetd.sock");
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(path.exists());
    let fleetd = probe(dir.path()).await;
    assert_eq!(ask(&path, &[r#"{"op":"version"}"#]).await[0]["binary"], BINARY);
    fleetd.stop().await;
}
