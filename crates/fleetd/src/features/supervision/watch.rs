//! The watch (start step 6, "the supervision loop"): each tick it copies
//! replica alerts, probes the unit of each silent agent, raises
//! `agent_down` once per episode, and every `supervision.vm_poll` asks
//! exe.dev for the VMs. [`view`] is one agent's [`View`], for
//! `fleet_status`, the tick and the dashboard. Every watched agent down at
//! once is one `fleet_silent` alert, and no agent's `agent_down` is raised
//! while a fleet outage alert is open (daffy-3666cd).

use std::time::Duration;

use daffy_core::fleet::definitions as defs;
use daffy_core::fleet::supervision::status::{self, ReplicaView, Usage};
use daffy_core::fleet::supervision::{self as sup, Inputs, Status, Unit, acks, alerts};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::proxy::provider_down;
use daffy_core::{Seq, Timestamp, replica};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use super::{Probe, Sup};
use crate::blocking;
use crate::exe_api::{ExecError, SW};
use crate::fleet::error_body;
use crate::vm_driver::{Driver, DriverKind, VmDriver as _};

/// How often the watch looks.
const TICK: Duration = Duration::from_secs(1);
/// The code of an outage of `daffy-exe-api` (`fleetd/supervision.md`, "Failures").
pub(super) const EXE_API_DOWN: &str = alerts::OUTAGE;
const AGENT_DOWN: &str = "agent_down";

pub(super) async fn run(s: Sup) {
    // The first `ls` waits one `vm_poll`: until then a VM's state is unknown.
    let mut poll_at = tokio::time::Instant::now() + s.fleet.settings().vm_poll;
    loop {
        tokio::time::sleep(TICK).await;
        if tokio::time::Instant::now() >= poll_at {
            poll_vms(&s).await;
            poll_at = tokio::time::Instant::now() + s.fleet.settings().vm_poll;
        }
        let f = s.fleet.clone();
        let agents = blocking(move || {
            let db = f.reader().map_err(|e| error_body(&e))?;
            sup::agents(db.db()).map_err(|e| error_body(&e))
        })
        .await
        .unwrap_or_default();
        let mut looks = Vec::with_capacity(agents.len());
        for agent in agents {
            let Ok(name) = AgentName::parse(&agent) else { continue };
            if let Some(look) = observe(&s, &name).await {
                looks.push(look);
            }
        }
        // Every agent down at once is one fleet alert, and it is raised
        // before the agents' own (daffy-3666cd).
        fleet_silent(&s, &looks).await;
        let outage = outage_open(&s).await;
        for look in &looks {
            announce(&s, look, outage).await;
        }
    }
}

/// One agent's look: its replica alerts, a probe if silent, and its
/// `agent_down` episode, which [`announce`] raises.
async fn observe(s: &Sup, agent: &AgentName) -> Option<Look> {
    let (f, a) = (s.fleet.clone(), agent.clone());
    let _ = blocking(move || {
        let path = replica::file(f.data(), a.as_str());
        f.write(|db| alerts::scan(db, &a, &path)).map_err(|e| error_body(&e))
    })
    .await;
    let (mut now, mut down) = status_of(s, agent).await?;
    if now == Status::Silent && probe_due(s, agent.as_str()) {
        probe(s, agent.as_str()).await;
        (now, down) = status_of(s, agent).await.unwrap_or((now, down));
    }
    let name = agent.as_str();
    let mut seen = s.seen();
    let episode = if down {
        if seen.down.insert(name.to_owned()) {
            Episode::Fresh
        } else if seen.folded.contains(name) {
            Episode::Folded
        } else {
            Episode::Announced
        }
    } else {
        seen.down.remove(name);
        seen.folded.remove(name);
        Episode::Up
    };
    let unit = seen.probes.get(name).map(|p| p.unit.clone());
    drop(seen);
    Some(Look { agent: agent.clone(), status: now, episode, unit })
}

/// One agent's look, before its alert: where its `agent_down` episode
/// stands.
struct Look {
    agent: AgentName,
    status: Status,
    episode: Episode,
    unit: Option<Unit>,
}

/// Where one agent's `agent_down` episode stands.
#[derive(Clone, Copy)]
enum Episode {
    /// Up: no episode.
    Up,
    /// This look started it: an `agent_down` to raise.
    Fresh,
    /// Raised already.
    Announced,
    /// Folded under an open fleet outage alert: raised when the operator
    /// acks that (daffy-3666cd).
    Folded,
}

/// The agent's `agent_down`, once: a new episode, or one folded under a
/// fleet outage alert that the operator has acked since (daffy-3666cd).
/// While `outage`, an episode waits folded under that alert instead.
async fn announce(s: &Sup, look: &Look, outage: bool) {
    let name = look.agent.as_str();
    match look.episode {
        Episode::Up | Episode::Announced => return,
        Episode::Fresh | Episode::Folded if outage => {
            s.seen().folded.insert(name.to_owned());
            return;
        }
        Episode::Fresh | Episode::Folded => {}
    }
    s.seen().folded.remove(name);
    let journal = if matches!(look.status, Status::Failed | Status::CrashLoop) {
        match s.driver.as_ref() {
            Driver::ExeDev(_) => s
                .exe
                .exec(&format!("ssh {name} {SW}/journalctl -u agentd -n 20 -o cat"))
                .await
                .unwrap_or_default(),
            Driver::Aws(_) => {
                s.driver.journal_tail(name, "agentd", 20).await.unwrap_or_default()
            }
        }
    } else {
        String::new()
    };
    let text = status::agent_down(name, &look.status, look.unit.as_ref(), &journal);
    super::raise(&s.fleet, name, AGENT_DOWN, text).await;
}

/// Every watched agent down at once is one fleet alert, not one per agent:
/// the fleetd integration or the fleet's network is down, and no agent's
/// own agentd is at fault (daffy-3666cd).
async fn fleet_silent(s: &Sup, looks: &[Look]) {
    if looks.len() < 2 || looks.iter().any(|l| matches!(l.episode, Episode::Up)) {
        return;
    }
    let names: Vec<&str> = looks.iter().map(|l| l.agent.as_str()).collect();
    let text = status::fleet_silent(&names);
    let quiet = s.fleet.settings().alert_quiet;
    super::raise_every(&s.fleet, None, alerts::FLEET_SILENT, text, quiet).await;
}

/// Whether a fleet outage alert is open: what a per-agent outage folds
/// under (daffy-3666cd).
async fn outage_open(s: &Sup) -> bool {
    let f = s.fleet.clone();
    blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        acks::outage_open(db.db()).map_err(|e| error_body(&e))
    })
    .await
    .unwrap_or(false)
}

/// The agent's status, and whether it raises `agent_down`.
async fn status_of(s: &Sup, agent: &AgentName) -> Option<(Status, bool)> {
    let (s, a) = (s.clone(), agent.clone());
    blocking(move || {
        let db = s.fleet.reader().map_err(|e| error_body(&e))?;
        let (view, down) = view(&s, &db, &a);
        Ok((view.status, down))
    })
    .await
    .ok()
}

/// A silent agent is probed every third of `silent_after`.
fn probe_due(s: &Sup, agent: &str) -> bool {
    let now = s.fleet.clock().now();
    let every = s.fleet.settings().silent_after / 3;
    s.seen().probes.get(agent).is_none_or(|p| now.saturating_since(p.at) >= every)
}

async fn probe(s: &Sup, agent: &str) {
    let unit = match s.driver.as_ref() {
        Driver::ExeDev(_) => probe_exe_dev(s, agent).await,
        Driver::Aws(_) => probe_aws(s, agent).await,
    };
    let Some(unit) = unit else { return };
    let now = s.fleet.clock().now();
    let window = s.fleet.settings().silent_after;
    let mut seen = s.seen();
    let probe = seen.probes.entry(agent.to_owned()).or_insert_with(|| Probe {
        at: now,
        unit: Unit::default(),
        samples: Vec::new(),
    });
    probe.at = now;
    probe.samples.retain(|(at, _)| now.saturating_since(*at) <= window);
    probe.samples.push((now, unit.n_restarts));
    probe.unit = unit;
}

/// The probe through `daffy-exe-api` (`--vm-driver exe-dev`): the unit's
/// `systemctl show` output, or `None` when the command failed.
async fn probe_exe_dev(s: &Sup, agent: &str) -> Option<Unit> {
    let answer = s.exe.exec(&probe_command(agent)).await;
    // A command that ran and failed (the VM is stopping) is no outage.
    exe_api(s, !matches!(answer, Err(ExecError::Api(_)))).await;
    let text = answer.ok()?;
    Some(Unit::parse(&text))
}

/// The probe through the VM driver (`--vm-driver aws`): `unit_status` of
/// `agentd`, mapped to supervision's [`Unit`].
async fn probe_aws(s: &Sup, agent: &str) -> Option<Unit> {
    let answer = s.driver.unit_status(agent, "agentd").await;
    // A command that ran and failed (the VM is stopping) is no outage.
    exe_api(s, !matches!(&answer, Err(e) if e.is_outage())).await;
    let state = answer.ok()?;
    Some(Unit {
        active_state: state.active,
        sub_state: state.sub,
        result: state.result.unwrap_or_default(),
        n_restarts: state.restarts.unwrap_or(0),
        exec_main_status: 0,
    })
}

/// The probe of a silent agent's unit (`fleetd/supervision.md`, "exe.dev access").
/// `vm-live` exe-api-probe runs the same command.
fn probe_command(agent: &str) -> String {
    format!(
        "ssh {agent} {SW}/systemctl show agentd -p ActiveState,SubState,Result,NRestarts,ExecMainStatus"
    )
}

/// Records whether `daffy-exe-api` answered; the first failure of an
/// outage raises one alert.
pub(super) async fn exe_api(s: &Sup, ok: bool) {
    let first = {
        let mut seen = s.seen();
        let first = !ok && !seen.exe_down;
        seen.exe_down = !ok;
        first
    };
    if first {
        let text = match s.driver.kind() {
            DriverKind::ExeDev => {
                "fleetd cannot reach daffy-exe-api: VM and unit states are unknown, so a silent agent stays silent. Check the integration on the fleet VM (exe.dev integrations)."
            }
            DriverKind::Aws => {
                "fleetd cannot reach EC2 or SSM: VM and unit states are unknown, so a silent agent stays silent. Check the fleet VM's AWS credentials, IAM role and network."
            }
        };
        let quiet = s.fleet.settings().alert_quiet;
        super::raise_every(&s.fleet, None, EXE_API_DOWN, text.into(), quiet).await;
    }
}

async fn poll_vms(s: &Sup) {
    match s.driver.as_ref() {
        Driver::ExeDev(_) => {
            let answer = s
                .exe
                .exec("ls --json")
                .await
                .map_err(|e| e.to_string())
                .and_then(|t| status::vms(&t));
            exe_api(s, answer.is_ok()).await;
            if let Ok(vms) = answer {
                s.seen().vms = Some(vms);
            }
        }
        Driver::Aws(_) => {
            let answer = s.driver.list_agents().await;
            exe_api(s, answer.is_ok()).await;
            if let Ok(agents) = answer {
                let vms = agents.into_iter().map(|vm| (vm.name, vm.state)).collect();
                s.seen().vms = Some(vms);
            }
        }
    }
}

/// One agent's status and view (`fleetd/supervision.md`, "Agent status"):
/// the JSON of `fleet_status`, and what the dashboard shows.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct View {
    pub agent: String,
    pub status: Status,
    /// The reason of each mark.
    pub held: Option<String>,
    pub stopped: Option<String>,
    pub rejected: Option<String>,
    pub vm: Option<String>,
    pub unit: Option<Unit>,
    pub last_contact: Timestamp,
    pub replicated_seq: Seq,
    pub agent_seq: Seq,
    pub lag: u64,
    /// The running and the latest definition version.
    pub running: Option<u64>,
    pub latest: Option<u64>,
    #[serde(serialize_with = "started_json")]
    pub started: Option<(Timestamp, String)>,
    #[serde(serialize_with = "usage_json")]
    pub usage: Usage,
    /// The upstream that served its most recent call of the last 24 h that
    /// reported one; `None` with none, and left out of the JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    /// The code of each open alert, once.
    pub alerts: Vec<String>,
}

/// One agent's view from `db` (a reader), its replica and what fleetd has
/// seen; with whether its status raises `agent_down`.
pub(super) fn view(s: &Sup, db: &FleetDb, agent: &AgentName) -> (View, bool) {
    let name = agent.as_str();
    let now = s.fleet.clock().now();
    let path = replica::file(s.fleet.data(), name);
    let rv = status::replica_view(&path).unwrap_or_default();
    let held = sup::held(db.db(), name).ok().flatten();
    let stopped = sup::stopped(db.db(), name).ok().flatten();
    let rejected = sup::rejection(db.db(), name).ok().flatten();
    let marks =
        Marks { held: held.is_some(), stopped: stopped.is_some(), rejected: rejected.is_some() };
    let mut input = inputs(s, &rv, marks, name, now);
    if rv.working {
        input.waiting = provider_down::waiting(db.db(), name).ok().flatten();
    }
    let status = status::status(&input);
    let down = status::raises_down(&input, &status);
    let mut alerts: Vec<String> = Vec::new();
    for o in sup::acks::open(db.db(), Some(name)).unwrap_or_default() {
        if !alerts.contains(&o.alert.code) {
            alerts.push(o.alert.code);
        }
    }
    let view = View {
        agent: name.to_owned(),
        status,
        held,
        stopped,
        rejected,
        vm: input.vm,
        unit: input.unit,
        last_contact: input.last_contact,
        replicated_seq: rv.replicated_seq,
        agent_seq: rv.agent_seq,
        lag: rv.agent_seq.get().saturating_sub(rv.replicated_seq.get()),
        running: replica::running(&path).ok().flatten(),
        latest: defs::latest(db.db(), agent).ok().map(|v| v.meta.version),
        started: rv.started,
        usage: status::usage(db.db(), name, now).unwrap_or_default(),
        upstream: status::upstream(db.db(), name, Some(day_ago(now))).ok().flatten(),
        alerts,
    };
    (view, down)
}

/// The time 24 h before `now`: the window of [`Usage`] and the upstream.
fn day_ago(now: Timestamp) -> Timestamp {
    Timestamp(now.as_millis() - daffy_core::proxy::DAY_MS)
}

#[expect(clippy::ref_option, reason = "serde's serialize_with takes &T")]
fn started_json<S: Serializer>(v: &Option<(Timestamp, String)>, s: S) -> Result<S::Ok, S::Error> {
    v.as_ref().map(|(ts, binary)| json!({"ts": ts, "binary": binary})).serialize(s)
}

fn usage_json<S: Serializer>(u: &Usage, s: S) -> Result<S::Ok, S::Error> {
    usage_value(u).serialize(s)
}

/// The `usage` of a view: an agent's, or a child's (`fleet_status`).
pub(super) fn usage_value(u: &Usage) -> Value {
    json!({
        "calls": u.calls,
        "cost": daffy_core::units::Usd(u.cost_micros).to_string(),
        "input_tokens": u.input_tokens,
        "output_tokens": u.output_tokens,
        "cache_read": u.cache_read,
        "cache_write": u.cache_write,
        "cache_hit_rate": u.cache_hit_rate(),
    })
}

/// The operator's and replication's marks on an agent, from `fleet.db`.
#[derive(Clone, Copy)]
struct Marks {
    held: bool,
    stopped: bool,
    rejected: bool,
}

fn inputs(s: &Sup, r: &ReplicaView, m: Marks, agent: &str, now: Timestamp) -> Inputs {
    let seen = s.seen();
    let heard = r.last_contact.is_some() || seen.contact.contains_key(agent);
    let contact = [Some(s.started), r.last_contact, seen.contact.get(agent).copied()]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(s.started);
    // A probe counts while the agent has not been heard from since.
    let probe = seen.probes.get(agent).filter(|p| p.at >= contact);
    let restarts = probe.map_or(0, |p| {
        let first = p.samples.first().map_or(0, |(_, n)| *n);
        p.unit.n_restarts.saturating_sub(first)
    });
    Inputs {
        vm: seen.vms.as_ref().and_then(|v| v.get(agent).cloned()),
        unit: probe.map(|p| p.unit.clone()),
        restarts,
        last_contact: contact,
        heard,
        now,
        silent_after: s.fleet.settings().silent_after,
        rejected: m.rejected,
        stopped: m.stopped,
        held: m.held,
        paused: r.paused,
        waiting: None,
        working: r.working,
    }
}
