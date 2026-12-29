//! `daffy fleet` against a real fleetd (`fleetd/supervision.md`,
//! "Commands"), started in-process on a temp data directory.

use super::def::{Fleet, PM};
use super::{json, path};
use crate::output::exit;

fn with_pm() -> Fleet {
    let f = Fleet::start();
    let r = f.daffy(&["def", "add", "pm", path(&f.file("pm.toml", PM))]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    f
}

#[test]
fn hold_kill_and_their_undo_show_in_status_and_log() {
    let f = with_pm();
    let r = f.daffy(&["fleet", "status"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(r.out.starts_with("kill switch off  fleet budget off  alert lag 0\npm  "), "{}", r.out);

    let r = f.daffy(&["fleet", "hold", "pm", "--reason", "looks stuck"]);
    assert_eq!((r.code, r.out.as_str(), r.err.as_str()), (exit::OK, "", ""));
    let r = f.daffy(&["fleet", "hold", "pm", "--reason", "again"]);
    assert_eq!(r.err, "pm was already held\n");
    let r = f.daffy(&["fleet", "status", "pm"]);
    assert!(r.out.starts_with("pm  held\nheld: looks stuck\n"), "{}", r.out);
    let doc = json(&f.daffy(&["--json", "fleet", "status", "pm"]));
    assert_eq!(
        (doc["command"].as_str(), doc["status"].as_str()),
        (Some("fleet status"), Some("held"))
    );

    let r = f.daffy(&["fleet", "kill"]);
    assert_eq!(r.code, exit::USAGE, "a reason is required");
    assert_eq!(f.daffy(&["fleet", "kill", "--reason", "runaway"]).code, exit::OK);
    let r = f.daffy(&["fleet", "status"]);
    assert!(r.out.starts_with("kill switch on "), "{}", r.out);
    assert_eq!(f.daffy(&["fleet", "unkill"]).code, exit::OK);
    assert_eq!(f.daffy(&["fleet", "release", "pm"]).code, exit::OK);
    let r = f.daffy(&["fleet", "release", "pm"]);
    assert_eq!(r.err, "pm was not held\n");

    let doc = json(&f.daffy(&["--json", "fleet", "log", "--agent", "pm"]));
    let kinds: Vec<&str> =
        doc["events"].as_array().unwrap().iter().filter_map(|e| e["kind"].as_str()).collect();
    assert!(kinds.contains(&"agent_held") && kinds.contains(&"agent_released"), "{kinds:?}");
}

#[test]
fn fleet_log_text_is_the_dashboards_line_after_a_date_line() {
    let f = with_pm();
    assert_eq!(f.daffy(&["fleet", "kill", "--reason", "runaway"]).code, exit::OK);
    assert_eq!(f.daffy(&["fleet", "hold", "pm", "--reason", "looks stuck"]).code, exit::OK);
    let r = f.daffy(&["fleet", "log"]);
    let lines: Vec<&str> = r.out.lines().collect();
    assert_eq!(lines[0], "-- 2026-01-01 Thu --", "{}", r.out);
    let line = |kind: &str| *lines.iter().find(|l| l.contains(&format!(" {kind} "))).unwrap();
    let kill = line("kill_switch_set");
    assert!(kill.starts_with("00:00:00  "), "{kill}");
    assert!(kill.ends_with(" kill_switch_set       operator               runaway"), "{kill}");
    let held = line("agent_held");
    assert!(held.ends_with(" operator               pm looks stuck"), "{held}");
}

#[test]
fn budget_alerts_and_bad_arguments() {
    let f = with_pm();
    let r = f.daffy(&["fleet", "budget", "12.50"]);
    assert_eq!(r.out, "fleet budget off -> $12.50\n", "{}", r.err);
    let r = f.daffy(&["fleet", "budget", "--off"]);
    assert_eq!(r.out, "fleet budget $12.50 -> off\n");
    assert_eq!(f.daffy(&["fleet", "budget"]).code, exit::USAGE);
    assert_eq!(f.daffy(&["fleet", "budget", "ten"]).code, exit::INVALID);

    let r = f.daffy(&["fleet", "alerts"]);
    assert_eq!(r.out, "no alerts in the last 24h.\n", "{}", r.err);
    let r = f.daffy(&["fleet", "alerts", "--since", "soon"]);
    assert_eq!(r.code, exit::USAGE, "{}", r.err);
    let r = f.daffy(&["fleet", "hold", "nobody", "--reason", "x"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    let r = f.daffy(&["fleet", "status", "nobody"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
}

#[test]
fn stop_without_exe_api_still_holds_and_start_keeps_it_stopped() {
    let f = with_pm();
    // The test fleetd's daffy-exe-api is a closed port.
    let r = f.daffy(&["fleet", "stop", "pm"]);
    assert_eq!(r.code, exit::USAGE, "a reason is required");
    let r = f.daffy(&["fleet", "stop", "pm", "--reason", "wedged"]);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.contains("pm is held, but fleetd cannot stop its agentd"), "{}", r.err);
    let r = f.daffy(&["fleet", "status", "pm"]);
    assert!(r.out.starts_with("pm  stopped\nstopped: wedged\nheld: wedged\n"), "{}", r.out);
    let r = f.daffy(&["fleet", "start", "pm"]);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.contains("pm stays stopped"), "{}", r.err);
    let doc = json(&f.daffy(&["--json", "fleet", "status", "pm"]));
    assert_eq!(doc["status"], "stopped");
    let r = f.daffy(&["fleet", "start", "nobody"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
}

#[test]
fn ack_closes_an_alert() {
    let f = with_pm();
    let raise = |db: &mut _| {
        daffy_core::fleet::supervision::alerts::raise(db, Some("pm"), "budget", "over")
    };
    let seq = f.fleet().write(raise).unwrap().get().to_string();
    let r = f.daffy(&["fleet", "alerts", "--open"]);
    assert!(r.out.starts_with(&format!("{seq}  ")), "{}", r.out);
    // The delivery (notify is a closed port here) is between code and state.
    assert!(r.out.contains("  pm  budget  ") && r.out.contains("  open  over"), "{}", r.out);
    let r = f.daffy(&["fleet", "ack", &seq, "--note", "known"]);
    assert_eq!((r.code, r.out.as_str(), r.err.as_str()), (exit::OK, "", ""));
    let r = f.daffy(&["fleet", "ack", &seq]);
    assert_eq!(r.err, "the alerts were already acknowledged\n");
    assert_eq!(f.daffy(&["fleet", "alerts", "--open"]).out, "no open alerts.\n");
    let r = f.daffy(&["fleet", "alerts"]);
    assert!(r.out.contains("  acked  over"), "{}", r.out);
    assert_eq!(f.daffy(&["fleet", "ack"]).code, exit::USAGE);
    assert_eq!(f.daffy(&["fleet", "ack", "1"]).code, exit::NOT_FOUND, "seq 1 is no alert");
}

// fleetd/supervision.md, "Commands (CLI on the fleet VM)": the operator's
// command to an agent or a subagent path (daffy-acac).
#[test]
fn fleet_pause_takes_an_agent_or_a_subagent_path() {
    let f = with_pm();
    let r = f.daffy(&["fleet", "pause", "pm", "--reason", "review"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert!(r.out.starts_with("pause queued for pm as command "), "{}", r.out);
    let doc = json(&f.daffy(&["--json", "fleet", "compact", "pm"]));
    assert_eq!(doc["command"], "fleet compact");
    assert_eq!(doc["op"], "compact");
    // pm's replica starts no subagent.
    let r = f.daffy(&["fleet", "pause", "pm/verifier"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
    assert!(r.err.contains("pm has no subagent verifier"), "{}", r.err);
    let r = f.daffy(&["fleet", "resume", "pm/sub-3"]);
    assert_eq!(r.code, exit::INVALID, "{}", r.err);
    let r = f.daffy(&["fleet", "pause", "nobody/verifier"]);
    assert_eq!(r.code, exit::NOT_FOUND, "{}", r.err);
}

/// `daffy fleet status` shows the alert pusher's lag: the `alert` rows past
/// `alert_cursor` (daffy-21a89e).
#[test]
fn fleet_status_shows_the_alert_cursor_lag() {
    let f = with_pm();
    let seq = f
        .fleet()
        .write(|db| daffy_core::fleet::supervision::alerts::raise(db, Some("pm"), "budget", "over"))
        .unwrap();
    assert!(seq.get() > 0);
    // This fleetd's notify is a closed port: the push fails and the cursor
    // stays before the row, so the lag is one.
    let doc = json(&f.daffy(&["--json", "fleet", "status"]));
    assert_eq!(doc["alert_cursor"]["lag"], 1, "{doc}");
    assert!(doc["alert_cursor"]["seq"].is_u64(), "{doc}");
    let r = f.daffy(&["fleet", "status"]);
    assert!(r.out.starts_with("kill switch off  fleet budget off  alert lag 1\n"), "{}", r.out);
}
