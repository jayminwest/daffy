//! agentd's exit codes (`agentd/startup.md`, "Exit codes"): one table for
//! agentd, which exits with them, and fleetd, which names them in alerts.
//! Codes 0-5 follow the CLI contract; 6 and 7 are agentd's own, so fleetd
//! can tell them apart.

/// Clean stop (SIGTERM).
pub const OK: u8 = 0;
/// An error with no other code.
pub const ERROR: u8 = 1;
/// Bad arguments.
pub const USAGE: u8 = 2;
/// No `agent.db` in the data directory.
pub const NOT_FOUND: u8 = 3;
/// The lock is held, or `init` found a DB.
pub const CONFLICT: u8 = 4;
/// `init` only: the definition is not valid.
pub const INVALID: u8 = 5;
/// `check_versions` failed: the log is newer than the binary.
pub const LOG_TOO_NEW: u8 = 6;
/// `check_integrity` failed.
pub const DB_CORRUPT: u8 = 7;

/// Every code with its name, in code order.
pub const TABLE: [(u8, &str); 8] = [
    (OK, "ok"),
    (ERROR, "error"),
    (USAGE, "usage"),
    (NOT_FOUND, "not_found"),
    (CONFLICT, "conflict"),
    (INVALID, "invalid"),
    (LOG_TOO_NEW, "log_too_new"),
    (DB_CORRUPT, "db_corrupt"),
];

/// The name of exit status `code`. A status agentd never exits with
/// (a signal, a negative value) is `error`.
#[must_use]
pub fn name(code: i32) -> &'static str {
    TABLE.iter().find(|(c, _)| i32::from(*c) == code).map_or("error", |(_, n)| n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_has_its_spec_name_and_unknown_codes_are_error() {
        for (i, (code, name)) in TABLE.iter().enumerate() {
            assert_eq!(usize::from(*code), i);
            assert_eq!(super::name(i32::from(*code)), *name);
        }
        assert_eq!(name(7), "db_corrupt");
        assert_eq!((name(8), name(-1), name(143)), ("error", "error", "error"));
    }
}
