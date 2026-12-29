//! The ref updates at the start of a push's body (`git-receive-pack`
//! request, protocol v0 and v1): pkt-lines of `<old> <new> <ref>`, the
//! first with `\0<capabilities>`, maybe after `shallow <oid>` lines, then
//! a flush (`0000`) and the pack. fleetd reads them for `git_pushed` and
//! forwards the bytes unchanged.

use serde::{Deserialize, Serialize};

/// The most bytes of a push's body that may come before the flush that
/// ends its ref updates. A longer list is refused.
pub const COMMANDS_MAX: usize = 64 * 1024;

/// One ref update of a push: an all-zero `old` creates the ref, an
/// all-zero `new` deletes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefUpdate {
    #[serde(rename = "ref")]
    pub name: String,
    pub old: String,
    pub new: String,
}

/// Why a push's prefix is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackError {
    /// No flush within [`COMMANDS_MAX`] bytes.
    #[error("the ref updates of a push are at most {} bytes", COMMANDS_MAX)]
    TooLong,
    /// Not git's ref updates.
    #[error("the push does not start with git's ref updates: {0}")]
    Invalid(String),
}

/// The ref updates in `prefix`, the first bytes of a push's body, or
/// `None` while `prefix` ends before their flush (a cut prefix: read
/// more). Pure.
///
/// # Errors
///
/// [`PackError::TooLong`] when no flush comes within [`COMMANDS_MAX`]
/// bytes; [`PackError::Invalid`] for anything that is not pkt-lines of
/// ref updates (a signed push's `push-cert` included).
pub fn receive_pack_commands(prefix: &[u8]) -> Result<Option<Vec<RefUpdate>>, PackError> {
    let mut at = 0;
    let mut updates = Vec::new();
    loop {
        if at >= COMMANDS_MAX {
            return Err(PackError::TooLong);
        }
        let Some(head) = prefix.get(at..at + 4) else { return cut(prefix) };
        let len = pkt_len(head)
            .ok_or_else(|| invalid(format!("bad pkt-line length {:?}", ascii(head))))?;
        if len == 0 {
            return Ok(Some(updates));
        }
        if len < 4 {
            return Err(invalid(format!("a {len:04x} pkt-line before the flush")));
        }
        let Some(line) = prefix.get(at + 4..at + len) else { return cut(prefix) };
        at += len;
        if let Some(update) = command(line)? {
            updates.push(update);
        }
    }
}

/// The length of the pkt-line whose four-byte header is `head`: exactly
/// four hex digits. `from_str_radix` alone reads `+000` as 0, a flush.
fn pkt_len(head: &[u8]) -> Option<usize> {
    if head.len() != 4 || !head.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    std::str::from_utf8(head).ok().and_then(|h| usize::from_str_radix(h, 16).ok())
}

/// `None`, or [`PackError::TooLong`] when `prefix` holds the cap already.
fn cut(prefix: &[u8]) -> Result<Option<Vec<RefUpdate>>, PackError> {
    if prefix.len() >= COMMANDS_MAX { Err(PackError::TooLong) } else { Ok(None) }
}

/// One pkt-line's payload: a ref update, or `None` for a `shallow` line.
fn command(line: &[u8]) -> Result<Option<RefUpdate>, PackError> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let text = line.split(|b| *b == 0).next().unwrap_or_default();
    let text =
        std::str::from_utf8(text).map_err(|_| invalid("a ref update is not UTF-8".into()))?;
    if text.starts_with("shallow ") {
        return Ok(None);
    }
    if text.starts_with("push-cert") {
        return Err(invalid("a signed push (push-cert) is not supported".into()));
    }
    let mut parts = text.splitn(3, ' ');
    let (old, new, name) = (parts.next(), parts.next(), parts.next());
    match (old, new, name) {
        (Some(old), Some(new), Some(name)) if oid(old) && oid(new) && !name.is_empty() => {
            Ok(Some(RefUpdate { name: name.to_owned(), old: old.to_owned(), new: new.to_owned() }))
        }
        _ => Err(invalid(format!("not <old> <new> <ref>: {:?}", ascii(line)))),
    }
}

/// An object id: 40 (SHA-1) or 64 (SHA-256) lowercase hex digits.
fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn invalid(why: String) -> PackError {
    PackError::Invalid(why)
}

/// At most 80 bytes of `bytes`, for an error text.
fn ascii(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len().min(80)]).into_owned()
}
