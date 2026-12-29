//! The socket server: accept, check the peer's uid, then answer one JSON
//! line per request line. A peer that is not the operator gets one
//! `not_operator` line and the close. Blocking work (the inbox, [`Control`],
//! `status`) runs on blocking tasks so a slow commit never stalls other
//! clients.

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use daffy_core::Clock;
use daffy_core::channels::InboxHandle;
use daffy_core::control::{Answer, ErrorBody, Request};
use daffy_core::log::payloads::InboxItem;
use daffy_core::log::{Source, Store};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;
use tokio::task::JoinSet;

use super::control::{Control, ControlError};
use super::{Settings, follow, status};
use crate::channels::link;
use daffy_core::children::subagent::Linked;

/// What every connection shares.
pub(super) struct Shared {
    pub control: Arc<dyn Control>,
    pub inbox: Arc<dyn InboxHandle>,
    pub db: PathBuf,
    pub clock: Arc<dyn Clock>,
    pub settings: Arc<RwLock<Settings>>,
    pub uid: u32,
    /// The operator as the refusal names them: the user name, else `uid <n>`.
    pub operator: String,
    pub binary: String,
    pub poll: Duration,
    pub commits: Arc<Notify>,
    pub dropped: Arc<AtomicU64>,
}

impl Shared {
    pub fn settings(&self) -> Settings {
        match self.settings.read() {
            Ok(s) => s.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// A read-only use of the log on a new connection of its own.
    pub fn reader(&self) -> Result<Store, ErrorBody> {
        Store::open(&self.db, self.clock.clone()).map_err(|e| {
            ErrorBody::new(
                e.code(),
                format!("cannot read the log: {e}"),
                e.hint().map(str::to_owned),
            )
        })
    }
}

/// Accepts until aborted. Aborting drops every connection task.
pub(super) async fn serve(listener: UnixListener, shared: Arc<Shared>) {
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        match listener.accept().await {
            Ok((stream, _)) => {
                connections.spawn(connection(stream, shared.clone()));
            }
            Err(_) => tokio::task::yield_now().await,
        }
    }
}

/// Who is on the other end of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Peer {
    /// The operator's uid: every op.
    Operator,
    /// agentd's own uid: the other agentd of the parent link, which may
    /// use the `link_*` ops only (`core/children.md`, "Parent link").
    Agentd,
}

/// The uid of the peer on the other end of a connection, if the kernel
/// gives it (`SO_PEERCRED`, or `getpeereid` on macOS).
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    stream.peer_cred().ok().map(|c| c.uid())
}

/// Only the operator's uid and agentd's own get an op answered. Any other
/// peer gets one `not_operator` line and is closed before a byte of its own
/// is read, so it cannot change the log.
fn allowed(peer: Option<u32>, operator: u32) -> Option<Peer> {
    peer.and_then(|p| peer_of(p, operator, nix::unistd::getuid().as_raw()))
}

/// The [`Peer`] that uid `peer` is, with `operator` the operator's uid and
/// `own` agentd's: `None` for any other uid. The operator's comes first,
/// so when both are one uid (M0-M2) it has every op.
fn peer_of(peer: u32, operator: u32, own: u32) -> Option<Peer> {
    if peer == operator {
        Some(Peer::Operator)
    } else if peer == own {
        Some(Peer::Agentd)
    } else {
        None
    }
}

/// The one line a peer that is not the operator and not agentd itself gets
/// (root through `sudo`, a tool's uid) before the close: it says who the
/// operator is, so `sudo daffy` says what to do instead.
fn not_operator(peer: Option<u32>, operator: &str) -> ErrorBody {
    let who = peer.map_or_else(|| "a peer with no uid".to_owned(), |uid| format!("uid {uid}"));
    ErrorBody::new(
        "not_operator",
        format!("{who} is not the operator; agentd answers only {operator}"),
        Some(format!("run daffy as {operator}, without sudo")),
    )
}

/// The operator as the refusal names them: the user name, else `uid <n>`.
pub(super) fn operator_name(uid: u32) -> String {
    nix::unistd::User::from_uid(uid.into())
        .ok()
        .flatten()
        .map_or_else(|| format!("uid {uid}"), |u| u.name)
}

fn is_link(request: &Request) -> bool {
    matches!(
        request,
        Request::LinkSend { .. } | Request::LinkVerify { .. } | Request::LinkHold { .. }
    )
}

async fn connection(stream: UnixStream, sh: Arc<Shared>) {
    let uid = peer_uid(&stream);
    let Some(peer) = allowed(uid, sh.uid) else {
        // agentd answers before it reads, so a peer that sent nothing or a
        // whole request is closed all the same: the line is tiny, and it
        // fits the socket's buffer.
        let (_read, mut write) = stream.into_split();
        let _ = reply(&mut write, &error(&not_operator(uid, &sh.operator))).await;
        return;
    };
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let request = match serde_json::from_str::<Request>(&line) {
            Ok(r) => r,
            Err(e) => {
                if reply(&mut write, &error(&bad_request(&e))).await.is_err() {
                    return;
                }
                continue;
            }
        };
        if peer == Peer::Agentd && !is_link(&request) {
            let refused = ErrorBody::new(
                "not_allowed",
                format!(
                    "{} is the operator's: agentd's own uid has the link ops only",
                    request.op()
                ),
                None,
            );
            if reply(&mut write, &error(&refused)).await.is_err() {
                return;
            }
            continue;
        }
        if let Request::Follow { since, kinds, wait } = request {
            let req = follow::Follow { since, kinds, wait };
            follow::run(write, lines, req, &sh).await;
            return;
        }
        let answer = answer(request, &sh).await;
        if reply(&mut write, &answer).await.is_err() {
            return;
        }
    }
}

fn bad_request(e: &serde_json::Error) -> ErrorBody {
    ErrorBody::new(
        "invalid",
        format!("bad request: {e}"),
        Some("send one JSON object per line with an op: send, pause, resume, status, follow, compact or purge".into()),
    )
}

pub(super) fn error(e: &ErrorBody) -> Value {
    serde_json::to_value(e).unwrap_or_else(|_| json!({"error": e.error, "code": e.code}))
}

pub(super) async fn reply(write: &mut OwnedWriteHalf, v: &Value) -> std::io::Result<()> {
    let mut line = v.to_string();
    line.push('\n');
    write.write_all(line.as_bytes()).await
}

fn control_error(e: &ControlError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

fn seq(r: Result<daffy_core::Seq, ErrorBody>) -> Value {
    match r {
        Ok(seq) => json!(Answer { seq }),
        Err(e) => error(&e),
    }
}

/// Runs `f` on a blocking task.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ErrorBody> + Send + 'static,
) -> Result<T, ErrorBody> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| {
        Err(ErrorBody::new("internal", format!("the request failed: {e}"), None))
    })
}

async fn answer(request: Request, sh: &Arc<Shared>) -> Value {
    let sh = sh.clone();
    match request {
        Request::Send { id, text } => seq(blocking(move || receive(&sh, id, text)).await),
        Request::Pause { reason } => {
            seq(blocking(move || sh.control.pause(&reason).map_err(|e| control_error(&e))).await)
        }
        Request::Resume {} => {
            seq(blocking(move || sh.control.resume().map_err(|e| control_error(&e))).await)
        }
        Request::Compact { emergency, reason } => seq(blocking(move || {
            sh.control.compact(emergency, &reason).map_err(|e| control_error(&e))
        })
        .await),
        Request::Purge { needle, reason } => {
            match blocking(move || {
                sh.control.purge(&needle, &reason).map_err(|e| control_error(&e))
            })
            .await
            {
                Ok(p) => json!(p),
                Err(e) => error(&e),
            }
        }
        Request::Status {} => match blocking(move || status_of(&sh)).await {
            Ok(s) => json!(s),
            Err(e) => error(&e),
        },
        Request::Follow { .. } => error(&ErrorBody::new("internal", "follow is a stream", None)),
        Request::LinkSend { from, key, step_id, text } => seq(blocking(move || {
            let msg = Linked { from: &from, key: &key, step_id, text: &text };
            let def = sh.settings().def;
            link::receive(&sh.reader()?, &def, sh.inbox.as_ref(), sh.clock.now(), &msg)
        })
        .await),
        Request::LinkVerify { from, key } => {
            match blocking(move || link::find(&sh.reader()?, &from, &key)).await {
                Ok(seq) => json!({ "seq": seq }),
                Err(e) => error(&e),
            }
        }
        Request::LinkHold { paused, reason } => seq(blocking(move || {
            sh.control.link_hold(paused, &reason).map_err(|e| control_error(&e))
        })
        .await),
    }
}

/// `inbox::receive` of a `cli` item. The answer goes out only after it
/// commits (R15); a resend with the same `id` gives the first seq.
fn receive(sh: &Shared, id: String, text: String) -> Result<daffy_core::Seq, ErrorBody> {
    if id.trim().is_empty() {
        return Err(ErrorBody::new(
            "invalid",
            "send has no id",
            Some("give each message a new UUID as id, and the same id on a retry".into()),
        ));
    }
    let item = InboxItem {
        source: Source::new("cli"),
        sender: Some("operator".into()),
        sent_at: sh.clock.now(),
        dedupe_key: id,
        body: text,
        meta: json!({}),
        ambient: false,
    };
    sh.inbox.receive(item).map_err(|e| ErrorBody::new(e.code(), e.to_string(), None))
}

fn status_of(sh: &Shared) -> Result<daffy_core::control::Status, ErrorBody> {
    let store = sh.reader()?;
    let settings = sh.settings();
    let cx = status::Context {
        now: sh.clock.now(),
        zone: &settings.zone,
        timezone: &settings.timezone,
        binary: &sh.binary,
    };
    status::read(&store, &cx).map_err(|e| {
        ErrorBody::new(
            e.code(),
            format!("cannot read the status: {e}"),
            e.hint().map(str::to_owned),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{Peer, allowed, not_operator, peer_of};

    #[test]
    fn only_the_operator_s_uid_and_agentd_s_own_are_peers() {
        // Uids: 1000 the operator's, 1001 agentd's, 1002 a tool user's.
        assert_eq!(peer_of(1000, 1000, 1001), Some(Peer::Operator));
        assert_eq!(peer_of(1001, 1000, 1001), Some(Peer::Agentd));
        assert_eq!(peer_of(1002, 1000, 1001), None);
        assert_eq!(peer_of(1000, 1000, 1000), Some(Peer::Operator), "M0-M2: one uid");
    }

    #[test]
    fn a_peer_with_no_uid_is_refused_like_any_other() {
        let me = nix::unistd::getuid().as_raw();
        assert_eq!(allowed(Some(me), me), Some(Peer::Operator));
        assert_eq!(allowed(Some(me.wrapping_add(2)), me), None);
        assert_eq!(allowed(None, me), None);
    }

    #[test]
    fn a_peer_that_is_not_the_operator_gets_not_operator_and_a_hint() {
        let body = not_operator(Some(4242), "exedev");
        assert_eq!(body.code, "not_operator");
        assert_eq!(body.error, "uid 4242 is not the operator; agentd answers only exedev");
        assert_eq!(body.hint.as_deref(), Some("run daffy as exedev, without sudo"));
        // A peer the kernel gives no uid for still gets a line.
        let body = not_operator(None, "exedev");
        assert_eq!(body.code, "not_operator");
        assert!(body.error.starts_with("a peer with no uid is not the operator"), "{body:?}");
    }
}
