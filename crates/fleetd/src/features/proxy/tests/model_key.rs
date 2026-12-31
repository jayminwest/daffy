//! The direct model proxy's `Authorization: Bearer` injection: with a model
//! key, fleetd sends it to the configured upstream only, never a client's
//! own `Authorization` and never in an error; with no key, the upstream
//! gets no `Authorization` header. `Debug` never prints the key.

use std::time::Duration;

use super::fake::sse;
use super::{World, body, world_defs};
use crate::model_key::ModelKey;

const WAIT: Duration = Duration::from_millis(300);

/// A world whose fleetd has `key` as its model key (`None`: no key) and
/// `upstream` as the model upstream (`None`: the fake).
async fn world_with_key(key: Option<&str>, upstream: Option<String>) -> World {
    let defs = [("pm", "anthropic", "")];
    let key = key.map(|k| ModelKey::new(k).unwrap());
    world_defs(WAIT, &defs, upstream, Duration::from_mins(2), key).await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_upstream_gets_the_model_key_as_a_bearer() {
    let mut w = world_with_key(Some("sk-model-key-1"), None).await;
    w.up.respond(sse(0.0));
    let (status, _, got) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&got));
    let seen = w.up.seen.recv().await.unwrap();
    assert_eq!(
        seen.head.matches("authorization:").count(),
        1,
        "one Authorization header: {}",
        seen.head
    );
    assert!(seen.head.contains("authorization: bearer sk-model-key-1"), "{}", seen.head);
    assert!(!seen.head.contains("sk-must-not-pass"), "{}", seen.head);
    w.settled().await;
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_model_key_the_upstream_gets_no_authorization() {
    let mut w = world_with_key(None, None).await;
    w.up.respond(sse(0.0));
    let (status, _, got) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&got));
    let seen = w.up.seen.recv().await.unwrap();
    assert!(!seen.head.contains("authorization"), "{}", seen.head);
    assert!(!seen.head.contains("sk-must-not-pass"), "{}", seen.head);
    w.settled().await;
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_upstream_error_holds_no_model_key() {
    let url = format!("http://127.0.0.1:{}/v1/messages", crate::tests::unused_port());
    let mut w = world_with_key(Some("sk-model-key-secret"), Some(url)).await;
    let (status, headers, got) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!(status, 502);
    assert_eq!(headers["x-daffy-upstream"], "1");
    let text = String::from_utf8_lossy(&got);
    assert!(!text.contains("sk-model-key-secret"), "{text}");
    w.settled().await;
    w.fleetd.stop().await;
}

#[test]
fn debug_never_prints_the_model_key() {
    let key = ModelKey::new("sk-debug-secret").unwrap();
    let shown = format!("{key:?}");
    assert_eq!(shown, "ModelKey(<redacted>)");
    assert!(!shown.contains("sk-debug-secret"));
    let settings = crate::Settings {
        model_key: Some(key),
        ..crate::Settings::new("https://fleet.exe.xyz")
    };
    let settings = format!("{settings:?}");
    assert!(!settings.contains("sk-debug-secret"), "{settings}");
}
