//! The `:8081` machine plane (`fleetd/self-hosted.md`, "Agent/Pass auth on
//! `:8081`" and "One-time enrollment"): the machines feature's tables
//! ([`FEATURE`]), the Ed25519 request signing and verification
//! ([`sign_request`], [`verify_signature_headers`]) and the HTTP layer:
//! [`enroll_handler`] for `POST /v1/enroll` and [`verify_middleware`] for
//! every other `/v1/*` route. The tables, the canonical string and the
//! invite, enroll, revoke and nonce operations are
//! `daffy_core::fleet::machines`'s; this module is their IO.
//!
//! The `:8081` router is mounted by the host wiring, not as a feature's
//! [`Parts`]: the feature's [`Parts`] carry only the `machine_invite`,
//! `machine_ls` and `machine_revoke` ops on the control socket
//! (`daffy machine`).

mod ops;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{CONTENT_LENGTH, HeaderName, HeaderValue};
use axum::http::request::Parts as RequestParts;
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::{self, Refusal};
use daffy_core::fleet::machines::{
    self, AuthReject, EnrollError, EnrollRequest, Enrolled, HDR_BODY_SHA256, HDR_MACHINE,
    HDR_NONCE, HDR_SIGNATURE, HDR_TIMESTAMP, MachineKind, MachineRecord, MachineStanding,
    canonical_string, check_and_record_nonce, constant_time_eq, enroll_machine, get_machine,
    hex_decode, hex_encode, sha256_bytes, sha256_hex,
};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::procedure::vms;
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde_json::json;

use crate::{Feature, Fleet, Parts, blocking, no_recover};

/// The machines feature: its `machines` and `machine_nonces` tables and the
/// `machine_invite`, `machine_ls` and `machine_revoke` ops. The `:8081`
/// routes are mounted by the host, not by [`Parts`].
pub const FEATURE: Feature = Feature { schema: machines::SCHEMA, recover: no_recover, mount };

fn mount(fleet: &Fleet) -> Parts {
    ops::parts(fleet)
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
    /// Inserts all five headers into `headers`. A value that is not a valid
    /// header value is left out, so the request then fails verification.
    pub fn insert(&self, headers: &mut HeaderMap) {
        let timestamp = self.timestamp.to_string();
        let pairs = [
            (HeaderName::from_static(HDR_MACHINE), self.machine.as_str()),
            (HeaderName::from_static(HDR_TIMESTAMP), timestamp.as_str()),
            (HeaderName::from_static(HDR_NONCE), self.nonce.as_str()),
            (HeaderName::from_static(HDR_BODY_SHA256), self.body_sha256.as_str()),
            (HeaderName::from_static(HDR_SIGNATURE), self.signature.as_str()),
        ];
        for (name, value) in pairs {
            if let Ok(value) = HeaderValue::from_str(value) {
                headers.insert(name, value);
            }
        }
    }

    /// All five headers as a new [`HeaderMap`].
    #[must_use]
    pub fn to_header_map(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        self.insert(&mut headers);
        headers
    }
}

/// Signs one `:8081` request with `keypair`: the body's SHA-256, the
/// canonical string ([`canonical_string`]) and its Ed25519 signature.
/// `method` is signed uppercase; `nonce_hex` is the 32 lowercase hex
/// characters of the request's 16 random bytes.
#[must_use]
pub fn sign_request(
    keypair: &Ed25519KeyPair,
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
    let signature = hex_encode(keypair.sign(canonical.as_bytes()).as_ref());
    SignatureHeaders {
        machine: machine.to_owned(),
        timestamp,
        nonce: nonce_hex.to_owned(),
        body_sha256,
        signature,
    }
}

/// The single value of header `name`: `MissingHeader` when absent,
/// `InvalidHeader` when it appears more than once or is not ASCII text.
fn header_str<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<&'a str, AuthReject> {
    let mut all = headers.get_all(name).iter();
    let Some(value) = all.next() else {
        return Err(AuthReject::MissingHeader(name));
    };
    if all.next().is_some() {
        return Err(AuthReject::InvalidHeader(name));
    }
    value.to_str().map_err(|_| AuthReject::InvalidHeader(name))
}

/// A decimal Unix-seconds timestamp: ASCII digits only, fitting an `i64`.
fn parse_timestamp(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Exactly `N` bytes of lowercase hex.
fn fixed_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 {
        return None;
    }
    hex_decode(s)?.try_into().ok()
}

/// Verifies a signed `:8081` request (`fleetd/self-hosted.md`, "Agent/Pass
/// auth on `:8081`"): the machine is an enrolled machine of the registry,
/// every required header is present and well-formed, the timestamp is inside
/// `skew_seconds` of `now`, the nonce is fresh inside `2 * skew_seconds`
/// (and is recorded), the body's SHA-256 matches `X-Daffy-Body-SHA256`, and
/// the Ed25519 signature over [`canonical_string`] verifies against the
/// machine's stored public key. Returns the verified machine name.
///
/// # Errors
///
/// The [`AuthReject`] of the first check that fails.
pub fn verify_signature_headers(
    db: &mut FleetDb,
    headers: &HeaderMap,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    now: i64,
    skew_seconds: i64,
) -> Result<String, AuthReject> {
    verify_machine_headers(db, headers, method, path_and_query, body, now, skew_seconds)
        .map(|record| record.name)
}

/// Same checks as [`verify_signature_headers`], returning the full
/// [`MachineRecord`] so [`verify_middleware`] knows whether the caller is a
/// durable agent or an ephemeral pass.
///
/// # Errors
///
/// The [`AuthReject`] of the first check that fails.
pub fn verify_machine_headers(
    db: &mut FleetDb,
    headers: &HeaderMap,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    now: i64,
    skew_seconds: i64,
) -> Result<MachineRecord, AuthReject> {
    // 1. The machine is enrolled, with a public key.
    let machine = header_str(headers, HDR_MACHINE)?;
    if machine.is_empty() {
        return Err(AuthReject::InvalidHeader(HDR_MACHINE));
    }
    let Some(record) = get_machine(db, machine)? else {
        return Err(AuthReject::UnknownMachine);
    };
    match record.standing {
        MachineStanding::Revoked => return Err(AuthReject::Revoked),
        MachineStanding::Invited => return Err(AuthReject::UnknownMachine),
        MachineStanding::Enrolled => {}
    }
    let Some(public_key) = record.public_key.as_deref().and_then(|k| <[u8; 32]>::try_from(k).ok())
    else {
        return Err(AuthReject::UnknownMachine);
    };
    // 2. Every required header is present and well-formed.
    let timestamp_text = header_str(headers, HDR_TIMESTAMP)?;
    let Some(timestamp) = parse_timestamp(timestamp_text) else {
        return Err(AuthReject::InvalidHeader(HDR_TIMESTAMP));
    };
    let nonce_text = header_str(headers, HDR_NONCE)?;
    let Some(nonce) = fixed_hex::<16>(nonce_text) else {
        return Err(AuthReject::InvalidHeader(HDR_NONCE));
    };
    let body_hash_text = header_str(headers, HDR_BODY_SHA256)?;
    let Some(body_hash) = fixed_hex::<32>(body_hash_text) else {
        return Err(AuthReject::InvalidHeader(HDR_BODY_SHA256));
    };
    let signature_text = header_str(headers, HDR_SIGNATURE)?;
    let Some(signature) = fixed_hex::<64>(signature_text) else {
        return Err(AuthReject::InvalidHeader(HDR_SIGNATURE));
    };
    // 3. The timestamp is inside the skew window.
    if now.abs_diff(timestamp) > skew_seconds.unsigned_abs() {
        return Err(AuthReject::Stale { server_time: now });
    }
    // 4. The nonce is fresh inside the replay window, and is recorded now.
    if !check_and_record_nonce(db, machine, &nonce, now, skew_seconds)? {
        return Err(AuthReject::Replayed);
    }
    // 5. The body is the one the signature covers.
    if !constant_time_eq(&sha256_bytes(body), &body_hash) {
        return Err(AuthReject::BodyHashMismatch);
    }
    // 6. The Ed25519 signature covers the canonical string.
    let canonical =
        canonical_string(method, path_and_query, machine, timestamp, nonce_text, body_hash_text);
    let key = UnparsedPublicKey::new(&ED25519, public_key);
    if key.verify(canonical.as_bytes(), &signature).is_err() {
        return Err(AuthReject::BadSignature);
    }
    Ok(record)
}

/// The state of the `:8081` machine routes: the fleet (its clock and its one
/// writer of `fleet.db`), the skew window in seconds and the request body cap
/// in bytes.
#[derive(Clone)]
pub struct MachineAuthState {
    pub fleet: Fleet,
    pub skew_seconds: i64,
    pub max_body_bytes: usize,
}

/// The machine whose Ed25519 signature verified the request;
/// [`verify_middleware`] sets it in the request extensions. Take it as a
/// handler argument on a `:8081` route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedMachine(pub String);

impl<S: Send + Sync> FromRequestParts<S> for AuthenticatedMachine {
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut RequestParts,
        _: &S,
    ) -> impl Future<Output = Result<Self, Response>> + Send {
        let machine = parts.extensions.get::<Self>().cloned();
        std::future::ready(machine.ok_or_else(|| {
            crate::http::error(
                StatusCode::UNAUTHORIZED,
                &ErrorBody::new("unknown_machine", "no verified machine for this route", None),
            )
        }))
    }
}

/// The fleet clock in Unix seconds.
fn now_seconds(fleet: &Fleet) -> i64 {
    fleet.clock().now().as_millis() / 1000
}

/// The whole request body, or `None` when it is over `max` bytes. A declared
/// `Content-Length` over `max` is refused before any byte is read, and
/// [`axum::body::to_bytes`] stops at the cap.
async fn read_body(headers: &HeaderMap, body: Body, max: usize) -> Option<Bytes> {
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    let cap = u64::try_from(max).unwrap_or(u64::MAX);
    if declared.is_some_and(|n| n > cap) {
        return None;
    }
    axum::body::to_bytes(body, max).await.ok()
}

/// `413 Payload Too Large`.
fn too_large() -> Response {
    crate::http::error(
        StatusCode::PAYLOAD_TOO_LARGE,
        &ErrorBody::new("payload_too_large", "request body is over the size cap", None),
    )
}

/// Body size cap for `POST /v1/enroll` (independent of the signed-route cap
/// so tests can exercise a tight signed-route cap alongside real enrollment).
const ENROLL_MAX_BODY_BYTES: usize = 4096;

/// `POST /v1/enroll` (`fleetd/self-hosted.md`, "One-time enrollment"): the
/// sole unauthenticated `:8081` route. `200` with [`Enrolled`], `400`
/// (`invalid_request`, `invalid_key`), `401` (`invalid_token`,
/// `expired_token`), `409` (`already_enrolled`, `revoked`), `413` for an
/// oversized body, `500` on a DB failure.
pub async fn enroll_handler(
    State(MachineAuthState { fleet, .. }): State<MachineAuthState>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let Some(bytes) = read_body(&parts.headers, body, ENROLL_MAX_BODY_BYTES).await else {
        return too_large();
    };
    let Ok(enroll) = serde_json::from_slice::<EnrollRequest>(&bytes) else {
        let err = EnrollError::InvalidRequest("body is not a JSON enroll request".into());
        return enroll_refused(&err);
    };
    let now = now_seconds(&fleet);
    let out = blocking(move || {
        Ok(match fleet.write(|db| Ok(enroll_machine(db, &enroll, now))) {
            Ok(r) => r,
            Err(e) => Err(EnrollError::Db(e)),
        })
    })
    .await;
    match out {
        Ok(Ok(enrolled)) => (StatusCode::OK, Json::<Enrolled>(enrolled)).into_response(),
        Ok(Err(e)) => enroll_refused(&e),
        Err(e) => crate::http::error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// The `{error, code, hint}` answer of an [`EnrollError`].
fn enroll_refused(e: &EnrollError) -> Response {
    let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_REQUEST);
    crate::http::error(status, &ErrorBody::new(e.code(), e.to_string(), e.hint()))
}

/// The `:8081` auth layer: reads the body within `state.max_body_bytes`
/// (`413` before buffering when over), verifies the request's Ed25519 headers
/// with [`verify_signature_headers`], puts [`AuthenticatedMachine`] in the
/// request extensions and passes the request on with its body restored. A
/// refusal is `401` with `{error, code, hint}`; a stale timestamp also
/// carries `server_time` in Unix seconds.
pub async fn verify_middleware(
    State(MachineAuthState { fleet, skew_seconds, max_body_bytes }): State<MachineAuthState>,
    req: Request,
    next: Next,
) -> Response {
    let (parts, body) = req.into_parts();
    let Some(bytes) = read_body(&parts.headers, body, max_body_bytes).await else {
        return too_large();
    };
    let path = parts.uri.path().to_owned();
    let method = parts.method.as_str().to_owned();
    let path_and_query = parts.uri.path_and_query().map_or("/", PathAndQuery::as_str).to_owned();
    let now = now_seconds(&fleet);
    let headers = parts.headers.clone();
    let checked = bytes.clone();
    let check_fleet = fleet.clone();
    let verified = blocking(move || {
        let out = check_fleet.write(|db| {
            Ok(verify_machine_headers(
                db,
                &headers,
                &method,
                &path_and_query,
                &checked,
                now,
                skew_seconds,
            ))
        });
        Ok(match out {
            Ok(r) => r,
            Err(e) => Err(AuthReject::Db(e)),
        })
    })
    .await;
    match verified {
        Ok(Ok(record)) => {
            let mut req = Request::from_parts(parts, Body::from(bytes));
            match record.kind {
                MachineKind::Agent => {
                    let Ok(agent) = AgentName::parse(&record.name) else {
                        return reject_response(&AuthReject::UnknownMachine);
                    };
                    req.extensions_mut().insert(agent);
                }
                MachineKind::Pass => {
                    if !auth::is_run_path(&path) {
                        return crate::features::auth::json(&Refusal::RunNotAllowed { path });
                    }
                    let fleet_vm = &fleet.settings().proc.fleet_vm;
                    let Some((run, pass)) = vms::parse_name(fleet_vm, &record.name) else {
                        return reject_response(&AuthReject::UnknownMachine);
                    };
                    req.extensions_mut().insert(crate::http::Run { run, pass });
                }
            }
            req.extensions_mut().insert(AuthenticatedMachine(record.name));
            next.run(req).await
        }
        Ok(Err(reject)) => reject_response(&reject),
        Err(e) => crate::http::error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// The `401` (or `500` for a DB failure) JSON answer of an [`AuthReject`]:
/// `{error, code, hint}`, plus `server_time` (Unix seconds) for a stale
/// timestamp.
fn reject_response(reject: &AuthReject) -> Response {
    let status = StatusCode::from_u16(reject.status()).unwrap_or(StatusCode::UNAUTHORIZED);
    let mut body = json!({ "error": reject.to_string(), "code": reject.code() });
    if let Some(hint) = reject.hint() {
        body["hint"] = serde_json::Value::String(hint);
    }
    if let AuthReject::Stale { server_time } = reject {
        body["server_time"] = json!(server_time);
    }
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod ops_tests;

#[cfg(test)]
mod tests;
