//! The MCP wire's pure half: requests, answers, pages, SSE and the result
//! mapping (`fleetd/gateway.md`, "Call", table).

use serde_json::json;

use super::*;

#[test]
fn requests_are_json_rpc_with_their_params() {
    let init = initialize(1, "fleetd", "1.2.3");
    assert_eq!(init["method"], "initialize");
    assert_eq!(init["params"]["protocolVersion"], PROTOCOL);
    assert_eq!(init["params"]["clientInfo"], json!({"name": "fleetd", "version": "1.2.3"}));
    assert_eq!(initialized(), json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert_eq!(list(2, None)["params"], json!({}));
    assert_eq!(list(3, Some("c2"))["params"], json!({"cursor": "c2"}));
    let c = call(4, "get_me", &json!({"a": 1}));
    assert_eq!((c["id"].clone(), c["method"].clone()), (json!(4), json!("tools/call")));
    assert_eq!(c["params"], json!({"name": "get_me", "arguments": {"a": 1}}));
    assert_eq!(agreed(&json!({"protocolVersion": "2025-03-26"})), "2025-03-26");
    assert_eq!(agreed(&json!({})), PROTOCOL);
}

#[test]
fn the_answer_is_the_message_with_the_request_id() {
    let ok = json!({"jsonrpc": "2.0", "id": 7, "result": {"x": 1}});
    assert_eq!(answer(&ok, 7), Some(Ok(json!({"x": 1}))));
    assert_eq!(answer(&ok, 8), None);
    let note = json!({"jsonrpc": "2.0", "method": "notifications/progress"});
    assert_eq!(answer(&note, 7), None);
    let err = json!({"jsonrpc": "2.0", "id": 7, "error": {"code": -32602, "message": "no tool"}});
    assert_eq!(answer(&err, 7), Some(Err("no tool (JSON-RPC error -32602)".into())));
    assert_eq!(answer(&json!([note, ok]), 7), Some(Ok(json!({"x": 1}))));
    assert_eq!(answer(&json!({"id": 7}), 7), None);
}

#[test]
fn a_page_has_tools_and_maybe_a_cursor() {
    let one = json!({"tools": [
        {"name": "get_me", "description": "Me.", "inputSchema": {"type": "object"},
         "annotations": {"readOnlyHint": true, "title": "Get me"}},
        {"name": "bare"},
        {"name": "writes", "annotations": {"readOnlyHint": false}},
        {"name": "odd", "annotations": {"readOnlyHint": "yes"}}
    ], "nextCursor": "p2"});
    let (tools, next) = page(&one).unwrap();
    assert_eq!(next.as_deref(), Some("p2"));
    assert_eq!(tools.len(), 4);
    let read_only: Vec<_> = tools.iter().map(|t| t.read_only).collect();
    assert_eq!(read_only, [true, false, false, false], "only a true readOnlyHint reads only");
    assert_eq!((tools[0].name.as_str(), tools[0].description.as_str()), ("get_me", "Me."));
    assert_eq!((tools[1].description.as_str(), &tools[1].input_schema), ("", &json!({})));
    assert_eq!(page(&json!({"tools": []})).unwrap().1, None);
    assert_eq!(page(&json!({})).unwrap_err(), "tools/list: no tools");
    assert_eq!(page(&json!({"tools": [{}]})).unwrap_err(), "tools/list: a tool has no name");
}

/// Given a result with a `text` block and a text `resource` block, then
/// the value has both texts (`fleetd/gateway.md`, "Tests").
#[test]
fn text_and_resource_text_are_joined() {
    let r = json!({"content": [
        {"type": "text", "text": "successfully downloaded text file"},
        {"type": "resource", "resource": {"uri": "repo://a/b", "mimeType": "text/plain", "text": "hello\n"}}
    ]});
    assert_eq!(reply(&r), Reply::Ok(json!("successfully downloaded text file\nhello\n")));
}

#[test]
fn structured_content_wins_over_text() {
    let r =
        json!({"content": [{"type": "text", "text": "{\"a\":1}"}], "structuredContent": {"a": 1}});
    assert_eq!(reply(&r), Reply::Ok(json!({"a": 1})));
    let null = json!({"content": [{"type": "text", "text": "t"}], "structuredContent": null});
    assert_eq!(reply(&null), Reply::Ok(json!("t")));
    assert_eq!(reply(&json!({})), Reply::Ok(json!("")));
}

#[test]
fn binary_blocks_are_placeholders() {
    let r = json!({"content": [
        {"type": "image", "data": "AAEC", "mimeType": "image/png"},
        {"type": "resource", "resource": {"uri": "file:///x.bin", "mimeType": "application/zip", "blob": "AAE="}},
        {"type": "resource", "resource": {"uri": "file:///y", "blob": "AA=="}},
        {"type": "resource_link", "uri": "file:///z", "mimeType": "text/plain", "name": "z"},
        {"type": "audio", "mimeType": "audio/wav"},
        {"type": "video"},
        {"text": "no type"}
    ]});
    let want = [
        "[image/png, 3 bytes not shown]",
        "[application/zip file:///x.bin, 2 bytes not shown]",
        "[application/octet-stream file:///y, 1 bytes not shown]",
        "[text/plain file:///z, not shown]",
        "[audio/wav, 0 bytes not shown]",
        "[video block not shown]",
        "[untyped block not shown]",
    ];
    assert_eq!(reply(&r), Reply::Ok(json!(want.join("\n"))));
}

#[test]
fn is_error_is_a_tool_error_with_the_text() {
    let r = json!({"isError": true, "content": [{"type": "text", "text": "Not Found"}]});
    assert_eq!(reply(&r), Reply::ToolError("Not Found".into()));
    let only = json!({"isError": true, "content": [], "structuredContent": {"why": "x"}});
    assert_eq!(reply(&only), Reply::ToolError("{\"why\":\"x\"}".into()));
    let both = json!({"isError": true, "content": [{"type": "text", "text": "t"}], "structuredContent": {}});
    assert_eq!(reply(&both), Reply::ToolError("t".into()));
}

#[test]
fn sse_yields_each_event_data_across_chunks() {
    let mut sse = Sse::default();
    assert_eq!(sse.push(b": ping\n\nevent: message\nid: 1\nda"), Vec::<String>::new());
    assert_eq!(sse.push(b"ta: {\"a\":\r\n\r\n"), ["{\"a\":"]);
    assert_eq!(sse.push(b"data:one\ndata: two\nretry\n\ndata: x\n\n"), ["one\ntwo", "x"]);
    assert_eq!(sse.push(b"data: open\n"), Vec::<String>::new());
    assert_eq!(sse.push("data: \u{e9}\n\n".as_bytes()), ["open\n\u{e9}"]);
}
