//! "Addressed" (`fleetd/slack.md`): whether a `message` event that an
//! agent's app received is for that agent. Each app gets the events of the
//! conversations its bot is in; this decides, per app, in the order of the
//! spec's table.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Why fleetd delivered an event: `meta.addressed` of the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Addressed {
    /// A direct message to the bot.
    Dm,
    /// The text has `<@bot>`.
    Mention,
    /// The text has `<!here>`, `<!channel>` or `<!everyone>`.
    Broadcast,
    /// A reply in a thread the bot started or posted in.
    Thread,
    /// A top-level message that does not address the bot: it reaches the
    /// agent without waking it (`core/inbox.md`, "Ambient items").
    Ambient,
}

impl Addressed {
    /// The wire form.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Mention => "mention",
            Self::Broadcast => "broadcast",
            Self::Thread => "thread",
            Self::Ambient => "ambient",
        }
    }
}

/// What fleetd does with one event for one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// The agent's own message: record `(channel, thread_ts)` in
    /// `slack_threads`, deliver nothing.
    Own { channel: String, thread_ts: String },
    /// Not for this agent (an edit, a join, a message for someone else).
    Skip,
    /// Queue it for the agent.
    Deliver(Addressed),
}

/// Slack's subtypes that are still messages someone wrote.
pub(crate) const DELIVERED_SUBTYPES: [&str; 3] = ["thread_broadcast", "bot_message", "file_share"];

/// A special mention (`<!here>`, also `<!here|here>`) in `text`.
fn broadcast(text: &str) -> bool {
    ["here", "channel", "everyone"]
        .iter()
        .any(|w| text.contains(&format!("<!{w}>")) || text.contains(&format!("<!{w}|")))
}

/// The rule table of "Addressed" for `event` (Slack's `event` object) and
/// the agent whose bot is `bot_user_id`. `in_thread(channel, thread_ts)`
/// says whether the thread is in `slack_threads` for the agent.
#[must_use]
pub fn route(event: &Value, bot_user_id: &str, in_thread: impl Fn(&str, &str) -> bool) -> Route {
    let s = |k: &str| event.get(k).and_then(Value::as_str);
    if s("type") != Some("message") {
        return Route::Skip;
    }
    let channel = s("channel").unwrap_or_default();
    if s("user") == Some(bot_user_id) {
        return match s("thread_ts").or(s("ts")) {
            Some(t) if !channel.is_empty() => {
                Route::Own { channel: channel.to_owned(), thread_ts: t.to_owned() }
            }
            _ => Route::Skip,
        };
    }
    if s("subtype").is_some_and(|sub| !DELIVERED_SUBTYPES.contains(&sub)) {
        return Route::Skip;
    }
    if s("channel_type") == Some("im") {
        return Route::Deliver(Addressed::Dm);
    }
    let text = s("text").unwrap_or_default();
    if text.contains(&format!("<@{bot_user_id}>")) || text.contains(&format!("<@{bot_user_id}|")) {
        return Route::Deliver(Addressed::Mention);
    }
    if broadcast(text) {
        return Route::Deliver(Addressed::Broadcast);
    }
    if let Some(thread) = s("thread_ts")
        && (s("parent_user_id") == Some(bot_user_id) || in_thread(channel, thread))
    {
        return Route::Deliver(Addressed::Thread);
    }
    if s("thread_ts").is_none() || s("subtype") == Some("thread_broadcast") {
        return Route::Deliver(Addressed::Ambient);
    }
    Route::Skip
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const A: &str = "UA";

    fn msg(extra: Value) -> Value {
        let mut m = json!({"type": "message", "channel": "C1", "channel_type": "channel",
                           "user": "UP", "text": "hi", "ts": "1712.34"});
        let Value::Object(extra) = extra else { unreachable!() };
        for (k, v) in extra {
            m[&k] = v;
        }
        m
    }

    fn none(_: &str, _: &str) -> bool {
        false
    }

    #[test]
    fn the_agents_own_message_records_its_thread_and_is_not_delivered() {
        let own = |t: Option<&str>| route(&msg(json!({"user": A, "thread_ts": t})), A, none);
        assert_eq!(own(None), Route::Own { channel: "C1".into(), thread_ts: "1712.34".into() });
        assert_eq!(
            own(Some("1700.1")),
            Route::Own { channel: "C1".into(), thread_ts: "1700.1".into() }
        );
        // Even if it mentions itself or is a DM.
        let e = msg(json!({"user": A, "channel_type": "im", "text": "<@UA>"}));
        assert!(matches!(route(&e, A, none), Route::Own { .. }));
    }

    #[test]
    fn edits_deletes_and_joins_are_skipped_but_broadcasts_bot_messages_and_file_shares_are_not() {
        for sub in ["message_changed", "message_deleted", "channel_join"] {
            let e = msg(json!({"subtype": sub, "text": "<@UA>"}));
            assert_eq!(route(&e, A, none), Route::Skip, "{sub}");
        }
        for sub in ["thread_broadcast", "bot_message", "file_share"] {
            let e = msg(json!({"subtype": sub, "text": "<@UA>"}));
            assert_eq!(route(&e, A, none), Route::Deliver(Addressed::Mention), "{sub}");
        }
        assert_eq!(route(&json!({"type": "reaction_added"}), A, none), Route::Skip);
    }

    #[test]
    fn each_rule_in_table_order() {
        let r = |extra: Value| route(&msg(extra), A, none);
        assert_eq!(r(json!({"channel_type": "im"})), Route::Deliver(Addressed::Dm));
        assert_eq!(r(json!({"text": "hey <@UA> look"})), Route::Deliver(Addressed::Mention));
        assert_eq!(r(json!({"text": "<@UA|pm> look"})), Route::Deliver(Addressed::Mention));
        // Top level, for someone else or no one: ambient.
        assert_eq!(r(json!({"text": "<@UB> look"})), Route::Deliver(Addressed::Ambient));
        for t in ["<!here> all", "<!channel>", "<!everyone>", "<!here|here> x"] {
            assert_eq!(r(json!({"text": t})), Route::Deliver(Addressed::Broadcast), "{t}");
        }
        // A mention wins over a broadcast.
        assert_eq!(r(json!({"text": "<!here> <@UA>"})), Route::Deliver(Addressed::Mention));
        let reply = json!({"thread_ts": "1700.1", "parent_user_id": A});
        assert_eq!(r(reply), Route::Deliver(Addressed::Thread));
        // A thread the agent is not in does not reach it, unless broadcast.
        assert_eq!(r(json!({"thread_ts": "1700.1", "parent_user_id": "UB"})), Route::Skip);
        let shown = json!({"thread_ts": "1700.1", "subtype": "thread_broadcast"});
        assert_eq!(r(shown), Route::Deliver(Addressed::Ambient));
        assert_eq!(r(json!({})), Route::Deliver(Addressed::Ambient));
    }

    #[test]
    fn a_reply_in_a_thread_the_agent_posted_in_is_delivered() {
        let threads = |c: &str, t: &str| c == "C1" && t == "1700.1";
        let e = msg(json!({"thread_ts": "1700.1", "parent_user_id": "UP"}));
        assert_eq!(route(&e, A, threads), Route::Deliver(Addressed::Thread));
        let other = msg(json!({"thread_ts": "1700.2"}));
        assert_eq!(route(&other, A, threads), Route::Skip);
        assert_eq!(Addressed::Thread.as_str(), "thread");
        assert_eq!(serde_json::to_value(Addressed::Dm).unwrap(), "dm");
    }

    #[test]
    fn file_share_messages_are_delivered_like_plain_messages() {
        let r = |extra: Value| route(&msg(extra), A, none);
        // file_share with @here reaches the agent (the bug scenario).
        assert_eq!(
            r(json!({"subtype": "file_share", "text": "<!here>"})),
            Route::Deliver(Addressed::Broadcast)
        );
        // file_share with mention reaches the agent.
        assert_eq!(
            r(json!({"subtype": "file_share", "text": "<@UA>"})),
            Route::Deliver(Addressed::Mention)
        );
        // file_share at top level without mention reaches the agent as ambient.
        assert_eq!(
            r(json!({"subtype": "file_share", "text": ""})),
            Route::Deliver(Addressed::Ambient)
        );
    }
}
