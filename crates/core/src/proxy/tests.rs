//! The proxy's checks and rows on a real replica and `fleet.db`, no HTTP.

mod agent_scope;
mod attribution;
mod budget_waits;
mod in_flight;
mod provider_down;
mod upstream_error;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

use super::calls::{self, Call, End};
use super::*;
use crate::fleet::{
    Actor, AgentName, BASE, CommandQueued, FleetDb, definitions, procedures, supervision,
};
use crate::log::payloads::{
    AgentPaused, AgentResumed, CompactionCompleted, DefinitionLoaded, EffectPolicy, ModelId,
    ModelInput, Outcome, PauseBy, Prefix, StepCompleted, StepKind, StepOutput, StepStarted,
};
use crate::log::{EventKind, NewEvent, StepLink, Store};
use crate::procedure::runs;
use crate::replica::{self, After, Replica, batch, check_start};
use crate::units::Usd;
use crate::{Clock, FakeClock, Hash, Seq, Timestamp};

type Row = (Option<i64>, Option<i64>, Option<String>, Option<i64>, Option<i64>);

const DEF: &str = "name = \"pm\"\nidentity = \"x\"\nmodel = \"m4\"\nmax_tokens = 1000\n\
                   provider.upstream = \"anthropic\"\n[limits]\ndaily_cost = \"5\"\n";

struct Fx {
    dir: TempDir,
    clock: Arc<FakeClock>,
    agent: Store,
    replica: Replica,
    fleet: FleetDb,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let agent = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    // A replica where fleetd keeps it, so a pause in it is the pause of
    // `pm` that fleetd sees (`replica::file`).
    std::fs::create_dir_all(dir.path().join(replica::DIR)).unwrap();
    let replica = Replica::create(&replica::file(dir.path(), "pm"), 1, clock.clone()).unwrap();
    let mut fleet = FleetDb::open(&dir.path().join("fleet.db"), clock.clone()).unwrap();
    fleet.migrate(&[BASE, definitions::SCHEMA, supervision::SCHEMA, SCHEMA]).unwrap();
    // A run's checks read its row and its procedure's caps.
    let procs = [procedures::SCHEMA, runs::SCHEMA, procedures::caps::SCHEMA];
    fleet.migrate(&procs).unwrap();
    let mut fx = Fx { dir, clock, agent, replica, fleet };
    fx.load(DEF);
    fx
}

fn body(model: &str, max_tokens: u64) -> Vec<u8> {
    body_on(model, max_tokens, "anthropic")
}

fn pinned(model: &str, upstream: &str) -> Vec<u8> {
    body_on(model, 1000, upstream)
}

fn body_on(model: &str, max_tokens: u64, upstream: &str) -> Vec<u8> {
    let b = json!({"model": model, "max_tokens": max_tokens, "stream": true,
                   "provider": {"order": [upstream], "allow_fallbacks": false}});
    serde_json::to_vec(&b).unwrap()
}

impl Fx {
    fn load(&mut self, text: &str) {
        let e = DefinitionLoaded { version: "v".into(), text: text.into() };
        self.agent.append(NewEvent::new(EventKind::DefinitionLoaded(e))).unwrap();
    }

    fn started(&mut self, bytes: &[u8]) -> Seq {
        self.attempt(bytes, 1, StepLink::This)
    }

    fn attempt(&mut self, bytes: &[u8], attempt: u32, link: StepLink) -> Seq {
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
        self.agent.append(NewEvent::new(EventKind::StepStarted(s)).step(link)).unwrap()
    }

    fn sync(&mut self) {
        let state = self.replica.row().unwrap().state();
        let mut after = check_start(&self.agent, &state).unwrap().unwrap();
        loop {
            let push = batch(&self.agent, &after, 1 << 20).unwrap();
            let done = push.events.is_empty();
            let ok = self.replica.accept("pm", &push).unwrap();
            after = After { seq: ok.replicated_seq, hash: ok.last_hash };
            if done {
                return;
            }
        }
    }

    /// The operator's pause of `pm`, in its log and replicated. fleetd
    /// reads a pause in the replica alone (`fleetd/supervision.md`,
    /// "Agent status").
    fn pause(&mut self) {
        let e = AgentPaused { by: PauseBy::Operator, reason: "waiting on review".into() };
        self.agent.append(NewEvent::new(EventKind::AgentPaused(e))).unwrap();
        self.sync();
    }

    /// The operator's resume of `pm`, in its log and replicated.
    fn resume(&mut self) {
        let e = AgentResumed { by: PauseBy::Operator };
        self.agent.append(NewEvent::new(EventKind::AgentResumed(e))).unwrap();
        self.sync();
    }

    /// [`calls::resume_due`] at the fixture's clock: the paths it resumed.
    fn resume_due(&mut self) -> Vec<String> {
        calls::resume_due(&mut self.fleet, self.clock.now(), self.dir.path()).unwrap()
    }

    fn check(&mut self, step: Seq, bytes: &[u8]) -> Result<Checked, Stop> {
        self.check_attempt(step, None, bytes)
    }

    fn check_attempt(
        &mut self,
        step: Seq,
        attempt: Option<u32>,
        bytes: &[u8],
    ) -> Result<Checked, Stop> {
        let now = self.clock.now();
        let replica = self.replica.store().db();
        gate(self.fleet.db(), "pm")?;
        check(self.fleet.db(), replica, &of("pm", step, bytes), attempt, bytes, now)
    }

    /// A finished call of `path` (a caller's path) that cost `cost`.
    fn spend(&mut self, path: &str, cost: f64) {
        let call = Call {
            path: path.into(),
            step_id: 1,
            started_at: self.clock.now(),
            model: "m4".into(),
            pinned: None,
            request_hash: Hash::of(b""),
            bytes: 0,
            run: None,
        };
        let id = calls::start(&mut self.fleet, &call).unwrap();
        let mut meter = Meter::default();
        meter.push(format!("data: {{\"type\":\"message_delta\",\"usage\":{{\"output_tokens\":3,\"cost\":{cost}}}}}\n\n").as_bytes());
        let end = End { duration_ms: 5, status: Some(200), meter };
        calls::finish(&mut self.fleet, id, &end).unwrap();
    }
}

/// An agent's call of `path` at `step` with body `bytes`, as [`check`] takes it.
fn of(path: &str, step: Seq, bytes: &[u8]) -> Call {
    Call {
        path: path.into(),
        step_id: step.get(),
        started_at: Timestamp(0),
        model: String::new(),
        pinned: None,
        request_hash: Hash::of(bytes),
        bytes: bytes.len() as u64,
        run: None,
    }
}

fn refused(r: Result<Checked, Stop>) -> Refusal {
    match r {
        Err(Stop::Refused(r)) => r,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn a_logged_call_passes_and_its_hash_must_match() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    fx.sync();
    let ok = fx.check(step, &bytes).unwrap();
    assert_eq!((ok.started, ok.definition.as_str()), (step, "v"));
    // Another hash for the open step: maybe a rerun that fleetd has not
    // seen yet (daffy-b525), so fleetd waits, not refuses.
    let mut other = bytes.clone();
    other.push(b' ');
    match fx.check(step, &other) {
        Err(Stop::Pending(why)) => assert!(why.contains("no attempt of model step"), "{why}"),
        got => panic!("want Pending, got {got:?}"),
    }
    let r = refused(fx.check(Seq(99), &bytes));
    assert_eq!(r.code, Code::NotLogged);
    assert!(r.message.starts_with("not_logged: agent pm's replica has no model step"), "{r:?}");
}

/// daffy-813b: with `x-daffy-attempt`, fleetd tells a rerun on its way
/// (that attempt not replicated: wait) from a body agentd did not log
/// (that attempt has another hash: `not_logged`).
#[test]
fn with_its_attempt_a_forged_body_is_not_logged_and_a_rerun_waits() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    fx.sync();
    let mut forged = bytes.clone();
    forged.push(b' ');
    assert_eq!(fx.check_attempt(step, Some(1), &bytes).unwrap().started, step);
    let r = refused(fx.check_attempt(step, Some(1), &forged));
    assert_eq!(r.code, Code::NotLogged);
    assert!(r.message.contains("attempt 1 of model step"), "{r:?}");
    // A rerun (attempt 2) with other bytes, before its step_started arrives.
    match fx.check_attempt(step, Some(2), &forged) {
        Err(Stop::Pending(why)) => assert!(why.contains("no attempt 2 of model step"), "{why}"),
        got => panic!("want Pending, got {got:?}"),
    }
    let rerun = fx.attempt(&forged, 2, StepLink::Of(step));
    fx.sync();
    assert_eq!(fx.check_attempt(step, Some(2), &forged).unwrap().started, rerun);
    // Attempt 1's bytes claimed as attempt 2: not what agentd logged for it.
    assert_eq!(refused(fx.check_attempt(step, Some(2), &bytes)).code, Code::NotLogged);
}

#[test]
fn a_step_that_is_not_replicated_or_is_completed_is_not_logged() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    assert_eq!(refused(fx.check(step, &bytes)).code, Code::NotLogged);
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Failed { error: "x".into() },
        duration_ms: 1,
        verified: false,
    };
    fx.agent
        .append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(step)))
        .unwrap();
    fx.sync();
    assert_eq!(replicated(fx.replica.store().db()).unwrap(), Seq(3));
    let r = refused(fx.check(step, &bytes));
    assert!(r.message.contains("already completed"), "{r:?}");
}

#[test]
fn the_definition_checks_name_the_value_and_the_fix() {
    let mut fx = fx();
    let cases = [
        (body("m3", 1000), Code::Model, "request has m3, definition v has m4"),
        (
            body("m4", 1001),
            Code::MaxTokens,
            "request has max_tokens 1001, definition v allows 1000",
        ),
        (b"not json".to_vec(), Code::Model, "request has no model"),
        (
            serde_json::to_vec(&json!({"model": "m4", "max_tokens": 1,
                "provider": {"order": ["anthropic"], "allow_fallbacks": true}}))
            .unwrap(),
            Code::Upstream,
            "allow_fallbacks Some(true)",
        ),
    ];
    let steps: Vec<Seq> = cases.iter().map(|(b, _, _)| fx.started(b)).collect();
    fx.sync();
    for ((bytes, code, text), step) in cases.iter().zip(steps) {
        let r = refused(fx.check(step, bytes));
        assert_eq!(r.code, *code, "{r:?}");
        assert!(r.message.contains(text), "{r:?}");
        assert!(r.message.contains("report this as a bug"), "{r:?}");
        assert_eq!(r.body()["error"]["code"], code.as_str());
    }
}

#[test]
fn a_model_switch_fork_runs_on_the_old_model_and_upstream_and_the_next_step_on_the_new() {
    let mut fx = fx();
    let prefix = Prefix {
        definition: "v3".into(),
        model: ModelId("m3".into()),
        upstream: Some("amazon-bedrock".into()),
        thinking: None,
        cache_ttl: "1h".into(),
        reasoning: None,
        identity: "x".into(),
        tools: "[]".into(),
        system: None,
        plugin: None,
    };
    let c = CompactionCompleted {
        started: Seq(1),
        new_head: Seq(1),
        prefix,
        state_version: Seq(1),
        handoff: "h".into(),
        fork_steps: 0,
        tokens: None,
    };
    fx.agent.append(NewEvent::new(EventKind::CompactionCompleted(c))).unwrap();
    let (fork, next) = (pinned("m3", "amazon-bedrock"), body("m4", 1000));
    let (a, b) = (fx.started(&fork), fx.started(&next));
    let other = body("m2", 1000);
    let c = fx.started(&other);
    // daffy-9a36: the old model on the new upstream.
    let crossed = body("m3", 1000);
    let crossed_step = fx.started(&crossed);
    fx.sync();
    fx.check(a, &fork).unwrap();
    fx.check(b, &next).unwrap();
    assert_eq!(refused(fx.check(c, &other)).code, Code::Model);
    let r = refused(fx.check(crossed_step, &crossed));
    assert_eq!(r.code, Code::Upstream);
    assert!(r.message.contains("amazon-bedrock"), "{r:?}");
}

#[test]
fn kill_switch_then_hold_refuse_before_the_replica_is_read() {
    let mut fx = fx();
    fx.fleet.db().execute("INSERT INTO holds VALUES ('pm', 1, 'too chatty')", []).unwrap();
    let r = refused(fx.check(Seq(1), b""));
    assert_eq!(r.code, Code::AgentStopped);
    assert!(r.message.contains("(too chatty)") && r.message.contains("daffy fleet release pm"));
    fx.fleet.db().execute("UPDATE fleet_state SET kill_switch = 1", []).unwrap();
    let r = refused(fx.check(Seq(1), b""));
    assert_eq!(r.code, Code::KillSwitch);
    assert!(r.message.contains("daffy fleet unkill"), "{r:?}");
}

#[test]
fn the_agent_budget_names_the_amount_the_limit_and_the_fix() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    fx.sync();
    fx.spend("pm", 4.99);
    fx.check(step, &bytes).unwrap();
    fx.spend("pm", 0.04);
    let r = refused(fx.check(step, &bytes));
    assert_eq!(r.code, Code::Budget);
    assert_eq!(
        r.message,
        "budget: agent pm spent $5.03 in the last 24 h. limits.daily_cost is $5.00. Raise it with daffy def push, then daffy resume. limits.budget_resume = \"operator\"."
    );
    assert!(!r.auto_resume);
    // The calls leave the window after 24 h.
    fx.clock.advance(Duration::from_hours(24));
    fx.check(step, &bytes).unwrap();
}

#[test]
fn the_fleet_budget_sums_every_agent() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    fx.sync();
    let set =
        calls::set_fleet_budget(&mut fx.fleet, &Actor::Operator, Some(Usd::parse("3").unwrap()))
            .unwrap();
    assert_eq!((set.old, set.new.as_deref()), (None, Some("3.00")));
    fx.spend("pm", 1.0);
    fx.spend("b", 2.0);
    let r = refused(fx.check(step, &bytes));
    assert_eq!(r.code, Code::FleetBudget);
    assert!(r.message.contains("the fleet spent $3.00") && r.message.contains("$3.00"), "{r:?}");
    calls::set_fleet_budget(&mut fx.fleet, &Actor::Operator, None).unwrap();
    fx.check(step, &bytes).unwrap();
    let events = fx.fleet.events(Seq(0), 10).unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["fleet_budget_set", "fleet_budget_set"]);
}

/// A procedure run's agent call spends from no agent's `limits.daily_cost`,
/// its call definition's included; the fleet budget holds it, and fleetd
/// never resumes a run (`fleetd/procedures.md`, "Budgets").
#[test]
fn a_run_call_skips_agent_budgets_and_the_fleet_budget_names_proc_resume() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    fx.sync();
    fx.spend("pm", 6.0);
    let mut call = of("pm", step, &bytes);
    let check = |fx: &mut Fx, call: &Call| {
        let now = fx.clock.now();
        check(fx.fleet.db(), fx.replica.store().db(), call, None, &bytes, now)
    };
    assert_eq!(refused(check(&mut fx, &call)).code, Code::Budget);
    call.run = Some(crate::procedure::journal::RunId(42));
    check(&mut fx, &call).unwrap();
    calls::set_fleet_budget(&mut fx.fleet, &Actor::Operator, Some(Usd::parse("5").unwrap()))
        .unwrap();
    let r = refused(check(&mut fx, &call));
    assert_eq!(r.code, Code::FleetBudget);
    assert!(r.message.ends_with("then daffy proc resume 42."), "{r:?}");
    assert!(!r.auto_resume);
}

#[test]
fn an_auto_budget_wait_queues_a_resume_once_the_oldest_calls_leave_the_window() {
    let mut fx = fx();
    let auto = DEF.replace("daily_cost = \"5\"", "daily_cost = \"5\"\nbudget_resume = \"auto\"");
    fx.load(&auto);
    let name = AgentName::parse("pm").unwrap();
    definitions::add(&mut fx.fleet, &name, &auto, "operator", "").unwrap();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    fx.sync();
    fx.spend("pm", 3.0);
    fx.clock.advance(Duration::from_hours(1));
    fx.spend("pm", 3.0);
    let r = refused(fx.check(step, &bytes));
    assert!(r.auto_resume && r.message.contains("fleetd resumes the agent"), "{r:?}");
    let call = Call {
        path: "pm".into(),
        step_id: step.get(),
        started_at: fx.clock.now(),
        model: "m4".into(),
        pinned: None,
        request_hash: Hash::of(&bytes),
        bytes: 1,
        run: None,
    };
    calls::refused(&mut fx.fleet, &call, 403, Some(&r)).unwrap();
    let room = calls::room_at(fx.fleet.db(), Some("pm"), 5_000_000, fx.clock.now()).unwrap();
    assert_eq!(room, Timestamp(FakeClock::START.as_millis() + DAY_MS));
    fx.clock.advance(Duration::from_hours(22));
    assert_eq!(fx.resume_due(), Vec::<String>::new());
    fx.clock.advance(Duration::from_hours(1));
    assert_eq!(fx.resume_due(), ["pm"]);
    assert_eq!(fx.resume_due(), Vec::<String>::new());
    let events = fx.fleet.events(Seq(0), 10).unwrap();
    let alert = events.iter().find(|e| e.kind == "alert").unwrap();
    assert_eq!(alert.agent.as_deref(), Some("pm"));
    let queued: Vec<CommandQueued> =
        events.iter().filter_map(|e| e.payload::<CommandQueued>().unwrap()).collect();
    assert_eq!(queued.len(), 1);
    assert_eq!((queued[0].op.as_str(), queued[0].reason.as_str()), ("resume", calls::ROOM));
}

#[test]
fn rows_of_a_crash_are_closed_and_a_broken_stream_keeps_its_cost() {
    let mut fx = fx();
    let call = Call {
        path: "pm".into(),
        step_id: 4,
        started_at: fx.clock.now(),
        model: "m4".into(),
        pinned: None,
        request_hash: Hash::of(b"x"),
        bytes: 1,
        run: None,
    };
    let cut = calls::start(&mut fx.fleet, &call).unwrap();
    let broke = calls::start(&mut fx.fleet, &call).unwrap();
    let mut meter = Meter::default();
    meter.push(b"data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"provider\":\"Anthropic\",\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":2}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"cost\":0.25}}\n\n");
    calls::finish(&mut fx.fleet, broke, &End { duration_ms: 9, status: None, meter }).unwrap();
    calls::recover(&mut fx.fleet).unwrap();
    let row = |id: i64| -> Row {
        fx.fleet
            .db()
            .query_row(
                "SELECT duration_ms, status, message_id, cache_read, cost_micros FROM model_calls WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap()
    };
    assert_eq!(row(cut), (Some(0), None, None, None, None));
    assert_eq!(row(broke), (Some(9), None, Some("msg_1".into()), Some(2), Some(250_000)));
    assert_eq!(calls::spent(fx.fleet.db(), Some("pm"), fx.clock.now()).unwrap(), 250_000);
}

#[test]
fn the_meter_reads_any_chunking_and_skips_what_it_cannot_read() {
    let stream = include_str!("../provider/testdata/thinking_tool_use.sse");
    let mut whole = Meter::default();
    whole.push(stream.as_bytes());
    let mut bytes = Meter::default();
    for b in stream.as_bytes() {
        bytes.push(&[*b]);
    }
    assert_eq!(whole, bytes);
    assert_eq!(whole.upstream.as_deref(), Some("Amazon Bedrock"));
    assert!(whole.id.as_deref().is_some_and(|i| i.starts_with("msg_")));
    assert!(whole.has_usage && whole.usage.input_tokens == 597);
    let mut junk = Meter::default();
    junk.push(b"data: {not json\n\n\xff\xfe\n\n");
    junk.push(&vec![b'a'; super::meter::MAX_LINE + 10]);
    junk.push(b"\ndata: {\"type\":\"ping\"}\n\n");
    assert_eq!(junk.id, None);
    assert!(!junk.has_usage);
}

#[test]
fn codes_are_stable_and_costs_round_to_micros() {
    let codes: Vec<_> = Code::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(
        codes,
        [
            "wrong_agent",
            "kill_switch",
            "agent_stopped",
            "run_ended",
            "not_logged",
            "model",
            "upstream",
            "max_tokens",
            "model_not_allowed",
            "budget",
            "fleet_budget",
            "run_budget",
            "proc_budget"
        ]
    );
    assert_eq!(Code::ALL.iter().filter(|c| c.is_budget()).count(), 2);
    let paths: Vec<_> = lineage("pm/lead/sub-4").collect();
    assert_eq!(paths, ["pm/lead/sub-4", "pm/lead", "pm"]);
    assert_eq!(lineage("pm").collect::<Vec<_>>(), ["pm"]);
    assert_eq!(
        (micros(0.000_000_4), micros(1.25), micros(-1.0), micros(f64::NAN)),
        (0, 1_250_000, 0, 0)
    );
}
