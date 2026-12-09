//! Backgrounded tools (`core/step.md`): a `bash` call with `background:
//! true` is a `Verify` start step over [`FakeUnits`]; a rerun after a kill
//! starts no second unit; the job's end is one `tool:<step_id>` item.

use std::time::Duration;

use serde_json::json;

use super::recover::{in_flight_tool, kill_before_completed, restart};
use super::*;
use crate::Clock as _;
use crate::background::{self, INTERRUPTED, MainEnd, Units as _, Watch, running, unit_name};
use crate::log::payloads::{AgentPaused, AgentResumed, Outcome, PauseBy};
use crate::log::{EventKind, NewEvent};
use crate::step::in_flight;

fn start(command: &str) -> ToolRequest {
    call("bash", json!({"command": command, "background": true}), "toolu_bg")
}

impl Fixture {
    fn watch(&self) -> Watch {
        let data = self.dir.path().join("data");
        Watch::new(Jobs::new(self.units.clone(), &data, None, ToolUser::Agentd))
    }

    fn poll(&self, watch: &mut Watch) -> background::Polled {
        watch.poll(&self.store, self.clock.now()).unwrap()
    }

    /// Appends `item` as `Inbox::receive` would, without hooks.
    fn receive(&self, item: crate::log::payloads::InboxItem) {
        let source = item.source.clone();
        self.store().append(NewEvent::new(EventKind::InboxReceived(item)).source(source)).unwrap();
    }
}

#[test]
fn a_background_start_is_a_verify_step_that_completes_at_once_with_its_step_id() {
    let mut fx = Fixture::new();
    let ran = fx.tool(&start("sleep 100"));
    let id = ran.step_id;
    assert_eq!(ran.completed.outcome, Outcome::Ok);
    assert_eq!(shown(&ran), format!("started in background as {id}"));
    let policy = fx.events().into_iter().find_map(|e| match e.kind {
        EventKind::StepStarted(s) => Some(s.policy),
        _ => None,
    });
    assert_eq!(policy, Some(EffectPolicy::Verify), "whatever bash's own policy");
    assert_eq!(fx.units.starts(), vec![unit_name(id)]);
    let unit = fx.units.unit(&unit_name(id)).unwrap();
    assert_eq!(unit.command, "sleep 100");
    assert_eq!(unit.workdir, fx.def.tools.workdir);
    assert_eq!(unit.limits, fx.def.tools.background);
    let dir = fx.dir.path().join("data/bg").join(id.to_string());
    assert_eq!((unit.output, unit.exit_code), (dir.join("output"), dir.join("exit_code")));
    let jobs = running(&fx.store()).unwrap();
    assert_eq!(jobs.iter().map(|j| j.step_id).collect::<Vec<_>>(), vec![id]);
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn a_background_start_step_that_reruns_after_a_kill_leaves_one_unit() {
    let mut fx = Fixture::new();
    kill_before_completed(&fx);
    assert!(fx.try_tools(&[start("sleep 100")]).is_err());
    restart(&fx);
    let id = in_flight(&fx.store()).unwrap()[0].step_id;
    fx.recover(Duration::ZERO, Vec::new());
    let ran = fx.completed(id);
    assert_eq!((ran.completed.outcome, ran.completed.verified), (Outcome::Ok, true));
    assert_eq!(fx.units.starts(), vec![unit_name(id)], "one unit, from the first attempt");
    assert_eq!(running(&fx.store()).unwrap().len(), 1);
}

#[test]
fn a_start_step_killed_before_its_unit_started_reruns_and_starts_it_once() {
    let mut fx = Fixture::new();
    let id = in_flight_tool(&fx, &start("true"), EffectPolicy::Verify, 1);
    fx.recover(Duration::ZERO, Vec::new());
    assert_eq!(fx.attempts(id), vec![1, 2]);
    assert_eq!(fx.completed(id).completed.outcome, Outcome::Ok);
    assert_eq!(fx.units.starts(), vec![unit_name(id)]);
}

#[test]
fn a_unit_that_cannot_start_is_an_error_and_no_job() {
    let mut fx = Fixture::new();
    fx.units.set_broken(true);
    let ran = fx.tool(&start("true"));
    assert_eq!(ran.completed.outcome, Outcome::Error);
    assert!(
        shown(&ran).starts_with(&format!("cannot start background job daffy-bg-{}", ran.step_id))
    );
    assert_eq!(running(&fx.store()).unwrap(), Vec::new());
    let dir = fx.dir.path().join(format!("data/bg/{}", ran.step_id));
    assert!(!dir.exists(), "no item will come to remove its files");
}

#[test]
fn a_start_that_fails_while_its_unit_runs_keeps_the_job_s_files() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("sleep 100")).step_id;
    let data = fx.dir.path().join("data");
    let jobs = Jobs::new(fx.units.clone(), &data, None, ToolUser::Agentd);
    let err = jobs.start(id, "sleep 100", &fx.def.tools.workdir, &fx.def.tools.background);
    assert_eq!(err.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert!(jobs.exit_code_path(id).exists(), "the running job's files stay");
}

#[test]
fn a_job_that_ends_gives_one_tool_item_with_its_output_and_exit_code() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("make")).step_id;
    let mut watch = fx.watch();
    assert_eq!(fx.poll(&mut watch).items, Vec::new(), "it still runs");
    fx.units.finish(&unit_name(id), "built\nwarned", 2).unwrap();
    let items = fx.poll(&mut watch).items;
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.source.as_str(), format!("tool:{id}"));
    assert_eq!(item.dedupe_key, format!("tool:{id}"));
    assert_eq!(item.body, "built\nwarned\nexit 2");
    assert_eq!(item.meta["step_id"], json!(id.get()));
    assert_eq!(item.meta["unit"], json!(unit_name(id)));
    assert_eq!(item.meta["exit_code"], json!(2));
    let started_at = fx.events().into_iter().find(|e| e.seq == id).unwrap().ts;
    assert_eq!(item.meta["started_at"], json!(started_at.0));
    // The body holds the output; its file goes once the item is in the log.
    assert_eq!(item.meta.get("output_path"), None);
    assert!(item.meta["ended_at"].is_i64());
    fx.receive(items[0].clone());
    assert_eq!(running(&fx.store()).unwrap(), Vec::new(), "the item ends the watch");
    assert_eq!(fx.poll(&mut watch).items, Vec::new());
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn a_job_whose_unit_is_gone_with_no_exit_code_is_interrupted() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("sleep 100")).step_id;
    fx.units.vanish(&unit_name(id));
    let items = fx.poll(&mut fx.watch()).items;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].body, INTERRUPTED);
    assert_eq!(items[0].meta["exit_code"], json!(null));
}

#[test]
fn a_job_whose_unit_failed_with_no_exit_code_says_how_and_counts_as_started() {
    let mut fx = Fixture::new();
    let jobs = Jobs::new(fx.units.clone(), &fx.dir.path().join("data"), None, ToolUser::Agentd);
    let ids: Vec<_> = (0..2).map(|_| fx.tool(&start("sleep 100")).step_id).collect();
    let oom = background::Outcome { result: "oom-kill".into(), main: Some(MainEnd::Signal(9)) };
    fx.units.fail(&unit_name(ids[0]), oom);
    let timeout = background::Outcome { result: "timeout".into(), main: Some(MainEnd::Signal(9)) };
    fx.units.fail(&unit_name(ids[1]), timeout);
    // The manager's record is the unit: a rerun of the start would start none.
    assert!(jobs.started(ids[0]).unwrap());
    let items = fx.poll(&mut fx.watch()).items;
    let bodies: Vec<&str> = items.iter().map(|i| i.body.as_str()).collect();
    assert_eq!(
        bodies,
        [
            "killed: out of memory (tools.background.memory_max)",
            "ended with no exit code: systemd result timeout, signal 9",
        ]
    );
    assert_eq!(items[0].meta["exit_code"], json!(null));
    let exited = background::Outcome { result: "exit-code".into(), main: Some(MainEnd::Exited(1)) };
    let text = background::failed_text(&exited);
    assert_eq!(text, "ended with no exit code: systemd result exit-code, status 1");
}

#[test]
fn a_pause_freezes_every_running_job_until_the_resume() {
    let mut fx = Fixture::new();
    let a = fx.tool(&start("sleep 100")).step_id;
    let b = fx.tool(&start("sleep 100")).step_id;
    let mut watch = fx.watch();
    fx.poll(&mut watch);
    let paused = AgentPaused { by: PauseBy::Operator, reason: "lunch".into() };
    fx.store().append(NewEvent::new(EventKind::AgentPaused(paused))).unwrap();
    fx.poll(&mut watch);
    assert!(fx.units.frozen(&unit_name(a)) && fx.units.frozen(&unit_name(b)));
    // A restarted agentd knows no hold: it sets it again.
    fx.poll(&mut fx.watch());
    assert!(fx.units.frozen(&unit_name(a)));
    let resumed = AgentResumed { by: PauseBy::Operator };
    fx.store().append(NewEvent::new(EventKind::AgentResumed(resumed))).unwrap();
    let polled = fx.poll(&mut watch);
    assert!(polled.errors.is_empty(), "{:?}", polled.errors);
    assert!(!fx.units.frozen(&unit_name(a)) && !fx.units.frozen(&unit_name(b)));
}

#[test]
fn a_freeze_that_fails_is_tried_again_at_the_next_poll() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("sleep 100")).step_id;
    let mut watch = fx.watch();
    fx.poll(&mut watch);
    let paused = AgentPaused { by: PauseBy::Operator, reason: "lunch".into() };
    fx.store().append(NewEvent::new(EventKind::AgentPaused(paused))).unwrap();
    fx.units.set_broken(true);
    let polled = fx.poll(&mut watch);
    assert!(polled.errors.iter().any(|e| e.contains("cannot freeze")), "{:?}", polled.errors);
    fx.units.set_broken(false);
    let polled = fx.poll(&mut watch);
    assert!(polled.errors.is_empty(), "{:?}", polled.errors);
    assert!(fx.units.frozen(&unit_name(id)));
}

#[test]
fn a_freeze_that_keeps_failing_the_same_way_is_one_line_until_the_error_changes() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("sleep 100")).step_id;
    let mut watch = fx.watch();
    fx.poll(&mut watch);
    let paused = AgentPaused { by: PauseBy::Operator, reason: "lunch".into() };
    fx.store().append(NewEvent::new(EventKind::AgentPaused(paused))).unwrap();
    fx.units.set_broken(true);
    assert_eq!(fx.poll(&mut watch).errors.len(), 2, "the check and the freeze");
    for _ in 0..3 {
        let polled = fx.poll(&mut watch);
        assert!(polled.errors.is_empty(), "the same lines again: {:?}", polled.errors);
    }
    fx.units.set_broken(false);
    assert_eq!(fx.poll(&mut watch).errors, Vec::<String>::new());
    assert!(fx.units.frozen(&unit_name(id)));
    // A failure after a poll that worked is news again.
    let resumed = AgentResumed { by: PauseBy::Operator };
    fx.store().append(NewEvent::new(EventKind::AgentResumed(resumed))).unwrap();
    fx.units.set_broken(true);
    let polled = fx.poll(&mut watch);
    assert!(polled.errors.iter().any(|e| e.contains("cannot thaw")), "{:?}", polled.errors);
}

#[test]
fn a_manager_that_cannot_answer_is_one_error_line_per_job_and_no_item() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("sleep 100")).step_id;
    fx.units.set_broken(true);
    let polled = fx.poll(&mut fx.watch());
    assert_eq!(polled.items, Vec::new());
    assert_eq!(polled.errors.len(), 2, "{:?}", polled.errors);
    assert!(polled.errors[0].contains(&format!("cannot check background job daffy-bg-{id}")));
}

#[test]
fn a_job_s_files_stay_until_its_item_is_in_the_log_then_go() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("make")).step_id;
    let dir = fx.dir.path().join(format!("data/bg/{id}"));
    let mut watch = fx.watch();
    fx.units.finish(&unit_name(id), "built", 0).unwrap();
    let items = fx.poll(&mut watch).items;
    assert_eq!(items.len(), 1);
    assert!(dir.join("exit_code").exists(), "the item is not in the log yet");
    let again = fx.poll(&mut watch).items;
    assert_eq!(again, items, "not received: the same item again");
    assert!(dir.join("exit_code").exists());
    fx.receive(items[0].clone());
    let polled = fx.poll(&mut watch);
    assert!(polled.errors.is_empty(), "{:?}", polled.errors);
    assert!(!dir.exists(), "removed once the item is in the log");
    assert_eq!(fx.units.discards(), Vec::<String>::new(), "agentd's own directory");
}

#[test]
fn a_job_whose_output_is_not_agentd_s_has_it_removed_by_the_units() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("make")).step_id;
    let data = fx.dir.path().join("data");
    let out = fx.dir.path().join("out");
    let jobs = Jobs::new(fx.units.clone(), &data, Some(&out), ToolUser::Agentd);
    // The start step wrote the job's files to <data>/bg; the unit's go to <out>.
    let mut unit = fx.units.unit(&unit_name(id)).unwrap();
    unit.output = jobs.output_path(id);
    unit.exit_code = jobs.exit_code_path(id);
    fx.units.vanish(&unit.name);
    fx.units.start(&unit).unwrap();
    fx.units.finish(&unit.name, "built", 0).unwrap();
    let mut watch = Watch::new(jobs);
    let items = fx.poll(&mut watch).items;
    assert_eq!(items[0].body, "built\nexit 0");
    fx.receive(items[0].clone());
    fx.poll(&mut watch);
    assert_eq!(fx.units.discards(), vec![unit_name(id)]);
    assert!(!out.join(id.to_string()).exists() && !data.join(format!("bg/{id}")).exists());
}

#[test]
fn files_left_by_a_crash_after_the_item_go_at_the_next_start_and_a_running_job_keeps_its() {
    let mut fx = Fixture::new();
    let done = fx.tool(&start("make")).step_id;
    let runs = fx.tool(&start("sleep 100")).step_id;
    fx.units.finish(&unit_name(done), "built", 0).unwrap();
    let items = fx.poll(&mut fx.watch()).items;
    fx.receive(items[0].clone());
    // agentd stops here: a new watch knows nothing of the item.
    let bg = fx.dir.path().join("data/bg");
    assert!(bg.join(done.to_string()).exists());
    let polled = fx.poll(&mut fx.watch());
    assert!(polled.errors.is_empty(), "{:?}", polled.errors);
    assert!(!bg.join(done.to_string()).exists());
    assert!(bg.join(runs.to_string()).join("exit_code").exists());
}

#[test]
fn files_that_cannot_be_removed_are_one_error_line() {
    let mut fx = Fixture::new();
    let id = fx.tool(&start("make")).step_id;
    let data = fx.dir.path().join("data");
    let out = fx.dir.path().join("out");
    std::fs::create_dir_all(out.join(id.to_string())).unwrap();
    fx.units.finish(&unit_name(id), "built", 0).unwrap();
    let mut watch = Watch::new(Jobs::new(fx.units.clone(), &data, Some(&out), ToolUser::Agentd));
    let items = fx.poll(&mut watch).items;
    fx.receive(items[0].clone());
    fx.units.set_broken(true);
    let polled = fx.poll(&mut watch);
    assert_eq!(polled.errors.len(), 1, "{:?}", polled.errors);
    assert!(
        polled.errors[0]
            .contains(&format!("cannot remove the files of background job daffy-bg-{id}"))
    );
    assert!(fx.poll(&mut watch).errors.is_empty(), "the next start tries again");
}

#[test]
fn a_start_step_poisoned_at_its_attempt_limit_has_its_files_removed_by_the_first_poll() {
    let mut fx = Fixture::new();
    let id = in_flight_tool(&fx, &start("true"), EffectPolicy::Verify, fx.def.limits.poison);
    // Its attempts made the job directory, then crashed agentd.
    let dir = fx.dir.path().join(format!("data/bg/{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(fx.recover(Duration::ZERO, Vec::new()).poisoned, 1);
    let polled = fx.poll(&mut fx.watch());
    assert!(polled.errors.is_empty(), "{:?}", polled.errors);
    assert_eq!(polled.items, Vec::new(), "no job ran: no item");
    assert!(!dir.exists(), "no item will come to remove its files");
    assert!(fx.store().projections_match_rebuild().unwrap());
}

#[test]
fn a_poisoned_start_whose_unit_the_manager_cannot_tell_about_keeps_its_files_for_the_next_start() {
    let mut fx = Fixture::new();
    let id = in_flight_tool(&fx, &start("true"), EffectPolicy::Verify, fx.def.limits.poison);
    let dir = fx.dir.path().join(format!("data/bg/{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    fx.recover(Duration::ZERO, Vec::new());
    fx.units.set_broken(true);
    let mut watch = fx.watch();
    let polled = fx.poll(&mut watch);
    assert_eq!(polled.errors.len(), 1, "{:?}", polled.errors);
    assert!(polled.errors[0].contains(&format!("cannot check background job daffy-bg-{id}")));
    assert!(dir.exists(), "a unit may run");
    fx.units.set_broken(false);
    assert!(fx.poll(&mut watch).errors.is_empty(), "only a start's first poll looks");
    assert!(dir.exists());
    fx.poll(&mut fx.watch());
    assert!(!dir.exists(), "the next start's first poll removes them");
}
