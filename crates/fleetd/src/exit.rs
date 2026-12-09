//! fleetd's exit codes and the full error it writes before a non-zero exit
//! (`fleetd/supervision.md`, "Start"). The codes match agentd's where the
//! cause is the same: 4 the lock is held, 7 the DB is corrupt.

use std::io::Write;

use daffy_core::fleet::FleetError;

/// Clean stop (SIGTERM).
pub const OK: u8 = 0;
/// An error with no other code.
pub const ERROR: u8 = 1;
/// Bad arguments.
pub const USAGE: u8 = 2;
/// The data directory does not exist.
pub const NOT_FOUND: u8 = 3;
/// The lock is held: another fleetd runs on the data directory.
pub const CONFLICT: u8 = 4;
/// `fleet.db` cannot be opened, checked or migrated.
pub const DB_CORRUPT: u8 = 7;

/// A failed start step: the code, what failed with its values, and what the
/// operator does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub code: u8,
    /// The step that failed, for example `step 2 (db)`.
    pub check: String,
    pub error: String,
    pub hint: String,
}

impl Exit {
    #[must_use]
    pub fn new(code: u8, check: &str, error: impl Into<String>, hint: impl Into<String>) -> Self {
        Self { code, check: check.to_owned(), error: error.into(), hint: hint.into() }
    }

    /// A DB or lock failure in `check`, mapped by its stable code.
    #[must_use]
    pub fn fleet(check: &str, e: &FleetError) -> Self {
        let code = match e.code() {
            "conflict" => CONFLICT,
            "db_corrupt" => DB_CORRUPT,
            _ => ERROR,
        };
        let hint = e.hint().unwrap_or("read the error above and fix its cause");
        Self::new(code, check, e.to_string(), hint)
    }

    /// Writes `fleetd: <check> failed: <error>` and the hint.
    pub fn write(&self, err: &mut dyn Write) {
        let _ = writeln!(err, "fleetd: {} failed: {}\nhint: {}", self.check, self.error, self.hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_codes_map_to_exit_codes() {
        let cases = [
            (FleetError::Locked { path: "/d/fleetd.lock".into() }, CONFLICT, "other fleetd"),
            (FleetError::Corrupt { detail: "bad".into() }, DB_CORRUPT, "restore fleet.db"),
            (FleetError::Storage { detail: "io".into() }, ERROR, "journalctl -u fleetd"),
        ];
        for (e, code, hint) in cases {
            let exit = Exit::fleet("step 1 (lock)", &e);
            assert_eq!(exit.code, code, "{e}");
            assert!(exit.hint.contains(hint), "{}", exit.hint);
            let mut out = Vec::new();
            exit.write(&mut out);
            let text = String::from_utf8(out).unwrap();
            assert!(text.starts_with("fleetd: step 1 (lock) failed: "), "{text}");
            assert!(text.contains("\nhint: "), "{text}");
        }
    }
}
