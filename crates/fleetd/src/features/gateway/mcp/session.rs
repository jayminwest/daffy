//! [`Live`]: a kept MCP session, ended with an HTTP DELETE of its
//! `Mcp-Session-Id` when fleetd replaces it (MCP Streamable HTTP, "Session
//! Management"), so a refresh leaves no session behind on the backend.

use std::sync::atomic::{AtomicBool, Ordering};

use daffy_core::fleet::gateway::mcp::{SESSION, VERSION};

use super::post::Session;
use crate::features::gateway::backend::Bearer;

/// A session and what its DELETE needs. The client keeps it in an `Arc`:
/// each request holds one, so a session replaced while a request runs in
/// it ends when that request ends, not under it.
pub(super) struct Live {
    pub session: Session,
    pub url: String,
    /// A `github-app` backend's credential, sent on the DELETE too.
    pub bearer: Option<Bearer>,
    pub http: reqwest::Client,
    /// Ended, or dropped by the backend (a 404 or 400 to its id): no DELETE.
    pub ended: AtomicBool,
}

impl Live {
    /// The DELETE of this session, if it has an id and is not ended.
    fn delete(&self) -> Option<reqwest::RequestBuilder> {
        let sid = self.session.id.as_deref()?;
        if self.ended.swap(true, Ordering::Relaxed) {
            return None;
        }
        let mut req = self.http.delete(&self.url).header(SESSION, sid);
        if let Some(b) = &self.bearer {
            req = req.bearer_auth(b.secret());
        }
        Some(req.header(VERSION, &self.session.version))
    }

    /// Ends the session now. Its answer does not matter: a server that
    /// does not allow a DELETE answers 405, and its session times out.
    pub(super) async fn end(self) {
        if let Some(req) = self.delete() {
            let _ = req.send().await;
        }
    }
}

impl Drop for Live {
    /// The last request in a replaced session ends it, off that request.
    fn drop(&mut self) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        if let Some(req) = self.delete() {
            rt.spawn(async move {
                let _ = req.send().await;
            });
        }
    }
}
