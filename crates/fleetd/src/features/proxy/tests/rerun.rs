//! A model step that agentd re-runs after a crash (`core/step.md`,
//! `recover()`: the same `step_id`, attempt + 1) and calls before its new
//! `step_started` reaches fleetd (`fleetd/model-proxy.md`, check 4). With
//! `x-daffy-attempt` (daffy-813b), fleetd tells that rerun from a forged body.

use std::time::Duration;

use daffy_core::fleet::SOURCE_VM;
use daffy_core::log::payloads::{EffectPolicy, ModelId, ModelInput, StepKind, StepStarted};
use daffy_core::log::{EventKind, NewEvent, StepLink};
use daffy_core::provider::{ErrorClass, ProviderError};
use daffy_core::proxy::{ATTEMPT, STEP, UPSTREAM};
use daffy_core::{Hash, Seq};

use super::fake::sse;
use super::{World, body, code, world};

impl World {
    /// The `step_started` of `step`'s next attempt for `bytes`, not yet
    /// pushed: what `recover()` appends before it calls again.
    fn rerun(&mut self, agent: &str, step: Seq, attempt: u32, bytes: &[u8]) {
        let input = ModelInput {
            model: ModelId("m4".into()),
            reasoning: None,
            request_hash: Hash::of(bytes),
            bytes: bytes.len() as u64,
        };
        let s = StepStarted {
            kind: StepKind::Model,
            input: serde_json::to_value(input).unwrap(),
            policy: EffectPolicy::Rerun,
            attempt,
        };
        let e = NewEvent::new(EventKind::StepStarted(s)).step(StepLink::Of(step));
        self.store(agent).append(e).unwrap();
    }

    /// A call of `pm` as agentd makes it: `x-daffy-step` and `x-daffy-attempt`.
    async fn call_attempt(&self, step: Seq, attempt: u32, bytes: &[u8]) -> (u16, Vec<u8>) {
        let res = reqwest::Client::new()
            .post(format!("http://{}/v1/messages", self.fleetd.agent_addr()))
            .header("content-type", "application/json")
            .header(SOURCE_VM, "pm")
            .header(STEP, step.get())
            .header(ATTEMPT, attempt)
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.bytes().await.unwrap().to_vec())
    }
}

/// daffy-813b: a body that is not the one agentd logged for the attempt it
/// names is refused at once, though the step is open; a rerun that names
/// its attempt still waits for that `step_started`, then goes upstream
/// without the header.
#[tokio::test(flavor = "multi_thread")]
async fn with_x_daffy_attempt_a_forged_body_is_not_logged_and_a_rerun_waits() {
    let mut w = world(Duration::from_millis(300), &[("pm", "")]).await;
    let (old, new) = (body("m4", 1), body("m4", 2));
    let step = w.step("pm", &old);
    w.push("pm").await;
    let (status, got) = w.call_attempt(step, 1, &new).await;
    assert_eq!((status, code(&got).as_str()), (403, "not_logged"));
    w.rerun("pm", step, 2, &new);
    let (status, _) = w.call_attempt(step, 2, &new).await;
    assert_eq!(status, 503, "attempt 2 is not replicated within replica_wait");
    assert!(w.up.quiet(), "nothing went upstream");
    w.push("pm").await;
    w.up.respond(sse(0.0));
    let (status, _) = w.call_attempt(step, 2, &new).await;
    assert_eq!(status, 200);
    let seen = w.up.seen.recv().await.unwrap();
    assert!(!seen.head.contains(ATTEMPT), "{}", seen.head);
    w.settled().await;
    let statuses: Vec<_> = w.rows().into_iter().map(|r| (r.1, r.2)).collect();
    assert_eq!(
        statuses,
        [(Some(403), Some("not_logged".into())), (Some(503), None), (Some(200), None)]
    );
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_called_before_its_step_started_is_replicated_gets_503_then_its_retry_proceeds() {
    let mut w = world(Duration::from_millis(300), &[("pm", "")]).await;
    let bytes = body("m4", 1);
    // Attempt 1 commits, then agentd dies before the push.
    let step = w.step("pm", &bytes);
    // After the restart, recovery logs attempt 2 and calls at once.
    w.rerun("pm", step, 2, &bytes);
    let (status, headers, _) = w.call(Some("pm"), step, &bytes).await;
    assert_eq!(status, 503);
    assert!(headers.get(UPSTREAM).is_none());
    assert!(w.up.quiet(), "nothing went upstream");
    // agentd's class of that answer: unreachable, so the step waits and
    // calls again (`core/step.md`, "Calls to fleetd").
    let err = ProviderError::from_fleetd(status, false, None, "replica behind");
    assert_eq!(err.class(), ErrorClass::Unreachable);
    // The retry, once both attempts reached fleetd.
    w.up.respond(sse(0.0));
    w.push("pm").await;
    let (status, headers, _) = w.call(Some("pm"), step, &bytes).await;
    assert_eq!(status, 200);
    assert!(headers.get(UPSTREAM).is_none());
    w.settled().await;
    let statuses: Vec<_> = w.rows().into_iter().map(|r| (r.1, r.2)).collect();
    assert_eq!(statuses, [(Some(503), None), (Some(200), None)]);
    w.fleetd.stop().await;
}

/// daffy-b525: a rerun's request can have other bytes than attempt 1's
/// (recovery falls back to the definition file when the logged one no
/// longer builds). With only attempt 1 replicated, fleetd waits for the
/// rerun's `step_started` within `replica_wait`, then 503: never
/// `not_logged`, which would block the step.
#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_with_other_bytes_waits_for_its_step_started_then_503() {
    let mut w = world(Duration::from_millis(300), &[("pm", "")]).await;
    let (old, new) = (body("m4", 1), body("m4", 2));
    let step = w.step("pm", &old);
    w.push("pm").await;
    w.rerun("pm", step, 2, &new);
    let (status, headers, _) = w.call(Some("pm"), step, &new).await;
    assert_eq!(status, 503, "attempt 2 is not replicated within replica_wait");
    assert!(headers.get(UPSTREAM).is_none());
    assert!(w.up.quiet(), "nothing went upstream");
    // The retry, once attempt 2 reached fleetd.
    w.push("pm").await;
    w.up.respond(sse(0.0));
    let (status, _, _) = w.call(Some("pm"), step, &new).await;
    assert_eq!(status, 200);
    w.settled().await;
    let statuses: Vec<_> = w.rows().into_iter().map(|r| (r.1, r.2)).collect();
    assert_eq!(statuses, [(Some(503), None), (Some(200), None)]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_of_a_replicated_step_with_the_same_bytes_proceeds_at_once() {
    let mut w = world(Duration::from_millis(300), &[("pm", "")]).await;
    let bytes = body("m4", 1);
    let step = w.step("pm", &bytes);
    w.push("pm").await;
    // The log gives the same bytes again (`core/context.md`): attempt 1's
    // logged hash is the call's, though attempt 2 has not reached fleetd.
    w.rerun("pm", step, 2, &bytes);
    w.up.respond(sse(0.0));
    let (status, _, _) = w.call(Some("pm"), step, &bytes).await;
    assert_eq!(status, 200);
    w.settled().await;
    w.fleetd.stop().await;
}
