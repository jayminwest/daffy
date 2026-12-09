//! The edge secret (`fleetd/auth.md`, "Edge secret", daffy-435929): the
//! `fleetd` peer integration adds `Authorization: Bearer <secret>`, which
//! only root on the fleet VM and exe.dev hold. Every request that carries
//! `X-Exedev-Source-Vm`, from any peer address, loopback included, needs
//! exactly one `Authorization` value (a comma-joined header counts each
//! part) that is the current or the previous
//! secret ([`EdgeSecrets::check`]). A request without the header is not
//! checked: it is no agent.
//!
//! No byte of a secret is in a `Debug`, a [`EdgeCheck::line`] or an error
//! text. The compare is constant-time ([`same`]).

use std::fmt;

/// The header the edge sets from the integration's `--bearer`.
pub const AUTHORIZATION: &str = "authorization";

/// The current secret at rest on the fleet VM: root's, 0600.
pub const SECRET_FILE: &str = "/etc/daffy/edge-secret";

/// The previous secret during a rotation, until `retire`.
pub const PREVIOUS_FILE: &str = "/etc/daffy/edge-secret.previous";

/// The current secret's name in `$CREDENTIALS_DIRECTORY` (`LoadCredential=`).
pub const CREDENTIAL: &str = "edge-secret";

/// The previous secret's name in `$CREDENTIALS_DIRECTORY`.
pub const PREVIOUS_CREDENTIAL: &str = "edge-secret.previous";

/// The refusal's text (`fleetd/auth.md`, "Answer").
pub const REFUSED: &str =
    "edge secret missing or wrong: see docs/runbooks (daffy fleet edge-secret)";

/// The event name of a refusal in fleetd's journal.
pub const REFUSED_EVENT: &str = "edge_secret_refused";

/// fleetd's record, in its data directory, of the last request the current
/// secret passed: the unix time in seconds and a newline. `daffy fleet
/// edge-secret retire` reads it.
pub const MATCHED_CURRENT_FILE: &str = "edge-secret-matched-current";

/// fleetd's record of the last request the previous secret passed.
pub const MATCHED_PREVIOUS_FILE: &str = "edge-secret-matched-previous";

/// The record file of a match of `m` in fleetd's data directory.
#[must_use]
pub fn matched_file(m: Matched) -> &'static str {
    match m {
        Matched::Current => MATCHED_CURRENT_FILE,
        Matched::Previous => MATCHED_PREVIOUS_FILE,
    }
}

/// `true` for the text of a secret that `daffy fleet edge-secret` makes:
/// exactly 64 lowercase hex digits.
#[must_use]
pub fn is_secret(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The secrets fleetd accepts: the current one and, during a rotation, the
/// previous one. Each is trimmed; an empty one is none. Its `Debug` shows
/// which are set, never a byte of one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EdgeSecrets {
    current: Option<String>,
    previous: Option<String>,
}

impl fmt::Debug for EdgeSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |set: bool| if set { "<redacted>" } else { "none" };
        f.debug_struct("EdgeSecrets")
            .field("current", &shown(self.current.is_some()))
            .field("previous", &shown(self.previous.is_some()))
            .finish()
    }
}

fn secret(text: Option<&str>) -> Option<String> {
    text.map(str::trim).filter(|s| !s.is_empty()).map(Into::into)
}

impl EdgeSecrets {
    /// The secrets of the two files' texts; `None` or a blank text is no
    /// secret.
    #[must_use]
    pub fn new(current: Option<&str>, previous: Option<&str>) -> Self {
        Self { current: secret(current), previous: secret(previous) }
    }

    /// `true` when fleetd has no secret at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.current.is_none() && self.previous.is_none()
    }

    /// `true` when a previous secret is loaded (a rotation is under way).
    #[must_use]
    pub fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    /// The verdict on a request's `Authorization` values. A value counts
    /// once per comma-joined part (`Bearer a, Bearer b` is two), so a
    /// joined header is a duplicate, as two headers are. Each accepted
    /// secret is compared, also after a match, so the time does not tell
    /// which one matched.
    #[must_use]
    pub fn check(&self, authorization: &[&[u8]]) -> EdgeCheck {
        let values = authorization.iter().map(|v| v.split(|b| *b == b',').count()).sum();
        let verdict = match authorization {
            _ if self.is_empty() => Err(EdgeReason::NoSecret),
            [] => Err(EdgeReason::Missing),
            [_] if values > 1 => Err(EdgeReason::Duplicate),
            [one] => {
                let token = bearer(one).unwrap_or_default();
                let current = self.current.as_deref().is_some_and(|s| same(token, s.as_bytes()));
                let previous = self.previous.as_deref().is_some_and(|s| same(token, s.as_bytes()));
                match (current, previous) {
                    (true, _) => Ok(Matched::Current),
                    (false, true) => Ok(Matched::Previous),
                    (false, false) => Err(EdgeReason::Wrong),
                }
            }
            _ => Err(EdgeReason::Duplicate),
        };
        EdgeCheck { values, verdict }
    }
}

/// The token of `Bearer <token>` (the scheme in any case); `None` for
/// another scheme or no token.
fn bearer(value: &[u8]) -> Option<&[u8]> {
    let value = value.trim_ascii();
    let (scheme, rest) = value.split_at_checked(6)?;
    let spaced = rest.first().is_some_and(u8::is_ascii_whitespace);
    let token = rest.trim_ascii();
    (scheme.eq_ignore_ascii_case(b"bearer") && spaced && !token.is_empty()).then_some(token)
}

/// `a == b` in a time that depends only on their lengths: a secret's
/// length is not secret (64 hex digits), its bytes are.
#[must_use]
pub fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// Which accepted secret a request had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matched {
    Current,
    Previous,
}

/// Why a request with `X-Exedev-Source-Vm` has no right edge secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeReason {
    /// fleetd loaded no secret (no file, or an empty one): under enforce,
    /// every such request is refused (fail closed).
    NoSecret,
    /// No `Authorization`.
    Missing,
    /// More than one `Authorization` value, as headers or comma-joined in
    /// one: one may be the client's.
    Duplicate,
    /// One value, but not `Bearer <an accepted secret>`.
    Wrong,
}

impl EdgeReason {
    /// The word in the journal line. Never rename one: the runbook greps it.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::NoSecret => "no_secret_loaded",
            Self::Missing => "missing",
            Self::Duplicate => "duplicate",
            Self::Wrong => "wrong",
        }
    }
}

/// The edge check of one request: how many `Authorization` values it had,
/// and the verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeCheck {
    pub values: usize,
    pub verdict: Result<Matched, EdgeReason>,
}

impl EdgeCheck {
    /// The outcome's word: the reason of a refusal, else which secret
    /// matched. fleetd coalesces its lines per VM and outcome.
    #[must_use]
    pub fn outcome(&self) -> &'static str {
        match self.verdict {
            Ok(Matched::Current) => "current",
            Ok(Matched::Previous) => "previous",
            Err(reason) => reason.word(),
        }
    }

    /// `true` when this check has a journal line: all but a request that
    /// the current secret passed under enforce (no line per good request).
    /// A match of the previous one has a line also under enforce, so a
    /// rotation shows who still sends it.
    #[must_use]
    pub fn logged(&self, enforce: bool) -> bool {
        !(enforce && self.verdict == Ok(Matched::Current))
    }

    /// The journal line of this check of a request from `peer` that claims
    /// VM `vm`, with `enforce`; `None` when not [`EdgeCheck::logged`].
    /// `repeats` is how many like lines (same VM, same outcome) fleetd did
    /// not write since its last one; above 0 it ends the line. It holds the
    /// count of `Authorization` values and which secret matched, never a
    /// value:
    ///
    /// `edge_secret_refused vm=pm peer=127.0.0.1:4711 reason=wrong values=1 enforce=true`
    ///
    /// `edge_secret_ok vm=pm peer=127.0.0.1:47 matched=current values=1 enforce=false repeats=4`
    #[must_use]
    pub fn line(&self, vm: &str, peer: &str, enforce: bool, repeats: u64) -> Option<String> {
        if !self.logged(enforce) {
            return None;
        }
        let vm = vm.escape_debug().to_string();
        let vm = if vm.is_empty() { "-".to_owned() } else { vm };
        let values = self.values;
        let outcome = self.outcome();
        let (event, field) = match self.verdict {
            Err(_) => (REFUSED_EVENT, "reason"),
            Ok(_) => ("edge_secret_ok", "matched"),
        };
        let repeats = if repeats > 0 { format!(" repeats={repeats}") } else { String::new() };
        Some(format!(
            "{event} vm={vm} peer={peer} {field}={outcome} values={values} enforce={enforce}\
             {repeats}\n"
        ))
    }

    /// `true` when the request must get the 401: refused, under enforce.
    #[must_use]
    pub fn refuses(&self, enforce: bool) -> bool {
        enforce && self.verdict.is_err()
    }
}

#[cfg(test)]
mod tests;
