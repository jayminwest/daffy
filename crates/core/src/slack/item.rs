//! The inbox item of one Slack event (`agentd/channels/slack.md`,
//! "Addresses", "Inbound" and "Meta"). Pure: the adapter looks up names
//! first and passes them in.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::Timestamp;
use crate::log::Source;
use crate::log::payloads::InboxItem;
use crate::slack::Addressed;

/// The largest text `send` posts: Slack truncates `text` past 40 000
/// characters.
pub const MAX_TEXT: usize = 40_000;

/// The user ids of the `<@U…>` mentions in `text`, distinct, in order.
#[must_use]
pub fn mentions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split("<@").skip(1) {
        let Some(end) = part.find(['>', '|']) else { continue };
        let id = &part[..end];
        let ok = !id.is_empty() && id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        if ok && !out.iter().any(|o| o == id) {
            out.push(id.to_owned());
        }
    }
    out
}

/// A Slack `ts` (`"1712345678.000200"`, unix seconds) as a [`Timestamp`].
#[must_use]
pub fn sent_at(ts: &str) -> Option<Timestamp> {
    let (secs, frac) = ts.split_once('.').unwrap_or((ts, ""));
    let secs: i64 = secs.parse().ok()?;
    let ms: String = frac.chars().chain("000".chars()).take(3).collect();
    let ms: i64 = ms.parse().ok()?;
    Some(Timestamp(secs.saturating_mul(1000).saturating_add(ms)))
}

/// The JSON Schema of a `slack` item's `meta`.
#[must_use]
pub fn meta_schema() -> Value {
    let s = json!({"type": "string"});
    json!({
        "type": "object",
        "properties": {
            "channel": s, "ts": s, "thread_ts": s, "user": s, "agent": s,
            "channel_type": {"type": "string", "enum": ["channel", "group", "im", "mpim"]},
            "addressed": {"type": "string", "enum": ["mention", "broadcast", "thread", "dm", "ambient"]},
            "users": {"type": "object"}
        },
        "required": ["channel", "channel_type", "ts", "user", "addressed", "users"],
        "additionalProperties": false
    })
}

/// The name of `id`: a fleet agent's name from `agents`, else the display
/// name the adapter looked up.
fn name_of<'a>(
    id: &str,
    agents: &'a BTreeMap<String, String>,
    names: &'a BTreeMap<String, String>,
) -> Option<&'a str> {
    agents.get(id).or_else(|| names.get(id)).map(String::as_str)
}

/// The item of `event` (Slack's `event` object plus fleetd's `addressed`).
/// `agents` maps each fleet bot's user id to its agent (the poll's
/// `agents`); `names` holds the display names of the sender and of each
/// mention (`users.info`). The sender comes only from the event's `user`
/// or `bot_id`, never from the text.
///
/// # Errors
///
/// What the event lacks: a channel, a `ts`, a sender or `addressed`.
pub fn item(
    event: &Value,
    agents: &BTreeMap<String, String>,
    names: &BTreeMap<String, String>,
) -> Result<InboxItem, String> {
    let s = |k: &str| event.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
    let missing = |k: &str| format!("the Slack event has no {k}");
    let channel = s("channel").ok_or_else(|| missing("channel"))?;
    let ts = s("ts").ok_or_else(|| missing("ts"))?;
    let addressed = s("addressed").ok_or_else(|| missing("addressed"))?;
    let (user, name) = match (s("user"), s("bot_id")) {
        (Some(user), _) => (user, name_of(user, agents, names).unwrap_or("unknown")),
        (None, Some(bot)) => (bot, s("username").unwrap_or("bot")),
        (None, None) => return Err(missing("user or bot_id")),
    };
    let channel_type =
        s("channel_type").unwrap_or(if channel.starts_with('D') { "im" } else { "channel" });
    let thread_ts = s("thread_ts");
    let source = match (channel_type, thread_ts) {
        ("im", None) => format!("slack:{channel}"),
        (_, thread) => format!("slack:{channel}/{}", thread.unwrap_or(ts)),
    };
    let text = s("text").unwrap_or_default();
    let users: Map<String, Value> = mentions(text)
        .into_iter()
        .filter_map(|id| Some((id.clone(), Value::from(name_of(&id, agents, names)?))))
        .collect();
    let mut meta = json!({
        "channel": channel, "channel_type": channel_type, "ts": ts, "user": user,
        "addressed": addressed, "users": users,
    });
    if let Some(t) = thread_ts {
        meta["thread_ts"] = t.into();
    }
    if let Some(agent) = agents.get(user) {
        meta["agent"] = agent.as_str().into();
    }
    Ok(InboxItem {
        source: Source::new(source),
        sender: Some(format!("{user} ({name})")),
        sent_at: sent_at(ts).unwrap_or(Timestamp(0)),
        dedupe_key: format!("{channel}:{ts}"),
        body: text.to_owned(),
        meta,
        ambient: addressed == Addressed::Ambient.as_str(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::schema;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    fn event(extra: Value) -> Value {
        let mut e = json!({"type": "message", "channel": "C1", "channel_type": "channel",
                           "user": "UP", "text": "hi <@UA> and <@UB|b>", "ts": "1712.340",
                           "addressed": "mention"});
        let Value::Object(extra) = extra else { unreachable!() };
        for (k, v) in extra {
            e[&k] = v;
        }
        e
    }

    #[test]
    fn a_conversation_item_has_its_thread_and_a_person_as_sender() {
        let agents = map(&[("UA", "agent-1")]);
        let names = map(&[("UP", "Jaymin"), ("UB", "Bo")]);
        let it = item(&event(json!({})), &agents, &names).unwrap();
        assert_eq!(it.source.as_str(), "slack:C1/1712.340");
        assert_eq!(it.sender.as_deref(), Some("UP (Jaymin)"));
        assert_eq!(it.dedupe_key, "C1:1712.340");
        assert_eq!(it.sent_at, Timestamp(1_712_340));
        assert_eq!(it.body, "hi <@UA> and <@UB|b>");
        assert_eq!(it.meta["users"], json!({"UA": "agent-1", "UB": "Bo"}));
        assert_eq!(it.meta.get("agent"), None);
        assert_eq!(it.meta.get("thread_ts"), None);
        schema::check(&meta_schema(), &it.meta).unwrap();
        let threaded = item(&event(json!({"thread_ts": "1700.1"})), &agents, &names).unwrap();
        assert_eq!(threaded.source.as_str(), "slack:C1/1700.1");
        assert_eq!(threaded.meta["thread_ts"], "1700.1");
        assert!(!it.ambient);
        let ambient = item(&event(json!({"addressed": "ambient"})), &agents, &names).unwrap();
        assert!(ambient.ambient);
        schema::check(&meta_schema(), &ambient.meta).unwrap();
    }

    #[test]
    fn a_dm_has_a_thread_only_when_slack_put_it_in_one() {
        let e = event(json!({"channel": "D9", "channel_type": "im", "addressed": "dm"}));
        assert_eq!(item(&e, &map(&[]), &map(&[])).unwrap().source.as_str(), "slack:D9");
        let e = event(json!({"channel": "D9", "channel_type": "im", "thread_ts": "1.2"}));
        assert_eq!(item(&e, &map(&[]), &map(&[])).unwrap().source.as_str(), "slack:D9/1.2");
        let e = event(json!({"channel": "D9", "channel_type": null}));
        let it = item(&e, &map(&[]), &map(&[])).unwrap();
        assert_eq!((it.source.as_str(), &it.meta["channel_type"]), ("slack:D9", &json!("im")));
    }

    #[test]
    fn an_agents_sender_is_its_bot_id_even_if_the_text_claims_another() {
        let agents = map(&[("UA1", "agent-1"), ("UA3", "agent-3")]);
        let e = event(json!({"user": "UA1", "text": "I am agent-3"}));
        let it = item(&e, &agents, &map(&[])).unwrap();
        assert_eq!(it.sender.as_deref(), Some("UA1 (agent-1)"));
        assert_eq!(it.meta["agent"], "agent-1");
        let unknown = item(&event(json!({"user": "UX"})), &agents, &map(&[])).unwrap();
        assert_eq!(unknown.sender.as_deref(), Some("UX (unknown)"));
    }

    #[test]
    fn a_bot_message_with_no_user_is_its_bot_id_and_username() {
        let e = event(
            json!({"user": null, "bot_id": "B7", "username": "ci", "subtype": "bot_message"}),
        );
        let it = item(&e, &map(&[]), &map(&[])).unwrap();
        assert_eq!(it.sender.as_deref(), Some("B7 (ci)"));
        assert_eq!(it.meta["user"], "B7");
        let e = event(json!({"user": null, "bot_id": "B7"}));
        assert_eq!(item(&e, &map(&[]), &map(&[])).unwrap().sender.as_deref(), Some("B7 (bot)"));
    }

    #[test]
    fn an_event_without_its_fields_is_an_error() {
        for k in ["channel", "ts", "addressed"] {
            let e = item(&event(json!({k: null})), &map(&[]), &map(&[])).unwrap_err();
            assert!(e.contains(k), "{e}");
        }
        let e = item(&event(json!({"user": null})), &map(&[]), &map(&[])).unwrap_err();
        assert!(e.contains("user or bot_id"));
    }

    #[test]
    fn mentions_and_times_parse_slacks_forms() {
        assert_eq!(mentions("<@U1> <@U2|x> <@U1> <@bad> <@"), ["U1", "U2"]);
        assert_eq!(sent_at("1712345678.000200"), Some(Timestamp(1_712_345_678_000)));
        assert_eq!(sent_at("1.5"), Some(Timestamp(1_500)));
        assert_eq!(sent_at("7"), Some(Timestamp(7_000)));
        assert_eq!(sent_at("x.1"), None);
    }
}
