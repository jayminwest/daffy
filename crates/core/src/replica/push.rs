//! agentd's side of a push: the start check and the next batch. The task
//! that sends them (wake on commit, heartbeat, backoff, alerts) is agentd's.

use std::collections::BTreeSet;
use std::ops::Bound;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use super::{After, Push, PushAgent, Refusal, Reject, Rewrite, State, WireBlob};
use crate::Seq;
use crate::log::{EventKind, LogError, Row, Store, purged_seqs};

/// Step 1 of the replication task: whether this log may send to a replica
/// in `state`. `Ok(Ok(after))` is the cursor of the first push;
/// `Ok(Err(why))` means never send (`replication_rejected`): fleetd has a
/// higher epoch (this disk is from before a restore), or more rows than
/// this log, or another row at `replicated_seq` (a clone).
///
/// # Errors
///
/// Reads of the log.
pub fn check_start(store: &Store, state: &State) -> Result<Result<After, String>, LogError> {
    let epoch = store.agent()?.epoch;
    if let Some(theirs) = state.epoch
        && theirs > epoch
    {
        return Ok(Err(format!(
            "stale_epoch: fleetd accepts epoch {theirs}, this log has epoch {epoch}"
        )));
    }
    let seq = state.replicated_seq;
    let last = store.last_seq()?;
    if seq > last {
        return Ok(Err(format!("diverged: fleetd has seq {seq}, this log ends at {last}")));
    }
    let ours = if seq.get() == 0 {
        Row::none_hash()
    } else {
        store.row(seq)?.map_or_else(Row::none_hash, |r| r.hash())
    };
    if ours != state.last_hash && !purged_after(store, seq)? {
        return Ok(Err(format!("diverged: the row at seq {seq} differs from fleetd's")));
    }
    Ok(Ok(After { seq, hash: state.last_hash.clone() }))
}

/// After fleetd refused the push that started at `sent`: where to go on
/// from, if anywhere. Only a `diverged` to a resend (`sent` below fleetd's
/// `replicated_seq`) may go on: a purge since the first send rewrote rows
/// that fleetd has, and their `events_purged` is not on fleetd yet. Then
/// the start check against the refusal's row decides, as [`check_start`]
/// does: `Some` is the cursor at fleetd's row. `None`: never send again
/// (`replication_rejected`).
///
/// # Errors
///
/// Reads of the log.
pub fn resume(store: &Store, sent: &After, refusal: &Refusal) -> Result<Option<After>, LogError> {
    if refusal.error != Reject::Diverged || sent.seq >= refusal.replicated_seq {
        return Ok(None);
    }
    let state = State {
        epoch: None,
        replicated_seq: refusal.replicated_seq,
        last_hash: refusal.last_hash.clone(),
    };
    Ok(check_start(store, &state)?.ok())
}

/// Whether an `events_purged` after `seq` rewrote it: its new payload is
/// not on fleetd yet, so the hashes may differ.
fn purged_after(store: &Store, seq: Seq) -> Result<bool, LogError> {
    let later = store.read((Bound::Excluded(seq), Bound::Unbounded))?;
    Ok(later.iter().any(|e| matches!(&e.kind, EventKind::EventsPurged(p) if p.seqs.contains(&seq))))
}

/// The next push after `after`: the rows that follow, oldest first, up to
/// `max_bytes` of payloads, blobs and rewrites (at least one row when there
/// is one); the blobs those rows refer to that the log still has; and the
/// new payload of each seq an `events_purged` among them lists. No rows: a
/// heartbeat.
///
/// # Errors
///
/// Reads of the log.
pub fn batch(store: &Store, after: &After, max_bytes: u64) -> Result<Push, LogError> {
    let agent = store.agent()?;
    let (mut events, mut blobs, mut rewrites) = (Vec::new(), Vec::new(), Vec::new());
    let mut seen = BTreeSet::new();
    let mut bytes = 0u64;
    for row in store.rows(after.seq, max_bytes)? {
        let mut add = row.payload.len() as u64;
        let mut blob = None;
        if let Some(hash) = row.blob()?
            && !seen.contains(&hash)
            && let Some(b) = store.get_blob(&hash)?
        {
            add += (b.len() as u64).div_ceil(3) * 4;
            blob = Some(WireBlob { hash, size: b.len() as u64, bytes_b64: STANDARD.encode(&b) });
        }
        let mut rw = Vec::new();
        for seq in purged_seqs(&row)?.unwrap_or_default() {
            if let Some(r) = store.row(seq)? {
                add += r.payload.len() as u64;
                rw.push(Rewrite { seq, payload: r.payload });
            }
        }
        if !events.is_empty() && bytes + add > max_bytes {
            break;
        }
        bytes += add;
        if let Some(b) = blob {
            seen.insert(b.hash.clone());
            blobs.push(b);
        }
        rewrites.extend(rw);
        events.push(row);
    }
    Ok(Push {
        epoch: agent.epoch,
        agent: PushAgent { name: agent.name, created_at: agent.created_at, parent: agent.parent },
        after: after.clone(),
        events,
        blobs,
        rewrites,
        agent_seq: store.last_seq()?,
    })
}
