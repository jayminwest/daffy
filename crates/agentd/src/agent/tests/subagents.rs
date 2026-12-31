//! A parent's subagents through the loop (`core/children.md`, "Subagent",
//! "Parent link", "Cascade"): `spawn_subagent` over [`FakeUnits`], the
//! subagent's agentd run in this process on `<data>/children/<name>`, the
//! link over the two control sockets, and the pause cascade. systemd
//! itself is proven by the NixOS VM tests.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use daffy_core::Seq;
use daffy_core::background::{FakeUnits, SubUnit, UnitState, Units};
use daffy_core::control::Request;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{InboxItem, PauseBy};
use daffy_core::tools::{Output, PlainFiles, StepCtx, ToolUser, VerifyResult};
use serde_json::{Value, json};

use super::children::{git, outputs, repo};
use super::{Harness, calls, done, events, faux, receive, settle};
use crate::agent::Agent;
use crate::channels::cli::Control as _;
use crate::channels::link;
use crate::children::watch::{self, Watch};
use crate::children::{ENDED, Subsessions, log_of};
use crate::definition::FILE;

const UNIT: &str = "daffy-child@lead.service";

/// A parent with the child tools, `send` and [`FakeUnits`]: its
/// definition is these lines plus `extra`.
pub(super) fn parent(extra: &str) -> Harness {
    let mut h = Harness::bare();
    h.units = Some(Arc::default());
    let text = format!(
        "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
         tools.enabled = [\"read\", \"send\", \"spawn_subagent\", \"end_child\", \"list_children\"]\n\
         limits.daily_cost = \"10\"\nchildren.worktree = false\n{extra}"
    );
    std::fs::write(h.data().join(FILE), text).unwrap();
    crate::init::init(h.data(), &h.clock(), &h.env()).unwrap_or_else(|e| panic!("{e:?}"));
    h
}

fn units(h: &Harness) -> Arc<FakeUnits> {
    h.units.clone().unwrap()
}

fn subs(h: &Harness) -> Subsessions {
    let env = h.env();
    Subsessions::new(env.units.clone().unwrap(), h.data(), &env, None)
}

fn dir(h: &Harness) -> PathBuf {
    h.data().join("children").join("lead")
}

/// A subsession unit `unit` that runs, its data directory at `data`.
fn running(h: &Harness, unit: &str, data: &Path) {
    std::fs::create_dir_all(data).unwrap();
    let sub = SubUnit {
        name: unit.to_owned(),
        data: data.to_owned(),
        user: ToolUser::Agentd,
        fleetd: None,
        machine_key: None,
        machine_name: None,
    };
    units(h).start_subsession(&sub).unwrap();
}

const CHILD: &str = "identity = \"You lead.\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                     tools.enabled = [\"read\", \"send\"]\nlimits.daily_cost = \"1\"\n";

pub(super) fn spawn(name: &str, definition: &str) -> Value {
    json!({
        "name": name,
        "definition": definition,
        "state": "# lead\nreview the diff\n",
        "prompt": "review the diff",
    })
}

/// A parent whose model makes `blocks` in one turn, then ends it.
pub(super) async fn turn(h: &Harness, blocks: &[(&str, &str, Value)]) -> Agent {
    let mut agent = h.start(vec![calls(blocks), done(), done()]);
    receive(&agent, "k1", "delegate");
    assert_eq!(settle(&mut agent).await, ["call_model", "run_tools", "call_model"]);
    agent
}

/// Every item of family `family`.
fn items(agent: &Agent, family: &str) -> Vec<InboxItem> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxReceived(i) if i.source.family() == family => Some(i),
            _ => None,
        })
        .collect()
}

/// The kind names of the `subagent_*` events, with their step.
fn subagent_events(agent: &Agent) -> Vec<(&'static str, Option<Seq>)> {
    events(agent)
        .iter()
        .filter(|e| e.kind.name().starts_with("subagent_"))
        .map(|e| (e.kind.name(), e.step_id))
        .collect()
}

/// The subagent's agentd on its data directory, as its unit runs it.
pub(super) fn child(
    h: &Harness,
    script: Vec<Result<daffy_core::provider::Response, daffy_core::provider::ProviderError>>,
) -> Agent {
    let dir = dir(h);
    h.try_start_with(&faux(script), |o| o.data.clone_from(&dir)).unwrap_or_else(|e| panic!("{e:?}"))
}

// core/children.md, "Subagent", "Start".
#[tokio::test(flavor = "multi_thread")]
async fn a_spawn_writes_the_definition_the_state_and_the_log_then_starts_the_unit() {
    let h = parent("");
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", CHILD))]).await;
    assert_eq!(outputs(&agent, "spawn_subagent"), [Ok("started subagent lead".to_owned())]);
    assert_eq!(units(&h).starts(), [UNIT]);
    let text = std::fs::read_to_string(dir(&h).join(FILE)).unwrap();
    let def = daffy_core::definition::parse(&text).unwrap();
    assert_eq!((def.name.as_str(), def.operator.address.as_deref()), ("a/lead", Some("parent")));
    assert_eq!(def.channels.enabled, ["parent"]);
    // worktree = false: it shares the parent's tools.workdir, not its own `~`.
    assert_eq!(def.tools.workdir, h.home());
    let state = std::fs::read_to_string(h.home().join("state-lead.md")).unwrap();
    assert_eq!(state, "# lead\nreview the diff\n");
    let log = log_of(&dir(&h)).unwrap().unwrap();
    let row = log.agent().unwrap();
    assert_eq!((row.name.as_str(), row.parent.as_deref()), ("a/lead", Some("a")));
    // Made with the parent's clock, not the system's.
    assert_eq!(row.created_at, h.clock().now());
    // The prompt is its first item, from parent, and wakes it (daffy-d988).
    let got: Vec<InboxItem> = log
        .read(..)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxReceived(i) => Some(i),
            _ => None,
        })
        .collect();
    assert_eq!(got.len(), 1);
    let (body, sender) = (got[0].body.as_str(), got[0].sender.as_deref());
    assert_eq!((got[0].source.as_str(), body, sender), ("parent", "review the diff", Some("a")));
    assert_eq!(daffy_core::inbox::pending(&log).unwrap().len(), 1);
    assert!(daffy_core::inbox::should_wake(&log, None, h.clock().now()).unwrap());
    let started = subagent_events(&agent);
    assert_eq!(started.len(), 1);
    let step = started[0].1.unwrap();
    // A rerun of the step finds its `subagent_started`: no second unit.
    let tool = agent.now.registry.get("spawn_subagent").unwrap();
    let ctx = |step_id| StepCtx {
        step_id,
        attempt: 2,
        workdir: h.data(),
        clock: h.clock.as_ref(),
        files: &PlainFiles,
    };
    let input = spawn("lead", CHILD);
    let want = VerifyResult::Happened(Output::text("started subagent lead"));
    assert_eq!(tool.verify(&input, &ctx(step)), want);
    assert_eq!(tool.verify(&input, &ctx(Seq(999))), VerifyResult::NotHappened);
    crate::children::subagent::check_parent(&dir(&h), "a", &h.clock()).unwrap();
    let e = crate::children::subagent::check_parent(&dir(&h), "b", &h.clock()).unwrap_err();
    assert_eq!((e.code, e.error.as_str()), (crate::exit::USAGE, "a/lead has parent a, not b"));
    let e = crate::children::subagent::check_parent(h.data(), "a", &h.clock()).unwrap_err();
    assert!(e.hint.contains("without --parent"), "{}", e.hint);
}

// core/children.md, "Subagent", "Start": a rerun of a spawn whose agentd
// was killed while it made the subagent's log makes the whole log.
#[tokio::test(flavor = "multi_thread")]
async fn a_spawn_after_a_kill_that_left_part_of_the_log_makes_the_whole_log() {
    let h = parent("");
    std::fs::create_dir_all(dir(&h)).unwrap();
    let part = dir(&h).join(format!("{}.new", crate::startup::DB));
    rusqlite::Connection::open(&part).unwrap().pragma_update(None, "journal_mode", "WAL").unwrap();
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", CHILD))]).await;
    assert_eq!(outputs(&agent, "spawn_subagent"), [Ok("started subagent lead".to_owned())]);
    assert!(!part.exists());
    let log = log_of(&dir(&h)).unwrap().unwrap();
    assert_eq!(log.agent().unwrap().parent.as_deref(), Some("a"));
    let kinds: Vec<_> = log.read(..).unwrap().iter().map(|e| e.kind.name()).collect();
    assert_eq!(kinds.first(), Some(&"definition_loaded"));
    crate::children::subagent::check_parent(&dir(&h), "a", &h.clock()).unwrap();
}

// core/children.md, "Tests": a definition beyond the parent's.
#[tokio::test(flavor = "multi_thread")]
async fn a_definition_beyond_the_parent_is_refused_with_the_fields_and_starts_nothing() {
    let h = parent("");
    let wide = CHILD.replace("[\"read\", \"send\"]", "[\"read\", \"bash\"]");
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", &wide))]).await;
    let err = outputs(&agent, "spawn_subagent").remove(0).unwrap_err();
    assert!(err.contains("tools.enabled") && err.contains("bash"), "{err}");
    assert_eq!(units(&h).starts(), Vec::<String>::new());
    assert!(!h.data().join("children").exists());
    assert_eq!(subagent_events(&agent), []);
}

// core/children.md, "Tools": a new subagent needs a prompt (daffy-d988).
#[tokio::test(flavor = "multi_thread")]
async fn a_spawn_with_no_prompt_is_refused_and_starts_nothing() {
    let h = parent("");
    let mut input = spawn("lead", CHILD);
    input.as_object_mut().unwrap().remove("prompt");
    let agent = turn(&h, &[("t0", "spawn_subagent", input)]).await;
    let err = outputs(&agent, "spawn_subagent").remove(0).unwrap_err();
    assert!(err.starts_with("prompt: a new subagent needs one"), "{err}");
    assert_eq!(units(&h).starts(), Vec::<String>::new());
    assert!(!h.data().join("children").exists());
    assert_eq!(subagent_events(&agent), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spawn_on_a_running_name_saves_a_new_version_and_an_ended_name_is_refused() {
    let h = parent("children.max_subagents = 1\n");
    // A child's children.max_subagents may not be over its parent's.
    let child = format!("{CHILD}children.max_subagents = 1\n");
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", &child))]).await;
    let again = spawn("lead", &child.replace("You lead.", "You lead, briefly."));
    let other = spawn("review", &child);
    let end = json!({"child": "lead", "reason": "done"});
    let script = vec![
        calls(&[("t1", "spawn_subagent", again)]),
        calls(&[("t2", "spawn_subagent", other.clone())]),
        calls(&[("t3", "end_child", end.clone())]),
        calls(&[("t4", "end_child", end)]),
        calls(&[("t5", "spawn_subagent", spawn("lead", &child))]),
        done(),
    ];
    drop(agent);
    let mut agent = h.try_start(&faux(script)).unwrap();
    receive(&agent, "k2", "go on");
    settle(&mut agent).await;
    let out = outputs(&agent, "spawn_subagent");
    assert!(out[1].as_ref().unwrap().starts_with("saved sha256:"), "{out:?}");
    // Its prompt goes over the link, and this lead has no agentd to take it.
    let not_sent = "your prompt did not reach it (subagent lead is not running): send it with \
                    send to subagent:lead";
    assert!(out[1].as_ref().unwrap().ends_with(not_sent), "{out:?}");
    let text = std::fs::read_to_string(dir(&h).join(FILE)).unwrap();
    assert!(text.contains("You lead, briefly."), "{text}");
    assert_eq!(
        out[2],
        Err("1 subagents run on this VM, and children.max_subagents is 1. Running: lead. End \
             one with end_child, or save a new definition of one that runs."
            .into())
    );
    let ends = outputs(&agent, "end_child");
    assert_eq!(ends, [Ok("ended lead".into()), Ok("subagent lead already ended".into())]);
    assert_eq!(
        out[3],
        Err("subagent lead ended, and a name is never used again. Pick another name.".into())
    );
    assert_eq!(units(&h).starts(), [UNIT], "one unit: a new version needs no restart");
    assert_eq!(units(&h).stops(), [UNIT]);
    let kinds: Vec<_> = subagent_events(&agent).iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, ["subagent_started", "subagent_started", "subagent_ended"]);
}

// core/children.md, "Subagent", "End": ending a subagent ends its running
// subsessions, and no one else's.
#[tokio::test(flavor = "multi_thread")]
async fn end_child_ends_the_subagent_and_its_running_subsessions_only() {
    let h = parent("");
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", CHILD))]).await;
    let lead = dir(&h);
    // Two of lead's subsessions run; a third directory's unit is gone.
    for id in ["5", "6", "7"] {
        std::fs::create_dir_all(lead.join("sub").join(id)).unwrap();
    }
    for id in ["5", "6"] {
        let data = lead.join("sub").join(id);
        running(&h, &format!("daffy-sub-lead-{id}"), &data);
    }
    // A sibling subagent's subsession, and one of the agent's own, run too.
    let sibling = h.data().join("children/review/sub/9");
    running(&h, "daffy-sub-review-9", &sibling);
    let own_sub = h.data().join("sub/3");
    running(&h, "daffy-sub-3", &own_sub);

    let end = calls(&[("e1", "end_child", json!({"child": "lead", "reason": "done"}))]);
    drop(agent);
    let mut agent = h.try_start(&faux(vec![end, done()])).unwrap();
    receive(&agent, "k2", "that is enough");
    settle(&mut agent).await;

    assert_eq!(outputs(&agent, "end_child"), [Ok("ended lead".to_owned())]);
    assert_eq!(
        units(&h).stops(),
        ["daffy-sub-lead-5", "daffy-sub-lead-6", UNIT],
        "its subsessions, then its own unit"
    );
    for name in ["daffy-sub-review-9", "daffy-sub-3"] {
        let state = units(&h).state(name, ToolUser::Agentd).unwrap();
        assert_eq!(state, UnitState::Running, "{name}");
    }
    // Each stopped subsession holds the reason, so a poll of lead that still
    // ran would give its item `ended`, not `lost`.
    for id in ["5", "6"] {
        let file = lead.join("sub").join(id).join(ENDED);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"reason\":\"done\"}");
    }
    assert!(!lead.join("sub/7").join(ENDED).exists(), "a unit that is gone is not ended");
    assert!(!sibling.join(ENDED).exists(), "a sibling's subsession");
    assert!(!own_sub.join(ENDED).exists(), "the agent's own subsession");
    let kinds: Vec<_> = subagent_events(&agent).iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, ["subagent_started", "subagent_ended"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_starts_a_subagent_with_no_unit_and_list_children_shows_it() {
    let h = parent("");
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", CHILD))]).await;
    units(&h).vanish(UNIT);
    drop(agent);
    let list = calls(&[("l1", "list_children", json!({}))]);
    let end = calls(&[("e1", "end_child", json!({"child": "lead", "reason": "done"}))]);
    let mut agent = h
        .try_start(&faux(vec![list, end, calls(&[("l2", "list_children", json!({}))]), done()]))
        .unwrap();
    assert_eq!(units(&h).starts(), [UNIT, UNIT], "a start brings it back");
    receive(&agent, "k2", "how is it going");
    settle(&mut agent).await;
    let lists = outputs(&agent, "list_children");
    let running = lists[0].as_ref().unwrap();
    assert!(running.starts_with("lead  subagent  running  started "), "{running}");
    assert!(running.ends_with("  $0.00"), "{running}");
    let ended = lists[1].as_ref().unwrap();
    assert!(ended.starts_with("lead  subagent  ended  started "), "{ended}");
    drop(agent);
    let _agent = h.start(vec![done()]);
    assert_eq!(units(&h).starts().len(), 2, "an ended subagent stays ended");
}

// core/children.md, "Tests": a subagent that sends to `parent`, and the
// reply that reaches it.
#[tokio::test(flavor = "multi_thread")]
async fn the_parent_link_carries_a_send_each_way_as_one_item() {
    let h = parent("");
    let tell = json!({"to": "subagent:lead", "text": "rebase first"});
    let script = vec![
        calls(&[("t0", "spawn_subagent", spawn("lead", CHILD))]),
        done(),
        calls(&[("t1", "send", tell)]),
        done(),
        done(),
    ];
    let mut agent = h.start(script);
    receive(&agent, "k1", "start lead");
    settle(&mut agent).await;
    let report = json!({"to": "parent", "text": "done: see notes.md"});
    let mut lead = child(&h, vec![calls(&[("c1", "send", report)]), done()]);
    receive(&agent, "k2", "tell lead");
    settle(&mut agent).await;
    let sent = outputs(&agent, "send").remove(0).unwrap();
    assert!(sent.starts_with("sent to subagent:lead as "), "{sent}");
    let got = items(&lead, "parent");
    // The spawn's prompt came first: it woke the subagent.
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].body, "review the diff");
    assert_eq!((got[1].body.as_str(), got[1].sender.as_deref()), ("rebase first", Some("a")));
    settle(&mut lead).await;
    assert_eq!(outputs(&lead, "send"), [Ok(format!("sent to parent as {}", items_seq(&agent)))]);
    let got = items(&agent, "subagent");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].source.as_str(), "subagent:lead");
    assert_eq!(
        (got[0].body.as_str(), got[0].sender.as_deref()),
        ("done: see notes.md", Some("a/lead"))
    );
    assert_eq!(got[0].meta["name"], "lead");
    assert!(got[0].meta["step_id"].as_u64().is_some());
    // A rerun of the child's send is deduped by its key: the same item.
    let socket = h.data().join(daffy_core::control::SOCKET);
    let key = got[0].dedupe_key.clone();
    let again =
        Request::LinkSend { from: "lead".into(), key: key.clone(), step_id: 1, text: "x".into() };
    let seq = items_seq(&agent).get();
    let answer = tokio::task::block_in_place(|| link::call(&socket, &again)).unwrap();
    assert_eq!(answer["seq"], seq);
    let found = Request::LinkVerify { from: "lead".into(), key };
    let answer = tokio::task::block_in_place(|| link::call(&socket, &found)).unwrap();
    assert_eq!(answer["seq"], seq);
    assert_eq!(items(&agent, "subagent").len(), 1);
    // Only a subagent that runs may send.
    let stranger =
        Request::LinkSend { from: "ghost".into(), key: "k".into(), step_id: 1, text: "x".into() };
    let Err(link::LinkError::Failed(e)) =
        tokio::task::block_in_place(|| link::call(&socket, &stranger))
    else {
        panic!("a stranger's send was taken");
    };
    assert_eq!(e, "ghost is not a subagent of a that runs");
}

/// The seq of the parent's one `subagent` item.
fn items_seq(agent: &Agent) -> Seq {
    events(agent)
        .iter()
        .find(|e| matches!(&e.kind, EventKind::InboxReceived(i) if i.source.family() == "subagent"))
        .map(|e| e.seq)
        .unwrap()
}

// core/children.md, "Tests": a paused parent pauses its subagents by
// `Parent`, and a resume undoes it; a pause of the subagent's own stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_of_the_parent_pauses_the_subagent_until_the_resume() {
    let h = parent("");
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", CHILD))]).await;
    let lead = child(&h, vec![done()]);
    let mut w = Watch::new(subs(&h));
    let poll = |w: &mut Watch| {
        tokio::task::block_in_place(|| watch::poll(agent.shared(), w, h.clock.as_ref()));
    };
    let by = |lead: &Agent| {
        daffy_core::control::paused(&lead.store()).unwrap().map(|p| (p.by, p.reason))
    };
    agent.shared().pause("review").unwrap();
    poll(&mut w);
    assert_eq!(by(&lead), Some((PauseBy::Parent, "parent a paused: review".into())));
    poll(&mut w);
    agent.shared().resume().unwrap();
    poll(&mut w);
    assert_eq!(by(&lead), None);
    lead.shared().pause("mine").unwrap();
    agent.shared().pause("again").unwrap();
    poll(&mut w);
    agent.shared().resume().unwrap();
    poll(&mut w);
    assert_eq!(by(&lead).map(|b| b.0), Some(PauseBy::Operator), "the operator's pause stays");
    let n = events(&lead).iter().filter(|e| e.kind.name().starts_with("agent_")).count();
    assert_eq!(n, 3, "paused, resumed, paused");
    // A subagent that does not run: one line, said once.
    drop(lead);
    agent.shared().pause("down").unwrap();
    poll(&mut w);
    poll(&mut w);
    let lines: Vec<String> =
        h.lines().into_iter().filter(|l| l.contains("cannot pause subagent lead")).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("not running"), "{lines:?}");
}

// daffy-730f1b: a resume that finds the subagent's agentd down (killed, its
// unit not started again yet) is one line, not a crash, and the next poll
// once it runs again resumes it. A pause by its parent outlives the kill.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_that_finds_the_subagent_down_takes_once_it_runs_again() {
    let h = parent("");
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", CHILD))]).await;
    let lead = child(&h, vec![done()]);
    let mut w = Watch::new(subs(&h));
    let poll = |w: &mut Watch| {
        tokio::task::block_in_place(|| watch::poll(agent.shared(), w, h.clock.as_ref()));
    };
    let by = |lead: &Agent| daffy_core::control::paused(&lead.store()).unwrap().map(|p| p.by);
    agent.shared().pause("poisoned").unwrap();
    poll(&mut w);
    assert_eq!(by(&lead), Some(PauseBy::Parent));
    drop(lead); // The kill.
    agent.shared().resume().unwrap();
    poll(&mut w);
    poll(&mut w);
    let down: Vec<String> =
        h.lines().into_iter().filter(|l| l.contains("cannot resume subagent lead")).collect();
    assert_eq!(down.len(), 1, "{down:?}");
    let lead = child(&h, vec![done()]);
    assert_eq!(by(&lead), Some(PauseBy::Parent), "its parent's pause outlives the kill");
    poll(&mut w);
    assert_eq!(by(&lead), None, "the resume is tried again and takes");
}

// core/children.md, "Tools": a subagent's worktree is on a branch that its
// own subsessions' branches can live beside (daffy-a1eb).
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_gets_its_own_worktree_on_a_branch_under_its_path() {
    let h = parent("");
    let work = repo(&h);
    let mut text = std::fs::read_to_string(h.data().join(FILE)).unwrap();
    text = text.replace("children.worktree = false\n", "");
    text = format!("{text}tools.workdir = {:?}\n", work.display().to_string());
    std::fs::write(h.data().join(FILE), text).unwrap();
    let agent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", CHILD))]).await;
    assert_eq!(outputs(&agent, "spawn_subagent"), [Ok("started subagent lead".to_owned())]);
    let at = work.join(".daffy/worktrees/lead");
    let def = std::fs::read_to_string(dir(&h).join(FILE)).unwrap();
    assert!(def.contains(&format!("workdir = {:?}", at.display().to_string())), "{def}");
    git(&work, &["branch", "agent/a/lead/sub-9"]);
    let branches = git(&work, &["branch", "--format=%(refname:short)"]);
    assert!(branches.contains("agent/a/lead/main"), "{branches}");
}

/// A fleetd that saves a child's definition as version 3, refuses `bad`
/// with a field error, and answers 500 to the rest.
async fn fake_fleetd() -> String {
    use axum::extract::Path;
    use axum::http::StatusCode;
    let app = axum::Router::new().route(
        "/v1/children/{name}/definition",
        axum::routing::put(|Path(name): Path<String>| async move {
            let (status, body) = match name.as_str() {
                "lead" => (StatusCode::OK, json!({"version": 3, "sha256": "x"})),
                "bad" => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({"error": "invalid", "code": "invalid", "errors": [
                        {"field": "model", "value": "\"big\"", "problem": "is not in the parent's children.models"}
                    ]}),
                ),
                _ => (StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "boom"})),
            };
            (status, axum::Json(body))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

// fleetd/definitions.md, "Child definitions": the save, and its failures.
#[tokio::test(flavor = "multi_thread")]
async fn fleetd_s_answer_to_a_save_is_the_stamped_text_or_the_reason() {
    let url = fake_fleetd().await;
    let closed = format!("http://127.0.0.1:{}", daffy_core::testing::unused_port());
    let save = move |url: String, name: &'static str| {
        tokio::task::spawn_blocking(move || {
            crate::children::subagent::save(&url, "a", name, "name = \"a/x\"\n", None)
        })
    };
    let saved = save(url.clone(), "lead").await.unwrap().unwrap();
    assert_eq!(saved, "name = \"a/x\"\nversion = 3\n");
    let err = save(url.clone(), "bad").await.unwrap().unwrap_err();
    assert_eq!(
        err,
        "fleetd refused the definition:\nmodel: is not in the parent's children.models"
    );
    let err = save(url, "other").await.unwrap().unwrap_err();
    assert!(err.starts_with("the definition was not saved: fleetd answered 500"), "{err}");
    assert!(err.ends_with("No unit started."), "{err}");
    let err = save(closed, "lead").await.unwrap().unwrap_err();
    assert!(err.starts_with("the definition was not saved: fleetd is unreachable"), "{err}");
}
