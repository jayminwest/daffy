//! agentd's exit codes and the full error it writes before a non-zero exit
//! (`agentd/startup.md`, "Exit codes"). The codes are in
//! [`daffy_core::exit`], which fleetd shares.

use std::io::Write;
use std::path::Path;

use daffy_core::log::LogError;

pub use daffy_core::exit::{
    CONFLICT, DB_CORRUPT, ERROR, INVALID, LOG_TOO_NEW, NOT_FOUND, OK, USAGE,
};

/// A failed check: the code, what failed with the values that failed it,
/// and the operator action from the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub code: u8,
    /// The check that failed, for example `step 4 (versions)`.
    pub check: String,
    /// What failed, with the values (path, field, kind).
    pub error: String,
    /// What the operator does next.
    pub hint: String,
}

impl Exit {
    #[must_use]
    pub fn new(code: u8, check: &str, error: impl Into<String>, hint: impl Into<String>) -> Self {
        Self { code, check: check.to_owned(), error: error.into(), hint: hint.into() }
    }

    /// A log failure in `check`, mapped by its stable code. `data` is the
    /// data directory the hints name.
    #[must_use]
    pub fn log(check: &str, e: &LogError, data: &Path) -> Self {
        let dir = data.display();
        let (code, hint) = match e.code() {
            "not_found" => (
                NOT_FOUND,
                format!(
                    "run `agentd init --data {dir}` to make a new agent, or restore agent.db (agentd/replication.md, M3)"
                ),
            ),
            "conflict" => (CONFLICT, format!("stop the other agentd on {dir} first")),
            "log_too_new" => (LOG_TOO_NEW, "deploy a newer agentd binary".to_owned()),
            "db_corrupt" => (
                DB_CORRUPT,
                "restore agent.db from the fleetd replica (agentd/replication.md, M3)".to_owned(),
            ),
            _ => (ERROR, e.hint().unwrap_or("read the error above and fix its cause").to_owned()),
        };
        Self::new(code, check, e.to_string(), hint)
    }

    /// Writes the full error: `agentd: <check> failed: <error>` and the hint.
    pub fn write(&self, err: &mut dyn Write) {
        let _ = writeln!(err, "agentd: {} failed: {}\nhint: {}", self.check, self.error, self.hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_codes_map_to_exit_codes_with_the_table_action() {
        let data = Path::new("/d");
        let cases = [
            (LogError::NotFound { path: "/d/agent.db".into() }, NOT_FOUND, "agentd init --data /d"),
            (LogError::Locked { path: "/d/agentd.lock".into() }, CONFLICT, "stop the other agentd"),
            (LogError::TooNew { unknown: vec![("x".into(), 9)] }, LOG_TOO_NEW, "newer agentd"),
            (LogError::Corrupt { detail: "bad".into() }, DB_CORRUPT, "replica"),
            (LogError::Storage { detail: "io".into() }, ERROR, "fix its cause"),
        ];
        for (e, code, hint) in cases {
            let exit = Exit::log("step 2 (open)", &e, data);
            assert_eq!(exit.code, code, "{e}");
            assert!(exit.hint.contains(hint), "{}", exit.hint);
            let mut out = Vec::new();
            exit.write(&mut out);
            let text = String::from_utf8(out).unwrap();
            assert!(text.starts_with("agentd: step 2 (open) failed: "), "{text}");
            assert!(text.contains(&e.to_string()) && text.contains("\nhint: "), "{text}");
        }
    }
}
