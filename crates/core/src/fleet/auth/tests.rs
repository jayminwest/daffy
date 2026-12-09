use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::fleet::{BASE, DB, Query};
use crate::{Clock, FakeClock};

const DASH: &str = "https://fleet.exe.xyz:8000";

fn ops() -> Operators {
    Operators::full(["usr-op", " usr-two "])
}

fn caller_for(pairs: &[(&'static str, &'static [u8])]) -> Caller {
    caller_of(&Headers::new(pairs.iter().copied()), &ops(), "fleet")
}

fn user(id: &str, email: &str) -> User {
    User { id: id.into(), email: email.into(), read_only: false }
}

fn ro(id: &str) -> User {
    User { read_only: true, ..user(id, "") }
}

#[test]
fn an_operator_entry_is_an_id_or_an_id_and_ro_and_skips_blanks_and_comments() {
    let text = "# the operators\nusr-op\n\n  usr-two  \r\n#usr-old\nusr-ro\tro\n";
    let mut ops = Operators::default();
    ops.add_text(text).unwrap();
    assert!(ops.contains("usr-op") && ops.contains("usr-two"), "{ops:?}");
    assert!(!ops.read_only("usr-op") && !ops.read_only("usr-two"));
    assert!(ops.contains("usr-ro") && ops.read_only("usr-ro"), "{ops:?}");
    assert!(!ops.contains("usr-old") && !ops.contains("#usr-old"));
    let mut empty = Operators::default();
    empty.add_text("").unwrap();
    assert_eq!(empty, Operators::default());
    // The flag's items, one entry each, whitespace trimmed.
    let mut flagged = Operators::default();
    flagged
        .add_items(&["usr-a".into(), " usr-b ".into(), "usr-c ro".into(), String::new()])
        .unwrap();
    assert_eq!(flagged, {
        let mut want = Operators::full(["usr-a", "usr-b"]);
        want.add("usr-c ro").unwrap();
        want
    });
}

#[test]
fn an_unknown_role_or_an_extra_field_is_an_error_that_names_the_entry() {
    for entry in ["usr-x readonly", "usr-x ro extra", "usr-x Ro", "usr-x  ro  x"] {
        let err = Operators::default().add(entry).unwrap_err();
        assert_eq!(err.entry, entry, "{entry}");
        assert!(err.to_string().contains(entry), "{err}");
        assert!(err.to_string().contains("\"<id> ro\""), "{err}");
    }
    let mut ops = Operators::default();
    ops.add("usr-a").unwrap();
    assert!(ops.add_items(&["usr-b".into(), "usr-x readonly".into()]).is_err());
    assert!(ops.contains("usr-b"), "the entries before the bad one count");
    assert!(ops.add_text("usr-a\nusr-x readonly\n").is_err());
}

#[test]
fn an_id_listed_twice_is_read_only_whichever_order_and_source() {
    for entries in [["usr-a", "usr-a ro"], ["usr-a ro", "usr-a"]] {
        let mut ops = Operators::default();
        for entry in entries {
            ops.add(entry).unwrap();
        }
        assert!(ops.read_only("usr-a"), "{entries:?}");
    }
    // `--operators` first, then the file: `ro` in either source wins.
    for (flag, file) in [("usr-a", "usr-a ro"), ("usr-a ro", "usr-a")] {
        let mut ops = Operators::default();
        ops.add_items(&[flag.into()]).unwrap();
        ops.add_text(file).unwrap();
        assert!(ops.read_only("usr-a"), "{flag} / {file}");
    }
}

#[test]
fn the_source_vm_decides_first_then_the_operator_list() {
    let agent = caller_for(&[("X-Exedev-Source-Vm", b"pm"), ("X-Exedev-Userid", b"usr-op")]);
    assert_eq!(agent, Caller::Agent(Ok(AgentName::parse("pm").unwrap())));
    let bad = caller_for(&[("x-exedev-source-vm", b""), ("x-exedev-userid", b"usr-op")]);
    assert_eq!(bad, Caller::Agent(Err(CallerError::NoCaller)), "a set header is a VM, also empty");
    let op = caller_for(&[("x-exedev-userid", b"usr-op"), ("x-exedev-email", b"a@b.c")]);
    assert_eq!(op, Caller::Operator(user("usr-op", "a@b.c")));
    assert_eq!(
        caller_for(&[("x-exedev-userid", b" usr-two")]),
        Caller::Operator(user("usr-two", ""))
    );
    let other = caller_for(&[("x-exedev-userid", b"usr-x")]);
    assert_eq!(other, Caller::Stranger(user("usr-x", "")));
    assert_eq!(caller_for(&[]), Caller::Anonymous);
    assert_eq!(caller_for(&[("x-exedev-email", b"a@b.c")]), Caller::Anonymous);
    assert_eq!(caller_for(&[("x-exedev-userid", b"  ")]), Caller::Anonymous);
    assert_eq!(caller_for(&[("x-exedev-userid", b"\xff")]), Caller::Anonymous);
    // Two user ids: one may be forged, so neither counts.
    let two = caller_for(&[("x-exedev-userid", b"usr-x"), ("x-exedev-userid", b"usr-op")]);
    assert_eq!(two, Caller::Anonymous);
    assert_eq!(
        caller_of(
            &Headers::new([("x-exedev-userid", b"usr-op".as_slice())]),
            &Operators::default(),
            ""
        ),
        Caller::Stranger(user("usr-op", ""))
    );
}

#[test]
fn a_listed_read_only_operator_is_an_operator_that_may_not_write() {
    let mut ops = ops();
    ops.add("usr-ro ro").unwrap();
    let headers = Headers::new([
        ("x-exedev-userid", b"usr-ro".as_slice()),
        ("x-exedev-email", b"ro@x.y".as_slice()),
    ]);
    assert_eq!(
        caller_of(&headers, &ops, "fleet"),
        Caller::Operator(User { read_only: true, ..user("usr-ro", "ro@x.y") })
    );
    // A full operator of the same list is unchanged.
    let full = caller_of(&Headers::new([("x-exedev-userid", b"usr-op".as_slice())]), &ops, "");
    assert_eq!(full, Caller::Operator(user("usr-op", "")));
}

#[test]
fn a_run_vm_of_this_fleet_is_a_run_before_an_agent_and_gets_its_paths_only() {
    let run =
        caller_for(&[("x-exedev-source-vm", b"fleet-r42-pass2"), ("x-exedev-userid", b"usr-op")]);
    assert_eq!(run, Caller::Run { run: RunId(42), pass: 2 });
    for vm in [&b"other-r42-pass2"[..], b"fleet-r42-pass02", b"fleet-r42", b"fleet"] {
        let pairs = [("x-exedev-source-vm", vm)];
        assert!(matches!(caller_of(&Headers::new(pairs), &ops(), "fleet"), Caller::Agent(Ok(_))));
    }
    // Procedures off: no fleet VM name, no run.
    let off = caller_of(
        &Headers::new([("x-exedev-source-vm", &b"fleet-r42-pass2"[..])]),
        &Operators::default(),
        "",
    );
    assert!(matches!(off, Caller::Agent(Ok(_))), "{off:?}");
    for path in [
        "/v1/proc/run",
        "/v1/proc/calls/3/done",
        "/v1/replica",
        "/v1/replica/state",
        "/v1/messages",
        "/v1/tools/call",
        "/v1/tools/search",
    ] {
        assert_eq!(refusal(&run, path, "POST", &[]), None, "{path}");
    }
    for path in [
        "/v1/definition",
        "/v1/control",
        "/v1/proc",
        "/v1/replicas",
        "/v1/messagesx",
        "/v1/children/x/definition",
        "/v1",
    ] {
        let r = refusal(&run, path, "GET", &[]).unwrap();
        assert_eq!((r.code(), r.status(), r.login()), ("run_not_allowed", 403, None), "{path}");
    }
    assert_eq!(refusal(&run, "/", "GET", &[]).unwrap().code(), "agent_not_allowed");
}

#[test]
fn the_actor_is_the_email_else_the_id() {
    assert_eq!(user("usr-op", "a@b.c").actor().to_string(), "dashboard:a@b.c");
    assert_eq!(user("usr-op", "").actor().to_string(), "dashboard:usr-op");
}

fn refusal(
    caller: &Caller,
    path: &str,
    method: &str,
    pairs: &[(&'static str, &'static [u8])],
) -> Option<Refusal> {
    allow(caller, path, method, &Headers::new(pairs.iter().copied()), DASH).err()
}

#[test]
fn an_agent_gets_the_agent_api_only_and_a_person_the_dashboard_only() {
    let pm = Caller::Agent(Ok(AgentName::parse("pm").unwrap()));
    let op = Caller::Operator(user("usr-op", ""));
    assert_eq!(refusal(&pm, "/v1/definition", "GET", &[]), None);
    assert_eq!(refusal(&pm, "/v1", "POST", &[]), None);
    for path in ["/", "/agents/pm", "/v1x", "/static/daffy.css", "/theme"] {
        let r = refusal(&pm, path, "GET", &[]).unwrap();
        assert_eq!(
            (r.code(), r.status(), r.is_page()),
            ("agent_not_allowed", 403, false),
            "{path}"
        );
    }
    let bad = Caller::Agent(Err(CallerError::NotAnAgent { name: "X".into() }));
    assert_eq!(refusal(&bad, "/v1/x", "GET", &[]).unwrap().status(), 404);
    assert_eq!(refusal(&bad, "/", "GET", &[]).unwrap().code(), "agent_not_allowed");
    for caller in [&op, &Caller::Stranger(user("usr-x", "")), &Caller::Anonymous] {
        let r = refusal(caller, "/v1/messages", "POST", &[]).unwrap();
        assert_eq!((r.code(), r.status()), ("no_caller", 401), "{caller:?}");
        assert_eq!(r.login(), None);
    }
    assert_eq!(refusal(&op, "/", "GET", &[]), None);
    assert_eq!(refusal(&op, "/agents/pm/files", "HEAD", &[]), None);
}

#[test]
fn every_person_reads_the_static_files_and_the_theme_link_and_nothing_else_without_a_login() {
    let stranger = Caller::Stranger(user("usr-x", ""));
    for caller in [&Caller::Anonymous, &stranger, &Caller::Operator(user("usr-op", ""))] {
        for method in ["GET", "HEAD"] {
            for path in ["/static/daffy.css", "/theme"] {
                assert_eq!(refusal(caller, path, method, &[]), None, "{caller:?} {path}");
            }
        }
    }
    for caller in [&Caller::Anonymous, &stranger] {
        for path in ["/static/daffy.css", "/theme"] {
            assert!(refusal(caller, path, "POST", &[]).unwrap().is_page(), "{caller:?} {path}");
        }
        for path in ["/static", "/staticx", "/x/static/daffy.css", "/theme/x", "/themes"] {
            assert!(refusal(caller, path, "GET", &[]).unwrap().is_page(), "{path}");
        }
    }
}

#[test]
fn a_person_without_a_listed_login_gets_a_page_that_says_what_to_do() {
    let r = refusal(&Caller::Anonymous, "/agents/pm", "GET", &[]).unwrap();
    assert_eq!((r.code(), r.status(), r.is_page(), r.login()), ("no_login", 401, true, Some("")));
    assert_eq!(
        r.to_string(),
        "No exe.dev login. Open https://fleet.exe.xyz:8000/ in a browser that is logged in to exe.dev."
    );
    let r = refusal(&Caller::Stranger(user("usr-x", "x@y.z")), "/", "POST", &[]).unwrap();
    assert_eq!(
        (r.code(), r.status(), r.is_page(), r.login()),
        ("not_operator", 403, true, Some("usr-x"))
    );
    assert_eq!(
        r.to_string(),
        "exe.dev user usr-x (x@y.z) is not a daffy operator. To allow this user, add \"usr-x\" \
         to /var/lib/fleetd/operators on the fleet VM and restart fleetd."
    );
    let r = refusal(&Caller::Stranger(user("usr-x", "")), "/", "GET", &[]).unwrap();
    assert!(r.to_string().starts_with("exe.dev user usr-x is not"), "{r}");
}

#[test]
fn a_write_needs_the_dashboards_own_origin() {
    let op = Caller::Operator(user("usr-op", ""));
    let post = |pairs: &[(&'static str, &'static [u8])]| refusal(&op, "/fleet/kill", "POST", pairs);
    assert_eq!(post(&[("origin", b"https://fleet.exe.xyz:8000")]), None);
    assert_eq!(
        post(&[("Origin", b"HTTPS://Fleet.exe.xyz:8000"), ("sec-fetch-site", b"same-origin")]),
        None
    );
    for bad in [
        &[][..],
        &[("origin", b"https://other.exe.xyz".as_slice())][..],
        &[("origin", b"https://fleet.exe.xyz")],
        &[("origin", b"null")],
        &[("origin", b"https://fleet.exe.xyz:8000"), ("origin", b"https://fleet.exe.xyz:8000")],
        &[("origin", b"https://fleet.exe.xyz:8000"), ("sec-fetch-site", b"same-site")],
        &[("origin", b"https://fleet.exe.xyz:8000"), ("sec-fetch-site", b"cross-site")],
        &[("origin", b"https://fleet.exe.xyz:8000"), ("sec-fetch-site", b"")],
    ] {
        let r = post(bad).unwrap();
        assert_eq!(
            (r.code(), r.status(), r.is_page(), r.login()),
            ("cross_site", 403, false, None),
            "{bad:?}"
        );
    }
    for method in ["PUT", "DELETE", "PATCH"] {
        assert_eq!(refusal(&op, "/", method, &[]).unwrap().code(), "cross_site", "{method}");
    }
}

#[test]
fn a_read_only_operator_reads_every_page_and_writes_nothing() {
    let ro = Caller::Operator(ro("usr-ro"));
    for method in ["GET", "HEAD"] {
        for path in ["/", "/agents/pm", "/theme", "/static/daffy.css", "/stream", "/agents/pm/x"] {
            assert_eq!(refusal(&ro, path, method, &[]), None, "{method} {path}");
        }
    }
    // Any other method is refused before the origin check runs: also with
    // the dashboard's own origin, and with no origin at all.
    let no_origin: &[(&str, &[u8])] = &[];
    let own: &[(&str, &[u8])] = &[("origin", b"https://fleet.exe.xyz:8000".as_slice())];
    let other: &[(&str, &[u8])] = &[("origin", b"https://other.exe.xyz".as_slice())];
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        for pairs in [no_origin, own, other] {
            let r = refusal(&ro, "/fleet/kill", method, pairs).unwrap();
            assert_eq!(
                (r.code(), r.status(), r.is_page(), r.login()),
                ("read_only", 403, true, None),
                "{method} {pairs:?}"
            );
            assert_eq!(
                r.to_string(),
                "exe.dev user usr-ro is a read-only daffy operator and cannot make changes."
            );
        }
    }
    let r = refusal(&ro, "/", "DELETE", &[]).unwrap();
    assert_eq!((r.code(), r.status()), ("read_only", 403));
    let Refusal::ReadOnly(u) = &r else { panic!("{r:?}") };
    assert!(u.read_only);
    // A full operator of the same id keeps the origin check.
    let full = Caller::Operator(user("usr-ro", ""));
    assert_eq!(refusal(&full, "/", "POST", &[]).unwrap().code(), "cross_site");
}

#[test]
fn the_origin_of_a_url_drops_the_path_case_and_default_port() {
    let o = origin;
    assert_eq!(o("https://Fleet.exe.xyz:8000/").as_deref(), Some("https://fleet.exe.xyz:8000"));
    assert_eq!(o("https://fleet.exe.xyz:443/x?y").as_deref(), Some("https://fleet.exe.xyz"));
    assert_eq!(o("http://127.0.0.1:80").as_deref(), Some("http://127.0.0.1"));
    assert_eq!(o("http://127.0.0.1:8000#a").as_deref(), Some("http://127.0.0.1:8000"));
    assert_eq!(o("fleet.exe.xyz:8000").as_deref(), Some("https://fleet.exe.xyz:8000"));
    assert_eq!(o(" HTTPS://Fleet.exe.xyz:8000 ").as_deref(), Some("https://fleet.exe.xyz:8000"));
    assert_eq!(o("http://[::1]:8000/x").as_deref(), Some("http://[::1]:8000"));
    // `\` ends the host, as a browser reads it (daffy-c64647).
    assert_eq!(o(r"https://evil.com\fleet.exe.xyz:8000/").as_deref(), Some("https://evil.com"));
    for bad in ["ftp://fleet.exe.xyz", "https://", "http://[::1/", "https://:8000"] {
        assert_eq!(o(bad), None, "{bad}");
    }
}

#[test]
fn a_dashboard_url_with_no_origin_takes_no_write() {
    let op = Caller::Operator(user("usr-op", ""));
    let headers = Headers::new([("origin", b"null".as_slice())]);
    let r = allow(&op, "/fleet/kill", "POST", &headers, "ftp://fleet.exe.xyz").unwrap_err();
    assert_eq!(r.code(), "cross_site");
}

#[test]
fn login_refused_is_one_row_per_user_and_code_per_quiet() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut db = FleetDb::open(&dir.path().join(DB), dyn_clock).unwrap();
    db.migrate(&[BASE]).unwrap();
    let quiet = Duration::from_mins(10);
    let stranger = Refusal::NotOperator(user("usr-x", ""));
    let anon = Refusal::NoLogin { dashboard: DASH.into() };
    let mut written = 0;
    for _ in 0..50 {
        written += usize::from(refused(&mut db, &stranger, "/", quiet).unwrap().is_some());
        written += usize::from(refused(&mut db, &anon, "/agents/pm", quiet).unwrap().is_some());
    }
    assert_eq!(written, 2);
    assert_eq!(refused(&mut db, &Refusal::CrossSite, "/", quiet).unwrap(), None);
    assert_eq!(refused(&mut db, &Refusal::AgentNotAllowed, "/", quiet).unwrap(), None);
    // A read-only operator's refusal is no refused login: no row.
    assert_eq!(refused(&mut db, &Refusal::ReadOnly(user("usr-ro", "")), "/", quiet).unwrap(), None);
    let other = Refusal::NotOperator(user("usr-y", ""));
    let long = format!("/{}", "é".repeat(PATH_MAX));
    assert!(refused(&mut db, &other, &long, quiet).unwrap().is_some());
    clock.advance(Duration::from_mins(11));
    assert!(refused(&mut db, &stranger, "/again", quiet).unwrap().is_some());
    let rows: Vec<LoginRefused> = db
        .find(&Query { kind: Some(LoginRefused::KIND), ..Query::default() })
        .unwrap()
        .iter()
        .map(|e| {
            assert_eq!((e.actor.as_str(), e.agent.as_deref()), ("fleetd", None));
            e.payload().unwrap().unwrap()
        })
        .collect();
    let seen: Vec<_> = rows.iter().map(|r| (r.user.as_str(), r.code.as_str())).collect();
    assert_eq!(
        seen,
        [
            ("usr-x", "not_operator"),
            ("", "no_login"),
            ("usr-y", "not_operator"),
            ("usr-x", "not_operator")
        ]
    );
    assert_eq!((rows[1].path.as_str(), rows[3].path.as_str()), ("/agents/pm", "/again"));
    assert!(rows[2].path.len() <= PATH_MAX && rows[2].path.len() > PATH_MAX - 2);
}
