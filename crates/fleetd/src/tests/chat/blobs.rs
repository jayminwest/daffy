//! Attachments (`fleetd/chat.md`, "Attachments") both ways: an agent's
//! upload, the operator's download with the headers `blob_display` gives,
//! the operator's upload, and the limits.

use serde_json::json;

use super::{Reply, client, drain, fleetd, operator, send};

/// A PNG's first bytes: enough for a type and a hash.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really";

/// A small PDF.
const PDF: &[u8] = b"%PDF-1.4\n";

/// `POST /chat/send` as the operator with `hashes`, and the answer.
async fn said(addr: std::net::SocketAddr, to: &str, text: &str, hashes: &[&str]) -> Reply {
    let body = json!({"to": to, "text": text, "blobs": hashes});
    operator(addr, "POST", "/chat/send", Some(body)).await
}

/// `GET /chat/blobs/<hash>` as the operator.
async fn blob(addr: std::net::SocketAddr, hash: &str) -> Reply {
    operator(addr, "GET", &format!("/chat/blobs/{hash}"), None).await
}

/// Uploads `data` as `name` of type `mime`, and gives the hash fleetd
/// answers.
async fn store(addr: std::net::SocketAddr, name: &str, mime: &str, data: &[u8]) -> String {
    let up = super::upload(addr, "ci", name, mime, data).await;
    assert_eq!(up.status, 200, "{}", up.text());
    up.json()["hash"].as_str().unwrap().to_owned()
}

/// The status, the type and the disposition of one blob's answer.
async fn served(addr: std::net::SocketAddr, hash: &str) -> (u16, String, String) {
    let res = blob(addr, hash).await;
    (res.status, res.header("content-type"), res.header("content-disposition"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_png_is_inline_and_every_other_type_is_a_download() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let picture = store(addr, "shot.png", "image/png", PNG).await;
    let image = super::upload(addr, "ci", "shot.png", "image/png", PNG).await;
    assert_eq!(image.json()["mime"], "image/png");
    assert_eq!(image.json()["bytes"].as_u64(), Some(u64::try_from(PNG.len()).unwrap()));
    // The same bytes again are one row: content-addressed.
    let twice = super::upload(addr, "ci", "again.png", "image/png", PNG).await;
    assert_eq!(twice.json()["hash"], picture.as_str());
    // An image renders inline, same-origin, and never as a guess.
    let (status, kind, disposition) = served(addr, &picture).await;
    assert_eq!((status, kind.as_str()), (200, "image/png"));
    assert_eq!(disposition, "inline");
    assert_eq!(blob(addr, &picture).await.header("x-content-type-options"), "nosniff");
    assert_eq!(blob(addr, &picture).await.body, PNG.to_vec());
    // Every other type is a download: no HTML, no SVG, no script.
    let document = store(addr, "doc.pdf", "application/pdf", PDF).await;
    let (status, kind, disposition) = served(addr, &document).await;
    assert_eq!((status, kind.as_str()), (200, "application/octet-stream"));
    assert_eq!(disposition, "attachment; filename=\"doc.pdf\"");
    assert_eq!(blob(addr, &document).await.header("x-content-type-options"), "nosniff");
    assert_eq!(blob(addr, &document).await.body, PDF.to_vec());
    // An SVG is a download too.
    let vector = store(addr, "x.svg", "image/svg+xml", b"<svg/>").await;
    let (_, kind, disposition) = served(addr, &vector).await;
    assert_eq!(kind, "application/octet-stream");
    assert_eq!(disposition, "attachment; filename=\"x.svg\"");
    // The agent fetches the same bytes over its own port.
    let path = format!("/v1/chat/blob/{picture}");
    let fetched = super::agent(addr, "pm", "GET", &path, None).await;
    assert_eq!((fetched.status, fetched.body.clone()), (200, PNG.to_vec()));
    // A hash that is no blob, and one that is not a hash, are 404.
    let absent = blob(addr, "0".repeat(64).as_str()).await;
    assert_eq!(absent.status, 404);
    assert!(absent.json()["error"].as_str().unwrap().starts_with("no such attachment: "));
    assert_eq!(blob(addr, "nonsense").await.status, 404);
    // A message names both hashes, and the page shows their metadata.
    let sent = said(addr, "dm/ci", "look", &[&picture, &document]).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    let page = operator(addr, "GET", "/chat/api/messages?conv=dm/ci", None).await;
    let message = &page.json()["messages"][0];
    assert_eq!(message["blobs"].as_array().unwrap().len(), 2);
    assert_eq!(message["blobs"][0]["name"], "again.png");
    assert_eq!(drain(addr, "ci").await.len(), 1);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_operator_uploads_a_form_file_and_the_agent_gets_it() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    // A multipart form, as the page's no-JS composer sends it.
    let boundary = "daffyboundary";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    let disposition = "Content-Disposition: form-data; name=\"file\"; filename=\"shot.png\"\r\n";
    body.extend_from_slice(disposition.as_bytes());
    body.extend_from_slice(b"Content-Type: image/png\r\n\r\n");
    body.extend_from_slice(PNG);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let url = format!("http://{addr}/chat/dm/pm/blob");
    let form = format!("multipart/form-data; boundary={boundary}");
    let req = client()
        .post(url)
        .header("X-Exedev-Userid", super::OPERATOR)
        .header("Origin", super::DASH)
        .header("Content-Type", form)
        .body(body);
    let uploaded = send(req).await;
    assert_eq!(uploaded.status, 200, "{}", uploaded.text());
    assert_eq!(uploaded.json()["name"], "shot.png");
    assert_eq!(uploaded.json()["mime"], "image/png");
    assert_eq!(uploaded.json()["bytes"].as_u64(), Some(u64::try_from(PNG.len()).unwrap()));
    let hash = uploaded.json()["hash"].as_str().unwrap().to_owned();
    // The message that names it reaches pm, with the hash and its metadata.
    let sent = said(addr, "dm/pm", "here it is", &[&hash]).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    let items = drain(addr, "pm").await;
    assert_eq!(items[0]["attachments"][0]["hash"], hash.as_str());
    assert_eq!(items[0]["attachments"][0]["name"], "shot.png");
    // A DM that is no agent, and a room that is not there, are 404.
    let ghost = format!("http://{addr}/chat/dm/nobody/blob");
    let req = client()
        .post(ghost)
        .header("X-Exedev-Userid", super::OPERATOR)
        .header("Origin", super::DASH)
        .header("X-Daffy-Filename", "a.png")
        .body(PNG.to_vec());
    assert_eq!(send(req).await.status, 404);
    let nowhere = format!("http://{addr}/chat/rooms/nowhere/blob");
    let req = client()
        .post(nowhere)
        .header("X-Exedev-Userid", super::OPERATOR)
        .header("Origin", super::DASH)
        .header("X-Daffy-Filename", "a.png")
        .body(PNG.to_vec());
    assert_eq!(send(req).await.status, 404);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn too_many_files_and_one_too_large_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    // One file of 20 MB + 1 byte is over the limit, and nothing is stored.
    let huge = vec![7_u8; 20 * 1024 * 1024 + 1];
    let refused = super::upload(addr, "pm", "big.bin", "application/octet-stream", &huge).await;
    assert_eq!(refused.status, 422, "{}", refused.text());
    assert_eq!(refused.json()["code"], "attachment_refused");
    assert!(refused.json()["error"].as_str().unwrap().contains("too large"));
    // Eleven hashes in one message are too many.
    let mut names = Vec::new();
    for i in 0..11_u8 {
        let each = super::upload(addr, "pm", "f.bin", "application/octet-stream", &[i]).await;
        assert_eq!(each.status, 200, "{}", each.text());
        names.push(each.json()["hash"].as_str().unwrap().to_owned());
    }
    let hashes: Vec<&str> = names.iter().map(String::as_str).collect();
    let refused = said(addr, "dm/pm", "eleven", &hashes).await;
    assert_eq!(refused.status, 422, "{}", refused.text());
    assert_eq!(refused.json()["code"], "attachment_refused");
    assert!(refused.json()["error"].as_str().unwrap().contains("too many"));
    // A hash that is no stored blob refuses the message too.
    let missing = said(addr, "dm/pm", "ghost", &["1".repeat(64).as_str()]).await;
    let body = missing.json();
    assert_eq!((missing.status, body["code"].as_str()), (422, Some("attachment_refused")));
    // A redaction drops the blob nothing else names.
    let alone = store(addr, "one.png", "image/png", b"only once").await;
    let sent = said(addr, "dm/pm", "one file", &[&alone]).await;
    let id = sent.json()["id"].as_i64().unwrap();
    assert_eq!(blob(addr, &alone).await.status, 200);
    let redacted = operator(addr, "POST", "/chat/api/redact", Some(json!({"msg": id}))).await;
    assert_eq!(redacted.status, 200, "{}", redacted.text());
    assert_eq!(blob(addr, &alone).await.status, 404);
    fleetd.stop().await;
}
