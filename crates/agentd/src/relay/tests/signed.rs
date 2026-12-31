//! The relay with a machine key (`fleetd/self-hosted.md`, "Agent/Pass auth
//! on `:8081`"): each forwarded request carries the five signed headers,
//! covering its exact body bytes, and the unsigned relay adds none.

use std::sync::Arc;

use axum::http::StatusCode;
use daffy_core::FakeClock;
use daffy_core::fleet::machines::{
    HDR_BODY_SHA256, HDR_MACHINE, HDR_NONCE, HDR_SIGNATURE, HDR_TIMESTAMP, canonical_string,
    hex_decode, sha256_hex,
};
use daffy_core::hooks::Sink;
use ring::signature::{ED25519, UnparsedPublicKey};
use tokio::net::TcpListener;

use super::{AGENT, Fake, relay};
use crate::machine_auth::{MachineKey, MachineSigner};
use crate::relay::{Relay, serve};

const MACHINE: &str = "example-machine";
const NAMES: [&str; 5] = [HDR_MACHINE, HDR_TIMESTAMP, HDR_NONCE, HDR_BODY_SHA256, HDR_SIGNATURE];

/// A relay to `upstream` with `signer`, its journal dropped, and `bounds`
/// applied first.
async fn signed_relay(
    upstream: &str,
    signer: MachineSigner,
    bounds: impl FnOnce(&mut Relay),
) -> String {
    let sink: Sink = Arc::new(|_: &str| {});
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut relay = Relay::new(upstream, AGENT, sink).unwrap().with_signer(Some(signer));
    bounds(&mut relay);
    tokio::spawn(serve(listener, relay));
    format!("http://{addr}")
}

fn signer(key: &Arc<MachineKey>) -> MachineSigner {
    MachineSigner::new(Arc::clone(key), MACHINE, Arc::new(FakeClock::default()))
}

fn verifies(key: &MachineKey, canonical: &str, signature_hex: &str) -> bool {
    let public = hex_decode(&key.public_key_hex()).unwrap();
    let signature = hex_decode(signature_hex).unwrap();
    UnparsedPublicKey::new(&ED25519, public.as_slice())
        .verify(canonical.as_bytes(), &signature)
        .is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_relay_signs_the_exact_body_it_forwards() {
    let fake = Fake::default();
    let origin = fake.serve().await;
    let key = Arc::new(MachineKey::generate().unwrap());
    let relay_url = signed_relay(&format!("{origin}/v1/git"), signer(&key), |_| {}).await;
    let body: &[u8] = b"0000hello";
    let resp = reqwest::Client::new()
        .post(format!("{relay_url}/o/r.git/git-receive-pack"))
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), body);
    let all = fake.seen();
    let [seen] = all.as_slice() else { panic!("{all:?}") };
    assert_eq!(
        (seen.method.as_str(), seen.uri.as_str()),
        ("POST", "/v1/git/o/r.git/git-receive-pack")
    );
    let header = |name: &str| seen.headers.get(name).unwrap().to_str().unwrap().to_owned();
    let machine = header(HDR_MACHINE);
    assert_eq!(machine, MACHINE);
    let ts: i64 = header(HDR_TIMESTAMP).parse().unwrap();
    let nonce = header(HDR_NONCE);
    let digest = header(HDR_BODY_SHA256);
    assert_eq!(digest, sha256_hex(body));
    let canonical = canonical_string(
        "POST",
        "/v1/git/o/r.git/git-receive-pack",
        &machine,
        ts,
        &nonce,
        &digest,
    );
    assert!(verifies(&key, &canonical, &header(HDR_SIGNATURE)));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unsigned_relay_adds_no_machine_headers() {
    let fake = Fake::default();
    let (relay_url, _) = relay(&fake.serve().await).await;
    let resp = reqwest::Client::new()
        .post(format!("{relay_url}/o/r.git/git-receive-pack"))
        .body("0000")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let all = fake.seen();
    let [seen] = all.as_slice() else { panic!("{all:?}") };
    for name in NAMES {
        assert!(seen.headers.get(name).is_none(), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_body_over_the_cap_gets_413_and_reaches_no_upstream() {
    let fake = Fake::default();
    let origin = fake.serve().await;
    let key = Arc::new(MachineKey::generate().unwrap());
    let relay_url = signed_relay(&origin, signer(&key), |r| r.upload = 10).await;
    let resp = reqwest::Client::new()
        .post(format!("{relay_url}/o/r.git/git-receive-pack"))
        .body("01234567890")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(fake.seen().is_empty(), "no byte reached the upstream");
}
