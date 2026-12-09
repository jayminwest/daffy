//! Plain HTTP/1.1 for the fake fleetds: one request per connection, then
//! `Connection: close`. A kill of a client mid-request only breaks its
//! connection.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::time::Duration;

use daffy_core::codemode::gateway::REFUSED;

/// One request.
pub struct Request {
    pub method: String,
    /// The path, without the query.
    pub path: String,
    /// Lowercase names.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// Reads one request from `conn`; `None` for a broken one.
pub fn read(conn: &TcpStream) -> Option<Request> {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(30)));
    let mut read = BufReader::new(conn.try_clone().ok()?);
    let mut line = String::new();
    read.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        match read.read_line(&mut header) {
            Ok(0) | Err(_) => return None,
            Ok(_) if header.trim().is_empty() => break,
            Ok(_) => {
                if let Some((name, value)) = header.split_once(':') {
                    headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
                }
            }
        }
    }
    let length = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; length];
    read.read_exact(&mut body).ok()?;
    let path = target.split('?').next().unwrap_or("").to_owned();
    Some(Request { method: method.to_owned(), path, headers, body })
}

/// Answers `status` with the JSON `answer`; a 403 is a refusal
/// (`fleetd/model-proxy.md`).
pub fn respond(mut conn: TcpStream, status: u16, answer: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        409 => "Conflict",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let refused = if status == 403 { format!("{REFUSED}: 1\r\n") } else { String::new() };
    let _ = write!(
        conn,
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n{refused}\
         content-length: {}\r\nconnection: close\r\n\r\n{answer}",
        answer.len()
    );
}
