//! The dashboard's live tests: the parsers, and each check against a
//! scripted shell.

use serde_json::json;

use super::super::dashboard::{self, Dash};
use super::super::destructive;
use super::{Fake, Output, ctx, env, ok, opts};

const ARGV: &str = "/nix/store/x/bin/fleetd\n--data\n/var/lib/fleetd\n--operators\nusr-op,usr-2\n\
                    --dashboard-url\nhttps://fleet.exe.xyz:8000\n";

fn argv(fake: Fake) -> Fake {
    fake.on("fleet", "cmdline", &[ok(ARGV)])
}

#[test]
fn fleetd_args_give_operators_and_the_dashboard_origin() {
    let (ops, url) = dashboard::fleetd_args(ARGV);
    assert_eq!(
        (ops, url.as_deref()),
        (vec!["usr-op".into(), "usr-2".into()], Some("https://fleet.exe.xyz:8000"))
    );
    let (ops, url) = dashboard::fleetd_args("fleetd\n--operators=a\n--operators\n b ,\n");
    assert_eq!((ops, url), (vec!["a".to_owned(), "b".to_owned()], None));
    // A read-only operator is left out: the live checks post the forms.
    let (ops, url) = dashboard::fleetd_args("fleetd\n--operators\nusr-a,usr-ro ro\n");
    assert_eq!((ops, url), (vec!["usr-a".to_owned()], None));
    assert_eq!(dashboard::origin("https://fleet.exe.xyz:8000/x/y"), "https://fleet.exe.xyz:8000");
    assert_eq!(dashboard::origin("https://fleet.exe.xyz:8000"), "https://fleet.exe.xyz:8000");
    let fake = argv(Fake::default());
    let o = opts();
    assert_eq!(
        dashboard::dash(&ctx(&fake, &o)).unwrap(),
        Dash { operator: "usr-op".into(), origin: "https://fleet.exe.xyz:8000".into() }
    );
}

#[test]
fn a_fleetd_without_operators_skips_the_dashboard_tests() {
    let fake = Fake::default().on("fleet", "cmdline", &[ok("fleetd\n--data\n/var/lib/fleetd\n")]);
    let o = opts();
    let c = ctx(&fake, &o);
    for check in [dashboard::files, dashboard::live_event, destructive::stop] {
        let f = check(&c).unwrap_err();
        assert!(f.skip && f.detail.contains("no operators"), "{f:?}");
        assert!(f.hint.unwrap().contains("/var/lib/fleetd/operators"));
    }
    assert_eq!(fake.ran("127.0.0.1:8000"), 0);
}

#[test]
fn a_fleetd_without_operators_flag_takes_the_first_of_its_operators_file() {
    let fake = Fake::default()
        .on("fleet", "cmdline", &[ok("fleetd\n--data\n/var/lib/fleetd\n")])
        .on("fleet", "fleetd/operators", &[ok("# who\n\n usr-file \nusr-2\n")]);
    let o = opts();
    assert_eq!(
        dashboard::dash(&ctx(&fake, &o)).unwrap(),
        Dash { operator: "usr-file".into(), origin: "https://fleet.exe.xyz:8000".into() }
    );
    // With `--operators`, the file is not read.
    let fake = argv(Fake::default());
    assert_eq!(dashboard::dash(&ctx(&fake, &o)).unwrap().operator, "usr-op");
    assert_eq!(fake.ran("fleetd/operators"), 0);
}

#[test]
fn small_parsers() {
    assert_eq!(
        dashboard::redirect("<a>x</a>\n307 https://f/__exe.dev/login?r=%2F"),
        ("<a>x</a>", 307, "https://f/__exe.dev/login?r=%2F")
    );
    assert_eq!(dashboard::redirect("\n200 "), ("", 200, ""));
    let page = "<p>exe.dev user usr-9 (a@example.com) is not a daffy operator.</p>";
    assert_eq!(dashboard::refused_user(page), Some("usr-9"));
    let html = "<form method=\"post\" action=\"/__exe.dev/logout\"><button>x</button></form>\
                <form method=\"post\" action=\"/agents/a/pause\">";
    assert_eq!(
        dashboard::writing_forms(html),
        ["<form method=\"post\" action=\"/agents/a/pause\">"]
    );
    let filters = "<form class=\"filters\" method=\"get\" action=\"/agents/a/log\">";
    assert_eq!(dashboard::writing_forms(filters), Vec::<&str>::new());
    let cap = "10 event: patch\n10 data: {\"op\":\"prepend\",\"id\":\"log\",\"html\":\"<span id=\\\"ev-4\\\">\"}\n11 : ping\n";
    let p = dashboard::patches(cap);
    assert_eq!(
        (p.len(), p[0].at_ms, p[0].op.as_str(), p[0].id.as_str()),
        (1, 10, "prepend", "log")
    );
    assert_eq!(dashboard::is_stream(cap), Some(true));
    assert_eq!(dashboard::is_stream("10 {\"error\":\"no such path\"}\n"), Some(false));
    assert_eq!(dashboard::is_stream(""), None);
}

#[test]
fn login_redirect_wants_the_exe_dev_login_for_each_request() {
    let o = opts();
    let login = ok(
        "<a href=\"x\">Temporary Redirect</a>\n307 https://fleet.exe.xyz:8000/__exe.dev/login?redirect=%2F",
    );
    let fake = Fake::default().on("local", ":8000", &[login]);
    assert_eq!(
        dashboard::login_redirect(&ctx(&fake, &o)).unwrap(),
        "no login, forged headers or not: / 307, /agents/agent-1 307 to /__exe.dev/login"
    );
    assert_eq!(fake.ran("X-Exedev-Userid: vmlive-N1"), 1);
    let open = Fake::default().on("local", ":8000", &[ok("<html>fleet</html>\n200 ")]);
    let f = dashboard::login_redirect(&ctx(&open, &o)).unwrap_err();
    assert!(f.detail.starts_with("https://fleet.exe.xyz:8000/ answered 200"), "{f:?}");
}

#[test]
fn forged_user_wants_the_token_s_user() {
    let o = opts();
    let run = |answer: &str| {
        let fake = Fake::default().on("local", "ssh-keygen -Y sign", &[ok(answer)]);
        let got = dashboard::forged_user(&ctx(&fake, &o));
        assert_eq!(fake.ran("v0@$h"), 1);
        assert_eq!(fake.ran("X-Exedev-Userid: vmlive-forged-N1"), 1);
        got
    };
    let page = "exe.dev user usr-9 (a@example.com) is not a daffy operator.\n403";
    assert_eq!(run(page).unwrap(), "fleetd saw the token's user usr-9, not the forged id; 403");
    assert!(run("<table id=\"agents\">\n200").is_ok());
    let leak = "exe.dev user vmlive-forged-N1 () is not a daffy operator.\n403";
    assert!(run(leak).unwrap_err().detail.contains("forged X-Exedev-Userid"));
    let agent = "{\"code\":\"agent_not_allowed\"}\n403";
    assert!(run(agent).unwrap_err().detail.contains("forged X-Exedev-Source-Vm"));
    assert!(run("\n0").unwrap_err().skip);
    let old = "{\"error\":\"no such path\",\"code\":\"not_found\"}\n404";
    assert!(run(old).unwrap_err().detail.contains("before M4"));
}

fn page(fake: Fake, body: &str) -> Fake {
    fake.on(
        "fleet",
        "127.0.0.1:8000/agents/agent-1/context/files?path=/home/agent",
        &[ok(&format!("{body}\n200"))],
    )
}

#[test]
fn files_wants_every_entry_agent_sees_and_no_writing_form() {
    let o = opts();
    let ls = ok(".bashrc\nstate.md\nwork\n");
    let row = |name: &str| {
        format!(
            "<tr><td class=\"id\"><a href=\"/agents/agent-1/context/files?path=/home/agent/{name}\">\
             {name}</a></td><td class=\"num\">5.8K</td></tr>\n"
        )
    };
    let rows = format!(
        "<table class=\"g full\" id=\"files\"><tbody>\n{}{}{}</tbody></table>",
        row(".bashrc"),
        row("state.md"),
        row("work/")
    );
    let rows = rows.as_str();
    let fake = page(argv(Fake::default()), rows).on(
        "agent-1",
        "sudo -n -u agent ls -A /home/agent",
        std::slice::from_ref(&ls),
    );
    assert_eq!(
        dashboard::files(&ctx(&fake, &o)).unwrap(),
        "agent-1 /home/agent: the 3 entries user agent sees, through daffy-exe-api; no form writes"
    );
    assert_eq!(fake.ran("X-Exedev-Userid: usr-op"), 1);
    let fake = page(argv(Fake::default()), "<a>.bashrc</a>").on(
        "agent-1",
        "ls -A",
        std::slice::from_ref(&ls),
    );
    assert_eq!(
        dashboard::files(&ctx(&fake, &o)).unwrap_err().detail,
        "the page lists no state.md, which user agent sees in /home/agent on agent-1"
    );
    let form = format!("{rows}<form method=\"post\" action=\"/x\">");
    let fake = page(argv(Fake::default()), &form).on("agent-1", "ls -A", &[ls]);
    assert!(dashboard::files(&ctx(&fake, &o)).unwrap_err().detail.contains("a form that writes"));
}

fn status(paused: Option<&str>) -> Output {
    env(json!({"agent": "agent-1", "paused": paused.map(|by| json!({"by": by}))}))
}

fn patch(at: i64, op: &str, id: &str, html: &str) -> String {
    let data = json!({"op": op, "id": id, "html": html});
    format!("{at} event: patch\n{at} data: {data}\n")
}

#[test]
fn live_event_finds_the_pause_in_both_streams_and_resumes() {
    let first = format!(
        "{}@@@\n{}@@@\n",
        patch(10, "replace", "agents", "<tr id=\"agent-agent-1\">"),
        patch(10, "replace", "summary", "x")
    );
    let row = "<tr id=\"agent-agent-1\"><td><a href=\"/agents/agent-1\">agent-1</a></td>\
               <td class=\"amb\">paused</td><td>v3</td><td class=\"num wide\">42</td>\
               <td class=\"num gray\">0</td><td class=\"id wide\">agent_paused</td></tr>";
    let line = "<div id=\"ev-42\" class=\"ln\"><span class=\"time\" title=\"t\">17:42:07</span>\
                <span class=\"num\"><a href=\"/agents/agent-1/events/42\">42</a></span>\
                <span class=\"id\">agent_paused</span><span class=\"code\">by operator: vm-live N1</span></div>";
    let later = format!(
        "{}{}@@@\n{}{}@@@\n",
        patch(10, "replace", "agents", "<tr>"),
        patch(1_001_200, "replace", "agent-agent-1", row),
        patch(10, "replace", "summary", "x"),
        patch(1_000_900, "prepend", "log", line)
    );
    let fake = argv(Fake::default())
        .on("fleet", "setsid /run/current-system/sw/bin/sh -c", &[ok("")])
        .on("fleet", "cat /tmp/N1.0", &[ok(&first), ok(&later)])
        .on("fleet", "pkill -s", &[ok("")])
        .on("agent-1", "daffy --json status", &[status(None)])
        .on("agent-1", "pause vm-live N1", &[env(json!({"seq": 42}))])
        .on(
            "agent-1",
            "log --since 41",
            &[env(json!({"events": [{"seq": 42, "ts": 1_000_500, "kind": "agent_paused"}]}))],
        )
        .on("agent-1", "daffy --json resume", &[env(json!({}))]);
    let mut o = opts();
    o.write = true;
    assert_eq!(
        dashboard::live_event(&ctx(&fake, &o)).unwrap(),
        "agent-1 paused (seq 42): /stream replace agent-agent-1 after 700 ms; /agents/agent-1/stream prepend log after 400 ms"
    );
    assert_eq!(fake.ran("http://127.0.0.1:8000$1"), 1);
    assert_eq!(fake.ran("daffy --json resume"), 1);
    assert_eq!(fake.ran("pkill -s"), 1);
}

#[test]
fn live_event_leaves_a_paused_agent_alone_and_names_a_missing_stream() {
    let o = opts();
    let fake = argv(Fake::default()).on("agent-1", "status", &[status(Some("operator"))]);
    assert!(dashboard::live_event(&ctx(&fake, &o)).unwrap_err().skip);
    assert_eq!(fake.ran("setsid"), 0);
    let not_found = "10 {\"error\":\"no such path\"}\n@@@\n@@@\n";
    let fake = argv(Fake::default())
        .on("agent-1", "status", &[status(None)])
        .on("fleet", "setsid", &[ok("")])
        .on("fleet", "cat /tmp", &[ok(not_found)])
        .on("fleet", "pkill -s", &[ok("")]);
    let f = dashboard::live_event(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.starts_with("/stream is not a stream"), "{f:?}");
    assert_eq!((fake.ran("pause"), fake.ran("resume"), fake.ran("pkill -s")), (0, 0, 1));
}

fn view(status: &str, held: Option<&str>) -> Output {
    env(json!({"agent": "agent-2", "status": status, "held": held}))
}

#[test]
fn dashboard_stop_kills_and_starts_agent_2_through_the_page() {
    let fake = argv(Fake::default())
        .on(
            "fleet",
            "fleet status agent-2",
            &[view("idle", None), view("stopped", Some("x")), view("idle", None)],
        )
        .on(
            "fleet",
            "fleet alerts",
            &[env(json!({"alerts": [{"seq": 3, "agent": "agent-2", "code": "agent_down"}]}))],
        )
        .on("fleet", "/agents/agent-2/stop", &[ok("\n303")])
        .on("fleet", "/agents/agent-2/start", &[ok("\n303")])
        .on("agent-2", "is-active", &[ok("inactive\n"), ok("active\n")])
        .on("agent-2", "/v1/messages", &[ok("{\"error\":{\"code\":\"agent_stopped\"}}\n403")]);
    let mut o = opts();
    o.destructive = true;
    assert_eq!(
        destructive::stop(&ctx(&fake, &o)).unwrap(),
        "Kill agent: agent-2 stopped, agentd inactive, model call 403 agent_stopped, no agent_down; Start agent: agentd active, hold gone"
    );
    assert_eq!(fake.ran("Origin: https://fleet.exe.xyz:8000"), 2);
    assert_eq!(fake.ran("reason=vm-live N1"), 2);
}

#[test]
fn dashboard_stop_starts_the_agent_again_after_a_failure() {
    let fake = argv(Fake::default())
        .on(
            "fleet",
            "fleet status agent-2",
            &[view("idle", None), view("stopped", Some("x")), view("idle", None)],
        )
        .on("fleet", "fleet alerts", &[env(json!({"alerts": []}))])
        .on("fleet", "/agents/agent-2/stop", &[ok("\n303")])
        .on("fleet", "/agents/agent-2/start", &[ok("\n303")])
        .on("agent-2", "is-active", &[ok("inactive\n"), ok("active\n")])
        .on("agent-2", "/v1/messages", &[ok("{}\n200")]);
    let o = opts();
    let f = destructive::stop(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.contains("got 200, not 403 agent_stopped"), "{f:?}");
    assert_eq!(fake.ran("/agents/agent-2/start"), 1);
    let held =
        argv(Fake::default()).on("fleet", "fleet status agent-2", &[view("held", Some("x"))]);
    assert!(destructive::stop(&ctx(&held, &o)).unwrap_err().skip);
    assert_eq!(held.ran("/stop"), 0);
}
