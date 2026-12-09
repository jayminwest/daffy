//! Provider settings and the API key.

use std::fmt;
use std::time::Duration;

use crate::Error;

/// The env var that holds the `OpenRouter` key in M0-M2.
pub const KEY_VAR: &str = "OPENROUTER_API_KEY";

/// The definition's `[provider]` table (`core/provider.md`, "Config").
pub type ProviderConfig = crate::definition::Provider;

/// True when `reported`, the upstream name in a response, is the `pinned`
/// slug. `OpenRouter` reports display names (`Amazon Bedrock`) and takes slugs
/// (`amazon-bedrock`, `google-vertex/global`). The name matches when its
/// kebab-case form equals the slug's provider part, or is its first words
/// (`Google` for `google-vertex`).
#[must_use]
pub fn upstream_matches(pinned: &str, reported: &str) -> bool {
    let slug = pinned.split('/').next().unwrap_or_default().to_ascii_lowercase();
    let name: Vec<String> = reported
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let name = name.join("-");
    !name.is_empty() && (slug == name || slug.starts_with(&format!("{name}-")))
}

/// True when `base_url` is `OpenRouter`'s own API, which takes the key
/// (M0-M2). Any other URL is fleetd's proxy (M3): agentd sends no key there.
#[must_use]
pub fn takes_key(base_url: &str) -> bool {
    let rest = base_url.split_once("://").map_or(base_url, |(_, r)| r);
    let host = rest.split(['/', ':', '?']).next().unwrap_or_default().to_ascii_lowercase();
    host == "openrouter.ai" || host.ends_with(".openrouter.ai")
}

/// How long a cache breakpoint lives (R10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheTtl {
    FiveMinutes,
    #[default]
    OneHour,
}

impl CacheTtl {
    /// The TTL for the definition's `cache_ttl`. Only 5 min and 1 h exist.
    #[must_use]
    pub fn from_duration(d: Duration) -> Option<Self> {
        match d.as_secs() {
            300 => Some(Self::FiveMinutes),
            3600 => Some(Self::OneHour),
            _ => None,
        }
    }

    /// The wire value: `5m` or `1h`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FiveMinutes => "5m",
            Self::OneHour => "1h",
        }
    }
}

/// The model key. It never prints: `Debug` shows `ApiKey(***)`.
#[derive(Clone)]
pub struct ApiKey(String);

impl ApiKey {
    /// Wrap a key.
    #[must_use]
    pub fn new(key: String) -> Self {
        Self(key)
    }

    /// The key text, for the `Authorization` header only.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    /// Read [`KEY_VAR`] and remove it from this process's environment, so no
    /// tool or hook inherits it.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] when the variable is unset or empty.
    ///
    /// # Safety
    ///
    /// Call it at start, before the process starts other threads: removing an
    /// env var races with any thread that reads the environment.
    #[expect(
        unsafe_code,
        reason = "removing an env var is unsafe since edition 2024; the spec requires it"
    )]
    pub unsafe fn take_from_env() -> Result<Self, Error> {
        let key = std::env::var(KEY_VAR).unwrap_or_default();
        // SAFETY: the caller guarantees that no other thread reads or writes
        // the environment now.
        unsafe { std::env::remove_var(KEY_VAR) };
        if key.trim().is_empty() {
            return Err(Error::NotFound {
                what: KEY_VAR.into(),
                hint: Some(format!(
                    "export {KEY_VAR}=<your OpenRouter key> before you start agentd"
                )),
            });
        }
        Ok(Self(key))
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(***)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_ttl_maps_from_the_definition() {
        assert_eq!(CacheTtl::from_duration(Duration::from_hours(1)), Some(CacheTtl::OneHour));
        assert_eq!(
            CacheTtl::from_duration(Duration::from_mins(5)).map(CacheTtl::as_str),
            Some("5m")
        );
        assert_eq!(CacheTtl::from_duration(Duration::from_mins(7)), None);
        assert_eq!(CacheTtl::default().as_str(), "1h");
    }

    #[test]
    fn upstream_names_match_their_slugs() {
        assert!(upstream_matches("amazon-bedrock", "Amazon Bedrock"));
        assert!(upstream_matches("anthropic", "Anthropic"));
        assert!(upstream_matches("google-vertex/global", "Google"));
        assert!(!upstream_matches("anthropic", "Amazon Bedrock"));
        assert!(!upstream_matches("anthropic", ""));
    }

    #[test]
    fn only_openrouter_takes_the_key() {
        assert!(takes_key("https://openrouter.ai/api/v1"));
        assert!(takes_key("https://api.OpenRouter.ai:443/v1"));
        assert!(!takes_key("https://fleetd.int.exe.xyz/v1"));
        assert!(!takes_key("https://openrouter.ai.example.com/v1"));
        assert!(!takes_key("http://127.0.0.1:8000/v1"));
    }

    #[test]
    fn the_key_never_prints() {
        let key = ApiKey::new("sk-secret".into());
        assert_eq!(format!("{key:?}"), "ApiKey(***)");
        assert_eq!(key.expose(), "sk-secret");
    }
}
