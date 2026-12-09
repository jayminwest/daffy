//! The dashboard's actions through the real port 8000, as an operator's
//! browser posts them (`fleetd/dashboard.md`, "Actions", M4 tests 4 and 5).

use serde_json::{Value, json};

use super::{World, ops};
use daffy_core::fleet::AgentName;
use daffy_core::fleet::supervision::alerts;
use daffy_core::log::payloads::{
    AgentPaused, AlertCode, AlertRaised, EffectPolicy, PauseBy, StepKind, StepPoisoned, StepStarted,
};
use daffy_core::log::{EventKind, NewEvent, StepLink, Store};
use daffy_core::replica::{self, After, Replica, batch};
use daffy_core::{Clock, Seq};

/// The dashboard's origin in the test settings.
const ORIGIN: &str = "https://fleet.exe.xyz:8000";
const ME: &str = "dashboard:op@x.y";

struct Answer {
    status: u16,
    location: String,
    body: String,
}

impl World {
    /// A form post from the operator's browser: no redirect followed.
    async fn post(&self, path: &str, form: &[(&str, &str)]) -> Answer {
        self.send(path, Some(form)).await
    }

    /// A post with `form`, or a script's bare post with no body and no
    /// Content-Type (`None`).
    async fn send(&self, path: &str, form: Option<&[(&str, &str)]>) -> Answer {
        let client =
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let req = client
            .post(format!("http://{}{path}", self.fleetd().agent_addr()))
            .header("X-Exedev-Userid", crate::tests::OPERATOR)
            .header("X-Exedev-Email", "op@x.y")
            .header("Origin", ORIGIN);
        let req = match form {
            Some(form) => req.form(form),
            None => req,
        };
        let res = req.send().await.unwrap();
        let status = res.status().as_u16();
        let location = res.headers().get("location").map_or("", |v| v.to_str().unwrap());
        let location = location.to_owned();
        Answer { status, location, body: res.text().await.unwrap() }
    }

    /// A page as the operator's browser gets it: status and body.
    async fn get(&self, path: &str) -> (u16, String) {
        let res = reqwest::Client::new()
            .get(format!("http://{}{path}", self.fleetd().agent_addr()))
            .header("X-Exedev-Userid", crate::tests::OPERATOR)
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    /// `fleet_events` of `agent` (or all) as `(kind, actor)`.
    async fn rows(&self, agent: Option<&str>) -> Vec<(String, String)> {
        let log = self.op(json!({"op": "fleet_log", "agent": agent})).await;
        let events = log["events"].as_array().unwrap().iter();
        events
            .map(|e| (e["kind"].as_str().unwrap().into(), e["actor"].as_str().unwrap().into()))
            .collect()
    }

    /// `pm`'s replica: a poisoned model step that paused it by `Agentd`,
    /// its alert copied to `fleet.db` as the watch copies it. Returns the
    /// step's id.
    fn poisoned_model_step(&self) -> Seq {
        let dir = tempfile::tempdir().unwrap();
        let clock: std::sync::Arc<dyn Clock> = self.clock.clone();
        let mut log = Store::create(&dir.path().join("pm.db"), "pm", clock.clone()).unwrap();
        let started = StepStarted {
            kind: StepKind::Model,
            input: json!({}),
            policy: EffectPolicy::Rerun,
            attempt: 3,
        };
        let ev = NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This);
        let id = log.append(ev).unwrap();
        let p = StepPoisoned { attempts: 3, last_error: None };
        log.append(NewEvent::new(EventKind::StepPoisoned(p)).step(StepLink::Of(id))).unwrap();
        let reason = format!("model step {id}: not run: this call crashed agentd 3 times");
        let paused = AgentPaused { by: PauseBy::Agentd, reason };
        log.append(NewEvent::new(EventKind::AgentPaused(paused))).unwrap();
        let text = format!("step {id} (model) crashed agentd 3 times and will not run again.");
        let a = AlertRaised { code: AlertCode::Poisoned, text };
        log.append(NewEvent::new(EventKind::AlertRaised(a))).unwrap();
        let file = replica::file(self.dir.path(), "pm");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut replica = Replica::create(&file, 1, clock).unwrap();
        replica.accept("pm", &batch(&log, &After::start(), 1 << 20).unwrap()).unwrap();
        let pm = AgentName::parse("pm").unwrap();
        self.fleetd().fleet().write(|db| alerts::scan(db, &pm, &file)).unwrap();
        id
    }
}

fn cmd(c: &Value) -> (&str, &str, &str) {
    (c["op"].as_str().unwrap(), c["by"].as_str().unwrap(), c["reason"].as_str().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_resume_and_compact_from_the_page_are_by_operator_and_name_the_actor() {
    let w = World::new().await;
    w.def("pm").await;
    let a = w.post("/agents/pm/pause", &[("reason", "waiting on review"), ("back", "/agents/pm")]);
    let a = a.await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm"), "{}", a.body);
    let a = w.post("/agents/pm/resume", &[("back", "//evil.example")]).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm"), "no other origin");
    let a = w.post("/agents/pm/compact", &[("back", "/agents/pm?before=9")]).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm?before=9"));
    let cmds = w.control("pm").await;
    assert_eq!(cmd(&cmds[0]), ("pause", "operator", "dashboard:op@x.y: waiting on review"));
    assert_eq!(cmd(&cmds[1]), ("resume", "operator", ME));
    assert_eq!(cmd(&cmds[2]), ("compact", "operator", ME));
    let queued = w.rows(Some("pm")).await;
    assert!(queued.iter().filter(|r| r.0 == "command_queued").all(|r| r.1 == ME), "{queued:?}");
    // Compact now is refused while the replica says paused.
    w.poisoned_model_step();
    let a = w.post("/agents/pm/compact", &[]).await;
    assert_eq!(a.status, 409);
    assert!(a.body.contains("pm is paused</b> (conflict)<br>Resume pm first"), "{}", a.body);
    assert!(a.body.contains("action=\"/agents/pm/resume\""), "the controls: {}", a.body);
    assert_eq!(w.control("pm").await.len(), 3, "nothing queued");
    // An unknown agent is the 404 page; another origin changes nothing.
    let a = w.post("/agents/zz/pause", &[]).await;
    assert_eq!(a.status, 404);
    assert!(a.body.contains("There is no agent zz."), "{}", a.body);
    let res = reqwest::Client::new()
        .post(format!("http://{}/agents/pm/pause", w.fleetd().agent_addr()))
        .header("X-Exedev-Userid", crate::tests::OPERATOR)
        .form(&[("reason", "x")])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    assert_eq!(w.control("pm").await.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kill_switch_from_the_page_pauses_every_agent_and_a_resume_is_refused_with_the_fix() {
    let w = World::new().await;
    w.def("a").await;
    w.def("b").await;
    let a = w.post("/fleet/kill", &[("reason", " ")]).await;
    assert_eq!(a.status, 409);
    assert!(a.body.contains("the kill switch needs a reason"), "{}", a.body);
    assert!(a.body.contains("action=\"/fleet/kill\""), "the form again: {}", a.body);
    let a = w.post("/fleet/kill", &[("reason", "runaway"), ("back", "/")]).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/"));
    assert_eq!(w.call("a").await, (403, Some("kill_switch".into())));
    for agent in ["a", "b"] {
        assert_eq!(cmd(&w.control(agent).await[0]), ("pause", "fleetd", "kill switch: runaway"));
    }
    assert!(w.rows(None).await.contains(&("kill_switch_set".into(), ME.into())));
    let a = w.post("/agents/a/resume", &[]).await;
    assert_eq!(a.status, 409);
    assert!(
        a.body.contains(
            "<div class=\"box alert\" role=\"alert\"><b class=\"red\">the kill switch is on</b> (conflict)<br>Turn it off on the Fleet page first.</div>"
        ),
        "{}",
        a.body
    );
    assert_eq!(ops(&w.control("a").await), ["pause"], "no resume");
    let a = w.post("/fleet/unkill", &[]).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/"));
    assert!(w.rows(None).await.contains(&("kill_switch_cleared".into(), ME.into())));
    assert_eq!(w.post("/agents/a/resume", &[]).await.status, 303);
}

#[tokio::test(flavor = "multi_thread")]
async fn hold_release_budget_and_bulk_from_the_page() {
    let w = World::new().await;
    w.def("a").await;
    w.def("b").await;
    assert_eq!(w.post("/agents/a/hold", &[]).await.status, 303);
    let one = w.op(json!({"op": "fleet_status", "agent": "a"})).await;
    assert_eq!(one["held"], "held from the dashboard");
    assert!(w.rows(Some("a")).await.contains(&("agent_held".into(), ME.into())));
    assert_eq!(w.post("/agents/a/release", &[]).await.status, 303);
    let a = w.post("/agents/a/release", &[]).await;
    assert_eq!(a.status, 409);
    assert!(a.body.contains("a is not held"), "{}", a.body);

    let a = w.post("/fleet/budget", &[("usd", "lots")]).await;
    assert_eq!(a.status, 409, "not a number");
    assert_eq!(w.post("/fleet/budget", &[("usd", "12.50")]).await.status, 303);
    let status = w.op(json!({"op": "fleet_status"})).await;
    assert_eq!(status["fleet_budget"], "12.50", "{status}");
    assert!(w.rows(None).await.contains(&("fleet_budget_set".into(), ME.into())));
    assert_eq!(w.post("/fleet/budget", &[("usd", "off")]).await.status, 303);
    assert!(w.op(json!({"op": "fleet_status"})).await["fleet_budget"].is_null());

    let a = w.post("/fleet/bulk", &[("op", "hold"), ("agents", "a"), ("agents", "b")]).await;
    assert_eq!(a.status, 303, "{}", a.body);
    for agent in ["a", "b"] {
        let one = w.op(json!({"op": "fleet_status", "agent": agent})).await;
        assert_eq!(one["status"], "held", "{agent}");
    }
    let a = w.post("/fleet/bulk", &[("op", "release"), ("agents", "a"), ("agents", "zz")]).await;
    assert_eq!(a.status, 409);
    assert!(a.body.contains("1 of 2 agents refused release."), "{}", a.body);
    assert!(a.body.contains("<li>a: done</li>\n<li>zz: there is no such agent</li>"));
    let one = w.op(json!({"op": "fleet_status", "agent": "a"})).await;
    assert!(one["held"].is_null(), "a's own transaction: {one}");
    let a = w.post("/fleet/bulk", &[("op", "resume"), ("agents", "b")]).await;
    assert!(a.body.contains("b: b is held: held from the dashboard (conflict). Release b first."));
    assert_eq!(w.post("/fleet/bulk", &[("op", "delete"), ("agents", "b")]).await.status, 409);
    assert_eq!(w.post("/fleet/bulk", &[("op", "hold")]).await.status, 409, "no agent");
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_agent_and_start_agent_from_the_page() {
    let w = World::new().await;
    w.def("pm").await;
    let a = w.post("/agents/pm/stop", &[]).await;
    assert_eq!(a.status, 409, "a kill needs a reason");
    // daffy-exe-api refuses systemctl: the hold applies, and the page says so.
    let a = w.post("/agents/pm/stop", &[("reason", "wedged")]).await;
    assert_eq!(a.status, 409);
    assert!(a.body.contains("pm is held, but fleetd cannot stop its agentd"), "{}", a.body);
    assert!(a.body.contains("then kill it again"), "{}", a.body);
    assert_eq!(w.call("pm").await, (403, Some("agent_stopped".into())));
    w.systemctl_ok();
    let a = w.post("/agents/pm/stop", &[("reason", "again")]).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/agents/pm"), "{}", a.body);
    let one = w.op(json!({"op": "fleet_status", "agent": "pm"})).await;
    assert_eq!(one["status"], "stopped");
    let rows = w.rows(Some("pm")).await;
    assert!(rows.contains(&("agent_stopped".into(), ME.into())), "{rows:?}");
    assert_eq!(w.post("/agents/pm/start", &[]).await.status, 303);
    assert!(w.systemctls().last().unwrap().ends_with("start agentd"));
    let a = w.post("/agents/pm/start", &[]).await;
    assert_eq!(a.status, 409);
    assert!(a.body.contains("pm is not stopped"), "{}", a.body);
    let rows = w.rows(Some("pm")).await;
    assert!(rows.contains(&("agent_started".into(), ME.into())), "{rows:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn clear_poisoned_step_resumes_and_acks_and_alerts_ack_from_the_page() {
    let w = World::new().await;
    w.def("pm").await;
    let step = w.poisoned_model_step();
    let a = w.post("/agents/pm/poisoned/999/clear", &[]).await;
    assert_eq!(a.status, 409);
    let fix = format!("step 999 of pm is not poisoned. Poisoned steps: {step}.");
    assert!(a.body.contains(&fix), "{}", a.body);
    assert!(a.body.contains(&format!("action=\"/agents/pm/poisoned/{step}/clear\"")));
    let path = format!("/agents/pm/poisoned/{step}/clear");
    assert_eq!(w.post(&path, &[]).await.status, 303);
    let cmds = w.control("pm").await;
    let want = format!("{ME}: cleared poisoned step {step}");
    assert_eq!(cmd(&cmds[0]), ("resume", "operator", want.as_str()));
    let open = w.op(json!({"op": "fleet_alerts", "open": true})).await;
    assert_eq!(open["alerts"], json!([]), "the poisoned alert is acked");

    let fleet = w.fleetd().fleet().clone();
    let seq = fleet.write(|db| alerts::raise(db, Some("pm"), "budget", "over")).unwrap();
    let a = w.post("/alerts/ack", &[("note", "seen")]).await;
    assert_eq!(a.status, 409, "none selected");
    let row = "<td class=\"id\" data-head=\"Code\"><span class=\"redb\">budget</span></td><td class=\"prose\" data-head=\"Text\">over</td>";
    assert!(a.body.contains(row), "the open alerts: {}", a.body);
    let a = w.post("/alerts/ack", &[("ids", "1")]).await;
    assert!(a.status == 409 && a.body.contains("no alert 1"), "{}", a.body);
    let id = seq.get().to_string();
    let a = w.post("/alerts/ack", &[("ids", &id), ("note", "seen")]).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/alerts"));
    let all = w.alerts().await;
    let acked = all.iter().find(|x| x["seq"] == seq.get()).unwrap();
    assert_eq!(
        (acked["acked"]["by"].as_str(), acked["acked"]["note"].as_str()),
        (Some(ME), Some("seen"))
    );
    // The Fleet page's Ack: one alert, back to the Fleet page.
    let seq = fleet.write(|db| alerts::raise(db, None, "disk_low", "full")).unwrap();
    let a = w.post("/alerts/ack", &[("ids", &seq.get().to_string()), ("back", "/")]).await;
    assert_eq!((a.status, a.location.as_str()), (303, "/"));
    assert_eq!(w.op(json!({"op": "fleet_alerts", "open": true})).await["alerts"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pages_carry_the_forms_and_a_refusal_answers_the_page_with_the_error_box() {
    let w = World::new().await;
    w.def("pm").await;
    let step = w.poisoned_model_step();

    let (status, page) = w.get("/").await;
    assert_eq!(status, 200, "{page}");
    for part in ["action=\"/fleet/kill\"", "action=\"/fleet/budget\"", "<form id=\"bulk\""] {
        assert!(page.contains(part), "{part}: {page}");
    }
    assert!(page.contains("name=\"agents\" value=\"pm\" form=\"bulk\""), "{page}");
    let (_, page) = w.get("/agents/pm").await;
    // The clear is in the box of the step's alert.
    let clear = format!("action=\"/agents/pm/poisoned/{step}/clear\"");
    let alert = page.find("<div id=\"alert-").expect(&page);
    let alert = &page[alert..alert + page[alert..].find("</div>\n").unwrap()];
    assert!(alert.contains("<b class=\"red\">poisoned</b>") && alert.contains(&clear), "{alert}");
    // View step is the step's step_started event (its seq is the step id).
    let view = format!("/agents/pm/events/{step}");
    assert!(alert.contains(&format!("<a href=\"{view}\">View step</a>")), "{alert}");
    assert!(alert.contains(">model: attempts 3, last error: none recorded</div>"), "{alert}");
    let (status, event) = w.get(&view).await;
    assert_eq!(status, 200, "{event}");
    assert!(event.contains("step_started"), "{event}");
    // The controls: one form, a button per action.
    for part in ["/agents/pm/resume", "/agents/pm/hold", "/agents/pm/stop"] {
        assert!(page.contains(&format!("formaction=\"{part}\"")), "{part}: {page}");
    }
    assert!(!page.contains("/agents/pm/compact"), "paused: no compact: {page}");
    let (_, page) = w.get("/alerts").await;
    assert!(page.contains("<form id=\"ack\"") && page.contains("form=\"ack\""), "{page}");

    // Each refusal is the page itself, the error box under its title.
    let a = w.post("/agents/pm/compact", &[("back", "/agents/pm")]).await;
    assert_eq!(a.status, 409);
    // The title line has the status: the box is under the tabs.
    let top = "PAUSED</span>";
    let under = a.body.find(top).and_then(|at| a.body[at..].find("</nav>\n").map(|n| at + n + 7));
    assert!(under.is_some_and(|at| {
        a.body[at..]
            .starts_with("<div class=\"box alert\" role=\"alert\"><b class=\"red\">pm is paused")
    }));
    assert!(a.body.contains(" id=\"summary\"") && a.body.contains(&clear), "{}", a.body);
    let a = w.post("/fleet/kill", &[]).await;
    assert_eq!(a.status, 409);
    let top = "<main>\n<div class=\"box alert\" role=\"alert\"><b class=\"red\">the kill switch needs a reason";
    assert!(a.body.contains(top) && a.body.contains(" id=\"agents\">"), "{}", a.body);
    // A script's bare post, no body and no Content-Type: the same page.
    let bare = w.send("/fleet/kill", None).await;
    assert_eq!(bare.status, 409, "not 415: {}", bare.body);
    assert!(bare.body.contains(top), "{}", bare.body);
    assert!(!a.body.contains(">Back</a>"), "the page, not a stand-in: {}", a.body);
    let a = w.post("/alerts/ack", &[]).await;
    assert_eq!(a.status, 409);
    let top = "<h1>Alerts</h1>\n<div class=\"box alert\" role=\"alert\"><b class=\"red\">no alert selected";
    assert!(a.body.contains(top) && a.body.contains(" id=\"alerts\">"), "{}", a.body);
}
