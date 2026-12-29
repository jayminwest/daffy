//! `daffy fleet send <to> <text>` (`fleetd/chat.md`, "Callers and routes"):
//! the operator's message to an agent's DM, to a room or into a thread,
//! through fleetd's control socket. The socket serves only the operator's
//! uid, so the message posts as the operator.
//!
//! The attachments go with the request, base64: fleetd stores them
//! content-addressed before it posts, and one `msg_id` makes a retry one
//! message (O22). A file that cannot be read posts nothing.

use std::path::{Path, PathBuf};

use daffy_core::control::ErrorBody;
use serde_json::{Value, json};

use crate::client::Remote;
use crate::fleet::FleetClient;

#[derive(clap::Args)]
pub struct Send {
    /// An agent's DM (pm), a room (room:daffy) or a thread (room:daffy/398)
    pub to: String,
    /// The message; several words are joined with spaces
    #[arg(required = true, num_args = 1..)]
    pub text: Vec<String>,
    /// A file to attach; repeat for more (at most 10, at most 20 MB each)
    #[arg(long, short = 'f', value_name = "PATH")]
    pub file: Vec<PathBuf>,
    /// One id for this send: a retry with the same id posts one message
    #[arg(long, value_name = "ID")]
    pub msg_id: Option<String>,
}

impl Send {
    /// The message through `chat_send`, and the line that names it.
    ///
    /// # Errors
    ///
    /// A file that cannot be read, fleetd's refusal, or `fleetd_down`.
    pub fn execute(&self, fleet: &FleetClient) -> Result<(Value, String), Remote> {
        let mut files = Vec::with_capacity(self.file.len());
        for path in &self.file {
            files.push(read(path)?);
        }
        let msg_id = self
            .msg_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let args =
            json!({"to": self.to, "text": self.text.join(" "), "files": files, "msg_id": msg_id});
        let answer = fleet.call("chat_send", args)?;
        let id = answer["id"].as_i64().unwrap_or_default();
        let conv = answer["conv"].as_str().unwrap_or_default();
        Ok((answer, format!("sent {id} to {conv}")))
    }
}

/// One attachment as the op takes it: its name and its bytes in base64.
/// fleetd takes the type from the name's extension.
fn read(path: &Path) -> Result<Value, Remote> {
    let data = std::fs::read(path).map_err(|e| unreadable(path, &e))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("attachment").to_owned();
    Ok(json!({"name": name, "data": b64(data.as_slice())}))
}

/// `cannot read <path>: <error>. Nothing was posted.`
fn unreadable(path: &Path, e: &std::io::Error) -> Remote {
    let error = format!("cannot read {}: {e}. Nothing was posted.", path.display());
    Remote(ErrorBody::new("invalid", error, None))
}

/// `data` in standard base64, as the op's `files[].data`.
fn b64(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_becomes_its_name_and_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        std::fs::write(&path, b"png").unwrap();
        let file = read(&path).unwrap();
        assert_eq!(file["name"], "shot.png");
        assert_eq!(file["data"], "cG5n");
    }

    #[test]
    fn a_file_that_is_not_there_posts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.png");
        let Remote(body) = read(&missing).unwrap_err();
        assert_eq!(body.code, "invalid");
        assert!(body.error.starts_with("cannot read "), "{}", body.error);
        assert!(body.error.ends_with(". Nothing was posted."), "{}", body.error);
    }
}
