//! The one time format that the model sees (`core/context.md`, "Time
//! format"): absolute `YYYY-MM-DD HH:MM ±HH:MM` in the definition's
//! `timezone`, relative with the two largest units of `d`, `h`, `m`, and both
//! together as `<absolute> (<relative>)`.

use std::time::Duration;

use crate::Timestamp;

/// An IANA time zone, from the definition's `timezone`.
#[derive(Debug, Clone, PartialEq)]
pub struct Zone(jiff::tz::TimeZone);

/// A `timezone` that the system time zone database does not know.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "unknown time zone {name:?}. Give an IANA zone, for example \"UTC\" or \"America/Los_Angeles\""
)]
pub struct ZoneError {
    /// The rejected name.
    pub name: String,
}

impl Zone {
    /// UTC.
    #[must_use]
    pub fn utc() -> Self {
        Self(jiff::tz::TimeZone::UTC)
    }

    /// The zone named `name`, for example `America/Los_Angeles`.
    ///
    /// # Errors
    ///
    /// [`ZoneError`] when the time zone database has no such zone.
    pub fn named(name: &str) -> Result<Self, ZoneError> {
        jiff::tz::TimeZone::get(name).map(Self).map_err(|_| ZoneError { name: name.to_owned() })
    }

    /// `YYYY-MM-DD HH:MM` as a local time in this zone. A local time that a
    /// DST change skips or repeats resolves as jiff's `compatible`: the later
    /// time in a gap, the earlier time in a fold.
    #[must_use]
    pub fn parse_local(&self, text: &str) -> Option<Timestamp> {
        let dt = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", text).ok()?;
        let zoned = dt.to_zoned(self.0.clone()).ok()?;
        Some(Timestamp(zoned.timestamp().as_millisecond()))
    }

    /// ISO 8601 in this zone: an instant with an offset, a local date-time
    /// (`2026-10-20T14:00`, `2026-10-20 14:00`, seconds optional), or a date
    /// (its start of day). As [`Zone::parse_local`] for a DST gap or fold.
    #[must_use]
    pub fn parse_iso(&self, text: &str) -> Option<Timestamp> {
        let text = text.trim();
        if let Ok(ts) = text.parse::<jiff::Timestamp>() {
            return Some(Timestamp(ts.as_millisecond()));
        }
        let dt = match text.parse::<jiff::civil::DateTime>() {
            Ok(dt) => dt,
            Err(_) => {
                text.parse::<jiff::civil::Date>().ok()?.to_datetime(jiff::civil::Time::midnight())
            }
        };
        let zoned = dt.to_zoned(self.0.clone()).ok()?;
        Some(Timestamp(zoned.timestamp().as_millisecond()))
    }

    /// The local date and time of `anchor`, `days` calendar days later, in
    /// this zone. The local time stays the same across a DST change (a time
    /// that the change skips resolves as in [`Zone::parse_local`]).
    #[must_use]
    pub fn add_days(&self, anchor: Timestamp, days: i64) -> Timestamp {
        let civil = zoned(anchor, self).datetime();
        let moved = civil
            .checked_add(jiff::Span::new().days(days))
            .ok()
            .and_then(|dt| dt.to_zoned(self.0.clone()).ok());
        moved.map_or(anchor, |z| Timestamp(z.timestamp().as_millisecond()))
    }
}

fn zoned(t: Timestamp, zone: &Zone) -> jiff::Zoned {
    let ts =
        jiff::Timestamp::from_millisecond(t.as_millis()).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    ts.to_zoned(zone.0.clone())
}

/// `t` as `YYYY-MM-DD HH:MM ±HH:MM` in `zone`.
#[must_use]
pub fn absolute(t: Timestamp, zone: &Zone) -> String {
    zoned(t, zone).strftime("%Y-%m-%d %H:%M %:z").to_string()
}

/// `t` as RFC 3339 in UTC: `2026-10-27T17:42:08Z` (a procedure run's
/// `input.trigger.at`).
#[must_use]
pub fn rfc3339(t: Timestamp) -> String {
    jiff::Timestamp::from_millisecond(t.as_millis())
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_string()
}

/// `t` with its weekday, seconds and zone, as the dashboard's header
/// shows it: `Tue 27 Oct 2026 17:42:08 UTC`.
#[must_use]
pub fn long(t: Timestamp, zone: &Zone) -> String {
    zoned(t, zone).strftime("%a %-d %b %Y %H:%M:%S %Z").to_string()
}

/// The local time of day of `t` in `zone`: `14:02`.
#[must_use]
pub fn clock(t: Timestamp, zone: &Zone) -> String {
    zoned(t, zone).strftime("%H:%M").to_string()
}

/// The local time of day of `t` in `zone`, with seconds: `14:02:07`.
#[must_use]
pub fn clock_secs(t: Timestamp, zone: &Zone) -> String {
    zoned(t, zone).strftime("%H:%M:%S").to_string()
}

/// The local date of `t` in `zone`, with its weekday: `2026-11-04 Wed`.
#[must_use]
pub fn day(t: Timestamp, zone: &Zone) -> String {
    zoned(t, zone).strftime("%Y-%m-%d %a").to_string()
}

/// The weekday of `t` in `zone`: `Sat`.
#[must_use]
pub fn weekday(t: Timestamp, zone: &Zone) -> String {
    zoned(t, zone).strftime("%a").to_string()
}

/// A duration with the two largest units of `d`, `h`, `m`: `1h 2m`, `<1m`.
#[must_use]
pub fn duration(d: Duration) -> String {
    span(d)
}

/// `t` relative to `reference`: `2h 10m ago`, `in 5m`, `<1m ago`.
#[must_use]
pub fn relative(t: Timestamp, reference: Timestamp) -> String {
    if t > reference {
        format!("in {}", span(t.saturating_since(reference)))
    } else {
        format!("{} ago", span(reference.saturating_since(t)))
    }
}

/// `<absolute> (<relative>)`.
#[must_use]
pub fn both(t: Timestamp, reference: Timestamp, zone: &Zone) -> String {
    format!("{} ({})", absolute(t, zone), relative(t, reference))
}

/// A duration with the two largest units from `d`, `h`, `m`, for example
/// `2h 10m`; a zero second unit is left out. Under one minute: `<1m`.
#[must_use]
pub fn span(d: Duration) -> String {
    let minutes = d.as_secs() / 60;
    let (days, hours, mins) = (minutes / 1_440, minutes / 60 % 24, minutes % 60);
    let units = [(days, "d"), (hours, "h"), (mins, "m")];
    let Some(first) = units.iter().position(|(n, _)| *n > 0) else { return "<1m".into() };
    units[first..]
        .iter()
        .take(2)
        .filter(|(n, _)| *n > 0)
        .map(|(n, u)| format!("{n}{u}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeClock;

    const MIN: i64 = 60_000;

    fn at(minutes: i64) -> Timestamp {
        Timestamp(FakeClock::START.as_millis() + minutes * MIN)
    }

    #[test]
    fn absolute_uses_the_zone_and_its_offset() {
        assert_eq!(absolute(FakeClock::START, &Zone::utc()), "2026-01-01 00:00 +00:00");
        let la = Zone::named("America/Los_Angeles").unwrap();
        assert_eq!(absolute(FakeClock::START, &la), "2025-12-31 16:00 -08:00");
        // Summer time in Los Angeles: 2026-07-01 12:00 UTC.
        assert_eq!(absolute(Timestamp(1_782_907_200_000), &la), "2026-07-01 05:00 -07:00");
        assert_eq!(long(FakeClock::START, &Zone::utc()), "Thu 1 Jan 2026 00:00:00 UTC");
        assert_eq!(long(Timestamp(1_782_907_200_000), &la), "Wed 1 Jul 2026 05:00:00 PDT");
    }

    #[test]
    fn local_times_parse_and_days_keep_the_local_time_across_dst() {
        let la = Zone::named("America/Los_Angeles").unwrap();
        let before = la.parse_local("2026-10-31 02:00").unwrap();
        assert_eq!(absolute(before, &la), "2026-10-31 02:00 -07:00");
        assert_eq!(absolute(la.add_days(before, 1), &la), "2026-11-01 02:00 -08:00");
        assert_eq!(absolute(la.add_days(before, 2), &la), "2026-11-02 02:00 -08:00");
        assert_eq!(weekday(before, &la), "Sat");
        assert!(la.parse_local("2026-10-31T02:00").is_none());
        assert_eq!(duration(Duration::from_mins(62)), "1h 2m");
    }

    #[test]
    fn an_unknown_zone_names_the_fix() {
        let err = Zone::named("Mars/Olympus").unwrap_err();
        assert!(err.to_string().contains("Give an IANA zone"), "{err}");
    }

    #[test]
    fn relative_gives_the_two_largest_units() {
        let r = at(0);
        assert_eq!(relative(at(0), r), "<1m ago");
        assert_eq!(relative(at(-5), r), "5m ago");
        assert_eq!(relative(at(-130), r), "2h 10m ago");
        assert_eq!(relative(at(-120), r), "2h ago");
        assert_eq!(relative(at(-(3 * 1_440 + 4 * 60 + 7)), r), "3d 4h ago");
        assert_eq!(relative(at(-(1_440 + 5)), r), "1d ago");
        assert_eq!(relative(at(5), r), "in 5m");
        assert_eq!(both(at(-120), r, &Zone::utc()), "2025-12-31 22:00 +00:00 (2h ago)");
    }
}
