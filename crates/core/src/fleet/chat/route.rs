//! Who receives a message, and whether it wakes them (`plans/web-chat`).
//!
//! [`room_delivery`] is one room member's verdict and the `route` function
//! is every member's, in the plan's order: a mention beats a broadcast,
//! which beats a thread the member is in, which beats a top-level room
//! message (ambient, and deferred). An agent never receives its own
//! message. [`mentions`] reads the `@<agent>`, `@all` and `@everyone` of a
//! text.

use std::fmt;

use super::types::{Conversation, Place};
use crate::fleet::AgentName;

/// Who sent a message, verified by fleetd from the request's auth and never
/// read from the text (O15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sender {
    /// A dashboard operator, or the control socket, which posts as the
    /// operator on the fleet VM.
    Operator(String),
    /// An agent of the fleet.
    Agent(AgentName),
    /// A bot or script (`plans/self-hosted`'s `App`).
    External(String),
}

impl Sender {
    /// The payload's `sender`: `operator:<id>`, `agent:<name>` or
    /// `external:<id>`.
    #[must_use]
    pub fn as_str(&self) -> String {
        let (kind, id) = self.parts();
        format!("{kind}:{id}")
    }

    /// The `sender_kind` and `sender_id` that `chat_messages` holds.
    #[must_use]
    pub fn parts(&self) -> (&'static str, &str) {
        match self {
            Self::Operator(id) => ("operator", id),
            Self::Agent(agent) => ("agent", agent.as_str()),
            Self::External(id) => ("external", id),
        }
    }

    /// The sender that `kind` and `id` name.
    pub fn parse(kind: &str, id: &str) -> Option<Self> {
        match kind {
            "operator" => Some(Self::Operator(id.to_owned())),
            "agent" => AgentName::parse(id).ok().map(Self::Agent),
            "external" => Some(Self::External(id.to_owned())),
            _ => None,
        }
    }
}

impl fmt::Display for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str())
    }
}

/// Why an agent receives a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressed {
    /// The operator's DM with it.
    Dm,
    /// Its name is in the text.
    Mention,
    /// The text names everyone (`@all`, `@everyone`).
    Broadcast,
    /// A reply in a thread it is in.
    Thread,
    /// A top-level room message that does not address it.
    Ambient,
}

impl Addressed {
    /// The wire form, `meta.addressed` of the item.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Mention => "mention",
            Self::Broadcast => "broadcast",
            Self::Thread => "thread",
            Self::Ambient => "ambient",
        }
    }
}

/// Whether a message wakes its agent now or waits in its inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// A step starts for it.
    Now,
    /// It waits as an ambient item (`core/inbox.md`, S3).
    Defer,
}

impl Wake {
    /// The wire form, `meta.wake` of the item.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Defer => "defer",
        }
    }
}

/// One agent's delivery from [`route`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub agent: AgentName,
    pub addressed: Addressed,
    pub wake: Wake,
}

/// One room member's facts about a room message.
#[derive(Debug, Clone, Copy)]
pub struct RoomContext<'a> {
    pub agent: &'a AgentName,
    /// The text names it.
    pub mentioned: bool,
    /// The text names everyone.
    pub broadcast: bool,
    /// The message is in a thread this agent wrote in.
    pub in_thread: bool,
}

/// Whether one room member receives a message, and whether it wakes them.
pub fn room_delivery(sender: &Sender, has_thread: bool, ctx: RoomContext<'_>) -> Option<Delivery> {
    if matches!(sender, Sender::Agent(a) if a == ctx.agent) {
        return None;
    }
    let addressed = if ctx.mentioned {
        Addressed::Mention
    } else if ctx.broadcast {
        Addressed::Broadcast
    } else if has_thread && ctx.in_thread {
        Addressed::Thread
    } else if has_thread {
        return None;
    } else {
        Addressed::Ambient
    };
    let wake = match addressed {
        Addressed::Ambient => Wake::Defer,
        Addressed::Dm | Addressed::Mention | Addressed::Broadcast | Addressed::Thread => Wake::Now,
    };
    Some(Delivery { agent: ctx.agent.clone(), addressed, wake })
}

/// Routes a message to its recipient agents: the other side of a DM, or
/// every room member [`room_delivery`] takes.
#[must_use]
pub fn route(place: &Place, sender: &Sender, room_members: &[RoomContext<'_>]) -> Vec<Delivery> {
    match &place.conversation {
        Conversation::Dm(agent) => {
            if matches!(sender, Sender::Agent(a) if a == agent) {
                Vec::new()
            } else {
                vec![Delivery {
                    agent: agent.clone(),
                    addressed: Addressed::Dm,
                    wake: Wake::Now,
                }]
            }
        }
        Conversation::Room(_) => room_members
            .iter()
            .filter_map(|m| {
                room_delivery(
                    sender,
                    place.thread.is_some(),
                    RoomContext {
                        agent: m.agent,
                        mentioned: m.mentioned,
                        broadcast: m.broadcast,
                        in_thread: m.in_thread,
                    },
                )
            })
            .collect(),
    }
}

/// The members a text mentions, and whether it broadcasts to all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mentions {
    /// The members named with `@<agent>`, once each, in the text's order.
    pub agents: Vec<AgentName>,
    /// `@all` or `@everyone` appears.
    pub broadcast: bool,
}

impl Mentions {
    /// Whether `agent` is mentioned: by name, or by a broadcast.
    #[must_use]
    pub fn mentions(&self, agent: &AgentName) -> bool {
        self.broadcast || self.agents.contains(agent)
    }

    /// Records one `@name`.
    fn record(&mut self, name: &str, members: &[AgentName]) {
        if name.eq_ignore_ascii_case("all") || name.eq_ignore_ascii_case("everyone") {
            self.broadcast = true;
            return;
        }
        if let Some(member) = members.iter().find(|m| m.as_str().eq_ignore_ascii_case(name))
            && !self.agents.contains(member)
        {
            self.agents.push(member.clone());
        }
    }
}

/// The members `text` mentions, and whether it broadcasts to all of them.
///
/// A mention is `@` at a token's start — not after a letter, a digit, `_`,
/// `-` or `@` — and then a name of `[a-z0-9-]` read as far as it goes, so
/// `@pm-x` names no member `pm` and `mail@pm` mentions nobody. Names are
/// compared without case, and `@all` and `@everyone` broadcast. Code spans
/// and fenced code blocks are ignored ([`without_code`]).
#[must_use]
pub fn mentions(text: &str, members: &[AgentName]) -> Mentions {
    let clean = without_code(text);
    let mut found = Mentions::default();
    let mut prev: Option<char> = None;
    let mut rest = clean.as_str();
    // A name's `@` must not continue a word: `mail@pm` mentions nobody.
    let joins = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '@');
    while let Some(at) = rest.find('@') {
        let before = rest[..at].chars().next_back().or(prev);
        let after = &rest[at + 1..];
        let len = after.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'-').count();
        let name = &after[..len];
        let boundary = !before.is_some_and(joins);
        if boundary && !name.is_empty() {
            found.record(name, members);
        }
        let used = at + 1 + len;
        prev = rest[..used].chars().next_back();
        rest = &rest[used..];
    }
    found
}

/// `text` without its fenced code blocks and inline code spans: a mention
/// in code is not a mention.
///
/// A fence is a line whose first non-blank characters are ```` ``` ```` or
/// `~~~`, and it hides every line to the next fence of its kind, or the rest
/// of the text (as Markdown reads an unclosed one). Inline code is between
/// two backticks on one line; an unmatched backtick hides the rest of its
/// line.
fn without_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = if trimmed.starts_with("```") {
            Some("```")
        } else if trimmed.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        if let Some(marker) = marker {
            fence = if fence == Some(marker) { None } else { fence.or(Some(marker)) };
        }
        if marker.is_some() || fence.is_some() {
            out.push('\n');
            continue;
        }
        out.push_str(&without_spans(line));
    }
    out
}

/// `line` without its inline code spans, backticks included.
fn without_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut span = false;
    for c in line.chars() {
        if c == '`' {
            span = !span;
        } else if !span {
            out.push(c);
        }
    }
    out
}
