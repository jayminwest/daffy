//! The timer tools (`core/tools.md`): their two spec tests and their texts.

use std::sync::Mutex;

use serde_json::Value;

use super::*;
use crate::inbox::{Book, TimerBook, add_tools, timers};
use crate::timefmt::{Zone, absolute};
use crate::tools::{Output, PlainFiles, Registry, StepCtx, ToolError};

/// The tools over a shared store, as agentd wires them.
struct Tools {
    fx: Fx,
    store: Arc<Mutex<Store>>,
    registry: Registry,
    zone: Zone,
}

impl Tools {
    fn new(zone: &str) -> Self {
        let mut fx = Fx::with(&format!("timezone = \"{zone}\""));
        let path = fx.store.path().to_owned();
        let store = Store::open(&path, fx.clock.clone()).unwrap();
        // The fixture's own store stays open for reads only.
        let store = Arc::new(Mutex::new(store));
        let zone = Zone::named(zone).unwrap();
        let book: Arc<dyn TimerBook> = Arc::new(Book::new(store.clone(), zone.clone()));
        let mut registry = Registry::empty();
        add_tools(&mut registry, &book).unwrap();
        fx.store.open_projections().unwrap();
        Self { fx, store, registry, zone }
    }

    fn step(&self) -> Seq {
        let started = StepStarted {
            kind: StepKind::Model,
            input: json!({}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let mut store = self.store.lock().unwrap();
        store.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap()
    }

    fn call(&self, name: &str, input: &Value) -> Result<Output, ToolError> {
        let step_id = self.step();
        self.call_in(step_id, name, input)
    }

    fn call_in(&self, step_id: Seq, name: &str, input: &Value) -> Result<Output, ToolError> {
        self.registry.validate(name, input).map_err(ToolError)?;
        let ctx = StepCtx {
            step_id,
            attempt: 1,
            workdir: self.fx.dir.path(),
            clock: self.fx.clock.as_ref(),
            files: &PlainFiles,
        };
        self.registry.get(name).unwrap().run(input, &ctx)
    }

    fn fire_due(&self) -> Vec<Seq> {
        let mut store = self.store.lock().unwrap();
        let now = self.fx.now();
        self.fx.inbox.fire_due(&mut store, &self.fx.def, &self.fx.hooks, now).unwrap()
    }

    fn sent(&self, item: Seq) -> String {
        let store = self.store.lock().unwrap();
        let EventKind::InboxReceived(item) = store.read(item..=item).unwrap().pop().unwrap().kind
        else {
            unreachable!("an item")
        };
        absolute(item.sent_at, &self.zone)
    }
}

#[test]
fn given_set_timer_repeat_1d_at_0200_in_a_zone_with_dst_then_it_fires_at_0200_local_on_both_sides()
{
    let t = Tools::new("America/Los_Angeles");
    t.fx.clock
        .set(Zone::named("America/Los_Angeles").unwrap().parse_local("2026-10-30 12:00").unwrap());
    let out = t
        .call("set_timer", &json!({"at": "2026-10-31 02:00", "repeat": "1d", "reason": "nightly"}))
        .unwrap();
    assert!(out.text.ends_with("fires 2026-10-31 02:00 -07:00 (in 14h)"), "{}", out.text);
    let mut fired = Vec::new();
    for _ in 0..3 {
        let next = timers(&t.store.lock().unwrap()).unwrap()[0].fire_at;
        t.fx.clock.set(next);
        let items = t.fire_due();
        assert_eq!(items.len(), 1);
        fired.push(t.sent(items[0]));
    }
    assert_eq!(
        fired,
        ["2026-10-31 02:00 -07:00", "2026-11-01 02:00 -08:00", "2026-11-02 02:00 -08:00"]
    );
}

#[test]
fn given_cancel_timer_on_a_fired_timer_then_the_outcome_is_ok_with_already_fired() {
    let t = Tools::new("UTC");
    let out = t.call("set_timer", &json!({"in": "5m", "reason": "r"})).unwrap();
    assert_eq!(out.text, "timer 2 fires 2026-01-01 00:05 +00:00 (in 5m)");
    t.fx.advance(Duration::from_mins(5));
    assert_eq!(t.fire_due().len(), 1);
    let out = t.call("cancel_timer", &json!({"timer": 2, "reason": "done"})).unwrap();
    assert_eq!(out.text, "timer 2 is already fired");
}

#[test]
fn set_timer_reruns_to_the_same_timer_and_refuses_bad_times() {
    let t = Tools::new("UTC");
    let step = t.step();
    let input = json!({"in": "2h", "reason": "r"});
    let first = t.call_in(step, "set_timer", &input).unwrap();
    t.fx.advance(Duration::from_mins(1));
    assert_eq!(
        t.call_in(step, "set_timer", &input).unwrap().text,
        first.text.replace("in 2h", "in 1h 59m")
    );
    let err = |input: Value| t.call("set_timer", &input).unwrap_err().0;
    assert_eq!(
        err(json!({"at": "2025-12-31T23:00:00Z", "reason": "r"})),
        "2025-12-31 23:00 +00:00 (1h 1m ago) is in the past. Now is 2026-01-01 00:01 +00:00 (<1m ago)."
    );
    assert!(err(json!({"at": "tomorrow", "reason": "r"})).contains("is not RFC 3339"));
    assert_eq!(err(json!({"reason": "r"})), "give exactly one of at or in");
    assert_eq!(
        err(json!({"at": "2026-02-01 00:00", "in": "1h", "reason": "r"})),
        "give exactly one of at or in"
    );
    assert!(err(json!({"in": "1h", "repeat": "0s", "reason": "r"})).contains("longer than 0s"));
    assert!(err(json!({"in": "soon", "reason": "r"})).contains("duration"));
}

#[test]
fn list_timers_shows_the_timers_block_and_cancel_timer_names_unknown_ids() {
    let t = Tools::new("UTC");
    assert_eq!(t.call("list_timers", &json!({})).unwrap().text, "no pending timers");
    t.call("set_timer", &json!({"at": "2026-01-02 09:00", "reason": "a & b"})).unwrap();
    assert_eq!(
        t.call("list_timers", &json!({})).unwrap().text,
        "<timers>\n<timer id=\"3\" fires=\"2026-01-02 09:00 +00:00 (in 1d 9h)\">a &amp; b</timer>\n</timers>\n"
    );
    let err = t.call("cancel_timer", &json!({"timer": 9, "reason": "x"})).unwrap_err().0;
    assert_eq!(err, "timer 9 does not exist. Pending timers: 3");
    assert_eq!(
        t.call("cancel_timer", &json!({"timer": 3, "reason": "x"})).unwrap().text,
        "cancelled timer 3"
    );
    assert_eq!(t.registry.names(), ["cancel_timer", "list_timers", "set_timer"]);
    for name in t.registry.names() {
        assert_eq!(t.registry.def(name).unwrap().policy, EffectPolicy::Rerun);
    }
}
