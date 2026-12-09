//! The detail of each `fleet_events` kind (`fleetd/supervision.md`,
//! "fleetd's log"). The row's agent leads the detail.

use std::time::Duration;

use super::{LogLine, Tone};
use crate::fleet::auth::LoginRefused;
use crate::fleet::definitions::DefinitionSaved;
use crate::fleet::supervision::acks::AlertAcked;
use crate::fleet::supervision::{
    AgentHeld, AgentReleased, AgentStarted, AgentStopped, CommandApplied, KillSwitchCleared,
    KillSwitchSet,
};
use crate::fleet::{Alert, CommandQueued, FleetEvent, FleetKind, FleetdStarted};
use crate::proxy::calls::FleetBudgetSet;
use crate::replica::{ReplicaRebuilt, RestoreStarted};
use crate::timefmt::{self, Zone};

/// `e` as a line, the time in `zone`. A kind or version this binary cannot
/// read shows its payload JSON.
#[must_use]
pub fn fleet(e: &FleetEvent, zone: &Zone) -> LogLine {
    let (detail, tone) = summary(e).unwrap_or_else(|| (e.payload.clone(), Tone::Plain));
    let detail = match &e.agent {
        Some(agent) if detail.is_empty() => agent.clone(),
        Some(agent) => format!("{agent} {detail}"),
        None => detail,
    };
    LogLine::new(e.ts, zone, e.seq, &e.kind, Some(&e.actor), &detail, tone)
}

/// The payload as `K`, if the row is one.
fn get<K: FleetKind>(e: &FleetEvent) -> Option<K> {
    e.payload::<K>().ok().flatten()
}

fn summary(e: &FleetEvent) -> Option<(String, Tone)> {
    let reason = |r: String| Some((r, Tone::Plain));
    match e.kind.as_str() {
        FleetdStarted::KIND => get::<FleetdStarted>(e).and_then(|p| {
            let down = timefmt::duration(Duration::from_millis(p.down_ms));
            reason(format!("{}, down {down}", p.binary))
        }),
        Alert::KIND => get::<Alert>(e).map(|p| (format!("{}: {}", p.code, p.text), Tone::Alarm)),
        CommandQueued::KIND => get::<CommandQueued>(e)
            .and_then(|p| reason(format!("{} #{}: {}", p.op, p.id, p.reason))),
        CommandApplied::KIND => get::<CommandApplied>(e)
            .and_then(|p| reason(format!("{} #{} at seq {}", p.op, p.id, p.seq))),
        KillSwitchSet::KIND => get::<KillSwitchSet>(e).and_then(|p| reason(p.reason)),
        KillSwitchCleared::KIND => get::<KillSwitchCleared>(e).and_then(|p| reason(p.reason)),
        AgentHeld::KIND => get::<AgentHeld>(e).and_then(|p| reason(p.reason)),
        AgentReleased::KIND => get::<AgentReleased>(e).and_then(|p| reason(p.reason)),
        AgentStopped::KIND => get::<AgentStopped>(e).and_then(|p| reason(p.reason)),
        AgentStarted::KIND => get::<AgentStarted>(e).and_then(|p| reason(p.reason)),
        AlertAcked::KIND => {
            get::<AlertAcked>(e).and_then(|p| reason(format!("alert {}: {}", p.alert_seq, p.note)))
        }
        DefinitionSaved::KIND => get::<DefinitionSaved>(e).and_then(|p| {
            // The row's agent leads the line; a row without one names it here.
            let agent = if e.agent.is_some() { String::new() } else { format!("{} ", p.agent) };
            reason(format!("{agent}v{}", p.version))
        }),
        FleetBudgetSet::KIND => get::<FleetBudgetSet>(e).and_then(|p| {
            let usd = |v: Option<String>| v.map_or_else(|| "off".to_owned(), |v| format!("${v}"));
            reason(format!("{} -> {}", usd(p.old), usd(p.new)))
        }),
        LoginRefused::KIND => get::<LoginRefused>(e).and_then(|p| {
            let user = if p.user.is_empty() { "no login" } else { p.user.as_str() };
            reason(format!("{}: {user} {}", p.code, p.path))
        }),
        RestoreStarted::KIND => get::<RestoreStarted>(e).and_then(|p| {
            reason(format!("epoch {}, replicated seq {}", p.epoch, p.replicated_seq))
        }),
        ReplicaRebuilt::KIND => get::<ReplicaRebuilt>(e).and_then(|p| {
            reason(format!("epoch {}, replicated seq {}", p.epoch, p.replicated_seq))
        }),
        _ => None,
    }
}
