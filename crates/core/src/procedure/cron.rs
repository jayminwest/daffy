//! The form of a `trigger.schedule` cron: 5 fields (minute, hour, day of
//! month, month, day of week), each `*` or a list of numbers and ranges,
//! with an optional `/<step>`. Numbers only: no names, no `@daily`.
//!
//! [`next_fire`] is the cron's next minute in a time zone. As in Vixie
//! cron: when both day fields are restricted (neither starts with `*`) a
//! day matches either; a time that a DST change skips fires at the same
//! offset after the change (jiff's `compatible`), and a repeated one once.

use jiff::civil::{DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Span, ToSpan as _};

use crate::Timestamp;

/// The fields in order: name and the range of their numbers. A day of
/// week of 7 is Sunday, as 0.
const FIELDS: [(&str, u32, u32); 5] = [
    ("minute", 0, 59),
    ("hour", 0, 23),
    ("day of month", 1, 31),
    ("month", 1, 12),
    ("day of week", 0, 7),
];

/// The cron's form, for error texts.
pub const VALID: &str = "5 fields: minute hour day-of-month month day-of-week, each * or numbers, a-b ranges and lists, with an optional /step, for example \"0 3 * * *\" or \"*/15 9-17 * * 1-5\"";

/// The most steps [`Cron::next`] takes before it says the cron never
/// fires (`0 0 31 2 *`): far more than 8 years of a leap-day cron.
const MAX_STEPS: u32 = 100_000;

/// A cron's fields as the numbers each matches (bit `n` for `n`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cron {
    sets: [u64; 5],
    /// Whether the day of month, and the day of week, start with `*`.
    any_day: (bool, bool),
}

impl Cron {
    /// The cron `text`; the error says which field is wrong.
    ///
    /// # Errors
    ///
    /// A text naming the field and its value.
    pub fn parse(text: &str) -> Result<Self, String> {
        let parts: Vec<&str> = text.split_whitespace().collect();
        if parts.len() != FIELDS.len() {
            return Err(format!("{text:?} has {} fields, not 5", parts.len()));
        }
        let mut sets = [0u64; 5];
        for ((part, (name, lo, hi)), set) in parts.iter().zip(FIELDS).zip(&mut sets) {
            for item in part.split(',') {
                match bits(item, lo, hi) {
                    Some(b) => *set |= b,
                    None => {
                        return Err(format!(
                            "the {name} {part:?} is not * or numbers from {lo} to {hi}"
                        ));
                    }
                }
            }
        }
        if sets[4] & (1 << 7) != 0 {
            sets[4] = (sets[4] | 1) & !(1 << 7);
        }
        Ok(Self { sets, any_day: (parts[2].starts_with('*'), parts[4].starts_with('*')) })
    }

    fn has(&self, field: usize, n: i8) -> bool {
        u32::try_from(n).is_ok_and(|n| self.sets[field] & (1 << n) != 0)
    }

    fn day(&self, dt: DateTime) -> bool {
        let dom = self.has(2, dt.day());
        let dow = self.has(4, dt.weekday().to_sunday_zero_offset());
        if self.any_day.0 || self.any_day.1 { dom && dow } else { dom || dow }
    }

    /// The first minute after `after` that the cron matches in `zone`;
    /// `None` when it never does.
    #[must_use]
    pub fn next(&self, zone: &TimeZone, after: Timestamp) -> Option<Timestamp> {
        let t = jiff::Timestamp::from_millisecond(after.as_millis()).ok()?;
        let now = t.to_zoned(zone.clone()).datetime();
        let mut c =
            now.with().second(0).subsec_nanosecond(0).build().ok()?.checked_add(1.minute()).ok()?;
        for _ in 0..MAX_STEPS {
            c = if !self.has(3, c.month()) {
                c.date().first_of_month().checked_add(1.month()).ok()?.to_datetime(Time::midnight())
            } else if !self.day(c) {
                c.date().tomorrow().ok()?.to_datetime(Time::midnight())
            } else if !self.has(1, c.hour()) {
                c.with().minute(0).build().ok()?.checked_add(1.hour()).ok()?
            } else if self.has(0, c.minute()) {
                let at = zone.to_ambiguous_zoned(c).compatible().ok()?.timestamp().as_millisecond();
                if at > after.as_millis() {
                    return Some(Timestamp(at));
                }
                c.checked_add(Span::new().minutes(1)).ok()?
            } else {
                c.checked_add(Span::new().minutes(1)).ok()?
            };
        }
        None
    }
}

/// Whether `cron` has the form; the error says which field is wrong.
///
/// # Errors
///
/// A text naming the field and its value.
pub fn check(cron: &str) -> Result<(), String> {
    Cron::parse(cron).map(drop)
}

/// The next fire of `cron` in the IANA zone `tz` after `after`
/// (`core/procedure.md`, "Triggers"). `None` when it never fires, or
/// when the cron or the zone is not valid (a save refuses both).
#[must_use]
pub fn next_fire(cron: &str, tz: &str, after: Timestamp) -> Option<Timestamp> {
    let zone = TimeZone::get(tz).ok()?;
    Cron::parse(cron).ok()?.next(&zone, after)
}

/// The numbers `item` matches, as bits; `None` when it is not valid.
fn bits(item: &str, lo: u32, hi: u32) -> Option<u64> {
    let (range, step) = match item.split_once('/') {
        Some((r, s)) => (r, Some(s)),
        None => (item, None),
    };
    let step = match step {
        Some(s) => s.parse::<u32>().ok().filter(|s| (1..=hi.max(1)).contains(s))?,
        None => 1,
    };
    let num = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
            .filter(|n| (lo..=hi).contains(n))
    };
    let (a, b) = if range == "*" {
        (lo, hi)
    } else {
        match range.split_once('-') {
            Some((a, b)) => match (num(a), num(b)) {
                (Some(a), Some(b)) if a <= b => (a, b),
                _ => return None,
            },
            // `a/step` runs from `a` to the end of the range.
            None => num(range).map(|a| (a, if step > 1 { hi } else { a }))?,
        }
    };
    Some((a..=b).step_by(step as usize).fold(0, |acc, n| acc | (1 << n)))
}

#[cfg(test)]
#[path = "cron_tests.rs"]
mod tests;
