//! Operator auth on `:8000` behind a reverse proxy (`fleetd/self-hosted.md`,
//! "Operator auth on `:8000` (Reverse-proxy identity)"): a TLS-terminating
//! proxy injects `X-Daffy-Proxy-Secret`, `X-Daffy-Operator-Id` and, when
//! known, `X-Daffy-Operator-Email`. [`verify_proxy_operator`] checks the
//! secret first (fail closed), then the operator id against the
//! [`Operators`] allowlist. No `X-Exedev-*` header is read in this mode.
//!
//! - No byte of a secret is in a `Debug` or an error text.
//! - A secret is at least [`MIN_SECRET_BYTES`] bytes; the compare is
//!   constant-time (as [`super::edge::same`]).
//! - In proxy mode fleetd listens on loopback only ([`is_loopback`],
//!   [`validate_proxy_startup`]).

use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;

pub use super::edge::Matched;

use super::edge;
use super::{Headers, Operators, User};

/// The current secret's name in `$CREDENTIALS_DIRECTORY` (`LoadCredential=`).
pub const CREDENTIAL: &str = "proxy-secret";

/// The previous secret's name in `$CREDENTIALS_DIRECTORY`, during a rotation.
pub const PREVIOUS_CREDENTIAL: &str = "proxy-secret.previous";

/// The shortest accepted secret, in bytes.
pub const MIN_SECRET_BYTES: usize = 32;

/// The header carrying the shared secret.
pub const HEADER_SECRET: &str = "x-daffy-proxy-secret";

/// The header carrying the operator's stable id.
pub const HEADER_OPERATOR_ID: &str = "x-daffy-operator-id";

/// The header carrying the operator's display email (optional).
pub const HEADER_OPERATOR_EMAIL: &str = "x-daffy-operator-email";

/// Which headers identify an operator on `:8000`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OperatorAuth {
    /// exe.dev's `X-Exedev-Userid` and `X-Exedev-Email` (default).
    #[default]
    ExeDev,
    /// A reverse proxy's `X-Daffy-Proxy-Secret` and `X-Daffy-Operator-*`.
    Proxy,
}

impl fmt::Display for OperatorAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ExeDev => "exe-dev",
            Self::Proxy => "proxy",
        })
    }
}

impl FromStr for OperatorAuth {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim() {
            "exe-dev" => Ok(Self::ExeDev),
            "proxy" => Ok(Self::Proxy),
            other => Err(format!("{other:?}: give exe-dev or proxy")),
        }
    }
}

/// Why a secret text is not a usable proxy secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretError {
    /// Nothing is left after trailing line breaks.
    Empty,
    /// Fewer than [`MIN_SECRET_BYTES`] bytes are left after trailing line
    /// breaks.
    TooShort {
        /// The length in bytes.
        bytes: usize,
    },
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the proxy secret is empty"),
            Self::TooShort { bytes } => {
                write!(f, "the proxy secret is {bytes} bytes, shorter than {MIN_SECRET_BYTES}")
            }
        }
    }
}

impl std::error::Error for SecretError {}

/// `text` as a secret's bytes: trailing `\r` and `\n` removed, as a file's
/// final line break, and every other byte kept as written.
///
/// # Errors
///
/// [`SecretError::Empty`] when nothing is left, or [`SecretError::TooShort`]
/// when fewer than [`MIN_SECRET_BYTES`] bytes are left.
pub fn validate_secret(text: &str) -> Result<Vec<u8>, SecretError> {
    let bytes = text.trim_end_matches(['\r', '\n']).as_bytes();
    if bytes.is_empty() {
        return Err(SecretError::Empty);
    }
    if bytes.len() < MIN_SECRET_BYTES {
        return Err(SecretError::TooShort { bytes: bytes.len() });
    }
    Ok(bytes.to_vec())
}

/// The secrets fleetd accepts on `:8000`: the current one and, during a
/// rotation, the previous one. Its `Debug` shows which are set, never a byte
/// of one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProxySecrets {
    current: Option<Vec<u8>>,
    previous: Option<Vec<u8>>,
}

impl fmt::Debug for ProxySecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |set: bool| if set { "<redacted>" } else { "none" };
        f.debug_struct("ProxySecrets")
            .field("current", &shown(self.current.is_some()))
            .field("previous", &shown(self.previous.is_some()))
            .finish()
    }
}

fn secret(text: Option<&str>) -> Option<Vec<u8>> {
    text.and_then(|t| validate_secret(t).ok())
}

impl ProxySecrets {
    /// The secrets of the two texts; a text that is absent, empty or shorter
    /// than [`MIN_SECRET_BYTES`] bytes (after trailing line breaks) is no
    /// secret.
    #[must_use]
    pub fn new(current: Option<&str>, previous: Option<&str>) -> Self {
        Self { current: secret(current), previous: secret(previous) }
    }

    /// `true` when fleetd has no secret at all: proxy auth refuses every
    /// request.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.current.is_none() && self.previous.is_none()
    }

    /// `true` when a previous secret is loaded (a rotation is under way).
    #[must_use]
    pub fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    /// Which accepted secret `candidate` is, if any. Each loaded secret is
    /// compared in constant time ([`super::edge::same`]), and both are
    /// compared before the answer, so the time tells neither which matched
    /// nor whether one did.
    #[must_use]
    pub fn matches(&self, candidate: &str) -> Option<Matched> {
        let candidate = candidate.as_bytes();
        let current = self.current.as_deref().is_some_and(|s| edge::same(candidate, s));
        let previous = self.previous.as_deref().is_some_and(|s| edge::same(candidate, s));
        match (current, previous) {
            (true, _) => Some(Matched::Current),
            (false, true) => Some(Matched::Previous),
            (false, false) => None,
        }
    }
}

/// Why a request on `:8000` is not an operator under `--operator-auth proxy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyAuthError {
    /// No proxy secret is loaded, or the request has no single non-empty
    /// `X-Daffy-Proxy-Secret`: fail closed.
    MissingSecret,
    /// `X-Daffy-Proxy-Secret` matches neither the current nor the previous
    /// secret.
    WrongSecret,
    /// No single non-empty `X-Daffy-Operator-Id`.
    MissingOperator,
    /// An operator id not on the allowlist.
    NotOperator(User),
}

impl ProxyAuthError {
    /// The HTTP status: 401 for a missing or wrong secret and a missing
    /// operator id, 403 for an operator not on the allowlist.
    #[must_use]
    pub fn status_code(&self) -> u16 {
        match self {
            Self::MissingSecret | Self::WrongSecret | Self::MissingOperator => 401,
            Self::NotOperator(_) => 403,
        }
    }

    /// Stable machine-readable code: `unauthorized` or `not_operator`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingSecret | Self::WrongSecret | Self::MissingOperator => "unauthorized",
            Self::NotOperator(_) => "not_operator",
        }
    }

    /// The short message for the response; never a secret byte.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            Self::MissingSecret => "X-Daffy-Proxy-Secret is missing",
            Self::WrongSecret => "X-Daffy-Proxy-Secret does not match",
            Self::MissingOperator => "X-Daffy-Operator-Id is missing",
            Self::NotOperator(_) => "operator is not on the allowlist",
        }
    }
}

impl fmt::Display for ProxyAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOperator(user) => write!(f, "{}: {}", self.message(), user.id),
            Self::MissingSecret | Self::WrongSecret | Self::MissingOperator => {
                f.write_str(self.message())
            }
        }
    }
}

impl std::error::Error for ProxyAuthError {}

/// The one value of a header as trimmed UTF-8; `None` for none, more than
/// one, not UTF-8, or empty.
fn one<'a>(values: &[&'a [u8]]) -> Option<&'a str> {
    let [raw] = values else { return None };
    let s = std::str::from_utf8(raw).ok()?.trim();
    (!s.is_empty()).then_some(s)
}

/// The operator of a request on `:8000` under `--operator-auth proxy`
/// (`fleetd/self-hosted.md`, "Operator auth on `:8000`"). The shared secret
/// is checked first: no loaded secret, no single non-empty
/// `X-Daffy-Proxy-Secret`, or one that matches neither loaded secret is a
/// 401 before any allowlist check. Then `X-Daffy-Operator-Id` must be one
/// non-empty value, optional `X-Daffy-Operator-Email` gives the display
/// email, and the id must be in `operators` (else 403). No `X-Exedev-*`
/// header is read.
///
/// # Errors
///
/// [`ProxyAuthError::MissingSecret`] or [`ProxyAuthError::WrongSecret`]
/// (401 `unauthorized`), [`ProxyAuthError::MissingOperator`] (401
/// `unauthorized`), or [`ProxyAuthError::NotOperator`] (403 `not_operator`).
pub fn verify_proxy_operator(
    headers: &Headers<'_>,
    secrets: &ProxySecrets,
    operators: &Operators,
) -> Result<User, ProxyAuthError> {
    if secrets.is_empty() {
        return Err(ProxyAuthError::MissingSecret);
    }
    let Some(presented) = one(&headers.proxy_secret) else {
        return Err(ProxyAuthError::MissingSecret);
    };
    if secrets.matches(presented).is_none() {
        return Err(ProxyAuthError::WrongSecret);
    }
    let Some(id) = one(&headers.operator_id) else {
        return Err(ProxyAuthError::MissingOperator);
    };
    let email = one(&headers.operator_email).unwrap_or("");
    let user = User {
        id: id.to_owned(),
        email: email.to_owned(),
        read_only: operators.read_only(id),
    };
    if operators.contains(id) { Ok(user) } else { Err(ProxyAuthError::NotOperator(user)) }
}

/// `true` when `addr` is a loopback address (`127.0.0.0/8` or `::1`): the
/// only addresses `--listen` may have in proxy mode.
#[must_use]
pub fn is_loopback(addr: SocketAddr) -> bool {
    addr.ip().is_loopback()
}

/// The startup check of `--operator-auth proxy` (`fleetd/self-hosted.md`,
/// "Listeners" and "Failures"): with [`OperatorAuth::Proxy`], `listen` must
/// be loopback and `secrets` must hold a secret; [`OperatorAuth::ExeDev`] is
/// always allowed.
///
/// # Errors
///
/// The message for fleetd's start error, with the offending `listen` address
/// when it is not loopback, or naming the missing secret; never a secret
/// byte.
pub fn validate_proxy_startup(
    auth: OperatorAuth,
    listen: SocketAddr,
    secrets: &ProxySecrets,
) -> Result<(), String> {
    if auth != OperatorAuth::Proxy {
        return Ok(());
    }
    if !is_loopback(listen) {
        return Err(format!(
            "fleetd: --operator-auth proxy requires a loopback --listen address (127.0.0.1 or \
             [::1]), not {listen}"
        ));
    }
    if secrets.is_empty() {
        return Err(format!(
            "fleetd: --operator-auth proxy requires a proxy secret ({CREDENTIAL}, at least \
             {MIN_SECRET_BYTES} bytes): none loaded"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUR: &str = "0123456789abcdef0123456789abcdef";
    const OLD: &str = "fedcba9876543210fedcba9876543210";
    const SHORT: &str = "0123456789abcdef0123456789abcde";

    fn ops() -> Operators {
        let mut ops = Operators::full(["op-1"]);
        ops.add("op-ro ro").unwrap();
        ops
    }

    fn secrets() -> ProxySecrets {
        ProxySecrets::new(Some(CUR), Some(OLD))
    }

    fn request(secret: Option<&'static [u8]>, id: Option<&'static [u8]>) -> Headers<'static> {
        let pairs = [(HEADER_SECRET, secret), (HEADER_OPERATOR_ID, id)];
        Headers::new(pairs.into_iter().filter_map(|(name, value)| value.map(|v| (name, v))))
    }

    /// [`verify_proxy_operator`] against the rotating [`secrets`] and [`ops`].
    fn check(
        secret: Option<&'static [u8]>,
        id: Option<&'static [u8]>,
    ) -> Result<User, ProxyAuthError> {
        verify_proxy_operator(&request(secret, id), &secrets(), &ops())
    }

    #[test]
    fn operator_auth_parses_and_displays() {
        assert_eq!(OperatorAuth::default(), OperatorAuth::ExeDev);
        assert_eq!("exe-dev".parse::<OperatorAuth>(), Ok(OperatorAuth::ExeDev));
        assert_eq!("proxy".parse::<OperatorAuth>(), Ok(OperatorAuth::Proxy));
        assert_eq!(" proxy ".parse::<OperatorAuth>(), Ok(OperatorAuth::Proxy), "trimmed");
        assert_eq!(OperatorAuth::ExeDev.to_string(), "exe-dev");
        assert_eq!(OperatorAuth::Proxy.to_string(), "proxy");
        for bad in ["", "Proxy", "exe_dev", "exe.dev", "aws", "proxy-auth"] {
            assert!(bad.parse::<OperatorAuth>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_secret_is_at_least_32_bytes_and_keeps_all_but_trailing_line_breaks() {
        assert_eq!(CUR.len(), MIN_SECRET_BYTES);
        assert_eq!(validate_secret(CUR), Ok(CUR.as_bytes().to_vec()));
        assert_eq!(validate_secret(&format!("{CUR}\n")), Ok(CUR.as_bytes().to_vec()));
        assert_eq!(validate_secret(&format!("{CUR}\r\n")), Ok(CUR.as_bytes().to_vec()));
        assert_eq!(
            validate_secret(&format!("{CUR} ")),
            Ok(format!("{CUR} ").into_bytes()),
            "a space is a byte of the secret"
        );
        assert_eq!(validate_secret(SHORT), Err(SecretError::TooShort { bytes: SHORT.len() }));
        assert_eq!(validate_secret(""), Err(SecretError::Empty));
        assert_eq!(validate_secret("\r\n\n"), Err(SecretError::Empty));
        let err = validate_secret(SHORT).unwrap_err();
        assert!(err.to_string().contains("shorter than 32"), "{err}");
        assert!(!err.to_string().contains(SHORT), "{err}");
    }

    #[test]
    fn debug_redacts_every_secret_byte() {
        let s = secrets();
        let shown = format!("{s:?}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(!shown.contains(CUR) && !shown.contains(OLD), "{shown}");
        let empty = ProxySecrets::default();
        assert!(empty.is_empty() && !empty.has_previous());
        assert!(format!("{empty:?}").contains("none"));
        let short = ProxySecrets::new(Some(SHORT), Some(""));
        assert!(short.is_empty(), "a short or empty text is no secret");
        assert!(ProxySecrets::new(Some(" \n"), None).is_empty(), "blank is no secret");
    }

    #[test]
    fn the_current_and_the_previous_secret_match_and_nothing_else_does() {
        let s = secrets();
        assert!(s.has_previous());
        assert_eq!(s.matches(CUR), Some(Matched::Current));
        assert_eq!(s.matches(OLD), Some(Matched::Previous));
        assert_eq!(s.matches(SHORT), None);
        assert_eq!(s.matches(&CUR[..CUR.len() - 1]), None, "a prefix does not match");
        assert_eq!(s.matches(&format!("{CUR} ")), None, "a longer value does not match");
        let current_only = ProxySecrets::new(Some(CUR), None);
        assert!(!current_only.has_previous());
        assert_eq!(current_only.matches(CUR), Some(Matched::Current));
        assert_eq!(current_only.matches(OLD), None, "the previous one is retired");
        assert_eq!(ProxySecrets::default().matches(CUR), None);
    }

    #[test]
    fn a_valid_secret_and_listed_operator_pass() {
        let ok = check(Some(CUR.as_bytes()), Some(b"op-1".as_slice())).unwrap();
        assert_eq!(ok, User { id: "op-1".into(), email: String::new(), read_only: false });
        let prev = check(Some(OLD.as_bytes()), Some(b"op-1".as_slice())).unwrap();
        assert_eq!(prev.id, "op-1", "the previous secret passes during a rotation");
        let ro = check(Some(CUR.as_bytes()), Some(b"op-ro".as_slice())).unwrap();
        assert_eq!(ro, User { id: "op-ro".into(), email: String::new(), read_only: true });
        let with_email = Headers::new([
            (HEADER_SECRET, CUR.as_bytes()),
            (HEADER_OPERATOR_ID, b"op-1".as_slice()),
            (HEADER_OPERATOR_EMAIL, b"op@x.y".as_slice()),
        ]);
        let user = verify_proxy_operator(&with_email, &secrets(), &ops()).unwrap();
        assert_eq!(user.email, "op@x.y");
    }

    #[test]
    fn a_missing_wrong_or_ambiguous_secret_is_401_before_the_allowlist() {
        let o = ops();
        for id in [b"op-1".as_slice(), b"not-listed".as_slice()] {
            let err = check(None, Some(id)).unwrap_err();
            assert_eq!(err, ProxyAuthError::MissingSecret, "{id:?}");
            assert_eq!((err.status_code(), err.code()), (401, "unauthorized"));
        }
        let wrong = check(Some(SHORT.as_bytes()), Some(b"op-1".as_slice())).unwrap_err();
        assert_eq!(wrong, ProxyAuthError::WrongSecret);
        assert_eq!((wrong.status_code(), wrong.code()), (401, "unauthorized"));
        let empty = check(Some(b"".as_slice()), Some(b"op-1".as_slice())).unwrap_err();
        assert_eq!(empty, ProxyAuthError::MissingSecret, "an empty value is no value");
        let two = Headers::new([
            (HEADER_SECRET, CUR.as_bytes()),
            (HEADER_SECRET, OLD.as_bytes()),
            (HEADER_OPERATOR_ID, b"op-1".as_slice()),
        ]);
        let err = verify_proxy_operator(&two, &secrets(), &o).unwrap_err();
        assert_eq!(err, ProxyAuthError::MissingSecret, "two values: ambiguous");
        assert_eq!(err.status_code(), 401);
        let none = verify_proxy_operator(
            &request(Some(CUR.as_bytes()), Some(b"op-1".as_slice())),
            &ProxySecrets::default(),
            &o,
        )
        .unwrap_err();
        assert_eq!(none, ProxyAuthError::MissingSecret, "fail closed with no secret loaded");
        assert_eq!(none.status_code(), 401);
    }

    #[test]
    fn a_missing_or_unlisted_operator_is_refused() {
        let o = ops();
        let missing = check(Some(CUR.as_bytes()), None).unwrap_err();
        assert_eq!(missing, ProxyAuthError::MissingOperator);
        assert_eq!((missing.status_code(), missing.code()), (401, "unauthorized"));
        let two = Headers::new([
            (HEADER_SECRET, CUR.as_bytes()),
            (HEADER_OPERATOR_ID, b"op-1".as_slice()),
            (HEADER_OPERATOR_ID, b"op-ro".as_slice()),
        ]);
        let err = verify_proxy_operator(&two, &secrets(), &o).unwrap_err();
        assert_eq!(err, ProxyAuthError::MissingOperator, "two ids: ambiguous");
        let unlisted = check(Some(CUR.as_bytes()), Some(b"nobody".as_slice())).unwrap_err();
        assert_eq!(
            unlisted,
            ProxyAuthError::NotOperator(User {
                id: "nobody".into(),
                email: String::new(),
                read_only: false,
            })
        );
        assert_eq!((unlisted.status_code(), unlisted.code()), (403, "not_operator"));
        assert!(unlisted.to_string().contains("nobody"), "{unlisted}");
        assert!(!unlisted.to_string().contains(CUR), "{unlisted}");
    }

    #[test]
    fn exedev_headers_are_never_read_in_proxy_mode() {
        let o = ops();
        let forged = Headers::new([
            (HEADER_SECRET, CUR.as_bytes()),
            (HEADER_OPERATOR_ID, b"op-1".as_slice()),
            ("x-exedev-userid", b"op-ro".as_slice()),
            ("x-exedev-email", b"forged@x.y".as_slice()),
        ]);
        let user = verify_proxy_operator(&forged, &secrets(), &o).unwrap();
        assert_eq!(user, User { id: "op-1".into(), email: String::new(), read_only: false });
        let exedev_only = Headers::new([
            (HEADER_SECRET, CUR.as_bytes()),
            ("x-exedev-userid", b"op-1".as_slice()),
        ]);
        let err = verify_proxy_operator(&exedev_only, &secrets(), &o).unwrap_err();
        assert_eq!(err, ProxyAuthError::MissingOperator);
    }

    #[test]
    fn proxy_startup_needs_loopback_and_a_secret() {
        let four: SocketAddr = "127.0.0.1:8000".parse().unwrap();
        let six: SocketAddr = "[::1]:8000".parse().unwrap();
        let public: SocketAddr = "0.0.0.0:8000".parse().unwrap();
        assert!(is_loopback(four) && is_loopback(six) && !is_loopback(public));
        let s = ProxySecrets::new(Some(CUR), None);
        assert_eq!(validate_proxy_startup(OperatorAuth::Proxy, four, &s), Ok(()));
        assert_eq!(validate_proxy_startup(OperatorAuth::Proxy, six, &s), Ok(()));
        let err = validate_proxy_startup(OperatorAuth::Proxy, public, &s).unwrap_err();
        assert!(err.contains("0.0.0.0:8000"), "{err}");
        let err = validate_proxy_startup(OperatorAuth::Proxy, four, &ProxySecrets::default())
            .unwrap_err();
        assert!(err.contains("proxy secret") && err.contains(CREDENTIAL), "{err}");
        assert_eq!(
            validate_proxy_startup(OperatorAuth::ExeDev, public, &ProxySecrets::default()),
            Ok(())
        );
    }
}
