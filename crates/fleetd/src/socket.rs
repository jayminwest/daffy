//! The control socket (`fleetd/supervision.md`, "Process and files"):
//! `<data>/fleetd.sock`, mode `0660`, for `daffy` on the fleet VM. Only the
//! operator's uid (`exedev`) is served, as in `agentd/channels/cli.md`; any
//! other peer gets one `not_operator` line and is closed unread.
//!
//! The protocol is agentd's: one JSON object per line with an `op`, one
//! answer line per request, `{error, code, hint}` on failure. Each op is a
//! feature's ([`crate::Parts::op`]).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;

use daffy_core::control::ErrorBody;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;

use crate::feature::Handler;

/// Binds `path` with mode `0660` (group `daffy-op` comes from the unit). A
/// socket file that no process listens on is a leftover of a crash: it is
/// removed.
pub(crate) fn bind(path: &Path) -> Result<std::os::unix::net::UnixListener, String> {
    let shown = path.display();
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() => {
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                return Err(format!("another process listens on {shown}"));
            }
            fs::remove_file(path)
                .map_err(|e| format!("cannot remove the stale socket {shown}: {e}"))?;
        }
        Ok(_) => return Err(format!("{shown} exists and is not a socket. Move it away")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {shown}: {e}")),
    }
    let listener = std::os::unix::net::UnixListener::bind(path)
        .map_err(|e| format!("cannot listen on {shown}: {e}"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o660))
        .and_then(|()| listener.set_nonblocking(true))
        .map_err(|e| format!("cannot set up {shown}: {e}"))?;
    Ok(listener)
}

pub(crate) struct Server {
    ops: BTreeMap<&'static str, Handler>,
    operator_uid: u32,
    /// The operator as the refusal names them: the user name, else `uid <n>`.
    operator: String,
}

impl Server {
    pub(crate) fn new(ops: BTreeMap<&'static str, Handler>, operator_uid: u32) -> Self {
        let operator = nix::unistd::User::from_uid(operator_uid.into())
            .ok()
            .flatten()
            .map_or_else(|| format!("uid {operator_uid}"), |u| u.name);
        Self { ops, operator_uid, operator }
    }
}

/// Accepts until aborted. Aborting drops every connection task.
pub(crate) async fn serve(listener: UnixListener, server: Arc<Server>) {
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        match listener.accept().await {
            Ok((stream, _)) => {
                connections.spawn(connection(stream, server.clone()));
            }
            Err(_) => tokio::task::yield_now().await,
        }
    }
}

/// The one line a peer that is not the operator gets (root through `sudo`,
/// the `fleetd` user) before it is closed: fleetd reads none of its bytes.
fn refusal(peer: Option<u32>, operator: &str) -> String {
    let who = peer.map_or_else(|| "a peer with no uid".to_owned(), |uid| format!("uid {uid}"));
    let body = ErrorBody::new(
        "not_operator",
        format!("{who} is not the operator; fleetd answers only {operator}"),
        Some(format!("run daffy as {operator}, without sudo")),
    );
    let mut line = serde_json::to_value(&body)
        .unwrap_or_else(|_| json!({"error": body.error, "code": body.code}))
        .to_string();
    line.push('\n');
    line
}

async fn connection(mut stream: UnixStream, server: Arc<Server>) {
    let peer = stream.peer_cred().ok().map(|c| c.uid());
    if peer != Some(server.operator_uid) {
        let _ = stream.write_all(refusal(peer, &server.operator).as_bytes()).await;
        return;
    }
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let answer = match answer(&line, &server).await {
            Ok(v) => v,
            Err(e) => serde_json::to_value(&e)
                .unwrap_or_else(|_| json!({"error": e.error, "code": e.code})),
        };
        let mut out = answer.to_string();
        out.push('\n');
        if write.write_all(out.as_bytes()).await.is_err() {
            return;
        }
    }
}

async fn answer(line: &str, server: &Server) -> Result<Value, ErrorBody> {
    let names = || server.ops.keys().copied().collect::<Vec<_>>().join(", ");
    let request: Value = serde_json::from_str(line).map_err(|e| {
        ErrorBody::new(
            "invalid",
            format!("bad request: {e}"),
            Some(format!("send one JSON object per line with an op: {}", names())),
        )
    })?;
    let op = request.get("op").and_then(Value::as_str).unwrap_or_default();
    let Some(handler) = server.ops.get(op) else {
        return Err(ErrorBody::new(
            "invalid",
            format!("unknown op {op:?}"),
            Some(format!("fleetd serves: {}", names())),
        ));
    };
    handler(request).await
}
