//! Alerts (`core/log.md`, "Alerts"): a message to the operator about a fault.
//! One alert is three things: the event `alert_raised{code, text}`, a
//! `system` item with the same text in the same transaction
//! (`core/inbox.md`), and one line on agentd's stderr after the commit.
//!
//! The texts live here, one constructor per code, so every module raises the
//! same words. The core does no terminal IO: the caller gives the stderr sink.

use std::io::Write;
use std::path::Path;

use super::payloads::{AlertCode, AlertRaised};
use super::{EventKind, NewEvent, Result, Store, Tx};
use crate::units::Percent;
use crate::{Seq, Timestamp};

/// The chars of the unsent text that `unsent_reply` quotes.
const UNSENT_QUOTE: usize = 200;

impl AlertCode {
    /// The wire name, for example `disk_low`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Poisoned => "poisoned",
            Self::Paused => "paused",
            Self::CompactionFailed => "compaction_failed",
            Self::StateOverCap => "state_over_cap",
            Self::CompactionIneffective => "compaction_ineffective",
            Self::DefinitionInvalid => "definition_invalid",
            Self::DefinitionOverwritten => "definition_overwritten",
            Self::IdleContinueCap => "idle_continue_cap",
            Self::ChannelDown => "channel_down",
            Self::DiskLow => "disk_low",
            Self::FleetdUnreachable => "fleetd_unreachable",
            Self::UpstreamDown => "upstream_down",
            Self::ReplicationLag => "replication_lag",
            Self::ReplicationRejected => "replication_rejected",
            Self::UnsentReply => "unsent_reply",
            Self::ModelRefused => "model_refused",
            Self::MaxTokensCuts => "max_tokens_cuts",
            Self::ContextPluginFailed => "context_plugin_failed",
        }
    }
}

impl AlertRaised {
    fn new(code: AlertCode, text: String) -> Self {
        Self { code, text }
    }

    /// `poisoned`, raised by core/step.
    #[must_use]
    pub fn poisoned(step_id: Seq, tool: &str, crashes: u32) -> Self {
        let text = format!(
            "step {step_id} ({tool}) crashed agentd {crashes} times and will not run again."
        );
        Self::new(AlertCode::Poisoned, text)
    }

    /// `paused`, raised by agentd/loop.
    #[must_use]
    pub fn paused(reason: &str) -> Self {
        let text = format!(
            "agent paused by agentd: {reason}. Run 'daffy resume' after you fix the cause."
        );
        Self::new(AlertCode::Paused, text)
    }

    /// `compaction_failed`, raised by core/compaction.
    #[must_use]
    pub fn compaction_failed(in_a_row: u32, error: &str) -> Self {
        let text = format!("{in_a_row} compactions failed in a row. Last error: {error}.");
        Self::new(AlertCode::CompactionFailed, text)
    }

    /// `state_over_cap`, raised by core/compaction.
    #[must_use]
    pub fn state_over_cap(bytes: u64, limit: u64) -> Self {
        let text = format!("state.md is {bytes} bytes after compaction. The limit is {limit}.");
        Self::new(AlertCode::StateOverCap, text)
    }

    /// `compaction_ineffective`, raised by core/compaction: the context is
    /// `tokens` right after a compaction, at or over `compact_at`.
    /// `Threshold` waits until the context reaches `rearm` (`None`: until
    /// the next compaction).
    #[must_use]
    pub fn compaction_ineffective(tokens: u64, compact_at: u64, rearm: Option<u64>) -> Self {
        let wait = rearm.map_or_else(
            || "until the next compaction".to_owned(),
            |r| format!("until the context reaches {r} tokens"),
        );
        let text = format!(
            "the context is {tokens} tokens after compaction, not under compaction.compact_at \
             ({compact_at}). Threshold compactions wait {wait}. Raise compaction.compact_at, or \
             lower compaction.keep_tokens, limits.state_bytes, limits.handoff_bytes, identity or \
             tools.enabled."
        );
        Self::new(AlertCode::CompactionIneffective, text)
    }

    /// `context_plugin_failed`, raised by core/context: `context.js` of
    /// `agent` failed at the compaction that `started` began.
    #[must_use]
    pub fn context_plugin_failed(started: Seq, error: &str, agent: &str) -> Self {
        let text = format!(
            "context.js failed at compaction {started}: {error}. This context has the default \
             system blocks until the next compaction. Fix context.js in the definition, then run \
             daffy compact {agent}."
        );
        Self::new(AlertCode::ContextPluginFailed, text)
    }

    /// `context_plugin_failed`, raised by core/context: `context.js` failed
    /// at the seed of the fresh subsession of spawn step `step_id`.
    #[must_use]
    pub fn context_plugin_failed_seed(step_id: Seq, error: &str) -> Self {
        let text = format!(
            "context.js failed at the seed of subsession {step_id}: {error}. That subsession has \
             the default system blocks until its first compaction. Fix context.js in the \
             definition: the next fresh subsession runs it again."
        );
        Self::new(AlertCode::ContextPluginFailed, text)
    }

    /// `definition_invalid`, raised by agentd/startup.
    #[must_use]
    pub fn definition_invalid(version: &str, errors: &[String]) -> Self {
        let text = format!(
            "definition.toml is not valid. agentd uses version {version}. Errors: {}",
            errors.join("; ")
        );
        Self::new(AlertCode::DefinitionInvalid, text)
    }

    /// `definition_overwritten`, raised by agentd's definition sync task
    /// (`fleetd/definitions.md`): `version` is fleetd's, `v<n> (sha256:…)`.
    #[must_use]
    pub fn definition_overwritten(version: &str) -> Self {
        let text = format!(
            "definition.toml did not match fleetd version {version}. agentd wrote fleetd's \
             version again. To change a definition, use daffy def push on the fleet VM."
        );
        Self::new(AlertCode::DefinitionOverwritten, text)
    }

    /// `idle_continue_cap`, raised by core/hooks.
    #[must_use]
    pub fn idle_continue_cap(continues: u32) -> Self {
        let text =
            format!("on_idle hooks gave {continues} continues. agentd skipped them and went idle.");
        Self::new(AlertCode::IdleContinueCap, text)
    }

    /// `channel_down`, raised by core/channels.
    #[must_use]
    pub fn channel_down(family: &str, since: Timestamp, error: &str) -> Self {
        let text = format!("channel {family} is down since {}: {error}", utc(since));
        Self::new(AlertCode::ChannelDown, text)
    }

    /// `disk_low`, raised by [`DiskCheck`](super::DiskCheck).
    #[must_use]
    pub fn disk_low(path: &Path, free: Percent, limit: Percent) -> Self {
        let text = format!("{} has {free} free. The limit is {limit}.", path.display());
        Self::new(AlertCode::DiskLow, text)
    }

    /// `fleetd_unreachable`, raised by core/step.
    #[must_use]
    pub fn fleetd_unreachable(since: Timestamp) -> Self {
        let text = format!("fleetd is unreachable since {}. Steps wait.", utc(since));
        Self::new(AlertCode::FleetdUnreachable, text)
    }

    /// `upstream_down`, raised by core/step: upstream `upstream` has failed
    /// since `since`, its last error being `last_error` (O26).
    #[must_use]
    pub fn upstream_down(upstream: &str, since: Timestamp, last_error: &str) -> Self {
        let text = format!(
            "upstream {upstream} has failed since {}: {last_error}. Steps wait and go on when it \
             answers; no action is needed.",
            utc(since)
        );
        Self::new(AlertCode::UpstreamDown, text)
    }

    /// `replication_lag`, raised by agentd/replication: `events` events and
    /// `behind` of time not yet on fleetd. With `events` 0 fleetd has every
    /// event the agent reported, so no model call waits: the text says
    /// instead that there was no contact with fleetd for `behind`
    /// (daffy-269ecd).
    #[must_use]
    pub fn replication_lag(events: u64, behind: std::time::Duration) -> Self {
        let text = if events == 0 {
            format!(
                "no contact with fleetd for {}, 0 events queued. Check the agent's VM and the \
                 fleetd integration.",
                crate::timefmt::duration(behind)
            )
        } else {
            format!(
                "replication to fleetd is {events} events and {} behind. Model calls wait for it. \
                 Check fleetd and the fleetd integration.",
                crate::timefmt::duration(behind)
            )
        };
        Self::new(AlertCode::ReplicationLag, text)
    }

    /// `replication_rejected`, raised by agentd/replication: fleetd refused
    /// this log with `error`, so agentd stopped sending.
    #[must_use]
    pub fn replication_rejected(error: &str, agent: &str) -> Self {
        let text = format!(
            "fleetd rejected this log: {error}. agentd stopped sending. If this VM is a clone, \
             stop it. If not, run daffy restore {agent} on the fleet VM."
        );
        Self::new(AlertCode::ReplicationRejected, text)
    }

    /// `unsent_reply`, raised by agentd/loop at `GoIdle`
    /// ([`unsent_reply`](crate::inbox::unsent_reply)): model step `step`
    /// ended its turn with `text` and no `send` to `sources`. The quote is
    /// on one line, cut at 200 chars.
    #[must_use]
    pub fn unsent_reply(step: Seq, sources: &[String], text: &str) -> Self {
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut quote: String = flat.chars().take(UNSENT_QUOTE).collect();
        if quote.len() < flat.len() {
            quote.push_str("...");
        }
        let text = format!(
            "step {step} ended its turn with text and no send to {}. Only send reaches a \
             channel, so no one saw: \"{quote}\". To reply, send to the source.",
            sources.join(", ")
        );
        Self::new(AlertCode::UnsentReply, text)
    }

    /// `model_refused`, raised by core/step: model step `step` ended with
    /// the upstream model's own refusal (`core/provider.md`, "Stop
    /// reasons"), so nothing was sent. `upstream` is the upstream that
    /// served the call, when the provider named it.
    #[must_use]
    pub fn model_refused(step: Seq, upstream: Option<&str>) -> Self {
        let at = upstream.map_or_else(String::new, |u| format!(" (upstream {u})"));
        let text = format!(
            "step {step}: the model refused to answer{at}. Nothing was sent; the next turn tells \
             the model."
        );
        Self::new(AlertCode::ModelRefused, text)
    }

    /// `max_tokens_cuts`, raised by core/step: the last `cuts` model steps
    /// stopped at `max_tokens`, the cap `max_tokens`, with no tool call, so
    /// the turn ended instead of looping (`core/inbox.md`, "System items").
    #[must_use]
    pub fn max_tokens_cuts(step: Seq, cuts: u32, max_tokens: u32) -> Self {
        let text = format!(
            "step {step}: the last {cuts} model steps stopped at max_tokens ({max_tokens}) with \
             no tool call. The turn ended instead of looping. Raise max_tokens in the definition."
        );
        Self::new(AlertCode::MaxTokensCuts, text)
    }

    /// The line agentd writes on stderr: `alert <code>: <text>`.
    #[must_use]
    pub fn line(&self) -> String {
        format!("alert {}: {}", self.code.as_str(), self.text)
    }
}

impl Tx<'_> {
    /// Appends `alert_raised` and its `system` item (the alert text, defer)
    /// in this transaction. Returns the seq of `alert_raised`. The caller
    /// writes [`AlertRaised::line`] to stderr after the commit, or uses
    /// [`Store::raise`] for an alert in a transaction of its own.
    ///
    /// # Errors
    ///
    /// As [`Tx::append`].
    pub fn raise(&mut self, alert: &AlertRaised) -> Result<Seq> {
        let seq = self.append(NewEvent::new(EventKind::AlertRaised(alert.clone())))?;
        self.receive_system(seq, alert.text.clone())?;
        Ok(seq)
    }
}

impl Store {
    /// Raises `alert` in a transaction of its own ("alert" in `core/log.md`,
    /// "Transactions"), then writes its line to `stderr`. A failed write to
    /// `stderr` is ignored: the alert is already in the log.
    ///
    /// # Errors
    ///
    /// As [`Tx::append`]; nothing is written then, not even the line.
    pub fn raise(&mut self, alert: &AlertRaised, stderr: &mut dyn Write) -> Result<Seq> {
        let seq = self.transaction(|tx| tx.raise(alert))?;
        let _ = writeln!(stderr, "{}", alert.line());
        Ok(seq)
    }
}

#[expect(clippy::many_single_char_names, reason = "the names of the published algorithm")]
/// `t` as RFC 3339 UTC to the second, for example `2026-01-01T00:00:00Z`.
pub(crate) fn utc(t: Timestamp) -> String {
    let secs = t.as_millis().div_euclid(1_000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s) = (rem / 3_600, rem % 3_600 / 60, rem % 60);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::FakeClock;
    use crate::log::tests::fixture;

    #[test]
    fn utc_renders_rfc3339_to_the_second() {
        assert_eq!(utc(FakeClock::START), "2026-01-01T00:00:00Z");
        assert_eq!(utc(Timestamp(0)), "1970-01-01T00:00:00Z");
        assert_eq!(utc(Timestamp(951_782_400_999)), "2000-02-29T00:00:00Z");
        assert_eq!(utc(Timestamp(1_767_225_599_000)), "2025-12-31T23:59:59Z");
        assert_eq!(utc(Timestamp(-1_000)), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn every_code_has_its_spec_text() {
        let t = FakeClock::START;
        let cases = [
            (
                AlertRaised::poisoned(Seq(42), "bash", 3),
                "poisoned",
                "step 42 (bash) crashed agentd 3 times and will not run again.",
            ),
            (
                AlertRaised::paused("model step failed"),
                "paused",
                "agent paused by agentd: model step failed. Run 'daffy resume' after you fix the cause.",
            ),
            (
                AlertRaised::compaction_failed(3, "timeout"),
                "compaction_failed",
                "3 compactions failed in a row. Last error: timeout.",
            ),
            (
                AlertRaised::state_over_cap(9_000, 8_192),
                "state_over_cap",
                "state.md is 9000 bytes after compaction. The limit is 8192.",
            ),
            (
                AlertRaised::compaction_ineffective(5_000, 4_000, Some(152_500)),
                "compaction_ineffective",
                "the context is 5000 tokens after compaction, not under compaction.compact_at (4000). Threshold compactions wait until the context reaches 152500 tokens. Raise compaction.compact_at, or lower compaction.keep_tokens, limits.state_bytes, limits.handoff_bytes, identity or tools.enabled.",
            ),
            (
                AlertRaised::definition_invalid("sha256:ab", &["a".into(), "b".into()]),
                "definition_invalid",
                "definition.toml is not valid. agentd uses version sha256:ab. Errors: a; b",
            ),
            (
                AlertRaised::definition_overwritten("v4 (sha256:0123456789ab)"),
                "definition_overwritten",
                "definition.toml did not match fleetd version v4 (sha256:0123456789ab). agentd wrote fleetd's version again. To change a definition, use daffy def push on the fleet VM.",
            ),
            (
                AlertRaised::idle_continue_cap(5),
                "idle_continue_cap",
                "on_idle hooks gave 5 continues. agentd skipped them and went idle.",
            ),
            (
                AlertRaised::channel_down("slack", t, "401"),
                "channel_down",
                "channel slack is down since 2026-01-01T00:00:00Z: 401",
            ),
            (
                AlertRaised::disk_low(Path::new("/data"), Percent(4), Percent(10)),
                "disk_low",
                "/data has 4% free. The limit is 10%.",
            ),
            (
                AlertRaised::fleetd_unreachable(t),
                "fleetd_unreachable",
                "fleetd is unreachable since 2026-01-01T00:00:00Z. Steps wait.",
            ),
            (
                AlertRaised::upstream_down("anthropic", t, "HTTP 529: overloaded"),
                "upstream_down",
                "upstream anthropic has failed since 2026-01-01T00:00:00Z: HTTP 529: overloaded. Steps wait and go on when it answers; no action is needed.",
            ),
            (
                AlertRaised::replication_lag(3, Duration::from_secs(180)),
                "replication_lag",
                "replication to fleetd is 3 events and 3m behind. Model calls wait for it. Check fleetd and the fleetd integration.",
            ),
            (
                AlertRaised::replication_lag(0, Duration::from_secs(180)),
                "replication_lag",
                "no contact with fleetd for 3m, 0 events queued. Check the agent's VM and the fleetd integration.",
            ),
        ];
        for (alert, code, text) in cases {
            assert_eq!(alert.code.as_str(), code);
            assert_eq!(serde_json::to_value(alert.code).unwrap(), code);
            assert_eq!(alert.text, text);
            assert_eq!(alert.line(), format!("alert {code}: {text}"));
        }
    }

    #[test]
    fn model_refused_names_the_step_and_optional_upstream() {
        let with = AlertRaised::model_refused(Seq(7), Some("anthropic"));
        let text = "step 7: the model refused to answer (upstream anthropic). Nothing was sent; \
                    the next turn tells the model.";
        assert_eq!(with.code.as_str(), "model_refused");
        assert_eq!(serde_json::to_value(with.code).unwrap(), "model_refused");
        assert_eq!(with.text, text);
        assert_eq!(with.line(), format!("alert model_refused: {text}"));
        let without = AlertRaised::model_refused(Seq(7), None);
        assert_eq!(
            without.text,
            "step 7: the model refused to answer. Nothing was sent; the next turn tells the model."
        );
    }

    #[test]
    fn max_tokens_cuts_names_the_cuts_and_the_cap() {
        let alert = AlertRaised::max_tokens_cuts(Seq(7), 2, 32_000);
        let text = "step 7: the last 2 model steps stopped at max_tokens (32000) with no tool \
                    call. The turn ended instead of looping. Raise max_tokens in the definition.";
        assert_eq!(alert.code.as_str(), "max_tokens_cuts");
        assert_eq!(serde_json::to_value(alert.code).unwrap(), "max_tokens_cuts");
        assert_eq!(alert.text, text);
        assert_eq!(alert.line(), format!("alert max_tokens_cuts: {text}"));
    }

    #[test]
    fn raise_logs_the_event_then_writes_one_stderr_line() {
        let (_fx, mut store) = fixture();
        let alert = AlertRaised::paused("x");
        let mut err = Vec::new();
        let seq = store.raise(&alert, &mut err).unwrap();
        let event = store.read(seq..=seq).unwrap().pop().unwrap();
        assert_eq!(event.kind, EventKind::AlertRaised(alert.clone()));
        assert_eq!(String::from_utf8(err).unwrap(), format!("{}\n", alert.line()));
    }

    #[test]
    fn a_failed_raise_writes_no_line() {
        // Make the next write fail: a projection that refuses every event.
        struct Refuse;
        impl crate::log::Projection for Refuse {
            fn name(&self) -> &'static str {
                "refuse"
            }
            fn version(&self) -> u32 {
                1
            }
            fn tables(&self) -> &'static [&'static str] {
                &[]
            }
            fn schema(&self) -> &'static str {
                ""
            }
            fn apply(&self, _: &rusqlite::Connection, _: &crate::log::Event) -> Result<()> {
                Err(crate::log::LogError::Storage { detail: "no".into() })
            }
        }
        let (_fx, mut store) = fixture();
        store.add_projection(Box::new(Refuse));
        let mut err = Vec::new();
        assert!(store.raise(&AlertRaised::paused("x"), &mut err).is_err());
        assert_eq!(err, b"");
    }
}
