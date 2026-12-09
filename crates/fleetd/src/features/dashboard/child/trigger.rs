//! A child's Trigger page (`fleetd/dashboard.md`, "Child pages"), read
//! only. A subsession's is its task, the first item in full: it has no
//! timers, no channels and no other item. A subagent's is the agent's page
//! without the send box: what woke it, its timers and channels, its inbox
//! items. In place of the send box, the line to the agent's Trigger.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::replica::{self, read};

use super::super::heads::Tab;
use super::super::pages::{AgentPage, Pairs};
use super::super::ui::block::h2;
use super::super::{charts, inbox, inbox_parts as parts, primitives, trigger, who};
use super::{is_subsession, replica_body, row};
use crate::Fleet;

/// `/agents/<a>/children/<c>/trigger?before=<seq>`.
pub(in super::super) const TRIGGER: AgentPage = AgentPage {
    tab: Tab::Trigger,
    main,
    parts: &["woke", "task", "timers", "channels", "inbox-summary", "envelope", "items", "fields"],
    controls: false,
    follow: None,
};

fn main(fleet: &Fleet, db: &FleetDb, s: &Subject, q: &Pairs) -> Result<Option<String>, ErrorBody> {
    let Some((path, c, under)) = row(fleet, db, s)? else { return Ok(None) };
    let mut main = who::child_head(fleet, &c, &under, Tab::Trigger)?;
    let own = trigger::read(fleet, db, s)?;
    let a = s.agent.as_str();
    let line = who::read_only(s, Tab::Trigger, &format!("{a}'s Trigger sends {a} a message."));
    let charts = match primitives::open(fleet, s.clone())? {
        Some(opened) => {
            let (replica, range) = (opened.store.db(), (Tab::Trigger, charts::range_of(q)));
            charts::primitive(fleet, db, s, replica, range, |ranged| {
                charts::trigger::rows(replica, ranged)
            })?
        }
        None => String::new(),
    };
    if is_subsession(s) {
        main.push_str(&charts);
        main.push_str(own.task.as_str());
        main.push_str(line.as_str());
        main.push_str(own.fields.as_str());
        return Ok(Some(main));
    }
    let file = replica::file(fleet.data(), &path.to_string());
    let before = super::super::agent::filter(q).1;
    let parts = parts::read(fleet, &file, before)?;
    let timers = if file.exists() {
        read::timers(&file).map_err(|e| replica_body(path, &e))?
    } else {
        Vec::new()
    };
    let href = who::base(s);
    main.push_str(&own.woke);
    main.push_str(&charts);
    let body = line
        .then(&trigger::timers(&href, &timers, fleet.clock().now()))
        .then(&own.channels)
        .then(&parts::side(&href, &parts))
        .then(&own.fields);
    main.push_str(body.as_str());
    main.push_str(h2("Inbox items").as_str());
    let range = charts::range_of(q);
    let items_at =
        |items| format!("{href}/trigger{}", inbox::Paged { items, messages: None, range }.query());
    main.push_str(&parts::items(&href, &parts, &items_at));
    Ok(Some(main))
}
