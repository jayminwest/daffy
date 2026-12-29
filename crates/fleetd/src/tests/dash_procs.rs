//! The procedures' pages and actions (`fleetd/dashboard.md`,
//! "Procedures (M10)"): the list, the editor's Validate, Save from a stale
//! base, Revert, Disable and Delete, the caps form, a run's page and its
//! Cancel. The
//! dispatch makes VMs on a fake exe.dev; the clock moves by hand.

use std::sync::Arc;
use std::time::Duration;

use daffy_core::FakeClock;
use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures as procs;
use serde_json::{Value, json};

use super::procedure_vms::{FakeExe, serve};
use super::socket::ask;
use super::{OPERATOR, options};
use crate::features::proc_runner::schedule;
use crate::features::procedures::{FEATURE as PROCEDURES, RUNS};
use crate::{Feature, Fleetd, features};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    features::dashboard::FEATURE,
    PROCEDURES,
    RUNS,
    features::procedure_vms::FEATURE,
    features::proc_runner::FEATURE,
    features::proc_caps::FEATURE,
    features::proc_triggers::FEATURE,
    schedule::FEATURE,
];

const ORIGIN: &str = "https://fleet.exe.xyz:8000";

fn text(description: &str) -> String {
    format!(
        "export const meta = {{ name: \"nightly\", description: \"{description}\", \
         trigger: {{ schedule: [{{ cron: \"0 3 * * *\" }}] }} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

struct World {
    fleetd: Fleetd,
    _clock: Arc<FakeClock>,
    _exe: FakeExe,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    /// A world whose fleet settings `settings` changes.
    async fn with(settings: impl FnOnce(&mut crate::Settings)) -> Self {
        let exe = FakeExe::default();
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut o = options(&dir.path().join("data"), &clock, FEATURES);
        std::fs::create_dir(&o.data).unwrap();
        o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
        let p = &mut o.settings.proc;
        (p.enable, p.exe_proc_url, p.fleet_vm) = (true, serve(&exe).await, "f".into());
        (p.image, p.build, p.sweep_every) = ("img".into(), "b".into(), Duration::from_hours(1));
        settings(&mut o.settings);
        let fleetd = crate::start(o).await.unwrap();
        let w = Self { fleetd, _clock: clock, _exe: exe, _dir: dir };
        let added = w.op(json!({ "op": "proc_add", "name": "nightly", "text": text("one") })).await;
        assert_eq!(added["version"], 1, "{added}");
        w
    }

    async fn op(&self, request: Value) -> Value {
        ask(self.fleetd.socket(), &[&request.to_string()]).await.remove(0)
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
    }

    async fn get(&self, path: &str) -> (u16, String) {
        self.get_as(OPERATOR, path).await
    }

    /// `GET path` as `user`, a read-only operator too (`fleetd/auth.md`,
    /// "Writes").
    async fn get_as(&self, user: &str, path: &str) -> (u16, String) {
        let res = Self::client()
            .get(format!("http://{}{path}", self.fleetd.agent_addr()))
            .header("X-Exedev-Userid", user)
            .header("X-Exedev-Email", "op@x.y")
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    async fn post(&self, path: &str, form: &[(&str, &str)]) -> (u16, String, String) {
        let res = Self::client()
            .post(format!("http://{}{path}", self.fleetd.agent_addr()))
            .header("X-Exedev-Userid", OPERATOR)
            .header("X-Exedev-Email", "op@x.y")
            .header("Origin", ORIGIN)
            .form(form)
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        let location = res.headers().get("location").map_or("", |v| v.to_str().unwrap()).to_owned();
        (status, location, res.text().await.unwrap())
    }

    fn latest(&self) -> procs::Version {
        let db = self.fleetd.fleet().reader().unwrap();
        procs::latest(db.db(), "nightly").unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_shows_each_procedure_with_its_next_fire_and_the_menu_has_procedures() {
    let w = World::new().await;
    let (status, page) = w.get("/procedures").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("<b aria-current=\"page\">Procedures</b>"), "{page}");
    assert!(page.contains("<span class=\"gray\" id=\"proc-count\">(1)</span>"), "{page}");
    assert!(page.contains("<tr id=\"proc-nightly\">"), "{page}");
    // On a phone each procedure is a block, not a row wider than the screen.
    assert!(page.contains("<table class=\"g full stack\" id=\"procedures\">"), "{page}");
    // The fake clock starts at 2026-01-01T00:00Z: 03:00 the same day.
    assert!(page.contains("title=\"2026-01-01 03:00 +00:00\""), "{page}");
    assert!(page.contains("No runs."), "{page}");
    // No procedure is named `stream`: a plain GET of the list's stream path.
    assert_eq!(w.get("/procedures/stream").await.0, 404);
    assert_eq!(w.get("/procedures/weekly").await.0, 404);
    assert_eq!(w.get("/procedures/weekly/runs").await.0, 404);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_versions_are_in_the_main_column_a_page_at_a_time_with_their_comments() {
    let w = World::with(|s| s.page_rows = 2).await;
    for n in ["two", "three", "four"] {
        let push = json!({"op": "proc_push", "name": "nightly", "text": text(n), "comment": n});
        assert!(w.op(push).await["version"].is_u64());
    }
    let (status, page) = w.get("/procedures/nightly").await;
    assert_eq!(status, 200, "{page}");
    let main = page.find("<div class=\"grow\">").expect("the main column");
    let side = page.find("<div class=\"fix\">").expect("the side pane");
    let at = page.find("<div id=\"versions\">").expect("the versions");
    assert!(main < at && at < side, "{page}");
    assert!(page.contains("<tr id=\"version-4\">") && page.contains("<tr id=\"version-3\">"));
    assert!(!page.contains("<tr id=\"version-2\">"), "{page}");
    assert!(page.contains("<td class=\"prose\" data-head=\"Comment\">four</td>"), "{page}");
    assert!(page.contains("2 of 4 versions. <a href=\"/procedures/nightly?before=3\">older</a>"));

    let (status, older) = w.get("/procedures/nightly?before=3").await;
    assert_eq!(status, 200, "{older}");
    assert!(older.contains("<tr id=\"version-2\">") && older.contains("<tr id=\"version-1\">"));
    assert!(!older.contains("<tr id=\"version-3\">"), "{older}");
    assert!(older.contains("<a href=\"/procedures/nightly\">newer</a>"), "{older}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_editor_validates_saves_on_its_base_reverts_disables_and_deletes() {
    let w = World::new().await;
    let (status, page) = w.get("/procedures/nightly").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("name=\"base\" value=\"1\""), "{page}");
    assert!(page.contains("Save as v2"), "{page}");
    assert!(page.contains("schedule <code>0 3 * * *</code>"), "{page}");
    assert!(page.contains("Cost: none. Models: any."), "{page}");

    let (status, _, page) =
        w.post("/procedures/nightly/validate", &[("text", "nope"), ("base", "1")]).await;
    assert_eq!(status, 200);
    assert!(page.contains("id=\"refusal\""), "{page}");
    assert!(page.contains("\nnope</textarea>"), "the draft stays: {page}");
    let two = text("two").replace('\n', "\r\n");
    let (status, _, page) =
        w.post("/procedures/nightly/validate", &[("text", &two), ("base", "1")]).await;
    assert!(page.contains("Valid. A save adds v2."), "{status} {page}");

    let form = [("text", two.as_str()), ("base", "1"), ("comment", "two")];
    let (status, location, _) = w.post("/procedures/nightly/save", &form).await;
    assert_eq!((status, location.as_str()), (303, "/procedures/nightly"));
    let v2 = w.latest();
    assert_eq!((v2.head.version, v2.head.saved_by.as_str()), (2, "dashboard:op@x.y"));
    assert_eq!(v2.text, text("two"), "CRLF is saved as LF");

    let three = text("three");
    let form = [("text", three.as_str()), ("base", "1"), ("comment", "")];
    let (status, _, page) = w.post("/procedures/nightly/save", &form).await;
    assert_eq!(status, 409);
    assert!(page.contains("procedure nightly is at v2; the text was made from v1"), "{page}");
    assert!(page.contains("Changes v1 \u{2192} v2"), "{page}");
    assert!(page.contains("name=\"base\" value=\"2\""), "the draft moves to v2: {page}");
    assert_eq!(w.latest().head.version, 2);

    let (status, location, _) = w.post("/procedures/nightly/revert", &[("version", "1")]).await;
    assert_eq!((status, location.as_str()), (303, "/procedures/nightly"));
    let v3 = w.latest();
    assert_eq!((v3.head.version, v3.text), (3, text("one")));

    let (status, _, _) = w.post("/procedures/nightly/disable", &[]).await;
    assert_eq!(status, 303);
    let (_, page) = w.get("/procedures").await;
    assert!(page.contains("<span class=\"amb\">disabled</span>"), "{page}");
    let (_, page) = w.get("/procedures/nightly").await;
    assert!(page.contains("action=\"/procedures/nightly/enable\""), "{page}");

    let (status, location, _) = w.post("/procedures/nightly/delete", &[]).await;
    assert_eq!((status, location.as_str()), (303, "/procedures"));
    assert_eq!(w.get("/procedures/nightly").await.0, 404);
    assert_eq!(w.post("/procedures/nightly/disable", &[]).await.0, 404);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runs_page_shows_it_and_cancel_ends_it_once() {
    let w = World::new().await;
    let (status, location, _) =
        w.post("/procedures/nightly/run", &[("args", "{\"day\": 1}")]).await;
    assert_eq!((status, location.as_str()), (303, "/runs/1"));
    let (status, page) = w.get("/runs/1").await;
    assert_eq!(status, 200, "{page}");
    // Under Procedures in the title line; its tabs, not the menu, mark it.
    assert!(page.contains("&gt; <a href=\"/procedures\">Procedures</a> &gt; "), "{page}");
    assert!(!page.contains("<b aria-current"), "{page}");
    assert!(page.contains("manual by dashboard:op@x.y"), "{page}");
    assert!(
        page.contains("<span class=\"id\">day</span>: <span class=\"num\">1</span>"),
        "the input: {page}"
    );
    assert!(page.contains("action=\"/runs/1/cancel\""), "{page}");
    let (_, runs) = w.get("/procedures/nightly/runs").await;
    assert!(runs.contains("<a href=\"/runs/1\">#1</a>"), "{runs}");
    // On a phone each run is a block, without its version, trigger and actor.
    assert!(runs.contains("<table class=\"g full stack\" id=\"runs\">"), "{runs}");
    assert!(runs.contains("<th class=\"id wide\">Trigger</th>"), "{runs}");

    let (status, location, _) = w.post("/runs/1/cancel", &[("reason", "test")]).await;
    assert_eq!((status, location.as_str()), (303, "/runs/1"));
    let (_, page) = w.get("/runs/1").await;
    assert!(page.contains("<span class=\"gray\">cancelled</span>"), "{page}");
    assert!(!page.contains("action=\"/runs/1/cancel\""), "{page}");
    assert!(page.contains("action=\"/runs/1/fork\""), "{page}");
    let (status, _, page) = w.post("/runs/1/cancel", &[]).await;
    assert_eq!(status, 409);
    assert!(page.contains("run 1 has ended"), "{page}");

    // A fork of the cancelled run, then the run itself again.
    let (status, location, page) = w.post("/runs/1/fork", &[("at", "1")]).await;
    assert_eq!((status, location.as_str()), (303, "/runs/2"), "{page}");
    let (_, page) = w.get("/runs/2").await;
    assert!(page.contains("<a href=\"/runs/1\">#1</a> at call 1"), "{page}");
    let (_, page) = w.get("/runs/1").await;
    if page.contains("action=\"/runs/1/resume\"") {
        let (status, location, _) = w.post("/runs/1/resume", &[]).await;
        assert_eq!((status, location.as_str()), (303, "/runs/1"));
    }
    let (status, _, page) = w.post("/runs/1/fork", &[("at", "9")]).await;
    assert_eq!(status, 409, "{page}");

    assert_eq!(w.post("/runs/9/cancel", &[]).await.0, 404);
    assert_eq!(w.get("/runs/9").await.0, 404);
    assert_eq!(w.get("/runs/x").await.0, 404);
    // Run 1 has no agent call.
    assert_eq!(w.get("/runs/1/calls/c1-1").await.0, 404);
    assert_eq!(w.get("/runs/1/calls/c01-1").await.0, 404);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_caps_form_sets_them_as_proc_cap_does_by_the_dashboard_actor() {
    let w = World::new().await;
    let (_, page) = w.get("/procedures/nightly").await;
    assert!(page.contains("action=\"/procedures/nightly/caps\""), "{page}");
    assert!(page.contains("name=\"daily\" value=\"off\" size=\"8\""), "{page}");

    let form = [("daily", "5"), ("models", "a, b,")];
    let (status, location, _) = w.post("/procedures/nightly/caps", &form).await;
    assert_eq!((status, location.as_str()), (303, "/procedures/nightly"));
    let (_, page) = w.get("/procedures/nightly").await;
    assert!(page.contains("Cost: $5.00 a day. Models: a, b."), "{page}");
    assert!(page.contains("name=\"models\" value=\"a,b\" size=\"36\""), "{page}");
    let cap = w.op(json!({ "op": "proc_cap", "name": "nightly" })).await;
    assert_eq!(
        (cap["daily_cost"].as_str(), cap["models"].clone()),
        (Some("5.00"), json!(["a", "b"]))
    );

    // The form as shown, unchanged, writes nothing; an empty field leaves its cap.
    let form = [("daily", "5.00"), ("models", "a,b")];
    assert_eq!(w.post("/procedures/nightly/caps", &form).await.0, 303);
    assert_eq!(w.post("/procedures/nightly/caps", &[("daily", "off")]).await.0, 303);
    let (_, page) = w.get("/procedures/nightly").await;
    assert!(page.contains("Cost: none. Models: a, b."), "{page}");

    let (status, _, page) = w.post("/procedures/nightly/caps", &[("daily", "lots")]).await;
    assert_eq!(status, 409);
    assert!(page.contains("id=\"refusal\"") && page.contains("daily: "), "{page}");
    let (status, _, page) = w.post("/procedures/nightly/caps", &[("models", ",")]).await;
    assert_eq!(status, 409);
    assert!(page.contains("models names no model"), "{page}");
    assert_eq!(w.post("/procedures/weekly/caps", &[("daily", "1")]).await.0, 404);

    let db = w.fleetd.fleet().reader().unwrap();
    let mut q = db
        .db()
        .prepare("SELECT actor FROM fleet_events WHERE kind = 'proc_cap_set' ORDER BY seq")
        .unwrap();
    let actors: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(actors, ["dashboard:op@x.y", "dashboard:op@x.y"]);
    drop(q);
    drop(db);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_procedure_page_names_its_trigger_tokens_by_prefix_and_never_shows_one() {
    let w = World::new().await;
    let (_, page) = w.get("/procedures/nightly").await;
    assert!(page.contains("No tokens: the trigger URL refuses every request."), "{page}");
    let fleet = w.fleetd.fleet();
    let add = |bytes: [u8; 32]| {
        fleet.write(|db| Ok(procs::hook::add_token(db, "nightly", &Actor::Operator, &bytes, 5)))
    };
    let (one, two) = (add([1; 32]).unwrap().unwrap(), add([2; 32]).unwrap().unwrap());
    fleet
        .write(|db| Ok(procs::hook::revoke_token(db, "nightly", &two.prefix, &Actor::Operator)))
        .unwrap()
        .unwrap();
    let (status, page) = w.get("/procedures/nightly").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("id=\"proc-tokens\""), "{page}");
    assert!(page.contains(&format!("{}\u{2026}", one.prefix)), "{page}");
    assert!(page.contains(&format!("{}\u{2026}", two.prefix)), "{page}");
    assert!(page.contains(">live<") && page.contains(">revoked <"), "{page}");
    assert!(page.contains("daffy proc token rm nightly</code> and its prefix"), "{page}");
    for secret in [&one.token, &two.token] {
        assert!(!page.contains(secret.as_str()), "a token's text: {page}");
    }
    w.fleetd.stop().await;
}

/// A read-only operator reads the editor and its source, and gets no form
/// (`fleetd/auth.md`, "Writes"; `daffy-ffed93`).
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_operator_reads_the_procedure_and_gets_no_form() {
    let w = World::with(|s| s.operators.add("usr-ro ro").unwrap()).await;
    let (status, page) = w.get("/procedures/nightly").await;
    assert_eq!(status, 200, "{page}");
    for action in [
        "/procedures/nightly/run",
        "/procedures/nightly/disable",
        "/procedures/nightly/delete",
        "/procedures/nightly/caps",
        "/procedures/nightly/save",
        "/procedures/nightly/validate",
    ] {
        assert!(page.contains(&format!("action=\"{action}\"")), "{action}: {page}");
    }
    assert!(page.contains("Save as v2") && page.contains("Set caps"), "{page}");

    let (status, page) = w.get_as("usr-ro", "/procedures/nightly").await;
    assert_eq!(status, 200, "{page}");
    // The site bar's sign-out is the only post on the page.
    assert_eq!(page.matches("method=\"post\"").count(), 1, "{page}");
    assert!(!page.contains("Set caps") && !page.contains("Save as v2"), "{page}");
    assert!(!page.contains("Run</b>") && !page.contains("Delete</button>"), "{page}");
    // The source is there, read only, and not called a draft.
    assert!(page.contains("nightly.js (v1)"), "{page}");
    assert!(page.contains("Read only: there is no save."), "{page}");
    assert!(page.contains("readonly"), "{page}");
    assert!(page.contains("export const meta"), "{page}");
    // The caps are shown without their form.
    assert!(page.contains("Cost: none. Models: any."), "{page}");
    w.fleetd.stop().await;
}
