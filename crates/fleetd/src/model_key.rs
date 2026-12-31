//! The model provider key for the direct model proxy: fleetd sends it as
//! `Authorization: Bearer <key>` only on the request it forwards to
//! `Settings::upstream` (`fleetd/model-proxy.md`, "Forwarding"). No log,
//! error or `Debug` output holds a byte of it.
//!
//! - `--model-key-file <FILE>` names the file; a path that cannot be read
//!   or holds only whitespace stops the start with an error that names the
//!   path, never the key.
//! - Without the flag, `$CREDENTIALS_DIRECTORY/model-key`
//!   (`LoadCredential=`) is read when present and not blank; a missing or
//!   blank file is no key.
//! - With no key, the forwarded request carries no `Authorization` header,
//!   and a client's own `Authorization` is never forwarded.

use std::fmt;
use std::path::Path;

/// The credential's name in `$CREDENTIALS_DIRECTORY` (`LoadCredential=`).
pub const CREDENTIAL: &str = "model-key";

/// The provider key. Its `Debug` shows no byte of it.
#[derive(Clone, PartialEq, Eq)]
pub struct ModelKey(String);

impl ModelKey {
    /// A key from `key`, trimmed; `None` when it is blank.
    #[must_use]
    pub fn new(key: &str) -> Option<Self> {
        let key = key.trim();
        if key.is_empty() { None } else { Some(Self(key.to_owned())) }
    }

    /// The key text, for the `Authorization` header only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ModelKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ModelKey(<redacted>)")
    }
}

/// The key of `--model-key-file`, or `$CREDENTIALS_DIRECTORY/model-key`.
///
/// # Errors
///
/// A `--model-key-file` that cannot be read, or is empty after trimming;
/// the error names the path, never the key.
pub fn load(file: Option<&Path>, credentials: Option<&Path>) -> Result<Option<ModelKey>, String> {
    if let Some(path) = file {
        let text = std::fs::read_to_string(path).map_err(|e| {
            format!(
                "fleetd: cannot read --model-key-file {}: {e}\nhint: give a file holding the \
                 provider key",
                path.display()
            )
        })?;
        return ModelKey::new(text.as_str()).map(Some).ok_or_else(|| {
            format!(
                "fleetd: --model-key-file {} is empty\nhint: write the provider key to it",
                path.display()
            )
        });
    }
    let Some(dir) = credentials else { return Ok(None) };
    let raw = std::fs::read_to_string(dir.join(CREDENTIAL)).ok();
    Ok(raw.and_then(|text| ModelKey::new(text.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_given_is_read_trimmed_and_must_not_be_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model-key");
        std::fs::write(&path, "  sk-test-1\n").unwrap();
        let key = load(Some(path.as_path()), None).unwrap().unwrap();
        assert_eq!(key.expose(), "sk-test-1");
        std::fs::write(&path, " \n\t").unwrap();
        let err = load(Some(path.as_path()), None).unwrap_err();
        assert!(err.contains("--model-key-file") && err.contains("empty"), "{err}");
        let missing = dir.path().join("nope");
        let err = load(Some(missing.as_path()), None).unwrap_err();
        assert!(err.contains("cannot read --model-key-file"), "{err}");
        assert!(!err.contains("sk-test-1"), "{err}");
    }

    #[test]
    fn the_credentials_directory_is_read_only_when_present_and_not_blank() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(None, None).unwrap().is_none(), "no directory");
        assert!(load(None, Some(dir.path())).unwrap().is_none(), "no file");
        std::fs::write(dir.path().join(CREDENTIAL), "\n  \n").unwrap();
        assert!(load(None, Some(dir.path())).unwrap().is_none(), "blank file");
        std::fs::write(dir.path().join(CREDENTIAL), "sk-creds\n").unwrap();
        let key = load(None, Some(dir.path())).unwrap().unwrap();
        assert_eq!(key.expose(), "sk-creds");
    }

    #[test]
    fn debug_never_prints_the_key() {
        let key = ModelKey::new("sk-debug-secret").unwrap();
        let shown = format!("{key:?}");
        assert_eq!(shown, "ModelKey(<redacted>)");
        assert!(!shown.contains("sk-debug-secret"));
    }
}
