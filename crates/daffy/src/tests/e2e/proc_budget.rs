//! A run's budget end to end (`fleetd/procedures.md`, "Budgets", K11):
//! on `proc_run`'s world with the agent calls' model requests going from
//! the run's VM through fleetd's real model proxy to a fake upstream that
//! bills each one. The second call of a run whose `limits.cost` the
//! first spent is refused `run_budget`, the run fails `budget`; a push
//! raises `limits.cost` and `daffy proc resume` finishes the run without
//! running the first call again.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::{Value, json};

use super::super::{json as doc, path};
use super::proc_run::{Setup, World};
use crate::output::exit;

fn script(cost: &str) -> String {
    format!(
        r#"export const meta = {{ name: "nightly", limits: {{ cost: {cost} }} }};
export default async function (input) {{
  const a = await agent({{ prompt: "one", definition: "pm" }});
  const b = await agent({{ prompt: "two", definition: "pm" }});
  return [a.text, b.text];
}}
"#
    )
}

/// One message that ends the turn with "hi", billed `cost` USD.
fn billed(cost: f64) -> String {
    format!(
        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"model\":\"m\",\"usage\":{{\"input_tokens\":11}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
         event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"hi\"}}}}\n\n\
         event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":3,\"cost\":{cost}}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// The model upstream fleetd forwards to: each request answered
/// [`billed`] `$0.50`, counted.
struct Upstream {
    url: String,
    seen: Arc<AtomicUsize>,
    _rt: tokio::runtime::Runtime,
}

impl Upstream {
    fn start() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("http://{}/v1/messages", listener.local_addr().unwrap());
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        let app = Router::new().fallback(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async move {
                let sse = [("content-type", "text/event-stream")];
                (StatusCode::OK, sse, billed(0.5)).into_response()
            }
        });
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, seen, _rt: rt }
    }
}

fn status(w: &World) -> Value {
    doc(&w.fleet.daffy(&["--json", "proc", "status", "1"]))
}

/// Run 1's status once it is `want`.
fn until(w: &World, want: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let s = status(w);
        if s["run"]["status"] == want {
            return s;
        }
        assert!(Instant::now() < deadline, "run 1 is {want}: {s}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_run_at_its_limits_cost_fails_budget_and_resumes_once_a_push_raises_it() {
    let up = Upstream::start();
    let text = script("0.5");
    let w = World::build(&Setup { runners: true, script: &text, upstream: Some(up.url.clone()) });
    let r = w.fleet.daffy(&["proc", "run", "nightly", "--wait"]);
    assert_eq!(r.code, exit::ERROR, "{} {}", r.out, r.err);
    let s = until(&w, "failed");
    assert_eq!(s["run"]["error_code"], "budget", "{s}");
    let error = s["run"]["error"].as_str().unwrap();
    assert_eq!(
        error,
        "run_budget: run 1 of nightly spent $0.50. Its limits.cost is $0.50. Raise limits.cost (daffy proc push), then daffy proc resume 1.",
    );
    // Call 1 went upstream; call 2 was refused at the proxy, before it.
    assert_eq!(up.seen.load(Ordering::SeqCst), 1);
    w.until("the VM goes", |e| e.names().is_empty());
    // A push raises limits.cost; the resumed run answers call 1 from its
    // journal and runs call 2 again, now within the budget.
    let raised = w.fleet.file("nightly.js", &script("2"));
    let r = w.fleet.daffy(&["proc", "push", "nightly", path(&raised)]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    let r = w.fleet.daffy(&["proc", "resume", "1"]);
    assert_eq!((r.code, r.out.as_str()), (exit::OK, ""), "{}", r.err);
    let s = until(&w, "succeeded");
    assert_eq!(s["run"]["result"], json!(["hi", "hi"]), "{s}");
    assert_eq!(up.seen.load(Ordering::SeqCst), 2);
    let journal = s["journal"].as_array().unwrap();
    assert_eq!(journal.len(), 2, "{s}");
    assert_eq!(journal[0]["pass"], 1, "call 1 ran once, in the first pass: {s}");
    let seen = w.exe.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|c| c.starts_with("new --name f-r1-pass2 ")), "{seen:?}");
    w.until("the VM goes", |e| e.names().is_empty());
}
