//! The operator's HTTP API (`fleetd/chat.md`, "Callers and routes") through
//! port 8000: a send, the rooms and their members, a page of a
//! conversation, the read cursor and a redaction.

use serde_json::{Value, json};

use super::{as_user, body, client, drain, fleetd, operator, reply, send};

/// A room `slug` with `members`, through the API; the answer must be 200.
async fn room(addr: std::net::SocketAddr, slug: &str, members: &[&str]) {
    let made = operator(
        addr,
        "POST",
        "/chat/api/rooms",
        Some(json!({"slug": slug, "members": members})),
    )
    .await;
    assert_eq!(made.status, 200, "{}", made.text());
}

/// `POST /chat/send` as the operator, and the message's id.
async fn said(addr: std::net::SocketAddr, to: &str, text: &str) -> i64 {
    let sent = operator(addr, "POST", "/chat/send", Some(json!({"to": to, "text": text}))).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    sent.json()["id"].as_i64().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_reaches_its_members_by_mention_broadcast_and_ambient() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    room(addr, "daffy", &["pm", "ci"]).await;
    // A top-level message that names nobody is ambient for every member: it
    // is stored and deferred, and wakes no one.
    said(addr, "room:daffy", "the build is green").await;
    for vm in ["pm", "ci"] {
        let items = drain(addr, vm).await;
        assert_eq!(items.len(), 1, "{vm} has {items:?}");
        assert_eq!(items[0]["addressed"], "ambient");
        assert_eq!(items[0]["wake"], "defer");
        assert_eq!(items[0]["conversation"], "room/daffy");
        assert_eq!(items[0]["sender"], format!("operator:{}", super::OPERATOR));
    }
    // A mention wakes the one it names, and the other stays ambient.
    said(addr, "room:daffy", "@ci look at this").await;
    let ci = drain(addr, "ci").await;
    let pair = (ci[0]["addressed"].as_str(), ci[0]["wake"].as_str());
    assert_eq!(pair, (Some("mention"), Some("now")));
    let pm = drain(addr, "pm").await;
    assert_eq!(pm[0]["addressed"], "ambient");
    // `@all` broadcasts to every member.
    said(addr, "room:daffy", "@all stand up").await;
    for vm in ["pm", "ci"] {
        let items = drain(addr, vm).await;
        assert_eq!(items[0]["addressed"], "broadcast");
        assert_eq!(items[0]["wake"], "now");
    }
    // An agent's own message is never delivered to it, and reaches the rest.
    let sent = super::post(addr, "ci", body("room/daffy", "ci here", "ci/1/1")).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    assert!(drain(addr, "ci").await.is_empty());
    let pm = drain(addr, "pm").await;
    assert_eq!(pm[0]["sender"], "agent:ci");
    assert_eq!(pm[0]["text"], "ci here");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_is_created_and_its_members_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    room(addr, "daffy", &["pm"]).await;
    let again =
        operator(addr, "POST", "/chat/api/rooms", Some(json!({"slug": "daffy"}))).await;
    assert_eq!(again.status, 409, "{}", again.text());
    assert_eq!(again.json()["code"], "already_exists");
    let bad = operator(addr, "POST", "/chat/api/rooms", Some(json!({"slug": "Bad_Slug"}))).await;
    assert_eq!((bad.status, bad.json()["code"].as_str()), (422, Some("invalid")));
    let ghost = operator(
        addr,
        "POST",
        "/chat/api/rooms",
        Some(json!({"slug": "ghost", "members": ["nobody"]})),
    )
    .await;
    assert_eq!((ghost.status, ghost.json()["code"].as_str()), (422, Some("unknown_agent")));
    let listed = operator(addr, "GET", "/chat/api/rooms", None).await;
    assert_eq!(listed.status, 200, "{}", listed.text());
    assert_eq!(listed.json()["rooms"], json!([{"room": "daffy", "members": ["pm"]}]));
    // A replaced member loses the room: it gets no new delivery.
    let changed = operator(
        addr,
        "POST",
        "/chat/api/rooms/daffy/members",
        Some(json!({"members": ["ci"]})),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text());
    said(addr, "room:daffy", "hello").await;
    assert!(drain(addr, "pm").await.is_empty());
    assert_eq!(drain(addr, "ci").await.len(), 1);
    let unknown = operator(
        addr,
        "POST",
        "/chat/api/rooms/nope/members",
        Some(json!({"members": []})),
    )
    .await;
    assert_eq!((unknown.status, unknown.json()["code"].as_str()), (404, Some("unknown_room")));
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_reaches_only_the_agents_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    room(addr, "daffy", &["pm", "ci"]).await;
    let root = said(addr, "room:daffy", "the root").await;
    drain(addr, "pm").await;
    drain(addr, "ci").await;
    // pm replies in the thread: it is in it now, and ci is not.
    let sent = super::post(addr, "pm", reply("room/daffy", root, "first reply", "pm/1/1")).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    assert!(drain(addr, "pm").await.is_empty());
    assert!(drain(addr, "ci").await.is_empty());
    // The operator's reply reaches pm, which is in the thread, and not ci.
    let sent = operator(
        addr,
        "POST",
        "/chat/send",
        Some(json!({"to": format!("room:daffy/{root}"), "text": "answer"})),
    )
    .await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    let pm = drain(addr, "pm").await;
    let pair = (pm[0]["addressed"].as_str(), pm[0]["thread_id"].as_i64());
    assert_eq!(pair, (Some("thread"), Some(root)));
    assert!(drain(addr, "ci").await.is_empty());
    // A thread root that is not there is 404.
    let absent = operator(
        addr,
        "POST",
        "/chat/send",
        Some(json!({"to": "room:daffy/9999", "text": "nowhere"})),
    )
    .await;
    assert_eq!((absent.status, absent.json()["code"].as_str()), (404, Some("unknown_thread")));
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_needs_the_dashboards_own_origin_and_a_full_operator() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let send_body = Some(json!({"to": "pm", "text": "hello"}));
    // No Origin: a cross-site write.
    let url = format!("http://{addr}/chat/send");
    let bare = client()
        .post(url)
        .header("X-Exedev-Userid", super::OPERATOR)
        .header("Content-Type", "application/json")
        .body(send_body.clone().unwrap().to_string());
    let refused = send(bare).await;
    assert_eq!((refused.status, refused.json()["code"].as_str()), (403, Some("cross_site")));
    // Another origin is no better.
    let url = format!("http://{addr}/chat/send");
    let other = client()
        .post(url)
        .header("X-Exedev-Userid", super::OPERATOR)
        .header("Origin", "https://other.exe.xyz")
        .header("Content-Type", "application/json")
        .body(send_body.clone().unwrap().to_string());
    assert_eq!(send(other).await.status, 403);
    // A read-only operator may read and may not write.
    let read = as_user(addr, "ro-user", "GET", "/chat/api/rooms", None).await;
    assert_eq!(read.status, 200, "{}", read.text());
    // A read-only write is the auth layer's page, before any handler
    // (`fleetd/auth.md`, "Writes"): 403, and nothing stored.
    let write = as_user(addr, "ro-user", "POST", "/chat/send", send_body).await;
    assert_eq!(write.status, 403);
    assert!(write.text().contains("Read-only operator"), "{}", write.text());
    // The operator's own send is stored and reaches pm.
    assert_eq!(drain(addr, "pm").await.len(), 0, "the refusals stored nothing");
    let ok = operator(addr, "POST", "/chat/send", Some(json!({"to": "pm", "text": "hi"}))).await;
    assert_eq!(ok.status, 200, "{}", ok.text());
    assert_eq!(drain(addr, "pm").await.len(), 1);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_lists_a_conversation_and_the_cursor_counts_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    room(addr, "daffy", &["pm"]).await;
    let first = super::post(addr, "pm", body("room/daffy", "one", "pm/1/1")).await;
    assert_eq!(first.status, 200, "{}", first.text());
    let id = first.json()["id"].as_i64().unwrap();
    super::post(addr, "pm", body("room/daffy", "two", "pm/1/2")).await;
    said(addr, "dm/pm", "from the operator").await;
    let page = operator(addr, "GET", "/chat/api/messages?conv=room/daffy", None).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let messages = page.json()["messages"].as_array().cloned().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["text"], "one", "oldest first");
    assert_eq!(messages[0]["id"].as_i64(), Some(id));
    assert_eq!(messages[0]["sender"], json!({"kind": "agent", "id": "pm"}));
    // Two conversations are unread; reading one leaves the other.
    let read = operator(
        addr,
        "POST",
        "/chat/api/read",
        Some(json!({"conv": "room/daffy", "through": id})),
    )
    .await;
    assert_eq!(read.status, 200, "{}", read.text());
    assert_eq!(read.json()["unread"], 1, "the second message is still unread");
    let dm = operator(addr, "GET", "/chat/api/messages?conv=dm/pm", None).await;
    assert_eq!(dm.json()["messages"].as_array().unwrap().len(), 1);
    let bad = operator(addr, "GET", "/chat/api/messages?conv=nonsense", None).await;
    assert_eq!((bad.status, bad.json()["code"].as_str()), (422, Some("invalid")));
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redaction_keeps_the_row_and_names_the_agents_to_purge() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    room(addr, "daffy", &["pm", "ci"]).await;
    let id = said(addr, "room:daffy", "the secret").await;
    let redacted = operator(addr, "POST", "/chat/api/redact", Some(json!({"msg": id}))).await;
    assert_eq!(redacted.status, 200, "{}", redacted.text());
    assert_eq!(redacted.json()["msg"].as_i64(), Some(id));
    let reminder = redacted.json()["reminder"].as_str().unwrap().to_owned();
    assert!(reminder.contains(&format!("redacted {id} in fleet.db")), "{reminder}");
    assert!(reminder.contains("run daffy purge on ci, pm."), "{reminder}");
    // The row stays, its place in the order too, and its text is gone.
    let page = operator(addr, "GET", "/chat/api/messages?conv=room/daffy", None).await;
    let messages = page.json()["messages"].as_array().cloned().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["id"].as_i64(), Some(id));
    assert_eq!(messages[0]["text"], Value::Null);
    assert_eq!(messages[0]["redacted"]["by"], super::OPERATOR);
    let no_text = serde_json::to_string(&messages).unwrap();
    assert!(!no_text.contains("the secret"), "{no_text}");
    // A message that is not there is 404, and a read-only operator 403.
    let missing = operator(addr, "POST", "/chat/api/redact", Some(json!({"msg": 9999}))).await;
    assert_eq!((missing.status, missing.json()["code"].as_str()), (404, Some("unknown_message")));
    // A read-only operator's redaction is the auth layer's 403 page.
    let ro = as_user(addr, "ro-user", "POST", "/chat/api/redact", Some(json!({"msg": id}))).await;
    assert_eq!(ro.status, 403);
    assert!(ro.text().contains("Read-only operator"), "{}", ro.text());
    fleetd.stop().await;
}
