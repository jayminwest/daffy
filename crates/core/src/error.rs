//! Typed errors. Every failure the core can report has a stable code, so front
//! ends map it to an exit code or a status without parsing messages. Add a
//! variant only when a caller needs to tell it apart from the others.

/// Result alias for the core.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A failure a caller can act on.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A named thing does not exist.
    #[error("{what} not found")]
    NotFound { what: String, hint: Option<String> },
    /// The thing exists or is in the wrong state for the request.
    #[error("{message}")]
    Conflict { message: String, hint: Option<String> },
    /// The input was understood but rejected.
    #[error("{message}")]
    Invalid { message: String, hint: Option<String> },
}

impl Error {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "not_found",
            Self::Conflict { .. } => "conflict",
            Self::Invalid { .. } => "invalid",
        }
    }

    /// What the caller can do about it, if anything.
    #[must_use]
    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::NotFound { hint, .. }
            | Self::Conflict { hint, .. }
            | Self::Invalid { hint, .. } => hint.as_deref(),
        }
    }
}

/// `e` and each error below it, joined with `": "`: the whole chain in one
/// line, where `e`'s own text often hides the cause (a reqwest error says
/// only "error sending request").
#[must_use]
pub fn source_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(inner) = cur {
        s.push_str(": ");
        s.push_str(&inner.to_string());
        cur = inner.source();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable() {
        let hint = None;
        assert_eq!(Error::NotFound { what: "x".into(), hint: hint.clone() }.code(), "not_found");
        assert_eq!(Error::Conflict { message: "x".into(), hint: hint.clone() }.code(), "conflict");
        assert_eq!(Error::Invalid { message: "x".into(), hint }.code(), "invalid");
    }

    /// An error whose text hides its cause, as a reqwest error does.
    #[derive(Debug, thiserror::Error)]
    #[error("send failed")]
    struct Wrap(#[source] std::io::Error);

    #[test]
    fn source_chain_joins_each_cause_in_order() {
        let outer = Wrap(std::io::Error::other("connection refused"));
        assert_eq!(source_chain(&outer), "send failed: connection refused");
        assert_eq!(source_chain(&std::io::Error::other("alone")), "alone");
    }

    #[test]
    fn not_found_names_the_thing() {
        let err = Error::NotFound { what: "project ada".into(), hint: None };
        assert_eq!(err.to_string(), "project ada not found");
        assert_eq!(err.hint(), None);
    }
}
