//! Each agent's status (`fleetd/supervision.md`, "Agent status"): the pure
//! [`status`] over [`Inputs`], the parsers of exe.dev's answers (`ls
//! --json`, `systemctl show`), the replica's part of an agent's view, and
//! the texts of the `agent_down` and `fleet_silent` alerts.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

use crate::{Seq, Timestamp};

/// One agent's status: the first row of the table that holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The VM is not `running`: `vm_<state>`.
    Vm(String),
    /// The operator killed the agent (`fleetd/dashboard.md`, "Kill and
    /// start"): no `agent_down` while it is.
    Stopped,
    Failed,
    CrashLoop,
    Silent,
    Rejected,
    Held,
    Paused,
    /// A step is in flight and its last model call failed on a down
    /// upstream: the agent waits for that upstream to answer (O26).
    Waiting(Waiting),
    Working,
    Idle,
}

/// An agent's wait on a down upstream (`fleetd/supervision.md`, "Agent
/// status"): the upstream its last call pinned, the open outage's start,
/// and the calls it made in the outage. A wait needs no operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub upstream: String,
    pub since: Timestamp,
    /// The agent's calls pinned to `upstream` since `since`.
    pub tries: u64,
}

impl Status {
    /// `failed`, `crash_loop` and `silent` raise `agent_down`.
    #[must_use]
    pub fn is_down(&self) -> bool {
        matches!(self, Self::Failed | Self::CrashLoop | Self::Silent)
    }

    /// The row of the status table, from 0 (`vm_<state>`) to 10 (`idle`):
    /// the dashboard sorts agents by it, so those that need the operator
    /// come first.
    #[must_use]
    pub fn rank(&self) -> u8 {
        match self {
            Self::Vm(_) => 0,
            Self::Stopped => 1,
            Self::Failed => 2,
            Self::CrashLoop => 3,
            Self::Silent => 4,
            Self::Rejected => 5,
            Self::Held => 6,
            Self::Paused => 7,
            Self::Waiting(_) => 8,
            Self::Working => 9,
            Self::Idle => 10,
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Vm(state) => return write!(f, "vm_{state}"),
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::CrashLoop => "crash_loop",
            Self::Silent => "silent",
            Self::Rejected => "rejected",
            Self::Held => "held",
            Self::Paused => "paused",
            Self::Waiting(_) => "waiting",
            Self::Working => "working",
            Self::Idle => "idle",
        };
        f.write_str(s)
    }
}

impl Serialize for Status {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// `systemctl show agentd -p ActiveState,SubState,Result,NRestarts,ExecMainStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Unit {
    pub active_state: String,
    pub sub_state: String,
    pub result: String,
    pub n_restarts: u32,
    /// The exit code of agentd's last run.
    pub exec_main_status: i32,
}

impl Unit {
    /// The `KEY=value` lines of `systemctl show`; a missing key is empty.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut u = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once('=') else { continue };
            match key {
                "ActiveState" => value.clone_into(&mut u.active_state),
                "SubState" => value.clone_into(&mut u.sub_state),
                "Result" => value.clone_into(&mut u.result),
                "NRestarts" => u.n_restarts = value.parse().unwrap_or(0),
                "ExecMainStatus" => u.exec_main_status = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        u
    }

    #[must_use]
    pub fn failed(&self) -> bool {
        self.active_state == "failed"
    }
}

/// What [`status`] decides on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent rows of the status table")]
pub struct Inputs {
    /// The VM's state from `ls --json`; `None` while unknown.
    pub vm: Option<String>,
    /// The unit, probed once the agent is silent.
    pub unit: Option<Unit>,
    /// How much `NRestarts` grew in the last `supervision.silent_after`.
    pub restarts: u32,
    /// The last request from the agent (any route), or fleetd's start.
    pub last_contact: Timestamp,
    /// fleetd has had a request from the agent, ever (its replica, or
    /// since fleetd's start). Not yet: added, not provisioned.
    pub heard: bool,
    pub now: Timestamp,
    pub silent_after: Duration,
    /// A replica push was refused (not `behind`) and none accepted since.
    pub rejected: bool,
    /// In `stops`.
    pub stopped: bool,
    pub held: bool,
    /// The replica's projection.
    pub paused: bool,
    /// The wait on a down upstream, when the agent's last call is an
    /// upstream-down failure (`fleetd/supervision.md`, "Agent status").
    pub waiting: Option<Waiting>,
    pub working: bool,
}

/// Whether `status` raises `agent_down`: a down status of an agent that
/// fleetd has heard from. One never heard from is not provisioned yet.
#[must_use]
pub fn raises_down(i: &Inputs, status: &Status) -> bool {
    i.heard && status.is_down()
}

/// The status table, in order: the first row that holds.
#[must_use]
pub fn status(i: &Inputs) -> Status {
    if let Some(vm) = i.vm.as_deref().filter(|s| *s != "running") {
        return Status::Vm(vm.to_owned());
    }
    if i.stopped {
        return Status::Stopped;
    }
    if i.unit.as_ref().is_some_and(Unit::failed) {
        return Status::Failed;
    }
    if i.restarts >= 3 {
        return Status::CrashLoop;
    }
    if i.now.saturating_since(i.last_contact) > i.silent_after {
        return Status::Silent;
    }
    if i.rejected {
        return Status::Rejected;
    }
    if i.held {
        return Status::Held;
    }
    if i.paused {
        return Status::Paused;
    }
    if i.working {
        return match &i.waiting {
            Some(waiting) => Status::Waiting(waiting.clone()),
            None => Status::Working,
        };
    }
    Status::Idle
}

/// The VMs of `ls --json`, name to status. exe.dev answers
/// `{"vms": [{"vm_name", "status", ...}]}` (`vm-live` exe-api-ls); it also
/// takes a list at the top or under any key, and `name` or `state`.
///
/// # Errors
///
/// Output that is not JSON or has no such list.
pub fn vms(text: &str) -> Result<BTreeMap<String, String>, String> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("exe.dev ls --json is not JSON: {e}"))?;
    let list = match &v {
        Value::Array(list) => Some(list),
        Value::Object(map) => map.values().find_map(Value::as_array),
        _ => None,
    };
    let list = list.ok_or("exe.dev ls --json has no list of VMs")?;
    let field = |vm: &Value, keys: &[&str]| {
        keys.iter().find_map(|k| vm.get(*k).and_then(Value::as_str)).map(str::to_owned)
    };
    Ok(list
        .iter()
        .filter_map(|vm| Some((field(vm, &["name", "vm_name"])?, field(vm, &["status", "state"])?)))
        .collect())
}

/// agentd's exit codes (`agentd/startup.md`, "Exit codes"): the name from
/// [`crate::exit`] and the operator's action.
#[must_use]
pub fn exit_code(code: i32, agent: &str) -> (&'static str, String) {
    use crate::exit;
    let action = match u8::try_from(code).unwrap_or(exit::ERROR) {
        exit::OK => "none".into(),
        exit::USAGE => "read the hint in the journal lines".into(),
        exit::NOT_FOUND => format!("run agentd init on {agent}'s VM, or daffy restore {agent}"),
        exit::CONFLICT => format!("stop the other agentd on {agent}'s VM"),
        exit::INVALID => "fix the definition (daffy def push)".into(),
        exit::LOG_TOO_NEW => format!("deploy a newer binary to {agent}"),
        exit::DB_CORRUPT => {
            format!("run daffy restore {agent}, then sudo daffy-restore on its VM")
        }
        _ => "read the journal lines".into(),
    };
    (exit::name(code), action)
}

/// The text of a `fleet_silent` alert: every watched agent stopped reaching
/// fleetd at once, so no agent's own agentd is at fault (daffy-3666cd).
#[must_use]
pub fn fleet_silent(agents: &[&str]) -> String {
    format!(
        "every agent stopped reaching fleetd at once ({}): the fleetd integration is down, or \
         the fleet VM's network. The agents' own agentd may be fine. Check the integration on \
         the fleet VM (exe.dev integrations).",
        agents.join(", ")
    )
}

/// The text of an `agent_down` alert for `status`, with the unit and the
/// last journal lines when fleetd has them.
#[must_use]
pub fn agent_down(agent: &str, status: &Status, unit: Option<&Unit>, journal: &str) -> String {
    let mut text = match (status, unit) {
        (Status::Failed, Some(u)) if u.result == "start-limit-hit" => format!(
            "agent {agent} is down: agentd hit systemd's start limit (last exit {}). Do: read the journal lines, then systemctl reset-failed agentd on its VM",
            u.exec_main_status
        ),
        (Status::Failed, Some(u)) => {
            let (name, action) = exit_code(u.exec_main_status, agent);
            format!(
                "agent {agent} is down: agentd exited with {} ({name}). Do: {action}",
                u.exec_main_status
            )
        }
        (Status::CrashLoop, u) => {
            let last = u.map_or(0, |u| u.exec_main_status);
            let (name, action) = exit_code(last, agent);
            format!(
                "agent {agent} restarts in a loop: agentd exited with {last} ({name}). Do: {action}"
            )
        }
        _ => format!(
            "agent {agent} is silent: no request from it in supervision.silent_after. Do: check its VM (ssh {agent} systemctl status agentd)"
        ),
    };
    let journal = journal.trim();
    if !journal.is_empty() {
        text.push_str("\nLast lines:\n");
        text.push_str(journal);
    }
    text
}

/// The replica's part of an agent's view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplicaView {
    pub replicated_seq: Seq,
    pub agent_seq: Seq,
    /// The last accepted replica request.
    pub last_contact: Option<Timestamp>,
    /// The replica's projection: the last pause has no later resume.
    pub paused: bool,
    /// A step is in flight in the replica.
    pub working: bool,
    /// The last `agentd_started`: its time and binary.
    pub started: Option<(Timestamp, String)>,
}

impl Default for ReplicaView {
    fn default() -> Self {
        Self {
            replicated_seq: Seq(0),
            agent_seq: Seq(0),
            last_contact: None,
            paused: false,
            working: false,
            started: None,
        }
    }
}

/// The view of the replica at `path`, read-only (its writer is the
/// replication feature). An agent without a replica has the default.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn replica_view(path: &Path) -> rusqlite::Result<ReplicaView> {
    if !path.exists() {
        return Ok(ReplicaView::default());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    let seq = |n: i64| Seq(u64::try_from(n).unwrap_or(0));
    let (replicated, agent_seq, contact): (i64, i64, i64) =
        conn.query_row("SELECT replicated_seq, agent_seq, last_contact FROM replica", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let last_pause: Option<String> = conn
        .query_row(
            "SELECT kind FROM events WHERE kind IN ('agent_paused', 'agent_resumed')
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let working: Option<i64> = conn
        .query_row("SELECT 1 FROM steps WHERE completed_seq IS NULL LIMIT 1", [], |r| r.get(0))
        .optional()?;
    let started: Option<(i64, String)> = conn
        .query_row(
            "SELECT ts, json_extract(payload, '$.binary') FROM events
             WHERE kind = 'agentd_started' ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())),
        )
        .optional()?;
    Ok(ReplicaView {
        replicated_seq: seq(replicated),
        agent_seq: seq(agent_seq),
        last_contact: (contact > 0).then_some(Timestamp(contact)),
        paused: last_pause.as_deref() == Some("agent_paused"),
        working: working.is_some(),
        started: started.map(|(ts, binary)| (Timestamp(ts), binary)),
    })
}

/// An agent's model calls in the last 24 h (`model_calls`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub calls: u64,
    pub cost_micros: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    /// Cache reads over every input token, 0 to 1; `None` with no input.
    #[must_use]
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let all = self.input_tokens + self.cache_read + self.cache_write;
        #[expect(clippy::cast_precision_loss, reason = "a ratio of token counts")]
        let rate = (all > 0).then(|| self.cache_read as f64 / all as f64);
        rate
    }
}

/// `agent`'s [`Usage`] in the 24 h before `now`: its own calls and its
/// descendants' (`<agent>/…`, the roll-up of `fleetd/model-proxy.md`,
/// "Budgets").
///
/// The descendants are the half-open range `[?1 || '/', ?1 || '0')` (`'0'`
/// is the byte after `'/'`), which holds exactly the calls of the paths
/// that start with `<agent>/` and lets SQLite read them from
/// `model_calls_agent_time` (daffy-215b1a); a `substr()` match scans.
///
/// # Errors
///
/// SQLite failures.
pub fn usage(db: &Connection, agent: &str, now: Timestamp) -> rusqlite::Result<Usage> {
    let since = now.as_millis() - crate::proxy::DAY_MS;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    db.query_row(
        "SELECT COUNT(*), COALESCE(SUM(cost_micros), 0), COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0), COALESCE(SUM(cache_read), 0),
                COALESCE(SUM(cache_write), 0)
         FROM model_calls WHERE started_at > ?2
           AND (agent = ?1 OR (agent >= ?1 || '/' AND agent < ?1 || '0'))",
        rusqlite::params![agent, since],
        |r| {
            Ok(Usage {
                calls: n(r.get(0)?),
                cost_micros: n(r.get(1)?),
                input_tokens: n(r.get(2)?),
                output_tokens: n(r.get(3)?),
                cache_read: n(r.get(4)?),
                cache_write: n(r.get(5)?),
            })
        },
    )
}

/// The upstream of `agent`'s most recent call that reported one
/// (`fleetd/model-proxy.md`, "Calls table"): the upstream that served it,
/// not the definition's pin. Rows after `since` only; `None` with none.
///
/// # Errors
///
/// SQLite failures.
pub fn upstream(
    db: &Connection,
    agent: &str,
    since: Option<Timestamp>,
) -> rusqlite::Result<Option<String>> {
    let since = since.map_or(i64::MIN, Timestamp::as_millis);
    db.query_row(
        "SELECT upstream FROM model_calls
         WHERE agent = ?1 AND started_at > ?2 AND upstream IS NOT NULL
         ORDER BY started_at DESC, id DESC LIMIT 1",
        rusqlite::params![agent, since],
        |r| r.get(0),
    )
    .optional()
}
