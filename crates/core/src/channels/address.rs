//! [`Address`]: where `send` delivers a message (`core/channels.md`,
//! "Address"). It has the form of a source, so an item's source is its
//! reply address.

use std::fmt;

use crate::log::Source;

/// `<family>`, `<family>:<detail>` or `<family>:<detail>/<thread>`, or
/// `operator`. The family is lowercase ASCII; the detail and the thread are
/// not empty and hold no whitespace. Which details and threads exist is the
/// adapter's decision.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Address {
    family: String,
    detail: Option<String>,
    thread: Option<String>,
}

/// An address that does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "{given:?} is not an address. Use <family>, <family>:<detail> or <family>:<detail>/<thread>, for example cli, slack:#daffy, agent:pm/412, or operator"
)]
pub struct AddressError {
    pub given: String,
}

impl Address {
    /// The address that resolves to `operator.address`.
    pub const OPERATOR: &str = "operator";

    /// Parses the wire form.
    ///
    /// # Errors
    ///
    /// [`AddressError`] naming the valid forms.
    pub fn parse(s: &str) -> Result<Self, AddressError> {
        let bad = || AddressError { given: s.to_owned() };
        let part =
            |p: &str| !p.is_empty() && !p.chars().any(|c| c.is_whitespace() || c.is_control());
        let (family, rest) = s.split_once(':').map_or((s, None), |(f, r)| (f, Some(r)));
        if family.is_empty() || !family.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(bad());
        }
        let (detail, thread) = match rest {
            None => (None, None),
            Some(rest) if family == "chat" => chat_parts(rest).ok_or_else(bad)?,
            Some(rest) => {
                let (d, t) = rest.split_once('/').map_or((rest, None), |(d, t)| (d, Some(t)));
                if !part(d) || t.is_some_and(|t| !part(t)) {
                    return Err(bad());
                }
                (Some(d.to_owned()), t.map(str::to_owned))
            }
        };
        let address = Self { family: family.to_owned(), detail, thread };
        if address.family == Self::OPERATOR && address.detail.is_some() {
            return Err(bad());
        }
        Ok(address)
    }

    /// The reply address of an inbox item with `source`, if the source has
    /// the form of an address.
    #[must_use]
    pub fn of_source(source: &Source) -> Option<Self> {
        Self::parse(source.as_str()).ok()
    }

    /// Whether this is `operator`.
    #[must_use]
    pub fn is_operator(&self) -> bool {
        self.family == Self::OPERATOR
    }

    /// The channel family, for example `slack`.
    #[must_use]
    pub fn family(&self) -> &str {
        &self.family
    }

    /// The part between `:` and `/`, for example `#daffy`.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    /// The part after `/`, for example `1712.33`.
    #[must_use]
    pub fn thread(&self) -> Option<&str> {
        self.thread.as_deref()
    }

    /// This address with no thread: the conversation a thread is in.
    #[must_use]
    pub fn without_thread(&self) -> Self {
        Self { thread: None, ..self.clone() }
    }
}

/// `chat`'s detail and thread (`agentd/channels/web.md`, "Addresses"):
/// `dm/<agent>` is the whole detail, and a DM's `/<thread>` parses too so
/// the adapter can refuse it with the fix; a room is `<room>` or
/// `<room>/<thread>`, `<thread>` being the root message's id.
fn chat_parts(rest: &str) -> Option<(Option<String>, Option<String>)> {
    let part = |p: &str| !p.is_empty() && !p.chars().any(|c| c.is_whitespace() || c.is_control());
    if let Some(after) = rest.strip_prefix("dm/") {
        let (agent, thread) = after.split_once('/').map_or((after, None), |(a, t)| (a, Some(t)));
        if !part(agent) || thread.is_some_and(|t| !part(t)) {
            return None;
        }
        return Some((Some(format!("dm/{agent}")), thread.map(str::to_owned)));
    }
    let (d, t) = rest.split_once('/').map_or((rest, None), |(d, t)| (d, Some(t)));
    if !part(d) || t.is_some_and(|t| !part(t)) {
        return None;
    }
    Some((Some(d.to_owned()), t.map(str::to_owned)))
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.family)?;
        if let Some(d) = &self.detail {
            write!(f, ":{d}")?;
        }
        if let Some(t) = &self.thread {
            write!(f, "/{t}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_form_of_the_spec_table() {
        let cases = [
            ("cli", "cli", None, None),
            ("agent:pm", "agent", Some("pm"), None),
            ("agent:pm/412", "agent", Some("pm"), Some("412")),
            ("slack:#daffy", "slack", Some("#daffy"), None),
            ("slack:#daffy/1712.33", "slack", Some("#daffy"), Some("1712.33")),
            ("slack:@me", "slack", Some("@me"), None),
            ("dashboard", "dashboard", None, None),
            ("operator", "operator", None, None),
            ("chat:dm/pm", "chat", Some("dm/pm"), None),
            ("chat:dm/pm/9", "chat", Some("dm/pm"), Some("9")),
            ("chat:daffy", "chat", Some("daffy"), None),
            ("chat:daffy/398", "chat", Some("daffy"), Some("398")),
        ];
        for (s, family, detail, thread) in cases {
            let a = Address::parse(s).unwrap();
            assert_eq!((a.family(), a.detail(), a.thread()), (family, detail, thread), "{s}");
            assert_eq!(a.to_string(), s);
        }
        assert!(Address::parse("operator").unwrap().is_operator());
        assert!(!Address::parse("cli").unwrap().is_operator());
    }

    #[test]
    fn rejects_malformed_addresses_with_the_valid_forms() {
        for bad in [
            "",
            "Slack:#x",
            "slack:",
            "slack:/1",
            "slack:#x/",
            "cli/1",
            "slack:a b",
            ":x",
            "operator:x",
            "sl4ck",
        ] {
            let e = Address::parse(bad).unwrap_err();
            assert!(e.to_string().contains("<family>:<detail>/<thread>"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_thread_is_in_the_conversation_without_it() {
        let t = Address::parse("slack:#daffy/1712.33").unwrap();
        assert_eq!(t.without_thread().to_string(), "slack:#daffy");
        let s = Source::new("agent:pm/412");
        assert_eq!(Address::of_source(&s).unwrap(), Address::parse("agent:pm/412").unwrap());
        assert_eq!(Address::of_source(&Source::new("tool:")), None);
    }
}
