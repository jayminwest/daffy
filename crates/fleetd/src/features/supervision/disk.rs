//! `disk_low` on the fleet VM (`fleetd/supervision.md`, "Alerts to the
//! operator"): once a minute, the free space of fleetd's data filesystem
//! against `--disk-alert` ([`crate::Settings::disk_alert`]); under it, one
//! fleet alert per hour, counted from the last row, so a restart does not
//! raise it again early.

use daffy_core::log::payloads::AlertRaised;
use daffy_core::log::{ALERT_EVERY, CHECK_EVERY, DiskSpace};

use crate::Fleet;

pub(super) async fn run(fleet: Fleet) {
    loop {
        tokio::time::sleep(CHECK_EVERY).await;
        let data = fleet.data().to_owned();
        if let Ok(Ok(space)) = tokio::task::spawn_blocking(move || DiskSpace::of(&data)).await {
            check(&fleet, space).await;
        }
    }
}

/// One measure: `disk_low` on the fleet if `space` is under
/// `--disk-alert` and none was raised in the last hour.
async fn check(fleet: &Fleet, space: DiskSpace) {
    let limit = fleet.settings().disk_alert;
    if !space.is_under(limit) {
        return;
    }
    let alert = AlertRaised::disk_low(fleet.data(), space.free_percent(), limit);
    super::raise_every(fleet, None, alert.code.as_str(), alert.text, ALERT_EVERY).await;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use daffy_core::fleet::Alert;
    use daffy_core::{FakeClock, Seq};

    use super::*;
    use crate::features::FEATURES;
    use crate::tests::options;

    /// Given free space under 10% on the fleet VM, then one fleet
    /// `disk_low` per hour; enough space raises nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn low_space_raises_one_fleet_disk_low_per_hour() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let fleetd = crate::start(options(dir.path(), &clock, FEATURES)).await.unwrap();
        let fleet = fleetd.fleet();
        let lows = || {
            let events = fleet.write(|db| db.events(Seq(0), 1000)).unwrap();
            events
                .into_iter()
                .filter_map(|e| Some((e.agent.clone(), e.payload::<Alert>().ok()??)))
                .filter(|(_, a)| a.code == "disk_low")
                .collect::<Vec<_>>()
        };
        check(fleet, DiskSpace { free: 50, total: 100 }).await;
        assert_eq!(lows().len(), 0);
        let low = DiskSpace { free: 5, total: 100 };
        check(fleet, low).await;
        check(fleet, low).await;
        clock.advance(Duration::from_mins(59));
        check(fleet, low).await;
        let found = lows();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, None);
        assert!(found[0].1.text.ends_with("has 5% free. The limit is 10%."), "{}", found[0].1.text);
        clock.advance(Duration::from_mins(2));
        check(fleet, low).await;
        assert_eq!(lows().len(), 2);
        fleetd.stop().await;
    }

    /// Given `--disk-alert 20%`, then 15% free raises `disk_low` with that
    /// limit and 25% free does not.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_limit_is_the_disk_alert_setting() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let mut o = options(dir.path(), &clock, FEATURES);
        o.settings.disk_alert = daffy_core::units::Percent(20);
        let fleetd = crate::start(o).await.unwrap();
        let fleet = fleetd.fleet();
        let lows = || {
            let events = fleet.write(|db| db.events(Seq(0), 1000)).unwrap();
            let all = events.into_iter().filter_map(|e| e.payload::<Alert>().ok()?);
            all.filter(|a| a.code == "disk_low").collect::<Vec<_>>()
        };
        check(fleet, DiskSpace { free: 25, total: 100 }).await;
        assert_eq!(lows().len(), 0);
        check(fleet, DiskSpace { free: 15, total: 100 }).await;
        let found = lows();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].text.ends_with("has 15% free. The limit is 20%."), "{}", found[0].text);
        fleetd.stop().await;
    }
}
