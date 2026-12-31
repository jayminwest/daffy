//! Agent-side Ed25519 machine auth for `:8081` (`fleetd/self-hosted.md`,
//! "Agent/Pass auth on `:8081`", "One-time enrollment" and "Ephemeral pass
//! `user_data` schema (v1)"): [`MachineKey`] and its `0600` PKCS#8 file,
//! [`SignatureHeaders`] and [`SignedClient`] for signing every `/v1/*`
//! request, [`enroll`] for `POST /v1/enroll`, and [`bootstrap_pass`] for an
//! ephemeral pass VM's first boot.
//!
//! The canonical string, the five header names and the Ed25519 signature
//! format are `daffy_core::fleet::machines`'s, the same that fleetd
//! verifies.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, chown};
use std::path::Path;
use std::sync::Arc;

use daffy_core::Clock;
use daffy_core::fleet::machines::{
    EnrollRequest, Enrolled, HDR_BODY_SHA256, HDR_MACHINE, HDR_NONCE, HDR_SIGNATURE, HDR_TIMESTAMP,
    canonical_string, hex_encode, sha256_hex,
};
use daffy_core::fleet::vm_driver::PassUserData;
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use serde_json::Value;
use thiserror::Error;

pub mod cli;

/// Where the machine key lives on a VM (`0600`, owned by `daffy`).
pub const DEFAULT_MACHINE_KEY_PATH: &str = "/var/lib/daffy/machine.key";

/// Why machine auth, enrollment or pass bootstrap failed.
#[derive(Debug, Error)]
pub enum MachineAuthError {
    /// A filesystem operation on the key or `user_data` failed.
    #[error("machine auth IO: {0}")]
    Io(String),
    /// The key is malformed, not a regular file, or not `0600`.
    #[error("machine key: {0}")]
    Key(String),
    /// The pass `user_data` cannot be read or is not valid v1.
    #[error("pass user_data: {0}")]
    UserData(String),
    /// fleetd refused `POST /v1/enroll`.
    #[error("enroll refused ({status} {code}): {message}")]
    Enroll {
        /// The HTTP status code.
        status: u16,
        /// fleetd's stable error code, or `http_<status>`.
        code: String,
        /// fleetd's error message.
        message: String,
    },
    /// The request could not be sent or its answer read.
    #[error("machine auth transport: {0}")]
    Transport(String),
    /// A request URL is not valid.
    #[error("machine auth URL: {0}")]
    Url(String),
}

/// A machine's Ed25519 keypair and its PKCS#8 bytes for [`Self::save_0600`].
///
/// Its [`fmt::Debug`] never prints key material.
pub struct MachineKey {
    keypair: Ed25519KeyPair,
    pkcs8: Vec<u8>,
}

impl fmt::Debug for MachineKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MachineKey")
            .field("public_key", &self.public_key_hex())
            .field("pkcs8", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl MachineKey {
    /// Generates a new Ed25519 keypair from the system's random source.
    ///
    /// # Errors
    ///
    /// [`MachineAuthError::Key`] when the random source or key generation
    /// fails.
    pub fn generate() -> Result<Self, MachineAuthError> {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| MachineAuthError::Key("cannot generate an Ed25519 key".into()))?;
        Self::from_pkcs8(pkcs8.as_ref().to_vec())
    }

    /// Loads the key at `path`. The file must be a regular file with no
    /// group or other permission bits (`mode & 0o077 == 0`).
    ///
    /// # Errors
    ///
    /// [`MachineAuthError::Io`] when `path` cannot be read, and
    /// [`MachineAuthError::Key`] when it is not a regular file, is readable
    /// by group or others, or is not an Ed25519 PKCS#8 key.
    pub fn load(path: &Path) -> Result<Self, MachineAuthError> {
        let meta = fs::metadata(path).map_err(|e| io_error(path, "stat", &e))?;
        if !meta.is_file() {
            return Err(MachineAuthError::Key(format!("{} is not a regular file", path.display())));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(MachineAuthError::Key(format!(
                "{} has mode {mode:04o}; the machine key must be 0600",
                path.display()
            )));
        }
        let bytes = fs::read(path).map_err(|e| io_error(path, "read", &e))?;
        Self::from_pkcs8(bytes)
    }

    /// Writes the key as PKCS#8 to `path` with mode `0600`: a temp file in
    /// the same directory, synced, set to `0600` and renamed onto `path`.
    /// When running as root, the temp file is chowned to the parent
    /// directory's owner and group first, so the key stays readable by the
    /// service user. Makes the parent directory when missing.
    ///
    /// # Errors
    ///
    /// [`MachineAuthError::Io`] on any filesystem failure.
    pub fn save_0600(&self, path: &Path) -> Result<(), MachineAuthError> {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(dir).map_err(|e| io_error(dir, "make", &e))?;
        let Some(name) = path.file_name() else {
            return Err(MachineAuthError::Io(format!("{} has no file name", path.display())));
        };
        let mut tmp_name = name.to_owned();
        tmp_name.push(".tmp");
        let tmp = path.with_file_name(tmp_name);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| io_error(&tmp, "write", &e))?;
        file.write_all(&self.pkcs8).map_err(|e| io_error(&tmp, "write", &e))?;
        file.sync_all().map_err(|e| io_error(&tmp, "sync", &e))?;
        drop(file);
        if nix::unistd::geteuid().is_root() {
            let meta = fs::metadata(dir).map_err(|e| io_error(dir, "stat", &e))?;
            chown(&tmp, Some(meta.uid()), Some(meta.gid()))
                .map_err(|e| io_error(&tmp, "chown", &e))?;
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
            .map_err(|e| io_error(&tmp, "chmod", &e))?;
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(MachineAuthError::Io(format!(
                "cannot move {} to {}: {e}",
                tmp.display(),
                path.display()
            )));
        }
        Ok(())
    }

    /// The 32-byte Ed25519 public key as 64 lowercase hex characters.
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        hex_encode(self.keypair.public_key().as_ref())
    }

    /// Signs one `:8081` request: the body's SHA-256, the canonical string
    /// and its Ed25519 signature, as the five headers fleetd verifies.
    /// `method` is signed uppercase; `nonce_hex` is 32 lowercase hex
    /// characters.
    #[must_use]
    pub fn sign_request(
        &self,
        method: &str,
        path_and_query: &str,
        machine: &str,
        timestamp: i64,
        nonce_hex: &str,
        body: &[u8],
    ) -> SignatureHeaders {
        let body_sha256 = sha256_hex(body);
        let canonical = canonical_string(
            &method.to_ascii_uppercase(),
            path_and_query,
            machine,
            timestamp,
            nonce_hex,
            &body_sha256,
        );
        let signature = hex_encode(self.keypair.sign(canonical.as_bytes()).as_ref());
        SignatureHeaders {
            machine: machine.to_owned(),
            timestamp,
            nonce: nonce_hex.to_owned(),
            body_sha256,
            signature,
        }
    }

    fn from_pkcs8(pkcs8: Vec<u8>) -> Result<Self, MachineAuthError> {
        let keypair = Ed25519KeyPair::from_pkcs8(&pkcs8)
            .map_err(|e| MachineAuthError::Key(format!("not an Ed25519 PKCS#8 key: {e}")))?;
        Ok(Self { keypair, pkcs8 })
    }
}

/// The five headers of a signed `:8081` request
/// (`fleetd/self-hosted.md`, "Agent/Pass auth on `:8081`").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureHeaders {
    /// `X-Daffy-Machine`.
    pub machine: String,
    /// `X-Daffy-Timestamp`, Unix seconds.
    pub timestamp: i64,
    /// `X-Daffy-Nonce`, 32 lowercase hex characters.
    pub nonce: String,
    /// `X-Daffy-Body-SHA256`, 64 lowercase hex characters.
    pub body_sha256: String,
    /// `X-Daffy-Signature`, 128 lowercase hex characters.
    pub signature: String,
}

impl SignatureHeaders {
    /// The five headers as `(name, value)` pairs, names as fleetd defines
    /// them.
    #[must_use]
    pub fn header_pairs(&self) -> [(&'static str, String); 5] {
        [
            (HDR_MACHINE, self.machine.clone()),
            (HDR_TIMESTAMP, self.timestamp.to_string()),
            (HDR_NONCE, self.nonce.clone()),
            (HDR_BODY_SHA256, self.body_sha256.clone()),
            (HDR_SIGNATURE, self.signature.clone()),
        ]
    }

    /// Adds the five headers to `builder`.
    pub fn apply(&self, mut builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        for (name, value) in self.header_pairs() {
            builder = builder.header(name, value);
        }
        builder
    }
}

/// 16 fresh random bytes as 32 lowercase hex characters: one request's
/// `X-Daffy-Nonce`.
///
/// # Errors
///
/// [`MachineAuthError::Key`] when the system's random source fails.
pub fn random_nonce_hex() -> Result<String, MachineAuthError> {
    let mut bytes = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| MachineAuthError::Key("cannot read 16 random bytes".into()))?;
    Ok(hex_encode(&bytes))
}

/// The raw path and query of `url`, beginning with `/` (no scheme, host or
/// port), as the canonical string signs it.
#[must_use]
pub fn path_and_query(url: &reqwest::Url) -> String {
    let mut out = url.path().to_owned();
    if let Some(query) = url.query() {
        out.push('?');
        out.push_str(query);
    }
    out
}

/// Signs `:8081` requests as one machine with a clock-stamped nonce
/// (`fleetd/self-hosted.md`, "Agent/Pass auth on `:8081`").
#[derive(Clone)]
pub struct MachineSigner {
    machine: String,
    key: Arc<MachineKey>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for MachineSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MachineSigner")
            .field("machine", &self.machine)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl MachineSigner {
    /// A signer for `machine`, signing with `key` and stamping requests
    /// from `clock`.
    #[must_use]
    pub fn new(key: Arc<MachineKey>, machine: &str, clock: Arc<dyn Clock>) -> Self {
        Self { machine: machine.to_owned(), key, clock }
    }

    /// The machine name the five headers carry.
    #[must_use]
    pub fn machine(&self) -> &str {
        &self.machine
    }

    /// The five headers for `method` to `path_and_query` with `body`.
    ///
    /// # Errors
    ///
    /// [`MachineAuthError::Key`] when the nonce's random source fails.
    pub fn sign_path(
        &self,
        method: &reqwest::Method,
        path_and_query: &str,
        body: &[u8],
    ) -> Result<SignatureHeaders, MachineAuthError> {
        let timestamp = self.clock.now().as_millis() / 1000;
        let nonce = random_nonce_hex()?;
        Ok(self.key.sign_request(
            method.as_str(),
            path_and_query,
            &self.machine,
            timestamp,
            &nonce,
            body,
        ))
    }

    /// The five headers for `method` to `url` with `body`.
    ///
    /// # Errors
    ///
    /// [`MachineAuthError::Key`] when the nonce's random source fails.
    pub fn sign_request(
        &self,
        method: &reqwest::Method,
        url: &reqwest::Url,
        body: &[u8],
    ) -> Result<SignatureHeaders, MachineAuthError> {
        self.sign_path(method, &path_and_query(url), body)
    }

    /// Adds the five headers to `builder`.
    ///
    /// # Errors
    ///
    /// [`MachineAuthError::Key`] when the nonce's random source fails.
    pub fn apply(
        &self,
        builder: reqwest::RequestBuilder,
        method: &reqwest::Method,
        url: &reqwest::Url,
        body: &[u8],
    ) -> Result<reqwest::RequestBuilder, MachineAuthError> {
        Ok(self.sign_request(method, url, body)?.apply(builder))
    }
}

impl daffy_core::provider::RequestSigner for MachineSigner {
    fn sign(
        &self,
        method: &str,
        path_and_query: &str,
        body: &[u8],
    ) -> Result<Vec<(String, String)>, String> {
        let timestamp = self.clock.now().as_millis() / 1000;
        let nonce = random_nonce_hex().map_err(|e| e.to_string())?;
        let headers =
            self.key.sign_request(method, path_and_query, &self.machine, timestamp, &nonce, body);
        Ok(headers
            .header_pairs()
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect())
    }
}

/// Adds the five signed headers to `builder` when `signer` is set; with
/// `None` the builder is unchanged (no `X-Daffy-*` header).
///
/// # Errors
///
/// [`MachineAuthError::Url`] when `url` is not a URL and
/// [`MachineAuthError::Key`] when the nonce's random source fails.
pub fn sign(
    signer: Option<&MachineSigner>,
    builder: reqwest::RequestBuilder,
    method: &reqwest::Method,
    url: &str,
    body: &[u8],
) -> Result<reqwest::RequestBuilder, MachineAuthError> {
    let Some(signer) = signer else { return Ok(builder) };
    let url = reqwest::Url::parse(url).map_err(|e| MachineAuthError::Url(format!("{url}: {e}")))?;
    signer.apply(builder, method, &url, body)
}

/// A client that signs every request to fleetd's `:8081` plane as one
/// machine (`fleetd/self-hosted.md`, "Agent/Pass auth on `:8081`").
#[derive(Clone)]
pub struct SignedClient {
    http: reqwest::Client,
    base_url: String,
    signer: MachineSigner,
}

impl SignedClient {
    /// A signed client for `machine` at `base_url` (a trailing `/` is
    /// dropped), signing with `key` and stamping requests from `clock`.
    #[must_use]
    pub fn new(
        http: reqwest::Client,
        base_url: &str,
        machine: &str,
        key: Arc<MachineKey>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            signer: MachineSigner::new(key, machine, clock),
        }
    }

    /// Builds a signed request: `method` to `path_and_query` (beginning with
    /// `/`) with `body` as its raw bytes, carrying the five `X-Daffy-*`
    /// headers.
    ///
    /// # Errors
    ///
    /// [`MachineAuthError::Url`] when the URL is not valid and
    /// [`MachineAuthError::Key`] when the nonce's random source fails.
    pub fn request(
        &self,
        method: reqwest::Method,
        path_and_query: &str,
        body: &[u8],
    ) -> Result<reqwest::RequestBuilder, MachineAuthError> {
        if !path_and_query.starts_with('/') {
            return Err(MachineAuthError::Url(format!(
                "path must start with '/': {path_and_query}"
            )));
        }
        let url_text = format!("{}{path_and_query}", self.base_url);
        let url = reqwest::Url::parse(&url_text)
            .map_err(|e| MachineAuthError::Url(format!("{url_text}: {e}")))?;
        let headers = self.signer.sign_request(&method, &url, body)?;
        let mut builder = self.http.request(method, url);
        if !body.is_empty() {
            builder = builder.body(body.to_vec());
        }
        Ok(headers.apply(builder))
    }
}

/// `POST <base_url>/v1/enroll` with `req` (`fleetd/self-hosted.md`,
/// "One-time enrollment").
///
/// # Errors
///
/// [`MachineAuthError::Transport`] when fleetd cannot be reached or a 2xx
/// answer is not an [`Enrolled`]; [`MachineAuthError::Enroll`] for any other
/// answer, with its status, `code` and message.
pub async fn enroll(
    client: &reqwest::Client,
    base_url: &str,
    req: &EnrollRequest,
) -> Result<Enrolled, MachineAuthError> {
    let url = format!("{}/v1/enroll", base_url.trim_end_matches('/'));
    let body = serde_json::to_vec(req)
        .map_err(|e| MachineAuthError::Transport(format!("cannot encode enroll: {e}")))?;
    let res = client
        .post(url)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| MachineAuthError::Transport(format!("enroll: {}", e.without_url())))?;
    let status = res.status().as_u16();
    let text = res
        .text()
        .await
        .map_err(|e| MachineAuthError::Transport(format!("enroll: {}", e.without_url())))?;
    if (200..300).contains(&status) {
        return serde_json::from_str::<Enrolled>(&text)
            .map_err(|e| MachineAuthError::Transport(format!("enroll: bad 2xx body: {e}")));
    }
    let (code, message) = enroll_error_fields(status, &text);
    Err(MachineAuthError::Enroll { status, code, message })
}

/// Bootstraps an ephemeral pass from `user_data_path`: reads the
/// [`PassUserData`], generates a key, enrolls at `user_data.fleetd_url`,
/// saves the key at `key_path` (`0600`) only once enrollment succeeds, and
/// clears the `join_token` from memory. When `remove_user_data` is true and
/// enrollment succeeded, removes `user_data_path`.
///
/// # Errors
///
/// [`MachineAuthError::UserData`] when `user_data_path` cannot be read or
/// is not valid v1 `user_data`; [`MachineAuthError::Key`] or
/// [`MachineAuthError::Io`] for the key; [`MachineAuthError::Enroll`] or
/// [`MachineAuthError::Transport`] from [`enroll`]; and
/// [`MachineAuthError::Io`] when removing `user_data_path` fails.
pub async fn bootstrap_pass(
    client: &reqwest::Client,
    user_data_path: &Path,
    key_path: &Path,
    remove_user_data: bool,
) -> Result<(Enrolled, PassUserData), MachineAuthError> {
    let text = fs::read_to_string(user_data_path).map_err(|e| {
        MachineAuthError::UserData(format!("cannot read {}: {e}", user_data_path.display()))
    })?;
    let mut user_data =
        PassUserData::from_json(&text).map_err(|e| MachineAuthError::UserData(e.to_string()))?;
    let key = MachineKey::generate()?;
    let mut req = EnrollRequest {
        machine: user_data.machine.clone(),
        join_token: user_data.join_token.clone(),
        public_key: key.public_key_hex(),
    };
    let result = enroll(client, &user_data.fleetd_url, &req).await;
    req.join_token.clear();
    req.join_token.shrink_to(0);
    user_data.clear_join_token();
    let enrolled = result?;
    key.save_0600(key_path)?;
    if remove_user_data
        && let Err(e) = fs::remove_file(user_data_path)
        && e.kind() != ErrorKind::NotFound
    {
        return Err(io_error(user_data_path, "remove", &e));
    }
    Ok((enrolled, user_data))
}

/// fleetd's `code` and message from a non-2xx `/v1/enroll` answer.
fn enroll_error_fields(status: u16, text: &str) -> (String, String) {
    let value: Value = serde_json::from_str(text).unwrap_or_default();
    let field = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let code = field("code").unwrap_or_else(|| format!("http_{status}"));
    let message = field("error").or_else(|| field("message")).unwrap_or_else(|| {
        let trimmed = text.trim();
        if trimmed.is_empty() { format!("HTTP {status}") } else { trimmed.to_owned() }
    });
    (code, message)
}

/// [`MachineAuthError::Io`] naming the `path` and what failed on it.
fn io_error(path: &Path, what: &str, e: &std::io::Error) -> MachineAuthError {
    MachineAuthError::Io(format!("cannot {what} {}: {e}", path.display()))
}

#[cfg(test)]
mod tests;
