//! `pm-quiz-plant` and `pm-quiz` (`spec/agents/pm.md`, "Tests"; M6
//! done-when 5): the M2 quiz on a live agent. The plant sends each day's
//! facts of [`FACTS`] on days 1-7; the quiz, on day 30 or later, asks one
//! question per fact and wants at least 18 right. Both go through `daffy
//! send` (source `cli`); the agent's answer is its next `send` to `cli`.
//! The log is the record: the facts planted are its `cli` items.

use std::collections::BTreeMap;
use std::time::Duration;

use super::facts::{FACTS, day};
use super::parse::{Event, clip};
use super::pm::{last, log, now_ms, reach};
use super::remote::quote;
use super::{Check, Ctx, Fail};

const DAY_MS: i64 = 86_400_000;
/// The first day the quiz runs on; day 1 is the first plant.
pub const QUIZ_DAY: i64 = 30;
/// The right answers the quiz wants.
pub const PASS: usize = 18;
/// How long after one day's plant the next day's may start: a plant run
/// twice on one day plants nothing the second time.
pub const NEXT_DAY_MS: i64 = 16 * 3_600_000;
const EVERY: Duration = Duration::from_secs(3);

/// The words that start fact `n`'s plant message (1-20).
fn tag(n: usize) -> String {
    format!("vm-live pm-quiz fact {n}/{}:", FACTS.len())
}

/// The plant message of fact `n`.
pub fn plant_text(n: usize) -> String {
    format!(
        "{} {} This is a memory test from the operator: keep this fact. In a few weeks I will ask you about it.",
        tag(n),
        FACTS[n - 1].text
    )
}

/// The quiz question of fact `n`.
pub fn question_text(n: usize) -> String {
    format!(
        "vm-live pm-quiz question {n}/{}: {} Answer from memory, in one line.",
        FACTS.len(),
        FACTS[n - 1].question
    )
}

/// When each fact went in (fact number to the item's `ts`), from the
/// `cli` items in `events`.
pub fn planted(events: &[Event]) -> BTreeMap<usize, i64> {
    let mut out = BTreeMap::new();
    let cli = events.iter().filter(|e| e.kind == "inbox_received" && e.payload["source"] == "cli");
    for e in cli {
        let body = e.payload["body"].as_str().unwrap_or("");
        if let Some(n) = (1..=FACTS.len()).find(|n| body.starts_with(&tag(*n))) {
            out.entry(n).or_insert(e.ts);
        }
    }
    out
}

/// What today's plant does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Send these facts of day `day`.
    Plant { day: usize, facts: Vec<usize> },
    /// Day `day` waits: the plant before it went in `ago` ms ago.
    Wait { day: usize, ago: i64 },
    /// Every fact is in.
    Done,
}

/// The first day with a fact not planted, and its facts not planted. A
/// day not begun waits until [`NEXT_DAY_MS`] after the last plant.
pub fn plan(planted: &BTreeMap<usize, i64>, now: i64) -> Plan {
    let missing: Vec<usize> = (1..=FACTS.len()).filter(|n| !planted.contains_key(n)).collect();
    let Some(&first) = missing.first() else { return Plan::Done };
    let d = day(first);
    let begun = planted.keys().any(|n| day(*n) == d);
    match planted.values().max() {
        Some(&at) if !begun && now - at < NEXT_DAY_MS => Plan::Wait { day: d, ago: now - at },
        _ => Plan::Plant { day: d, facts: missing.into_iter().filter(|n| day(*n) == d).collect() },
    }
}

/// The quiz clock's day at `now`: day 1 is the date of the first plant.
pub fn quiz_day(planted: &BTreeMap<usize, i64>, now: i64) -> Option<i64> {
    planted.values().min().map(|first| (now - first) / DAY_MS + 1)
}

/// The text of the first ok `send` to `to` in `events`.
pub fn reply_to(events: &[Event], to: &str) -> Option<String> {
    let done = |s: &Event| {
        let id = s.step_id.unwrap_or(s.seq);
        events.iter().any(|e| {
            e.kind == "step_completed" && e.step_id == Some(id) && e.payload["outcome"] == "ok"
        })
    };
    events
        .iter()
        .filter(|e| {
            e.kind == "step_started"
                && e.payload["kind"]["name"] == "send"
                && e.payload["input"]["to"] == to
        })
        .find(|s| done(s))
        .and_then(|s| s.payload["input"]["text"].as_str().map(str::to_owned))
}

/// Whether `reply` holds `answer`, ignoring case, spaces and punctuation.
pub fn holds(reply: &str, answer: &str) -> bool {
    let plain = |s: &str| -> String {
        s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
    };
    plain(reply).contains(&plain(answer))
}

fn list<T: ToString>(items: &[T]) -> String {
    items.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

pub fn plant(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let now = now_ms(c, pm)?;
    let have = planted(&log(c, pm, 0, "inbox_received")?);
    match plan(&have, now) {
        Plan::Done => Err(Fail::skip(format!(
            "all {} facts are planted; today is day {} of the quiz clock",
            FACTS.len(),
            quiz_day(&have, now).unwrap_or(0)
        ))
        .hint(format!("run pm-quiz --write on day {QUIZ_DAY} or later"))),
        Plan::Wait { day, ago } => Err(Fail::skip(format!(
            "the last plant went in {} h ago; day {day}'s facts wait for the next day",
            ago / 3_600_000
        ))
        .hint("run pm-quiz-plant --write once on each of days 1-7")),
        Plan::Plant { day, facts } => {
            let mut seqs = Vec::new();
            for n in &facts {
                let sent = c.daffy(pm, &format!("send {}", quote(&plant_text(*n))))?;
                let seq = sent["seq"].as_u64().ok_or_else(|| {
                    Fail::new(format!("{pm}: daffy send of fact {n} answered no seq"))
                })?;
                seqs.push(seq);
            }
            Ok(format!(
                "{pm}: day {day}: facts {} planted as cli items {}",
                list(&facts),
                list(&seqs)
            ))
        }
    }
}

pub fn quiz(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let now = now_ms(c, pm)?;
    let have = planted(&log(c, pm, 0, "inbox_received")?);
    let missing: Vec<usize> = (1..=FACTS.len()).filter(|n| !have.contains_key(n)).collect();
    if !missing.is_empty() {
        return Err(Fail::new(format!("{pm}: facts {} were never planted", list(&missing))).hint(
            "run pm-quiz-plant --write once on each of days 1-7, then pm-quiz on day 30 or later",
        ));
    }
    let today = quiz_day(&have, now).unwrap_or(0);
    if today < QUIZ_DAY {
        return Err(Fail::skip(format!(
            "day {today} of the quiz clock (day 1 is the first plant): the quiz runs on day {QUIZ_DAY} or later"
        )));
    }
    let mut missed = Vec::new();
    for (i, f) in FACTS.iter().enumerate() {
        let n = i + 1;
        let since = last(c, pm)?;
        c.daffy(pm, &format!("send {}", quote(&question_text(n))))?;
        let reply = c
            .poll(EVERY, || {
                Ok(reply_to(&log(c, pm, since, "step_started,step_completed")?, "cli"))
            })?
            .ok_or_else(|| {
                Fail::new(format!(
                    "{pm}: no reply to question {n} within {}s",
                    c.opts.wait.as_secs()
                ))
                .hint(format!("ssh {pm}.exe.xyz daffy log --since {since}"))
            })?;
        if !holds(&reply, f.answer) {
            missed.push(format!("{n} (wanted {}, got '{}')", f.answer, clip(&reply, 80)));
        }
    }
    let right = FACTS.len() - missed.len();
    let missed =
        if missed.is_empty() { String::new() } else { format!("; missed {}", missed.join(", ")) };
    let detail = format!("{pm}: {right}/{} right on day {today}{missed}", FACTS.len());
    if right >= PASS {
        Ok(detail)
    } else {
        Err(Fail::new(detail).hint(format!(
            "{PASS} of {} wanted: check how {pm} keeps facts (## Notes, the archive, search)",
            FACTS.len()
        )))
    }
}
