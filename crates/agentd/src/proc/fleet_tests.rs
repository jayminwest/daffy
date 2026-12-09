//! [`Http`]'s retries against a scripted fleetd: a restart is waited out,
//! fleetd's own failure is not waited on forever.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;

use super::*;

type Script = Arc<Mutex<VecDeque<(u16, &'static str)>>>;

/// Serves `script`'s answers in order, then 200 `{}` for good; the base
/// URL and the count of requests.
fn serve(script: Vec<(u16, &'static str)>) -> (String, Arc<Mutex<u32>>) {
    let script: Script = Arc::new(Mutex::new(script.into()));
    let hits = Arc::new(Mutex::new(0));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = (script, Arc::clone(&hits));
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let app = Router::new().fallback(answer).with_state(state);
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    (base, hits)
}

async fn answer(
    State((script, hits)): State<(Script, Arc<Mutex<u32>>)>,
) -> (StatusCode, &'static str) {
    *hits.lock().unwrap() += 1;
    let (status, body) = script.lock().unwrap().pop_front().unwrap_or((200, "{}"));
    (StatusCode::from_u16(status).unwrap(), body)
}

fn http(base: &str, give_up: Duration) -> Http {
    let backoff =
        Backoff { first: Duration::from_millis(5), ceiling: Duration::from_millis(20), give_up };
    Http::with_backoff(base, backoff).unwrap()
}

const STORAGE: &str = r#"{"error": "fleet DB: disk I/O error", "code": "error", "hint": "h"}"#;

#[test]
fn fleetds_own_5xx_in_a_row_gives_up_and_stops_the_pass() {
    let (base, hits) = serve(vec![(500, STORAGE); 1000]);
    let e = http(&base, Duration::from_millis(100)).heartbeat("r").unwrap_err();
    let Failure::Unavailable(text) = e else { panic!("{e:?}") };
    assert!(text.contains("HTTP 500") && text.contains("disk I/O error"), "{text}");
    assert!(*hits.lock().unwrap() > 1, "tried once only");
}

#[test]
fn a_restarting_fleetd_is_waited_out_with_no_bound() {
    // A 502 from the integration (no fleetd body) is fleetd away, even
    // with a give-up of zero; so is a 503 that is not fleetd's JSON.
    let (base, hits) = serve(vec![(502, "Bad Gateway"), (503, "{\"error\": \"x\"}"), (502, "")]);
    http(&base, Duration::ZERO).heartbeat("r").unwrap();
    assert_eq!(*hits.lock().unwrap(), 4);
}
