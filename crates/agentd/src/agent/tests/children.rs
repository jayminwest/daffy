//! A parent's subsessions through the loop (`core/children.md`, "Tools",
//! "Subsession"): `spawn_subsession` over [`FakeUnits`], the child run in
//! this process on the directory the unit was given, and its one
//! `subsession:<step_id>` item. systemd itself is proven by the NixOS VM
//! tests.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use daffy_core::Seq;
use daffy_core::background::FakeUnits;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{
    InboxItem, Outcome, OutputBody, StepOutput, SubsessionStarted, ToolOutput,
};
use daffy_core::provider::{Provider, ProviderError, Response};
use daffy_core::tools::{PlainFiles, StepCtx, VerifyResult};
use serde_json::{Value, json};

use super::{Harness, calls, done, events, faux, receive, reply, settle};
use crate::agent::Agent;
use crate::channels::cli::Control as _;
use crate::children::watch::{self, Watch};
use crate::children::{ENDED, Subsessions};
use crate::definition::FILE;
use crate::subsession::{self, JOB};

const TOOLS: &str =
    "tools.enabled = [\"read\", \"spawn_subsession\", \"end_child\", \"list_children\"]\n";

/// A parent with the child tools and [`FakeUnits`]: its definition is
/// these lines plus `extra`.
pub(super) fn parent(extra: &str) -> Harness {
    let mut h = Harness::bare();
    h.units = Some(Arc::default());
    let text = format!(
        "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n{TOOLS}{extra}"
    );
    std::fs::write(h.data().join(FILE), text).unwrap();
    crate::init::init(h.data(), &h.clock(), &h.env()).unwrap_or_else(|e| panic!("{e:?}"));
    h
}

pub(super) fn units(h: &Harness) -> Arc<FakeUnits> {
    h.units.clone().unwrap()
}

pub(super) fn spawn(task: &str) -> Value {
    json!({"task": task, "context": "fork"})
}

/// A parent whose model spawns one subsession per `inputs`, then ends its
/// turn. `later` more turns end at once.
pub(super) async fn spawned(h: &Harness, inputs: &[Value], later: usize) -> Agent {
    let ids: Vec<String> = (0..inputs.len()).map(|i| format!("t{i}")).collect();
    let blocks: Vec<(&str, &str, Value)> = ids
        .iter()
        .zip(inputs)
        .map(|(id, v)| (id.as_str(), "spawn_subsession", v.clone()))
        .collect();
    let mut script = vec![calls(&blocks), done()];
    script.extend((0..later).map(|_| done()));
    let mut agent = h.start(script);
    receive(&agent, "k1", "delegate");
    assert_eq!(settle(&mut agent).await, ["call_model", "run_tools", "call_model"]);
    agent
}

/// Every `subsession_started`, with its event's step.
pub(super) fn started(agent: &Agent) -> Vec<(SubsessionStarted, Option<Seq>)> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::SubsessionStarted(s) => Some((s, e.step_id)),
            _ => None,
        })
        .collect()
}

/// Every `subsession` item.
pub(super) fn items(agent: &Agent) -> Vec<InboxItem> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxReceived(i) if i.source.family() == "subsession" => Some(i),
            _ => None,
        })
        .collect()
}

/// The output text of each tool step `name`, in order.
pub(super) fn outputs(agent: &Agent, name: &str) -> Vec<Result<String, String>> {
    let mut names = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for e in events(agent) {
        match e.kind {
            EventKind::StepStarted(s) => {
                if let daffy_core::log::payloads::StepKind::Tool { name, .. } = s.kind {
                    names.insert(e.seq, name);
                }
            }
            EventKind::StepCompleted(c) if names.get(&e.step_id.unwrap()) == Some(&name.into()) => {
                let text = match c.output {
                    StepOutput::Tool(ToolOutput { body: OutputBody::Text { text }, .. }) => text,
                    _ => String::new(),
                };
                out.push(if c.outcome == Outcome::Ok { Ok(text) } else { Err(text) });
            }
            _ => {}
        }
    }
    out
}

pub(super) fn subs(h: &Harness) -> Subsessions {
    let env = h.env();
    Subsessions::new(env.units.clone().unwrap(), h.data(), &env, None)
}

/// One watcher poll, as the thread does every second (the harness starts
/// none).
pub(super) fn poll(h: &Harness, agent: &Agent) {
    let mut w = Watch::new(subs(h));
    watch::poll(agent.shared(), &mut w, h.clock.as_ref());
}

/// Runs the subsession in `dir` to its end, as its unit does.
pub(super) async fn run_child(
    h: &Harness,
    dir: &Path,
    script: Vec<Result<Response, ProviderError>>,
) {
    let prepared = subsession::create(dir, &h.clock(), &h.env()).unwrap();
    let p: Arc<dyn Provider> = faux(script);
    let mut child = h
        .try_start_with(&p, |o| {
            o.data = dir.to_owned();
            o.subsession = Some(prepared.clone());
        })
        .unwrap_or_else(|e| panic!("{e:?}"));
    child.run().await.unwrap();
}

pub(super) fn text(t: &str) -> Result<Response, ProviderError> {
    reply(json!([{"type": "text", "text": t}]), daffy_core::provider::StopReason::EndTurn)
}

// core/children.md, "Tests": 3 at once, 3 items, no step of theirs.
#[tokio::test(flavor = "multi_thread")]
async fn spawns_of_one_turn_start_one_unit_each_and_each_result_arrives_once() {
    let h = parent("children.worktree = false\n");
    let mut agent = spawned(&h, &[spawn("a"), spawn("b"), spawn("c")], 1).await;
    let started = started(&agent);
    assert_eq!(started.len(), 3);
    let mut names = units(&h).starts();
    names.sort();
    let mut want: Vec<String> = started.iter().map(|(s, _)| s.unit.clone()).collect();
    want.sort();
    assert_eq!(names, want);
    for (s, step) in &started {
        assert_eq!(*step, Some(s.step_id), "the event belongs to the spawn step");
        assert_eq!(s.unit, format!("daffy-sub-{}", s.step_id));
        assert_eq!(s.model.0, "m");
        let unit = units(&h).subsession(&s.unit).unwrap();
        assert_eq!(unit.data, h.data().join("sub").join(s.step_id.to_string()));
        assert!(unit.data.join(JOB).exists());
    }
    let ok: Vec<_> = outputs(&agent, "spawn_subsession");
    assert!(ok.iter().all(|o| o.as_ref().is_ok_and(|t| t.starts_with("started subsession "))));
    poll(&h, &agent);
    assert_eq!(items(&agent), Vec::new(), "they still run");
    for (s, _) in &started {
        let dir = units(&h).subsession(&s.unit).unwrap().data;
        run_child(&h, &dir, vec![text(&format!("result of {}", s.step_id))]).await;
        units(&h).vanish(&s.unit);
    }
    poll(&h, &agent);
    poll(&h, &agent);
    let items = items(&agent);
    assert_eq!(items.len(), 3, "{items:?}");
    for (s, _) in &started {
        let item = items.iter().find(|i| i.dedupe_key == format!("subsession:{}", s.step_id));
        let item = item.unwrap();
        assert_eq!(item.body, format!("result of {}", s.step_id));
        assert_eq!(item.meta["status"], "done");
    }
    assert!(events(&agent).iter().all(|e| e.kind.name() != "subsession_seeded"));
    assert_eq!(settle(&mut agent).await, ["call_model"]);
}

// core/children.md, "Tools": a fresh subsession takes a reasoning level; a
// fork keeps the parent's and may not set one.
#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_spawn_sets_the_reasoning_level_and_a_fork_may_not() {
    let h = parent("children.worktree = false\n");
    let inputs = [
        json!({"task": "a", "context": "fresh", "reasoning": "max"}),
        json!({"task": "b", "context": "fork", "reasoning": "low"}),
    ];
    let agent = spawned(&h, &inputs, 0).await;
    let (s, _) = started(&agent).remove(0);
    let data = units(&h).subsession(&s.unit).unwrap().data;
    let job: Value = serde_json::from_slice(&std::fs::read(data.join(JOB)).unwrap()).unwrap();
    assert_eq!(job["seed"]["reasoning"], json!("max"));
    let out = outputs(&agent, "spawn_subsession");
    assert!(out[0].as_ref().is_ok_and(|t| t.starts_with("started subsession ")));
    let err = out[1].as_ref().unwrap_err();
    assert!(err.contains("a forked subsession keeps your reasoning level"), "{err}");
}

// core/children.md, "Tests": a killed unit gives one lost item.
#[tokio::test(flavor = "multi_thread")]
async fn a_unit_that_dies_gives_one_lost_item() {
    let h = parent("children.worktree = false\n");
    let agent = spawned(&h, &[spawn("a")], 0).await;
    let (s, _) = started(&agent).remove(0);
    units(&h).vanish(&s.unit);
    poll(&h, &agent);
    poll(&h, &agent);
    let items = items(&agent);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].meta["status"], "lost");
}

// A result file or a log that is there and cannot be read is a line, not a
// wrong `lost` item: the item waits until the next poll can read them.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_result_or_log_is_a_line_and_the_item_waits() {
    use daffy_core::Clock as _;
    let h = parent("children.worktree = false\n");
    let agent = spawned(&h, &[spawn("a")], 0).await;
    let (s, _) = started(&agent).remove(0);
    let dir = units(&h).subsession(&s.unit).unwrap().data;
    run_child(&h, &dir, vec![text("x")]).await;
    units(&h).vanish(&s.unit);
    std::fs::write(dir.join(subsession::RESULT), b"{\"end\":").unwrap();
    let mut w = Watch::new(subs(&h));
    let mut look = || w.poll(&agent.shared().store, h.clock.now()).unwrap();
    let polled = look();
    assert!(polled.ended.is_empty(), "{:?}", polled.ended);
    let want = format!("agentd: cannot tell how subsession {} ended: cannot parse ", s.step_id);
    assert!(polled.errors.len() == 1 && polled.errors[0].starts_with(&want), "{polled:?}");
    assert!(look().errors.is_empty(), "the same line is said once");
    std::fs::remove_file(dir.join(subsession::RESULT)).unwrap();
    std::fs::write(dir.join(crate::startup::DB), b"not an sqlite database").unwrap();
    let polled = look();
    assert!(polled.ended.is_empty(), "{:?}", polled.ended);
    assert!(polled.errors[0].contains("(db_corrupt). Its item waits.\nhint: "), "{polled:?}");
    std::fs::remove_file(dir.join(crate::startup::DB)).unwrap();
    let polled = look();
    assert_eq!(polled.ended.len(), 1, "{polled:?}");
    assert!(polled.errors.is_empty(), "{polled:?}");
}

// core/children.md, "Tests": a kill of the parent's agentd while a
// subsession runs; its item arrives once after the restart.
#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_outlives_its_parent_s_agentd_and_its_item_arrives_once_at_startup() {
    let h = parent("children.worktree = false\n");
    let agent = spawned(&h, &[spawn("a")], 0).await;
    let (s, _) = started(&agent).remove(0);
    drop(agent); // The kill.
    let dir = units(&h).subsession(&s.unit).unwrap().data;
    run_child(&h, &dir, vec![text("counted")]).await;
    units(&h).vanish(&s.unit);
    let agent = h.start(vec![done()]);
    assert_eq!(units(&h).starts().len(), 1, "no second unit");
    let got = items(&agent);
    assert_eq!(got.len(), 1, "received in startup step 11");
    assert_eq!(got[0].body, "counted");
    poll(&h, &agent);
    assert_eq!(items(&agent).len(), 1);
}

// core/children.md, "Tests": a rerun of a spawn step starts no second unit.
#[tokio::test(flavor = "multi_thread")]
async fn the_verify_check_of_a_spawn_is_its_unit_or_its_job_file() {
    let h = parent("children.worktree = false\n");
    let agent = spawned(&h, &[spawn("a")], 0).await;
    let (s, _) = started(&agent).remove(0);
    let tool = agent.now.registry.get("spawn_subsession").unwrap();
    let ctx = |step_id| StepCtx {
        step_id,
        attempt: 2,
        workdir: h.data(),
        clock: h.clock.as_ref(),
        files: &PlainFiles,
    };
    let want = VerifyResult::Happened(daffy_core::tools::Output::text(format!(
        "started subsession {}",
        s.step_id
    )));
    assert_eq!(tool.verify(&spawn("a"), &ctx(s.step_id)), want);
    units(&h).vanish(&s.unit);
    assert_eq!(tool.verify(&spawn("a"), &ctx(s.step_id)), want, "the job file stays");
    assert_eq!(tool.verify(&spawn("a"), &ctx(Seq(999))), VerifyResult::NotHappened);
}

#[tokio::test(flavor = "multi_thread")]
async fn end_child_stops_the_unit_and_its_item_is_ended_with_the_reason() {
    let h = parent("children.worktree = false\n");
    let mut agent = spawned(&h, &[spawn("a")], 0).await;
    let (s, _) = started(&agent).remove(0);
    let id = s.step_id.to_string();
    let end = calls(&[("e1", "end_child", json!({"child": id, "reason": "not needed"}))]);
    let missing = calls(&[("e2", "end_child", json!({"child": "77", "reason": "x"}))]);
    let p = faux(vec![end, missing, done(), done()]);
    drop(agent);
    agent = h.try_start(&p).unwrap();
    receive(&agent, "k2", "stop it");
    settle(&mut agent).await;
    assert_eq!(units(&h).stops(), vec![s.unit.clone()]);
    assert!(h.data().join("sub").join(&id).join(ENDED).exists());
    let out = outputs(&agent, "end_child");
    assert_eq!(out[0], Ok(format!("ended {id}")));
    assert_eq!(out[1], Err(format!("no child 77. The children that run: {id}.")));
    poll(&h, &agent);
    let items = items(&agent);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].meta["status"], "ended");
    assert!(items[0].body.contains("ended: not needed"), "{}", items[0].body);
}

#[tokio::test(flavor = "multi_thread")]
async fn list_children_gives_each_child_s_status() {
    let h = parent("children.worktree = false\n");
    let mut agent = spawned(&h, &[spawn("a"), spawn("b")], 0).await;
    let mut ids: Vec<Seq> = started(&agent).iter().map(|(s, _)| s.step_id).collect();
    ids.sort(); // The two spawns ran in parallel: either may have written first.
    units(&h).vanish(&format!("daffy-sub-{}", ids[0]));
    poll(&h, &agent);
    let list = calls(&[("l1", "list_children", json!({}))]);
    drop(agent);
    agent = h.try_start(&faux(vec![list, done()])).unwrap();
    settle(&mut agent).await;
    let out = outputs(&agent, "list_children").remove(0).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(lines[0].starts_with(&format!("{}  subsession  lost  started ", ids[0])), "{out}");
    assert!(lines[1].starts_with(&format!("{}  subsession  running  started ", ids[1])), "{out}");
    assert!(lines[1].ends_with("  $0.00"), "{out}");
}

// core/children.md, "Tests": a paused parent freezes its subsessions.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_freezes_the_subsession_until_the_resume() {
    let h = parent("children.worktree = false\n");
    let agent = spawned(&h, &[spawn("a")], 0).await;
    let (s, _) = started(&agent).remove(0);
    let mut w = Watch::new(subs(&h));
    agent.shared().pause("wait").unwrap();
    watch::poll(agent.shared(), &mut w, h.clock.as_ref());
    assert!(units(&h).frozen(&s.unit));
    agent.shared().resume().unwrap();
    watch::poll(agent.shared(), &mut w, h.clock.as_ref());
    assert!(!units(&h).frozen(&s.unit));
}

// core/children.md, "Failures": a spawn over the cap (A21).
#[tokio::test(flavor = "multi_thread")]
async fn a_spawn_over_the_cap_fails_with_the_cap_and_starts_no_unit() {
    let h = parent("children.worktree = false\nchildren.max_subsessions = 2\n");
    // A subagent's subsession runs on the VM too.
    std::fs::create_dir_all(h.data().join("children/lead/sub/5")).unwrap();
    let other = daffy_core::background::SubUnit {
        name: "daffy-sub-lead-5".into(),
        data: h.data().join("children/lead/sub/5"),
        user: daffy_core::tools::ToolUser::Agentd,
        fleetd: None,
        machine_key: None,
        machine_name: None,
    };
    daffy_core::background::Units::start_subsession(units(&h).as_ref(), &other).unwrap();
    let agent = spawned(&h, &[spawn("a"), spawn("b")], 0).await;
    assert_eq!(started(&agent).len(), 1);
    assert_eq!(units(&h).starts().len(), 2);
    let out = outputs(&agent, "spawn_subsession");
    let err = out.iter().find_map(|o| o.clone().err()).unwrap();
    let ok = started(&agent)[0].0.step_id;
    assert_eq!(
        err,
        format!(
            "2 subsessions run on this VM, and children.max_subsessions is 2. Running: {ok}, \
             lead/5. Wait for one to end, or end one with end_child."
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn agentd_with_no_units_refuses_a_spawn() {
    let mut h = parent("children.worktree = false\n");
    h.units = None;
    let mut agent = h.start(vec![calls(&[("t0", "spawn_subsession", spawn("a"))]), done()]);
    receive(&agent, "k1", "delegate");
    settle(&mut agent).await;
    let err = outputs(&agent, "spawn_subsession").remove(0).unwrap_err();
    assert!(err.starts_with("spawn_subsession needs systemd"), "{err}");
    assert_eq!(started(&agent).len(), 0);
}

pub(super) fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// `tools.workdir` = a git repository with one commit.
pub(super) fn repo(h: &Harness) -> PathBuf {
    let work = h.home().join("repo");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    git(&work, &[&id[..], &["commit", "-q", "--allow-empty", "-m", "init"]].concat());
    work
}

// core/children.md, "Tests": two subsessions with worktrees.
#[tokio::test(flavor = "multi_thread")]
async fn each_subsession_gets_its_own_worktree_on_its_own_branch() {
    let h = parent("");
    let work = repo(&h);
    let mut text = std::fs::read_to_string(h.data().join(FILE)).unwrap();
    writeln!(text, "tools.workdir = {:?}", work.display().to_string()).unwrap();
    std::fs::write(h.data().join(FILE), text).unwrap();
    let agent = spawned(&h, &[spawn("a"), spawn("b")], 0).await;
    let started = started(&agent);
    assert_eq!(started.len(), 2, "{:?}", outputs(&agent, "spawn_subsession"));
    let branches = git(&work, &["branch", "--format=%(refname:short)"]);
    for (s, _) in &started {
        let at = work.join(".daffy/worktrees").join(format!("sub-{}", s.step_id));
        assert_eq!(s.worktree.as_deref(), Some(at.to_str().unwrap()));
        assert!(at.join(".git").exists());
        assert!(branches.contains(&format!("agent/a/sub-{}", s.step_id)), "{branches}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worktree_spawn_outside_a_git_repository_fails_with_the_fix() {
    let h = parent("");
    let agent = spawned(&h, &[spawn("a")], 0).await;
    let err = outputs(&agent, "spawn_subsession").remove(0).unwrap_err();
    let want = format!(
        "tools.workdir {} is not a git repository. Pass worktree = false to share it.",
        h.home().join("").display()
    );
    assert_eq!(err, want);
    assert_eq!(units(&h).starts().len(), 0);
}
