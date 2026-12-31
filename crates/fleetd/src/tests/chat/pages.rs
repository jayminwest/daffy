//! The `/chat/*` pages (`fleetd/chat.md`, "`/chat/*` pages";
//! `fleetd/dashboard.md`, "Chat (`/chat/*`)") through port 8000: safe
//! Markdown, the DM, room and thread pages with no script, the menu's
//! `Chat (n)` badge, the attachments, the redaction and the stream.

use std::net::SocketAddr;
use std::time::Duration;

use super::{DASH, Reply, body, fleetd, operator, post, send};

/// A PNG's first bytes: enough for a type and a hash.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\npng";
const JPEG: &[u8] = b"\xff\xd8\xff\xe0jpeg";
const GIF: &[u8] = b"GIF89a";
const WEBP: &[u8] = b"RIFF....WEBP";
const PDF: &[u8] = b"%PDF-1.4\n";
const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";

/// A client that never follows a redirect: a 303 is the answer under test.
fn bare() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

/// `path` as `user`, the operator or a read-only one.
async fn get_page(addr: SocketAddr, path: &str, user: &str) -> Reply {
    let req = bare()
        .get(format!("http://{addr}{path}"))
        .header("X-Exedev-Userid", user)
        .header("X-Exedev-Email", "op@x.y");
    send(req).await
}

/// `POST path` as `user` with a URL-encoded form, from the dashboard's own
/// origin.
async fn form(addr: SocketAddr, path: &str, user: &str, body: &str) -> Reply {
    let req = bare()
        .post(format!("http://{addr}{path}"))
        .header("X-Exedev-Userid", user)
        .header("X-Exedev-Email", "op@x.y")
        .header("Origin", DASH)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body.to_owned());
    send(req).await
}

/// `s` as one form value: every byte but `A-Z a-z 0-9 - _ . ~` as `%XX`.
fn enc(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0xf)]));
        }
    }
    out
}

/// The no-JS composer: a multipart form with `msg_id`, `text` and one
/// file.
async fn compose(
    addr: SocketAddr,
    path: &str,
    msg_id: &str,
    text: &str,
    file: Option<(&str, &str, &[u8])>,
) -> Reply {
    let boundary = "daffyboundary";
    let mut body = Vec::new();
    for (name, value) in [("msg_id", msg_id), ("text", text)] {
        let head = format!("--{boundary}\r\n");
        body.extend_from_slice(head.as_bytes());
        let line = format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n");
        body.extend_from_slice(line.as_bytes());
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    if let Some((name, mime, data)) = file {
        let head = format!("--{boundary}\r\n");
        body.extend_from_slice(head.as_bytes());
        let line = format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
             Content-Type: {mime}\r\n\r\n"
        );
        body.extend_from_slice(line.as_bytes());
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let req = bare()
        .post(format!("http://{addr}{path}"))
        .header("X-Exedev-Userid", super::OPERATOR)
        .header("X-Exedev-Email", "op@x.y")
        .header("Origin", DASH)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(body);
    send(req).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dm_renders_safe_markdown_and_posts_once() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let text = "<script>alert(1)</script> [x](javascript:alert(1)) \
                [ok](https://example.com) [mail](mailto:op@x.y)\n\
                # Head\n- a\n- b\n**bold** and *em* and `code`";
    let body = format!("msg_id=one&text={}", enc(text));
    let sent = form(addr, "/chat/dm/pm", super::OPERATOR, &body).await;
    assert_eq!(sent.status, 303, "{}", sent.text());
    assert_eq!(sent.header("location"), "/chat/dm/pm");
    // The same msg_id again posts nothing twice (O22).
    let again = form(addr, "/chat/dm/pm", super::OPERATOR, &body).await;
    assert_eq!(again.status, 303, "{}", again.text());
    let page = get_page(addr, "/chat/dm/pm", super::OPERATOR).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let html = page.text();
    assert_eq!(html.matches("<div id=\"msg-").count(), 1, "{html}");
    for part in [
        "&lt;script&gt;alert(1)&lt;/script&gt;",
        "[x](javascript:alert(1))",
        "<a href=\"https://example.com\">ok</a>",
        "<a href=\"mailto:op@x.y\">mail</a>",
        "<h1>Head</h1>",
        "<ul>\n<li>a</li>\n<li>b</li>\n</ul>",
        "<strong>bold</strong>",
        "<em>em</em>",
        "<code>code</code>",
        "<form id=\"composer\" method=\"post\" action=\"/chat/dm/pm\"",
        "data-chat-composer",
        "data-blob=\"/chat/dm/pm/blob\"",
        "enctype=\"multipart/form-data\"",
        "name=\"msg_id\"",
        "<textarea id=\"msg\" name=\"text\" rows=\"4\">",
    ] {
        assert!(html.contains(part), "{part}\n{html}");
    }
    assert!(!html.contains("<script>alert"), "{html}");
    assert!(!html.contains("href=\"javascript:"), "{html}");
    // Too long: 409, the page, the error and the kept composer.
    let big = "a".repeat(70_000);
    let refused =
        form(addr, "/chat/dm/pm", super::OPERATOR, &format!("msg_id=big&text={big}")).await;
    assert_eq!(refused.status, 409, "{}", refused.text());
    let page = refused.text();
    assert!(page.contains("the message is over the limit of 65536 bytes."), "{page}");
    assert!(page.contains("value=\"big\""), "{page}");
    assert!(page.contains("<textarea id=\"msg\" name=\"text\" rows=\"4\">aaaa"), "{page}");
    // Empty text is refused too, and stored nothing.
    let empty = form(addr, "/chat/dm/pm", super::OPERATOR, "msg_id=e1&text=+").await;
    assert_eq!(empty.status, 409);
    assert!(empty.text().contains("the message is empty. Write something."), "{}", empty.text());
    // A read-only operator reads the page and has no composer; a write is
    // the auth layer's 403.
    let ro = get_page(addr, "/chat/dm/pm", "ro-user").await;
    assert_eq!(ro.status, 200, "{}", ro.text());
    assert!(!ro.text().contains("<form id=\"composer\""), "{}", ro.text());
    assert!(!ro.text().contains("data-chat-composer"), "{}", ro.text());
    let refused = form(addr, "/chat/dm/pm", "ro-user", "msg_id=x&text=hi").await;
    assert_eq!(refused.status, 403);
    // An agent the fleet does not have is the 404 page.
    let absent = get_page(addr, "/chat/dm/nobody", super::OPERATOR).await;
    assert_eq!(absent.status, 404);
    assert!(absent.text().contains("there is no agent nobody."), "{}", absent.text());
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_and_its_thread_render_and_manage_members() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let made = form(addr, "/chat/rooms", super::OPERATOR, "slug=daffy&members=pm&members=ci").await;
    assert_eq!(made.status, 303, "{}", made.text());
    assert_eq!(made.header("location"), "/chat/rooms/daffy");
    let bad = form(addr, "/chat/rooms", super::OPERATOR, "slug=Bad_Slug").await;
    assert_eq!(bad.status, 409, "{}", bad.text());
    assert!(bad.text().contains("a room&#39;s name is"), "{}", bad.text());
    let again = form(addr, "/chat/rooms", super::OPERATOR, "slug=daffy").await;
    assert_eq!(again.status, 409, "{}", again.text());
    assert!(again.text().contains("already_exists"), "{}", again.text());
    let page = get_page(addr, "/chat/rooms/daffy", super::OPERATOR).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let html = page.text();
    for part in [
        "action=\"/chat/rooms/daffy/members\"",
        "name=\"members\" value=\"pm\" checked",
        "name=\"members\" value=\"ci\" checked",
        "<form id=\"composer\" method=\"post\" action=\"/chat/rooms/daffy\"",
    ] {
        assert!(html.contains(part), "{part}\n{html}");
    }
    let root = form(addr, "/chat/rooms/daffy", super::OPERATOR, "msg_id=r1&text=the+root").await;
    assert_eq!(root.status, 303, "{}", root.text());
    assert_eq!(root.header("location"), "/chat/rooms/daffy");
    let listed = operator(addr, "GET", "/chat/api/messages?conv=room/daffy", None).await;
    let id = listed.json()["messages"][0]["id"].as_i64().unwrap();
    let page = get_page(addr, "/chat/rooms/daffy", super::OPERATOR).await.text();
    assert!(page.contains("the root"), "{page}");
    let link = format!("<a href=\"/chat/rooms/daffy/{id}\">Reply</a>");
    assert!(page.contains(&link), "{link}\n{page}");
    let reply =
        form(addr, &format!("/chat/rooms/daffy/{id}"), super::OPERATOR, "msg_id=r2&text=a+reply")
            .await;
    assert_eq!(reply.status, 303, "{}", reply.text());
    assert_eq!(reply.header("location"), format!("/chat/rooms/daffy/{id}"));
    let thread = get_page(addr, &format!("/chat/rooms/daffy/{id}"), super::OPERATOR).await;
    assert_eq!(thread.status, 200, "{}", thread.text());
    let html = thread.text();
    assert!(html.contains("the root") && html.contains("a reply"), "{html}");
    assert!(html.contains(&format!("action=\"/chat/rooms/daffy/{id}\"")), "{html}");
    assert!(html.contains("data-blob=\"/chat/rooms/daffy/blob\""), "{html}");
    // A room or a thread that is not there is the 404 page.
    assert_eq!(get_page(addr, "/chat/rooms/daffy/9999", super::OPERATOR).await.status, 404);
    assert_eq!(get_page(addr, "/chat/rooms/nope", super::OPERATOR).await.status, 404);
    // Members replaced: only ci stays, and an unknown one is a 409 page.
    let changed = form(addr, "/chat/rooms/daffy/members", super::OPERATOR, "members=ci").await;
    assert_eq!(changed.status, 303, "{}", changed.text());
    let page = get_page(addr, "/chat/rooms/daffy", super::OPERATOR).await.text();
    assert!(page.contains("name=\"members\" value=\"ci\" checked"), "{page}");
    assert!(!page.contains("name=\"members\" value=\"pm\" checked"), "{page}");
    let ghost = form(addr, "/chat/rooms/daffy/members", super::OPERATOR, "members=nobody").await;
    assert_eq!(ghost.status, 409, "{}", ghost.text());
    assert!(ghost.text().contains("unknown_agent"), "{}", ghost.text());
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_menu_badge_is_the_unread_sum_and_a_read_clears_one() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let made = form(addr, "/chat/rooms", super::OPERATOR, "slug=daffy&members=pm").await;
    assert_eq!(made.status, 303, "{}", made.text());
    let dm = post(addr, "pm", body("dm/pm", "dm unread", "pm/1/1")).await;
    assert_eq!(dm.status, 200, "{}", dm.text());
    let dm_id = dm.json()["id"].as_i64().unwrap();
    let room = post(addr, "pm", body("room/daffy", "room unread", "pm/1/2")).await;
    assert_eq!(room.status, 200, "{}", room.text());
    let room_id = room.json()["id"].as_i64().unwrap();
    let index = get_page(addr, "/chat", super::OPERATOR).await;
    assert_eq!(index.status, 200, "{}", index.text());
    let html = index.text();
    assert!(html.contains("action=\"/chat/rooms\""), "{html}");
    assert!(html.contains("<a href=\"/chat/dm/pm\">pm</a> <span class=\"count\">1</span>"));
    // On `/chat` itself the menu marks Chat (bold); on another page it is
    // the link with the unread sum as its badge.
    let here =
        "<span><b aria-current=\"page\">Chat</b><span id=\"chat-count\" class=\"count\">2</span>";
    assert!(html.contains(here), "{html}");
    let events = get_page(addr, "/events", super::OPERATOR).await;
    assert_eq!(events.status, 200, "{}", events.text());
    let badge = "<span><a href=\"/chat\">Chat</a><span id=\"chat-count\" class=\"count\">2</span>";
    assert!(events.text().contains(badge), "{}", events.text());
    // A GET changes nothing (invariant 11): the cursor advances on the POST.
    let page = get_page(addr, "/chat/dm/pm", super::OPERATOR).await.text();
    assert!(page.contains("dm unread"), "{page}");
    assert!(page.contains("Unread: <span class=\"count\">1</span>"), "{page}");
    assert!(page.contains("id=\"mark-read\""), "{page}");
    assert!(page.contains("<input type=\"hidden\" name=\"through\" value=\"1\">"), "{page}");
    let still = get_page(addr, "/events", super::OPERATOR).await.text();
    assert!(still.contains(badge), "{still}");
    // Mark read posts through and redirects back to the page it came from.
    let body = format!("through={dm_id}&back=/chat/dm/pm");
    let read = form(addr, "/chat/dm/pm/read", super::OPERATOR, &body).await;
    assert_eq!(read.status, 303, "{}", read.text());
    assert_eq!(read.header("location"), "/chat/dm/pm");
    let after = get_page(addr, "/events", super::OPERATOR).await.text();
    assert!(after.contains("class=\"count\">1</span></span>"), "{after}");
    let dm_page = get_page(addr, "/chat/dm/pm", super::OPERATOR).await.text();
    assert!(!dm_page.contains("id=\"mark-read\""), "{dm_page}");
    // The room is still unread; reading it clears the badge.
    let body = format!("through={room_id}");
    let read = form(addr, "/chat/rooms/daffy/read", super::OPERATOR, &body).await;
    assert_eq!(read.status, 303, "{}", read.text());
    assert_eq!(read.header("location"), "/chat/rooms/daffy");
    let done = get_page(addr, "/events", super::OPERATOR).await.text();
    let empty = "<span><a href=\"/chat\">Chat</a><span id=\"chat-count\"></span>";
    assert!(done.contains(empty), "{done}");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attachments_render_inline_only_for_images() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let images = [
        ("shot.png", "image/png", PNG),
        ("photo.jpg", "image/jpeg", JPEG),
        ("anim.gif", "image/gif", GIF),
        ("pic.webp", "image/webp", WEBP),
    ];
    for (i, &(name, mime, data)) in images.iter().enumerate() {
        let id = format!("img{i}");
        let sent = compose(addr, "/chat/dm/pm", &id, "see file", Some((name, mime, data))).await;
        assert_eq!(sent.status, 303, "{}", sent.text());
    }
    let docs = [("doc.pdf", "application/pdf", PDF), ("vector.svg", "image/svg+xml", SVG)];
    for (i, &(name, mime, data)) in docs.iter().enumerate() {
        let id = format!("doc{i}");
        let sent = compose(addr, "/chat/dm/pm", &id, "download", Some((name, mime, data))).await;
        assert_eq!(sent.status, 303, "{}", sent.text());
    }
    let listed = operator(addr, "GET", "/chat/api/messages?conv=dm/pm", None).await;
    let messages = listed.json()["messages"].as_array().cloned().unwrap();
    assert_eq!(messages.len(), 6, "{}", listed.text());
    let page = get_page(addr, "/chat/dm/pm", super::OPERATOR).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let html = page.text();
    for message in &messages {
        let blob = &message["blobs"][0];
        let name = blob["name"].as_str().unwrap().to_owned();
        let hash = blob["hash"].as_str().unwrap().to_owned();
        let mime = blob["mime"].as_str().unwrap().to_owned();
        let img = format!("<img src=\"/chat/blobs/{hash}\" alt=\"{name}\">");
        let link = format!("<a href=\"/chat/blobs/{hash}\">{name}</a>");
        if matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
            assert!(html.contains(&img), "{img}\n{html}");
        } else {
            assert!(!html.contains(&img), "{img}\n{html}");
            assert!(html.contains(&link), "{link}\n{html}");
        }
    }
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn redaction_shows_the_reminder_and_hides_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let file = Some(("shot.png", "image/png", PNG));
    let sent = compose(addr, "/chat/dm/pm", "r1", "see file", file).await;
    assert_eq!(sent.status, 303, "{}", sent.text());
    let listed = operator(addr, "GET", "/chat/api/messages?conv=dm/pm", None).await.json();
    let message = &listed["messages"][0];
    let id = message["id"].as_i64().unwrap();
    let hash = message["blobs"][0]["hash"].as_str().unwrap().to_owned();
    let html = get_page(addr, "/chat/dm/pm", super::OPERATOR).await.text();
    let redact = format!("action=\"/chat/messages/{id}/redact\"");
    assert!(html.contains(&redact), "{redact}\n{html}");
    assert!(html.contains("run daffy purge on pm."), "{html}");
    // Redact: 303 back, and the page shows the line and the reminder, and
    // holds neither the text nor the blob.
    let back = "back=%2Fchat%2Fdm%2Fpm";
    let done = form(addr, &format!("/chat/messages/{id}/redact"), super::OPERATOR, back).await;
    assert_eq!(done.status, 303, "{}", done.text());
    assert_eq!(done.header("location"), "/chat/dm/pm");
    let page = get_page(addr, "/chat/dm/pm", super::OPERATOR).await.text();
    assert!(page.contains(&format!("<div id=\"msg-{id}\" ")), "{page}");
    assert!(page.contains("class=\"chat-redacted\">redacted by usr-op at "), "{page}");
    assert!(page.contains("run daffy purge on pm."), "{page}");
    assert!(!page.contains("see file"), "{page}");
    assert!(!page.contains(&hash), "{page}");
    // A message that is not there is a 409 page; a foreign `back` goes to
    // `/chat`.
    let absent = form(addr, "/chat/messages/9999/redact", super::OPERATOR, back).await;
    assert_eq!(absent.status, 409, "{}", absent.text());
    assert!(absent.text().contains("unknown_message"), "{}", absent.text());
    let file = Some(("doc.pdf", "application/pdf", PDF));
    let sent = compose(addr, "/chat/dm/pm", "r2", "second", file).await;
    assert_eq!(sent.status, 303, "{}", sent.text());
    let listed = operator(addr, "GET", "/chat/api/messages?conv=dm/pm", None).await.json();
    let doc = listed["messages"][1]["id"].as_i64().unwrap();
    let foreign = form(
        addr,
        &format!("/chat/messages/{doc}/redact"),
        super::OPERATOR,
        "back=https%3A%2F%2Fevil.example%2F",
    )
    .await;
    assert_eq!(foreign.status, 303, "{}", foreign.text());
    assert_eq!(foreign.header("location"), "/chat");
    fleetd.stop().await;
}

/// A page's open stream, as the browser's `EventSource` reads it.
struct Stream {
    res: reqwest::Response,
    buf: String,
}

impl Stream {
    async fn open(addr: SocketAddr, path: &str, last_event_id: Option<i64>) -> Self {
        let mut req = bare().get(format!("http://{addr}{path}"));
        req = req.header("X-Exedev-Userid", super::OPERATOR);
        if let Some(id) = last_event_id {
            req = req.header("Last-Event-ID", id.to_string());
        }
        let res = req.send().await.unwrap();
        assert_eq!(res.status(), 200, "{path}");
        assert_eq!(res.headers()["content-type"], "text/event-stream", "{path}");
        Self { res, buf: String::new() }
    }

    /// Reads until `needle` is in what arrived, within `within`, and gives
    /// everything read.
    async fn until(&mut self, within: Duration, needle: &str) -> String {
        let end = tokio::time::Instant::now() + within;
        loop {
            if self.buf.contains(needle) {
                return self.buf.clone();
            }
            let left = end.saturating_duration_since(tokio::time::Instant::now());
            let chunk = tokio::time::timeout(left, self.res.chunk()).await;
            let Ok(Ok(Some(chunk))) = chunk else {
                panic!("no {needle} within {within:?}: {}", self.buf);
            };
            self.buf.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_appends_a_new_message_and_resumes_after_last_event_id() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let mut first = Stream::open(addr, "/chat/dm/pm/stream?after=0", None).await;
    let sent = post(addr, "pm", body("dm/pm", "hello stream", "pm/1/1")).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    let id = sent.json()["id"].as_i64().unwrap();
    let got = first.until(Duration::from_secs(3), "\"op\":\"append\"").await;
    assert!(got.contains("event: patch"), "{got}");
    assert!(got.contains(&format!("msg-{id}")), "{got}");
    assert!(got.contains("hello stream"), "{got}");
    assert!(got.contains(&format!("id: {id}\n")), "{got}");
    // A reconnect with Last-Event-ID resumes after it: only the next one.
    let mut second = Stream::open(addr, "/chat/dm/pm/stream", Some(id)).await;
    let sent = post(addr, "pm", body("dm/pm", "second", "pm/1/2")).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    let next = sent.json()["id"].as_i64().unwrap();
    let got = second.until(Duration::from_secs(3), "\"op\":\"append\"").await;
    assert!(got.contains(&format!("msg-{next}")), "{got}");
    assert!(got.contains("second"), "{got}");
    assert!(!got.contains(&format!("msg-{id}")), "{got}");
    // A stream of a conversation that is not there is the 404 page.
    let absent = get_page(addr, "/chat/dm/nobody/stream", super::OPERATOR).await;
    assert_eq!(absent.status, 404, "{}", absent.text());
    fleetd.stop().await;
}
