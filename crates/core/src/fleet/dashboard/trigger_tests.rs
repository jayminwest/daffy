//! The Trigger page's reads against a real store and `fleet.db`.

use serde_json::json;

use super::*;
use crate::Clock as _;
use crate::children::ChildPath;
use crate::context::tests::{Fx, def_text, parse};
use crate::fleet::dashboard::fixture::{fleet_db, replica_fx};
use crate::fleet::supervision::alerts;
use crate::log::Source;
use crate::log::StepLink;
use crate::log::payloads::{AlertRaised, InboxDelivered, InboxItem};

fn item(fx: &mut Fx, body: &str) -> Seq {
    let item = InboxItem {
        source: Source::new("cli"),
        sender: None,
        sent_at: fx.clock.now(),
        dedupe_key: body.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    };
    fx.append(EventKind::InboxReceived(item), StepLink::None)
}

fn subject(path: &str) -> Subject {
    Subject::of(ChildPath::parse(path).unwrap())
}

#[test]
fn the_view_is_what_woke_the_agent_what_waits_and_its_channels() {
    let mut fx = replica_fx();
    let dir = tempfile::tempdir().unwrap();
    let mut db = fleet_db(dir.path());
    let a = item(&mut fx, "first");
    item(&mut fx, "second");
    let d = InboxDelivered { items: vec![a], now: fx.clock.now(), more: 1, text: "env".into() };
    let delivered = fx.append(EventKind::InboxDelivered(d), StepLink::None);
    let down = AlertRaised::channel_down("slack", fx.clock.now(), "401");
    alerts::raise(&mut db, Some("pm"), "channel_down", &down.text).unwrap();
    let text = def_text("").replace(
        "enabled = [\"cli\"]\nsend_to = [\"cli\"]",
        "enabled = [\"cli\", \"slack\"]\nsend_to = [\"cli\", \"slack:C1\"]\n\
         [channels.slack]\nallow_from = [\"U1\"]",
    );
    let def = parse(
        &format!("{text}[operator]\nslack = \"U1\"\n")
            .replace("[operator]\naddress = \"cli\"\n", ""),
    );
    let v = trigger_view(&fx.store, db.db(), &subject("pm"), &def).unwrap();
    let woke = v.woke.unwrap();
    assert_eq!(woke.seq, delivered);
    assert_eq!(woke.items.iter().map(|i| i.item.body.as_str()).collect::<Vec<_>>(), ["first"]);
    assert_eq!(v.waiting.iter().map(|i| i.item.body.as_str()).collect::<Vec<_>>(), ["second"]);
    assert_eq!((v.deferred, v.working, v.task), (0, false, None));
    let rows: Vec<(&str, bool, Vec<String>)> = v
        .channels
        .iter()
        .map(|c| (c.family.as_str(), c.down_since.is_some(), c.send_to.clone()))
        .collect();
    assert_eq!(
        rows,
        [("cli", false, vec!["cli".to_owned()]), ("slack", true, vec!["slack:C1".to_owned()])]
    );
    assert_eq!(v.channels[1].allow_from, Some(vec!["U1".to_owned()]));
}

#[test]
fn a_subsessions_trigger_is_its_task_with_no_timers_or_channels() {
    let mut fx = replica_fx();
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    item(&mut fx, "the task");
    item(&mut fx, "later");
    let v = trigger_view(&fx.store, db.db(), &subject("pm/sub-9"), &fx.def).unwrap();
    assert_eq!(v.task.map(|t| t.item.body), Some("the task".to_owned()));
    assert_eq!((v.channels, v.timers), (vec![], vec![]));
    let v = trigger_view(&fx.store, db.db(), &subject("pm"), &fx.def).unwrap();
    assert_eq!((v.task, v.channels.len()), (None, 1));
}
