//! Each agent's Slack app (`fleetd/slack.md`, "Adding an agent"): its
//! manifest and its install link.

use std::fmt::Write as _;

use serde_json::{Value, json};

/// The bot scopes of every agent's app. `files:write`: `send` attaches files
/// (`agentd/channels/slack.md`, "Files").
pub const BOT_SCOPES: [&str; 12] = [
    "chat:write",
    "users:read",
    "channels:read",
    "channels:history",
    "groups:read",
    "groups:history",
    "im:read",
    "im:history",
    "im:write",
    "mpim:read",
    "mpim:history",
    "files:write",
];

/// The events each app subscribes to.
pub const BOT_EVENTS: [&str; 4] =
    ["message.channels", "message.groups", "message.im", "message.mpim"];

/// The install redirect on fleetd's public port. `public_url` is
/// `https://<fleet>.exe.xyz`, no trailing `/`.
#[must_use]
pub fn redirect_url(public_url: &str) -> String {
    format!("{public_url}/slack/oauth")
}

/// The event subscription of `agent`'s app.
#[must_use]
pub fn events_url(public_url: &str, agent: &str) -> String {
    format!("{public_url}/slack/events/{agent}")
}

/// The manifest of `agent`'s app, shown in Slack as `name`.
#[must_use]
pub fn manifest(agent: &str, name: &str, public_url: &str) -> Value {
    json!({
        "display_information": {"name": name},
        "features": {
            "bot_user": {"display_name": name, "always_online": true},
            // The Messages tab: without it Slack refuses DMs to the bot.
            "app_home": {"messages_tab_enabled": true, "messages_tab_read_only_enabled": false}
        },
        "oauth_config": {
            "redirect_urls": [redirect_url(public_url)],
            "scopes": {"bot": BOT_SCOPES}
        },
        "settings": {
            "event_subscriptions": {
                "request_url": events_url(public_url, agent),
                "bot_events": BOT_EVENTS
            },
            "socket_mode_enabled": false
        }
    })
}

/// `s` as a URL query value.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// The link the operator opens to install an app: Slack's
/// `oauth/v2/authorize` on `slack_url` (`https://slack.com`).
#[must_use]
pub fn authorize_url(slack_url: &str, client_id: &str, state: &str, redirect: &str) -> String {
    format!(
        "{slack_url}/oauth/v2/authorize?client_id={}&scope={}&state={}&redirect_uri={}",
        encode(client_id),
        encode(&BOT_SCOPES.join(",")),
        encode(state),
        encode(redirect)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_points_slack_at_the_agents_public_paths() {
        let m = manifest("pm", "Project Manager", "https://fleet.exe.xyz");
        assert_eq!(m["display_information"]["name"], "Project Manager");
        assert_eq!(m["features"]["bot_user"]["display_name"], "Project Manager");
        assert_eq!(m["features"]["app_home"]["messages_tab_enabled"], true);
        assert_eq!(m["features"]["app_home"]["messages_tab_read_only_enabled"], false);
        assert_eq!(m["oauth_config"]["redirect_urls"][0], "https://fleet.exe.xyz/slack/oauth");
        let events = &m["settings"]["event_subscriptions"];
        assert_eq!(events["request_url"], "https://fleet.exe.xyz/slack/events/pm");
        assert_eq!(events["bot_events"].as_array().unwrap().len(), 4);
        assert_eq!(m["settings"]["socket_mode_enabled"], false);
        assert_eq!(m["oauth_config"]["scopes"]["bot"].as_array().unwrap().len(), 12);
    }

    #[test]
    fn the_install_link_encodes_every_value() {
        let url = authorize_url("https://slack.com", "1.2", "s t", "https://f.exe.xyz/slack/oauth");
        assert!(url.starts_with("https://slack.com/oauth/v2/authorize?client_id=1.2&scope=chat%3Awrite%2Cusers%3Aread"), "{url}");
        assert!(url.ends_with("&state=s%20t&redirect_uri=https%3A%2F%2Ff.exe.xyz%2Fslack%2Foauth"));
    }
}
