//! The Slack half of the inbound task (`agentd/channels/slack.md`,
//! "Inbound"): the item of a `slack` row, with the names it mentions, and
//! the agent's own bot user id.
//!
//! The poll, the ack and the backoff are the shared dispatcher's
//! (`crate::channels::inbound`), which also builds the `dashboard` items and
//! the `procedure` notices of the same queue. It runs for every agent with
//! `--fleetd`, so an agent with neither channel still gets its `procedure`
//! notices.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::fleet::inbound::Item;
use daffy_core::log::payloads::InboxItem;
use daffy_core::slack::{FAMILY, item, mentions};

use super::Inner;
use crate::channels::inbound::Handler;

const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_mins(1);

impl Handler for Inner {
    fn families(&self) -> &'static [&'static str] {
        &[FAMILY]
    }

    fn item<'a>(
        &'a self,
        it: &'a Item,
        agents: &'a BTreeMap<String, String>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<InboxItem>, String>> + Send + 'a>> {
        Box::pin(async move {
            let mut names = BTreeMap::new();
            let text = it.event["text"].as_str().unwrap_or_default();
            let user = it.event["user"].as_str().map(str::to_owned);
            for id in user.into_iter().chain(mentions(text)) {
                if !agents.contains_key(&id)
                    && !names.contains_key(&id)
                    && let Some(n) = self.name(&id).await
                {
                    names.insert(id, n);
                }
            }
            // An event that makes no item is acked too: it never will.
            Ok(item(&it.event, agents, &names).ok())
        })
    }
}

/// The adapter's own bot user id: `auth.test` through the `slack-<agent>`
/// integration, whose `user_id` it is. A failure (no integration yet,
/// Slack down) is tried again with the polls' backoff. While the definition
/// does not enable `slack` (the task runs for `dashboard`), it waits.
pub(super) async fn learn_bot(inner: Arc<Inner>) {
    let mut backoff = FIRST_BACKOFF;
    loop {
        if inner.settings().slack()
            && let Ok(v) = inner.web.call("auth.test", &[]).await
            && let Some(id) = v["user_id"].as_str().filter(|s| !s.is_empty())
        {
            *inner.bot.write().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(id.to_owned());
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}
