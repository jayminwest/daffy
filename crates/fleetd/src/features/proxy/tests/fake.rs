//! A fake `llm` integration: raw TCP, so the test sees the exact request
//! bytes that fleetd sent, and controls when each response part goes out.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};

/// One request as the upstream saw it.
pub struct Seen {
    /// The request line and headers, lowercased.
    pub head: String,
    pub body: Vec<u8>,
}

/// One canned answer: parts written in order; after the first part the
/// fake waits for `gate` when it is set.
#[derive(Clone, Default)]
pub struct Answer {
    pub parts: Vec<Vec<u8>>,
    pub gate: Option<Arc<Notify>>,
}

pub struct Upstream {
    pub url: String,
    pub seen: mpsc::UnboundedReceiver<Seen>,
    answers: Arc<Mutex<Vec<Answer>>>,
}

impl Upstream {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/openrouter/v1/messages", listener.local_addr().unwrap());
        let (tx, seen) = mpsc::unbounded_channel();
        let answers: Arc<Mutex<Vec<Answer>>> = Arc::default();
        let queue = answers.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (head, body) = read(&mut sock).await;
                let _ = tx.send(Seen { head, body });
                let answer = {
                    let mut q = queue.lock().unwrap();
                    if q.is_empty() { Answer::default() } else { q.remove(0) }
                };
                tokio::spawn(async move {
                    for (i, part) in answer.parts.iter().enumerate() {
                        if sock.write_all(part).await.is_err() {
                            return;
                        }
                        let _ = sock.flush().await;
                        if i == 0
                            && let Some(g) = &answer.gate
                        {
                            g.notified().await;
                        }
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        Self { url, seen, answers }
    }

    /// Queues the answer to the next request.
    pub fn answer(&self, a: Answer) {
        self.answers.lock().unwrap().push(a);
    }

    /// Queues one whole response.
    pub fn respond(&self, bytes: Vec<u8>) {
        self.answer(Answer { parts: vec![bytes], gate: None });
    }

    /// No request reached the upstream since the last `recv`.
    pub fn quiet(&mut self) -> bool {
        self.seen.try_recv().is_err()
    }
}

async fn read(sock: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let split = loop {
        let n = sock.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..split]).to_lowercase();
    let len: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .map_or(0, |v| v.trim().parse().unwrap());
    while buf.len() < split + len {
        let n = sock.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
    }
    (head, buf[split..].to_vec())
}

pub fn http(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// An SSE stream of one message with `cost` (USD) and cache tokens.
pub fn stream(cost: f64) -> String {
    format!(
        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"model\":\"m4\",\"provider\":\"Anthropic\",\"usage\":{{\"input_tokens\":11,\"cache_read_input_tokens\":40,\"cache_creation_input_tokens\":5}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
         event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"hi\"}}}}\n\n\
         event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":3,\"cost\":{cost}}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    )
}

pub fn sse(cost: f64) -> Vec<u8> {
    http("200 OK", "content-type: text/event-stream\r\n", &stream(cost))
}
