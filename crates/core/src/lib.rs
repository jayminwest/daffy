//! A minimal runtime for running fleets of durable agents, each in its own VM.
//!
//! The core holds the domain logic. It does no terminal or process IO and knows
//! nothing about its front ends, so every consumer gets the same behavior and
//! the same errors.
//!
//! One `pub mod` line per module, in alphabetical order. A new module adds its
//! own line and re-exports only the names most callers use.

pub mod background;
pub mod channels;
pub mod children;
pub mod clock;
pub mod codemode;
pub mod compaction;
pub mod context;
pub mod control;
pub mod definition;
mod error;
pub mod exit;
pub mod failpoint;
pub mod files;
pub mod fleet;
pub mod hash;
pub mod hooks;
pub mod inbox;
pub mod log;
pub mod logline;
pub mod operator;
pub mod plugin;
pub mod procedure;
mod process;
pub mod provider;
pub mod proxy;
pub mod relay;
pub mod replica;
pub mod slack;
pub mod state;
pub mod step;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub mod timefmt;
pub mod tools;
pub mod types;
pub mod units;
pub mod wire;

pub use clock::{Clock, FakeClock, SystemClock};
pub use error::{Error, Result, source_chain};
pub use hash::Hash;
pub use types::{Seq, Timestamp};

/// Placeholder capability: replace it with the first real one.
///
/// # Errors
///
/// [`Error::Invalid`] when `name` is blank.
pub fn greet(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Invalid {
            message: "name is empty".into(),
            hint: Some("pass a non-empty name".into()),
        });
    }
    Ok(format!("hello, {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greets_a_trimmed_name() {
        assert_eq!(greet("  ada ").unwrap(), "hello, ada");
    }

    #[test]
    fn rejects_a_blank_name_as_invalid() {
        let err = greet("   ").unwrap_err();
        assert_eq!(err.code(), "invalid");
        assert!(err.hint().is_some());
    }
}
