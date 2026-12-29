//! `exe_proc_down` (`fleetd/procedures.md`, "Failures"): a few failed
//! calls in a row raise one alert, a sweep's `ls` is tried again before a
//! failure counts, and the first answer after the outage acks the alert.
//! Through the real start, with a fake `daffy-exe-proc`.

use std::time::Duration;

use daffy_core::Seq;
use daffy_core::fleet::Alert;
use daffy_core::fleet::supervision::acks;

use super::procedure_vms::World;
use crate::features::procedure_vms::EXE_PROC_DOWN;

/// The `exe_proc_down` alert rows: each seq, and who acked it if anyone.
fn downs(w: &World) -> Vec<(u64, Option<String>)> {
    let db = w.fleetd.fleet().reader().unwrap();
    let acked = acks::acks(db.db(), Seq(0)).unwrap();
    let mut rows: Vec<(u64, Option<String>)> = db
        .events(Seq(0), 1000)
        .unwrap()
        .into_iter()
        .filter_map(|e| {
            let alert = e.payload::<Alert>().unwrap()?;
            if alert.code != EXE_PROC_DOWN {
                return None;
            }
            Some((e.seq.get(), acked.get(&e.seq).map(|a| a.by.clone())))
        })
        .collect();
    rows.sort_unstable();
    rows
}

/// The `ls --json` lines the fake answered.
fn ls_answers(w: &World) -> usize {
    w.exe.seen().iter().filter(|c| c.as_str() == "ls --json").count()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_failed_probes_then_a_good_one_raise_no_alert() {
    let w = World::new(|_| {}).await;
    // The next two calls fail: a sweep's `ls` and its first retry.
    *w.exe.fail_next.lock().unwrap() = 2;
    assert!(w.vms().sweep().await.is_ok(), "the third try answers");
    assert_eq!(ls_answers(&w), 2, "the start's `ls` and the one that answered");
    assert!(downs(&w).is_empty(), "two failures are no outage");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sustained_failures_raise_one_alert() {
    let w = World::new(|_| {}).await;
    // The start sweep's first answer is handled: this test's failures are
    // the ones that count.
    tokio::time::sleep(Duration::from_millis(100)).await;
    *w.exe.down.lock().unwrap() = true;
    // Each create is two failed calls: its `new`, then the `rm` of its pass.
    for run in [w.run(), w.run()] {
        assert_eq!(w.vms().create(run, 1).await.unwrap_err().code, "vm_failed");
    }
    let rows = downs(&w);
    assert_eq!(rows.len(), 1, "the third failed call raises it, once");
    assert!(rows[0].1.is_none(), "no ack while it is down");
    assert_eq!(w.vms().sweep().await.unwrap_err().code, EXE_PROC_DOWN);
    assert_eq!(downs(&w).len(), 1, "another sweep adds no alert");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_good_answer_acks_the_alert_and_a_later_outage_raises_a_new_one() {
    let w = World::new(|_| {}).await;
    // As above: the start sweep's first answer, which acks nothing.
    tokio::time::sleep(Duration::from_millis(100)).await;
    *w.exe.down.lock().unwrap() = true;
    for run in [w.run(), w.run()] {
        assert!(w.vms().create(run, 1).await.is_err());
    }
    assert_eq!(downs(&w).len(), 1);
    *w.exe.down.lock().unwrap() = false;
    assert!(w.vms().sweep().await.is_ok());
    let acked = downs(&w);
    assert_eq!(acked.len(), 1);
    assert_eq!(acked[0].1.as_deref(), Some("fleetd"), "the first answer acks it");
    // A new outage, past `alert_quiet`: a fresh alert, open.
    w.clock.advance(Duration::from_mins(11));
    *w.exe.down.lock().unwrap() = true;
    for run in [w.run(), w.run()] {
        assert!(w.vms().create(run, 1).await.is_err());
    }
    let rows = downs(&w);
    assert_eq!(rows.len(), 2, "a new row, not the acked one");
    assert_eq!(rows[0], acked[0], "the first stays acked");
    assert!(rows[1].1.is_none(), "the new one is open");
    w.fleetd.stop().await;
}
