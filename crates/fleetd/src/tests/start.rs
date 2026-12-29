use std::sync::Arc;
use std::time::{Duration, Instant};

use daffy_core::fleet::auth::edge;
use daffy_core::fleet::{DB, FleetdStarted, SOURCE_VM};
use daffy_core::{FakeClock, Seq};

use super::{OPERATOR, TEST_FEATURES, add_agent, options, probe};
use crate::exit;
use crate::feature::{self, Feature};
use crate::{BINARY, Parts, features, no_recover};

fn started(fleetd: &crate::Fleetd) -> Vec<FleetdStarted> {
    let events = fleetd.fleet().reader().unwrap().events(Seq(0), 100).unwrap();
    events.iter().filter_map(|e| e.payload::<FleetdStarted>().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_start_logs_fleetd_started_with_the_down_time() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = crate::start(options(dir.path(), &clock, TEST_FEATURES)).await.unwrap();
    assert_eq!(started(&fleetd), vec![FleetdStarted { binary: BINARY.into(), down_ms: 0 }]);
    fleetd.stop().await;
    clock.advance(Duration::from_secs(5));
    let fleetd = crate::start(options(dir.path(), &clock, TEST_FEATURES)).await.unwrap();
    assert_eq!(started(&fleetd)[1].down_ms, 5_000);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recover_runs_before_fleetd_started_and_tasks_run_after_start() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let rows = || -> Vec<(i64, String)> {
        let db = fleetd.fleet().reader().unwrap();
        let mut stmt = db.db().prepare("SELECT n, at FROM probe ORDER BY rowid").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while rows().len() < 2 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rows(), vec![(0, "recover".into()), (0, "task".into())]);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_fleetd_on_the_same_directory_exits_4() {
    let dir = tempfile::tempdir().unwrap();
    let first = probe(dir.path()).await;
    let Err(e) = crate::start(options(dir.path(), &Arc::default(), TEST_FEATURES)).await else {
        panic!("a second fleetd started");
    };
    assert_eq!((e.code, e.check.as_str()), (exit::CONFLICT, "step 1 (lock)"));
    assert!(e.hint.contains("other fleetd"), "{}", e.hint);
    first.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_corrupt_db_exits_7_and_a_missing_directory_3() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(DB), vec![9u8; 8192]).unwrap();
    let Err(e) = crate::start(options(dir.path(), &Arc::default(), TEST_FEATURES)).await else {
        panic!("started on a corrupt DB");
    };
    assert_eq!((e.code, e.check.as_str()), (exit::DB_CORRUPT, "step 2 (db)"));
    assert!(e.hint.contains("restore fleet.db"), "{}", e.hint);
    let missing = dir.path().join("none");
    let Err(e) = crate::start(options(&missing, &Arc::default(), TEST_FEATURES)).await else {
        panic!("started with no data directory");
    };
    assert_eq!(e.code, exit::NOT_FOUND);
    assert!(e.hint.contains("--data"), "{}", e.hint);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_match_record_that_cannot_be_removed_stops_the_start() {
    let dir = tempfile::tempdir().unwrap();
    // A directory where a record belongs: `remove_file` fails on it.
    std::fs::create_dir(dir.path().join(edge::MATCHED_CURRENT_FILE)).unwrap();
    let Err(e) = crate::start(options(dir.path(), &Arc::default(), TEST_FEATURES)).await else {
        panic!("started with a record it cannot remove");
    };
    assert_eq!((e.code, e.check.as_str()), (exit::ERROR, "step 1 (edge secret)"));
    assert!(e.error.contains("match records"), "{}", e.error);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shipped_features_start() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd =
        crate::start(options(dir.path(), &Arc::default(), features::FEATURES)).await.unwrap();
    assert_eq!(started(&fleetd).len(), 1);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_lets_a_request_in_flight_finish_and_cuts_one_past_the_drain() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), &Arc::default(), TEST_FEATURES);
    o.settings.drain = Duration::from_secs(2);
    let fleetd = crate::start(o).await.unwrap();
    let addr = fleetd.public_addr();
    let get = |ms: u64| {
        let url = format!("http://{addr}/sleep/{ms}");
        tokio::spawn(async move {
            let res = reqwest::get(url).await?;
            Ok::<_, reqwest::Error>((res.status().as_u16(), res.text().await?))
        })
    };
    let (short, long) = (get(300), get(60_000));
    let sleeping = || -> i64 {
        let db = fleetd.fleet().reader().unwrap();
        db.db()
            .query_row("SELECT COUNT(*) FROM probe WHERE at = 'sleep'", [], |r| r.get(0))
            .unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while sleeping() < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sleeping(), 2, "both requests are in flight");
    let at = Instant::now();
    fleetd.stop().await;
    let took = at.elapsed();
    assert!(took >= Duration::from_secs(2) && took < Duration::from_secs(30), "{took:?}");
    assert_eq!(short.await.unwrap().unwrap(), (200, "slept".to_owned()), "it finished");
    assert!(long.await.unwrap().is_err(), "the drain cut it");
    let refused = tokio::net::TcpStream::connect(addr).await;
    assert!(refused.is_err(), "the port is closed");
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_waits_for_no_idle_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), &Arc::default(), TEST_FEATURES);
    o.settings.drain = Duration::from_mins(1);
    let fleetd = crate::start(o).await.unwrap();
    // A keep-alive connection that answered and stays open.
    let client = reqwest::Client::new();
    let url = format!("http://{}/sleep/0", fleetd.public_addr());
    assert_eq!(client.get(url).send().await.unwrap().status(), 200);
    let at = Instant::now();
    fleetd.stop().await;
    assert!(at.elapsed() < Duration::from_secs(30), "{:?}", at.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_answers_the_long_polls_204_and_ends_the_live_streams_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), &Arc::default(), features::FEATURES);
    o.settings.drain = Duration::from_mins(1);
    o.settings.ping = Duration::from_millis(100);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    let fleetd = crate::start(o).await.unwrap();
    add_agent(&fleetd, "pm").await;
    let addr = fleetd.agent_addr();
    let poll = |path: &str| {
        let url = format!("http://{addr}{path}");
        tokio::spawn(async move {
            let res = reqwest::Client::new().get(url).header(SOURCE_VM, "pm").send().await?;
            Ok::<_, reqwest::Error>(res.status().as_u16())
        })
    };
    let polls = [
        poll("/v1/control?after=0&wait=300"),
        poll("/v1/definition?after=1&wait=300"),
        poll("/v1/inbound?wait=300"),
    ];
    let mut stream = reqwest::Client::new()
        .get(format!("http://{addr}/stream"))
        .header("X-Exedev-Userid", OPERATOR)
        .send()
        .await
        .unwrap();
    // The stream's first ping: the port is serving, the polls are in flight.
    let first = tokio::time::timeout(Duration::from_secs(10), stream.chunk()).await;
    assert!(matches!(first, Ok(Ok(Some(_)))), "{first:?}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let at = Instant::now();
    fleetd.stop().await;
    assert!(at.elapsed() < Duration::from_secs(15), "the drain waited: {:?}", at.elapsed());
    for p in polls {
        assert_eq!(p.await.unwrap().unwrap(), 204);
    }
    // The stream ended, not cut: its body has an end.
    let rest = tokio::time::timeout(Duration::from_secs(10), async {
        while stream.chunk().await?.is_some() {}
        Ok::<_, reqwest::Error>(())
    });
    assert!(matches!(rest.await, Ok(Ok(()))), "the stream was cut");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_features_with_one_op_or_one_name_do_not_mount() {
    const A: Feature = Feature {
        schema: daffy_core::fleet::Schema { feature: "a", migrations: &[] },
        recover: no_recover,
        mount: |_| Parts::new().op("x", |_| async { Ok(serde_json::Value::Null) }),
    };
    const B: Feature =
        Feature { schema: daffy_core::fleet::Schema { feature: "b", migrations: &[] }, ..A };
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let err = feature::mount(&[A, B], fleetd.fleet()).err().unwrap();
    assert_eq!(err, "two features serve the op x");
    let err = feature::mount(&[A, A], fleetd.fleet()).err().unwrap();
    assert_eq!(err, "two features are named a");
    fleetd.stop().await;
}

#[test]
fn cli_usage_errors_exit_2_and_help_exits_0() {
    let run = |args: &[&str]| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = crate::run(args, &mut out, &mut err);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    let (code, out, _) = run(&["fleetd", "--help"]);
    assert_eq!(code, exit::OK);
    for flag in ["--public-listen", "--operators", "--dashboard-url", "--dashboard-max-text"] {
        assert!(out.contains(flag), "{out}");
    }
    // `fleetd <semver> (<sha12>)`, as agentd's (daffy-dda7).
    let (code, out, _) = run(&["fleetd", "--version"]);
    assert_eq!(code, exit::OK);
    assert_eq!(out, format!("{BINARY}\n"));
    let commit = env!("DAFFY_COMMIT");
    assert!(!commit.is_empty() && !commit.contains(char::is_whitespace), "{commit}");
    assert!(out.ends_with(&format!(" ({commit})\n")), "{out}");
    assert_eq!(run(&["fleetd", "--nope"]).0, exit::USAGE);
    let (code, _, err) = run(&["fleetd", "--disk-alert", "10"]);
    assert_eq!(code, exit::USAGE);
    assert!(err.contains("--disk-alert"), "{err}");
    let (code, _, err) = run(&["fleetd", "--operator", "no-such-user-daffy"]);
    assert_eq!(code, exit::USAGE);
    assert!(err.contains("no such user"), "{err}");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("none");
    let (code, _, err) = run(&["fleetd", "--data", data.to_str().unwrap()]);
    assert_eq!(code, exit::NOT_FOUND);
    assert!(err.starts_with("fleetd: step 1 (lock) failed: no data directory"), "{err}");
}

#[test]
fn the_dashboard_settings_come_from_flags_or_the_host_name() {
    use clap::Parser;
    let parse = |args: &[&str]| crate::Cli::try_parse_from(args).unwrap();
    let host = || Ok::<_, String>("https://fleet.exe.xyz".to_owned());
    let s = crate::settings(&parse(&["fleetd"]), host).unwrap();
    assert_eq!(
        (s.public_url.as_str(), s.dashboard_url.as_str()),
        ("https://fleet.exe.xyz", "https://fleet.exe.xyz:8000")
    );
    assert_eq!(s.operators, daffy_core::fleet::auth::Operators::default());
    assert_eq!(
        (s.page_events, s.ping, s.file_max.bytes(), s.dir_max, s.max_text.bytes()),
        (200, Duration::from_secs(15), 256 * 1024, 1000, 64 * 1024)
    );
    assert_eq!((s.call_timeout, s.max_result.bytes()), (Duration::from_mins(2), 256 * 1024));
    assert_eq!(
        (s.refresh_every, s.backend_hosts.as_slice()),
        (Duration::from_hours(24), &["*.int.exe.xyz".to_owned()][..])
    );
    assert_eq!(s.fleet_tools_max_rows, 200);
    let cli = parse(&[
        "fleetd",
        "--operators",
        "usr-a, usr-b,",
        "--operators",
        "usr-c",
        "--dashboard-url",
        "https://dash.example.com/",
        "--public-url",
        "https://pub.exe.xyz",
    ]);
    let s = crate::settings(&cli, || Err("not asked".into())).unwrap();
    assert_eq!(s.operators, daffy_core::fleet::auth::Operators::full(["usr-a", "usr-b", "usr-c"]));
    assert_eq!(s.dashboard_url, "https://dash.example.com");
    let cli = parse(&["fleetd", "--public-url", "https://pub.exe.xyz"]);
    let err = crate::settings(&cli, || Err("no host name".into())).unwrap_err();
    assert_eq!(err, "no host name");
    let cli = parse(&[
        "fleetd",
        "--dashboard-page-events",
        "50",
        "--dashboard-ping",
        "5s",
        "--dashboard-file-max",
        "1MB",
        "--dashboard-dir-max",
        "10",
        "--dashboard-max-text",
        "2KB",
        "--gateway-call-timeout",
        "30s",
        "--gateway-max-result",
        "1KB",
        "--gateway-refresh-every",
        "1h",
        "--gateway-backend-hosts",
        "*.int.exe.xyz, 127.0.0.1,",
        "--fleet-tools-max-rows",
        "50",
    ]);
    let s = crate::settings(&cli, host).unwrap();
    assert_eq!(
        (s.page_events, s.ping, s.file_max.bytes(), s.dir_max, s.max_text.bytes()),
        (50, Duration::from_secs(5), 1 << 20, 10, 2048)
    );
    assert_eq!((s.call_timeout, s.max_result.bytes()), (Duration::from_secs(30), 1024));
    assert_eq!(s.refresh_every, Duration::from_hours(1));
    assert_eq!(s.backend_hosts, ["*.int.exe.xyz", "127.0.0.1"]);
    assert_eq!(s.fleet_tools_max_rows, 50);
    assert_zero_flags_refused();
}

fn assert_zero_flags_refused() {
    use clap::Parser;
    for bad in [
        ["--dashboard-ping", "0s"],
        ["--dashboard-page-events", "0"],
        ["--dashboard-dir-max", "0"],
        ["--dashboard-file-max", "256"],
        ["--gateway-call-timeout", "0s"],
        ["--gateway-refresh-every", "0s"],
        ["--fleet-tools-max-rows", "0"],
    ] {
        assert!(crate::Cli::try_parse_from(["fleetd", bad[0], bad[1]]).is_err(), "{bad:?}");
    }
}

#[test]
fn the_dashboard_text_settings_come_from_flags() {
    use clap::Parser;
    let host = || Ok::<_, String>("https://fleet.exe.xyz".to_owned());
    let settings = |args: &[&str]| {
        let s = crate::settings(&crate::Cli::try_parse_from(args).unwrap(), host).unwrap();
        (s.clamp_lines, s.page_rows, s.json_collapse.bytes())
    };
    assert_eq!(settings(&["fleetd"]), (12, 50, 1024));
    let args = [
        "fleetd",
        "--dashboard-clamp-lines",
        "6",
        "--dashboard-page-rows",
        "20",
        "--dashboard-json-collapse",
        "4KB",
    ];
    assert_eq!(settings(&args), (6, 20, 4096));
    for bad in [
        ["--dashboard-clamp-lines", "2"],
        ["--dashboard-page-rows", "0"],
        ["--dashboard-json-collapse", "1024"],
    ] {
        assert!(crate::Cli::try_parse_from(["fleetd", bad[0], bad[1]]).is_err(), "{bad:?}");
    }
}

#[test]
fn the_operators_are_the_flag_and_the_file_in_the_data_directory() {
    use clap::Parser;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    let cli = |extra: &[&str]| {
        let base = ["fleetd", "--data", data];
        let args: Vec<&str> = base.iter().chain(extra).copied().collect();
        crate::Cli::try_parse_from(args).unwrap()
    };
    let host = || Ok::<_, String>("https://fleet.exe.xyz".to_owned());
    // No file: the flag only.
    let s = crate::settings(&cli(&["--operators", "usr-a"]), host).unwrap();
    assert!(s.operators.contains("usr-a") && !s.operators.read_only("usr-a"));
    std::fs::write(dir.path().join("operators"), "# operators\nusr-b\n\n usr-c \n").unwrap();
    let s = crate::settings(&cli(&[]), host).unwrap();
    assert!(!s.operators.contains("usr-a"), "the flag is not read");
    assert!(s.operators.contains("usr-b") && s.operators.contains("usr-c"));
    let s = crate::settings(&cli(&["--operators", "usr-a"]), host).unwrap();
    for id in ["usr-a", "usr-b", "usr-c"] {
        assert!(s.operators.contains(id) && !s.operators.read_only(id), "{id}");
    }
    // A file fleetd cannot read stops the start.
    std::fs::remove_file(dir.path().join("operators")).unwrap();
    std::fs::create_dir(dir.path().join("operators")).unwrap();
    let err = crate::settings(&cli(&[]), host).unwrap_err();
    assert!(err.starts_with("fleetd: cannot read ") && err.contains("hint: "), "{err}");
}

#[test]
fn an_operator_is_full_or_read_only_and_ro_wins_across_the_two_sources() {
    use clap::Parser;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    let cli = |extra: &[&str]| {
        let base = ["fleetd", "--data", data];
        let args: Vec<&str> = base.iter().chain(extra).copied().collect();
        crate::Cli::try_parse_from(args).unwrap()
    };
    let host = || Ok::<_, String>("https://fleet.exe.xyz".to_owned());
    let file = dir.path().join("operators");
    std::fs::write(&file, "# the operators\n\nusr-b\nusr-c ro\n").unwrap();
    let s = crate::settings(&cli(&["--operators", "usr-a,usr-ro ro"]), host).unwrap();
    for id in ["usr-a", "usr-b"] {
        assert!(s.operators.contains(id) && !s.operators.read_only(id), "{id}");
    }
    for id in ["usr-ro", "usr-c"] {
        assert!(s.operators.contains(id) && s.operators.read_only(id), "{id}");
    }
    // The same id with different roles in the two sources: read-only, in
    // either order.
    for (flag, text) in [("usr-a", "usr-a ro\n"), ("usr-a ro", "usr-a\n")] {
        std::fs::write(&file, text).unwrap();
        let s = crate::settings(&cli(&["--operators", flag]), host).unwrap();
        assert!(s.operators.read_only("usr-a"), "{flag} / {text}");
    }
}

#[test]
fn a_malformed_operator_entry_stops_the_start_with_the_entry_and_a_hint() {
    use clap::Parser;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    let cli = |extra: &[&str]| {
        let base = ["fleetd", "--data", data];
        let args: Vec<&str> = base.iter().chain(extra).copied().collect();
        crate::Cli::try_parse_from(args).unwrap()
    };
    let host = || Ok::<_, String>("https://fleet.exe.xyz".to_owned());
    let err = crate::settings(&cli(&["--operators", "usr-x readonly"]), host).unwrap_err();
    assert!(err.contains("usr-x readonly") && err.contains("--operators"), "{err}");
    assert!(err.starts_with("fleetd: ") && err.contains("\nhint: "), "{err}");
    let err = crate::settings(&cli(&["--operators", "usr-x ro extra"]), host).unwrap_err();
    assert!(err.contains("usr-x ro extra"), "{err}");
    // The same in the file, named by its path.
    std::fs::write(dir.path().join("operators"), "usr-a\nusr-x readonly\n").unwrap();
    let err = crate::settings(&cli(&[]), host).unwrap_err();
    assert!(err.contains("usr-x readonly") && err.contains("operators"), "{err}");
    assert!(err.contains("\nhint: "), "{err}");
    // `fleetd` itself exits 2, as for every bad config.
    let (mut out, mut errs) = (Vec::new(), Vec::new());
    let code = crate::run(
        [
            "fleetd",
            "--data",
            data,
            "--public-url",
            "https://pub.exe.xyz",
            "--dashboard-url",
            "https://dash.example.exe.xyz",
            "--operators",
            "usr-x readonly",
        ],
        &mut out,
        &mut errs,
    );
    assert_eq!(code, exit::USAGE);
    assert!(String::from_utf8(errs).unwrap().contains("usr-x readonly"));
}
