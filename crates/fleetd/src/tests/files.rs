//! The files page (`fleetd/dashboard.md`, "Files"; M4 test 6) through the
//! real port 8000, with a fake `daffy-exe-api` that runs `daffy files` as
//! the core does on the agent VM and answers with the CLI's envelope.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use daffy_core::files::{self, FilesError};
use daffy_core::fleet::supervision::acks;
use daffy_core::log::payloads::{
    DefinitionLoaded, FileHash, Outcome, OutputBody, StepCompleted, StepOutput, ToolOutput,
};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::tools::FileView;
use daffy_core::units::Size;
use daffy_core::{FakeClock, Hash, replica};
use serde_json::{Value, json};

use super::{OPERATOR, TEST_FEATURES, add_agent, options};
use crate::Fleetd;

/// The prefix of every `daffy files` command fleetd sends to `pm`.
const DAFFY: &str =
    "ssh pm /run/wrappers/bin/sudo -n -u agent /run/current-system/sw/bin/daffy files ";

/// `daffy-exe-api`: `daffy files` on this host's disk, `ls --json` with
/// `vms`. With `ssh_fails`, every ssh exits 255 as with a VM that is down;
/// with `api_down`, it never runs the command (`{"error": …}`, as exe.dev
/// answers when the VM does not report one).
#[derive(Clone, Default)]
pub(super) struct FakeExe {
    vms: Arc<Mutex<String>>,
    ssh_fails: Arc<Mutex<bool>>,
    api_down: Arc<Mutex<bool>>,
    seen: Arc<Mutex<Vec<String>>>,
}

fn ndjson(out: &str, err: &str, code: i64) -> Response {
    let b64 = |t: &str| base64::engine::general_purpose::STANDARD.encode(t);
    let text = format!(
        "{}\n{}\n{}\n",
        json!({"stdout": b64(out)}),
        json!({"stderr": b64(err)}),
        json!({"exit_code": code})
    );
    (StatusCode::OK, [("content-type", "application/x-ndjson")], text).into_response()
}

/// exe.dev's answer when the VM never reports an exit code: one `error`
/// line, which `ExeApi` reads as an outage.
fn error_line(message: &str) -> Response {
    let line = json!({ "error": message });
    let text = format!("{line}\n");
    (StatusCode::OK, [("content-type", "application/x-ndjson")], text).into_response()
}

/// The envelope of `daffy --json files <verb>`, and its exit code.
fn envelope(verb: &str, answer: Result<Value, FilesError>) -> (String, i64) {
    let command = format!("files {verb}");
    match answer {
        Ok(Value::Object(data)) => {
            let mut doc = json!({"success": true, "command": command});
            doc.as_object_mut().unwrap().extend(data);
            (doc.to_string(), 0)
        }
        Ok(other) => panic!("{other}"),
        Err(e) => {
            let code = match e.code() {
                "not_found" => 3,
                "invalid" => 5,
                _ => 1,
            };
            let doc = json!({"success": false, "command": command, "error": e.to_string(),
                             "code": e.code(), "hint": e.hint()});
            (doc.to_string(), code)
        }
    }
}

async fn exec(State(f): State<FakeExe>, headers: HeaderMap, body: String) -> Response {
    assert_eq!(headers["accept"], "application/x-ndjson");
    f.seen.lock().unwrap().push(body.clone());
    if body == "ls --json" {
        return ndjson(&f.vms.lock().unwrap(), "", 0);
    }
    if *f.api_down.lock().unwrap() {
        return error_line("the VM did not report an exit code");
    }
    if *f.ssh_fails.lock().unwrap() {
        return ndjson("", "ssh: connect to host pm port 22: Connection refused\n", 255);
    }
    let Some(rest) = body.strip_prefix(DAFFY) else {
        return ndjson("", "sh: not found\n", 127);
    };
    let words: Vec<&str> = rest.split(' ').collect();
    let ["ls" | "cat", "--path-b64", b64, flag, n, "--json"] = words[..] else {
        panic!("{body}");
    };
    let n: u64 = n.parse().unwrap();
    let path = files::decode(b64);
    let (out, code) = match (words[0], flag) {
        ("ls", "--limit") => envelope(
            "ls",
            path.and_then(|p| files::ls(&p, n.try_into().unwrap()))
                .map(|l| serde_json::to_value(l).unwrap()),
        ),
        ("cat", "--max") => envelope(
            "cat",
            path.and_then(|p| files::cat(&p, n)).map(|c| serde_json::to_value(c).unwrap()),
        ),
        _ => panic!("{body}"),
    };
    ndjson(&out, "", code)
}

/// A fake `daffy-exe-api` on a local port, where VM `pm` runs: its URL.
pub(super) async fn fake_exe_api() -> (String, FakeExe) {
    let exe = FakeExe::default();
    *exe.vms.lock().unwrap() = r#"{"vms":[{"vm_name":"pm","status":"running"}]}"#.into();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/exec", post(exec)).with_state(exe.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), exe)
}

struct World {
    fleetd: Option<Fleetd>,
    exe: FakeExe,
    clock: Arc<FakeClock>,
    /// The agent's workdir: `notes.md` (viewed, unchanged), `todo.md`
    /// (viewed, changed since), `new.md` (no view), `sub/`.
    work: PathBuf,
    dir: tempfile::TempDir,
    _work: tempfile::TempDir,
}

impl World {
    /// fleetd with agent `pm`, whose replica has the views and the
    /// definition; `exe` is the fake unless `exe_api` is false (a closed port).
    async fn new(exe_api: bool) -> Self {
        let (url, exe) = fake_exe_api().await;
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<FakeClock> = Arc::default();
        let mut o = options(dir.path(), &clock, TEST_FEATURES);
        o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
        if exe_api {
            o.settings.exe_api_url = url;
        }
        o.settings.dir_max = 3;
        o.settings.file_max = Size(4);
        let fleetd = crate::start(o).await.unwrap();
        add_agent(&fleetd, "pm").await;
        let work_dir = tempfile::tempdir().unwrap();
        let work = work_dir.path().canonicalize().unwrap();
        std::fs::write(work.join("notes.md"), "notes\n").unwrap();
        std::fs::write(work.join("todo.md"), "todo\n").unwrap();
        std::fs::write(work.join("new.md"), "new\n").unwrap();
        std::fs::create_dir(work.join("sub")).unwrap();
        let w = Self { fleetd: Some(fleetd), exe, clock, work, dir, _work: work_dir };
        w.replica();
        // Changed outside the agent's steps, after its read.
        std::fs::write(w.work.join("todo.md"), "todo: more\n").unwrap();
        w
    }

    fn replica(&self) {
        std::fs::create_dir_all(self.dir.path().join(replica::DIR)).unwrap();
        // Pushed from a log of its own, as replication makes it.
        let clock: Arc<FakeClock> = Arc::new(FakeClock::default());
        let log_dir = tempfile::tempdir().unwrap();
        let mut log = Store::create(&log_dir.path().join("a.db"), "pm", clock.clone()).unwrap();
        let text = format!(
            "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
             tools.workdir = \"{}\"\nstate.path = \"state.md\"\n",
            self.work.display()
        );
        let loaded = DefinitionLoaded { version: "v1".into(), text };
        log.append(NewEvent::new(EventKind::DefinitionLoaded(loaded))).unwrap();
        for name in ["notes.md", "todo.md"] {
            log.append(read_step(&self.work.join(name))).unwrap();
        }
        let file = replica::file(self.dir.path(), "pm");
        let mut r = replica::Replica::create(&file, 1, clock).unwrap();
        r.accept("pm", &replica::batch(&log, &replica::After::start(), 1 << 20).unwrap()).unwrap();
    }

    fn fleetd(&self) -> &Fleetd {
        self.fleetd.as_ref().unwrap()
    }

    /// The operator's GET of `path`: status and body.
    async fn get(&self, path: &str) -> (u16, String) {
        let url = format!("http://{}{path}", self.fleetd().agent_addr());
        let res = reqwest::Client::new()
            .get(url)
            .header("X-Exedev-Userid", OPERATOR)
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    async fn stop(mut self) {
        self.fleetd.take().unwrap().stop().await;
    }

    /// How many `exe_api_down` rows the fleet's alerts have.
    fn exe_down(&self) -> usize {
        let db = self.fleetd().fleet().reader().unwrap();
        let open = acks::open(db.db(), None).unwrap();
        open.iter().filter(|o| o.alert.code == "exe_api_down").count()
    }
}

/// `pm`'s files page of `path`, the path percent-encoded.
fn page(path: &Path) -> String {
    let q: String = path
        .to_str()
        .unwrap()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'/' {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("/agents/pm/context/files?path={q}")
}

/// A `read` step of `path` as agentd logs it: the view of its bytes now.
pub(super) fn read_step(path: &Path) -> NewEvent {
    let bytes = std::fs::read(path).unwrap();
    let c = files::cat(path, files::MAX).unwrap();
    let view = FileView {
        path: path.to_owned(),
        hash: FileHash::Content(Hash::of(&bytes)),
        size: c.size,
        mtime: c.mtime,
        git: None,
    };
    NewEvent::new(EventKind::StepCompleted(StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(ToolOutput {
            body: OutputBody::Text { text: "x".into() },
            is_error: false,
            view: Some(view),
            blocked_by: None,
        }),
        duration_ms: 1,
        verified: false,
    }))
}

fn events(fleetd: &Fleetd) -> i64 {
    let db = fleetd.fleet().reader().unwrap();
    db.db().query_row("SELECT COUNT(*) FROM fleet_events", [], |r| r.get(0)).unwrap()
}

/// The page's `<main>`.
fn main_of(body: &str) -> &str {
    let start = body.find("<main>").unwrap();
    &body[start..body.find("</main>").unwrap()]
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workdir_lists_as_agent_sees_it_with_view_marks_and_no_form_that_writes() {
    let w = World::new(true).await;
    let before = events(w.fleetd());
    let (status, body) = w.get("/agents/pm/context/files").await;
    assert_eq!(status, 200, "{body}");
    let main = main_of(&body);
    let work = w.work.to_str().unwrap();
    let row = |name: &str| {
        let at = main.find(&format!("{name}</a></td>")).unwrap_or_else(|| panic!("{name}\n{main}"));
        &main[at..at + main[at..].find("</tr>").unwrap()]
    };
    // dir_max = 3: new.md, notes.md, sub/ of 4, by name.
    assert!(
        row("new.md").ends_with("<td class=\"st\" data-head=\"In context\"></td>"),
        "no view: {}",
        row("new.md")
    );
    assert!(
        row("new.md").contains("<td class=\"num\" data-head=\"Size\">4</td>"),
        "{}",
        row("new.md")
    );
    assert!(row("notes.md").contains("<span class=\"grn\">current</span>"));
    assert!(
        row("sub/")
            .contains("<td class=\"num\" data-head=\"Size\"><span class=\"gray\">-</span></td>"),
        "{}",
        row("sub/")
    );
    // The index has no todo.md; the files in context, under it, have.
    let index = &main[..main.find("id=\"context-files\"").unwrap()];
    assert!(!index.contains("todo.md</a></td>"), "{main}");
    // Directories first, each entry with its type.
    assert!(index.find("sub/</a>") < index.find("new.md</a>"), "{index}");
    let dir = "<td class=\"st\" data-head=\"Type\"><span class=\"blu\">dir</span></td>";
    assert!(row("sub/").contains(dir));
    assert!(
        row("new.md").contains("<td class=\"st\" data-head=\"Type\">file</td>"),
        "{}",
        row("new.md")
    );
    // The artboard's grid table, striped, `../` first; on a phone its rows
    // are blocks (daffy-c42f66).
    assert!(main.contains(&format!("<h2>Index of {work}/</h2>")), "{main}");
    assert!(main.contains("<table class=\"g full zebra stack\" id=\"files\">"), "{main}");
    assert!(
        main.contains(
            "../</a></td><td class=\"st\" data-head=\"Type\"><span class=\"blu\">dir</span></td>\
             <td class=\"num\" data-head=\"Size\"><span class=\"gray\">-</span></td>"
        ),
        "{main}"
    );
    assert!(main.contains("<tr><td class=\"id\"><a href"), "{main}");
    assert!(main.contains("as the agent user. 3 entries.</p>"), "{main}");
    assert!(
        main.contains("id=\"truncated\" class=\"small amb\">truncated: the first 3 entries"),
        "{main}"
    );
    // The shortcuts: state.md, the definition, workdir, the files in the context.
    for part in [
        format!("<a href=\"/agents/pm/context/files?path={work}\">workdir</a>"),
        format!("<a href=\"/agents/pm/context/files?path={work}/state.md\">state.md</a>"),
        "<a href=\"/agents/pm/harness\">Harness</a>".to_owned(),
        "<a href=\"#context-files\">files in context (2)</a>".to_owned(),
        "<h2 id=\"context-files\">Files in context (2)</h2>".to_owned(),
        format!("<a href=\"/agents/pm/context/files?path={work}/todo.md\">{work}/todo.md</a>"),
    ] {
        assert!(main.contains(&part), "{part}\n{main}");
    }
    assert!(!main.contains("<form"), "the files page writes nothing: {main}");
    let seen = w.exe.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let b64 = files::encode(work);
    assert_eq!(seen[0], format!("{DAFFY}ls --path-b64 {b64} --limit 3 --json"));
    assert_eq!(events(w.fleetd()), before, "a GET changes nothing");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_shows_its_start_its_hash_and_a_stale_view() {
    let w = World::new(true).await;
    let (status, body) = w.get(&page(&w.work.join("todo.md"))).await;
    assert_eq!(status, 200, "{body}");
    let main = main_of(&body);
    let path = w.work.join("todo.md");
    for part in [
        "<h2>todo.md</h2>".to_owned(),
        format!("<dt>Path</dt><dd class=\"code\">{}</dd>", path.display()),
        "<dt>Size</dt><dd class=\"st\">11 bytes</dd>".to_owned(),
        "<div class=\"ln\"><span class=\"gray\">   1  </span>todo</div>".to_owned(),
        "id=\"truncated\" class=\"small amb\">truncated: the first 4 of 11 bytes (dashboard.file_max).".to_owned(),
        Hash::of(b"todo: more\n").as_str().to_owned(),
        "<span class=\"amb\">stale</span>: changed since the agent saw it".to_owned(),
    ] {
        assert!(main.contains(&part), "{part}\n{main}");
    }
    // ls first: it is no directory, so cat.
    let seen = w.exe.seen.lock().unwrap().clone();
    let verbs: Vec<_> = seen.iter().map(|c| &c[DAFFY.len()..DAFFY.len() + 3]).collect();
    assert_eq!(verbs, ["ls ", "cat"], "{seen:?}");
    assert!(seen[1].ends_with(" --max 4 --json"), "{seen:?}");
    let (_, body) = w.get(&page(&w.work.join("notes.md"))).await;
    assert!(body.contains("<span class=\"grn\">current</span>: as the agent"), "{body}");
    assert!(body.contains("<dt>Size</dt><dd class=\"st\">6 bytes</dd>"), "{body}");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_with_shell_words_is_one_path_that_is_not_found() {
    let w = World::new(true).await;
    let evil = w.work.join("'; rm -rf /'");
    let (status, body) = w.get(&page(&evil)).await;
    assert_eq!(status, 404, "{body}");
    let main = main_of(&body);
    assert!(main.contains("does not exist</b> (not_found)"), "{main}");
    let seen = w.exe.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].contains(&files::encode(evil.to_str().unwrap())), "{seen:?}");
    assert!(w.work.join("notes.md").exists());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn exe_api_down_or_a_vm_down_is_an_error_box_and_other_pages_work() {
    let w = World::new(false).await;
    let (status, body) = w.get("/agents/pm/context/files").await;
    assert_eq!(status, 502, "{body}");
    let main = main_of(&body);
    assert!(main.contains("</b> (exe_api_down)<br>check the daffy-exe-api integration"), "{main}");
    assert_eq!(w.get("/").await.0, 200);
    w.stop().await;

    let w = World::new(true).await;
    *w.exe.ssh_fails.lock().unwrap() = true;
    *w.exe.vms.lock().unwrap() = r#"{"vms":[{"vm_name":"pm","status":"stopped"}]}"#.into();
    let (status, body) = w.get("/agents/pm/context/files?path=/").await;
    assert_eq!(status, 503, "{body}");
    assert!(
        body.contains("the VM of pm is stopped: fleetd cannot read its files</b> (vm_stopped)")
    );
    // Running, but ssh failed: the exit and its stderr.
    *w.exe.vms.lock().unwrap() = r#"{"vms":[{"vm_name":"pm","status":"running"}]}"#.into();
    let (status, body) = w.get("/agents/pm/context/files?path=/").await;
    assert_eq!(status, 502, "{body}");
    assert!(body.contains("daffy files on pm exited 255: ssh: connect to host pm"), "{body}");
    w.stop().await;
}

/// The page's failed call of `daffy-exe-api` is supervision's too: the
/// first failure of an outage raises `exe_api_down` once, as the watch's
/// own calls do (`fleetd/supervision.md`, "Failures").
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_call_of_the_files_page_raises_exe_api_down_once_per_outage() {
    let w = World::new(true).await;
    assert_eq!(w.exe_down(), 0);
    *w.exe.api_down.lock().unwrap() = true;
    let (status, body) = w.get("/agents/pm/context/files").await;
    assert_eq!(status, 502, "{body}");
    assert!(main_of(&body).contains("</b> (exe_api_down)"), "{body}");
    assert_eq!(w.exe_down(), 1, "the page's failed call raised it");
    // Within supervision.alert_quiet one outage is one row, however many
    // calls fail.
    let (status, _) = w.get("/agents/pm/context/files").await;
    assert_eq!(status, 502);
    assert_eq!(w.exe_down(), 1);
    // The first answer after it ends the outage; a failure after
    // alert_quiet is a new one.
    *w.exe.api_down.lock().unwrap() = false;
    assert_eq!(w.get("/agents/pm/context/files").await.0, 200);
    *w.exe.api_down.lock().unwrap() = true;
    w.clock.advance(Duration::from_mins(11));
    assert_eq!(w.get("/agents/pm/context/files").await.0, 502);
    assert_eq!(w.exe_down(), 2);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_agent_is_404_and_nobody_but_the_operator_gets_the_page() {
    let w = World::new(true).await;
    let (status, body) = w.get("/agents/nobody/context/files?path=/").await;
    assert_eq!(status, 404);
    assert!(body.contains("There is no agent nobody."), "{body}");
    let url = format!("http://{}/agents/pm/context/files", w.fleetd().agent_addr());
    let res = reqwest::get(url).await.unwrap();
    assert_eq!(res.status().as_u16(), 401);
    assert!(w.exe.seen.lock().unwrap().is_empty(), "no command for a refused request");
    w.stop().await;
}
