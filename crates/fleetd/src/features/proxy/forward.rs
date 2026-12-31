//! The forward (`fleetd/model-proxy.md`, "Forwarding"): the body bytes as
//! they came, four request headers, and the response streamed back while a
//! [`Meter`] reads a copy. The `model_calls` row is updated once the
//! stream ends, breaks, or agentd goes away: until then it counts against
//! the budgets at [`calls::IN_FLIGHT`], so no path leaves it open.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::procedures::budget;
use daffy_core::fleet::{FleetDb, Result as FleetResult};
use daffy_core::procedure::journal::RunId;
use daffy_core::proxy::calls::{self, End};
use daffy_core::proxy::{FORWARDED, Meter, UPSTREAM};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::Proxy;
use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// Response headers that pass back to agentd. The rest are the upstream's.
const BACK: [header::HeaderName; 2] = [header::CONTENT_TYPE, header::RETRY_AFTER];

/// Chunks in flight between the upstream and agentd.
const CHUNKS: usize = 16;

/// The open row of a forwarded call (`checks` wrote it). Dropped
/// before [`Row::finish`] (agentd went away while fleetd waited for the
/// upstream), it finishes the row as a broken stream with no cost.
pub(super) struct Row {
    fleet: Option<Fleet>,
    id: i64,
    started: Instant,
    /// A procedure run's call: its cost rolls up into `runs.cost_micros`.
    run: Option<RunId>,
}

impl Row {
    pub(super) fn new(fleet: Fleet, id: i64, run: Option<RunId>) -> Self {
        Self { fleet: Some(fleet), id, started: Instant::now(), run }
    }

    fn end(&self, status: Option<u16>, meter: Meter) -> End {
        End { duration_ms: ms(self.started), status, meter }
    }

    async fn finish(mut self, end: End) {
        if let Some(fleet) = self.fleet.take() {
            finish(&fleet, self.id, self.run, end).await;
        }
    }
}

impl Drop for Row {
    fn drop(&mut self) {
        let Some(fleet) = self.fleet.take() else { return };
        let (id, run, end) = (self.id, self.run, self.end(None, Meter::default()));
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn_blocking(move || {
                let _ = fleet.write(|db| finish_row(db, id, run, &end));
            });
        }
    }
}

pub(super) async fn forward(p: &Proxy, row: Row, headers: &HeaderMap, body: Bytes) -> Response {
    let settings = p.fleet.settings();
    let mut req = p.http.post(&settings.upstream);
    for name in FORWARDED {
        for value in headers.get_all(name) {
            req = req.header(name, value);
        }
    }
    // The model key goes to the configured upstream only; a client's own
    // `Authorization` is never in `FORWARDED`.
    if let Some(key) = &settings.model_key {
        req = req.bearer_auth(key.expose());
    }
    // `Bytes` goes out as it is: no layer parses or re-encodes it (R9).
    let mut resp = match req.body(body).send().await {
        Ok(r) => r,
        Err(e) => {
            let end = row.end(Some(502), Meter::default());
            row.finish(end).await;
            let body = ErrorBody::new(
                "upstream",
                format!("cannot reach the model upstream: {}", e.without_url()),
                Some("agentd retries; check the fleet VM's llm integration".into()),
            );
            let mut res = crate::http::error(StatusCode::BAD_GATEWAY, &body);
            res.headers_mut().insert(UPSTREAM, HeaderValue::from_static("1"));
            return res;
        }
    };
    let status = resp.status();
    let mut back = HeaderMap::new();
    for name in BACK {
        if let Some(v) = resp.headers().get(&name) {
            back.insert(name, v.clone());
        }
    }
    if !status.is_success() {
        back.insert(UPSTREAM, HeaderValue::from_static("1"));
    }
    let (tx, rx) = mpsc::channel(CHUNKS);
    tokio::spawn(async move {
        let mut meter = Meter::default();
        let whole = pump(&mut resp, &tx, &mut meter).await;
        let end = row.end(whole.then_some(status.as_u16()), meter);
        // The row before the end of the stream: agentd's next call sees
        // this one's cost, not its reservation.
        row.finish(end).await;
        drop(tx);
    });
    (status, back, Body::from_stream(Chunks(rx))).into_response()
}

/// Streams `resp` to agentd through `tx` while `meter` reads a copy. True
/// when the whole response went through; false when it broke or agentd
/// went away (then fleetd stops waiting for the upstream at once).
async fn pump(
    resp: &mut reqwest::Response,
    tx: &mpsc::Sender<io::Result<Bytes>>,
    meter: &mut Meter,
) -> bool {
    loop {
        let chunk = tokio::select! {
            chunk = resp.chunk() => chunk,
            () = tx.closed() => return false,
        };
        match chunk {
            Ok(Some(chunk)) => {
                meter.push(&chunk);
                if tx.send(Ok(chunk)).await.is_err() {
                    return false; // agentd went away
                }
            }
            Ok(None) => return true,
            Err(e) => {
                let _ = tx.send(Err(io::Error::other(e))).await;
                return false;
            }
        }
    }
}

fn ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

async fn finish(fleet: &Fleet, id: i64, run: Option<RunId>, end: End) {
    let fleet = fleet.clone();
    let _ = blocking(move || {
        fleet.write(|db| finish_row(db, id, run, &end)).map_err(|e| error_body(&e))
    })
    .await;
}

/// The row's end, then its run's cost (`runs.cost_micros`).
fn finish_row(db: &mut FleetDb, id: i64, run: Option<RunId>, end: &End) -> FleetResult<()> {
    calls::finish(db, id, end)?;
    run.map_or(Ok(()), |run| budget::roll_up(db, run))
}

/// The response body: the chunks the pump task sends.
struct Chunks(mpsc::Receiver<io::Result<Bytes>>);

impl futures_core::Stream for Chunks {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}
