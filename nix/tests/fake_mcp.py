"""A tool backend for the fleet VM test: an MCP server over Streamable HTTP,
as fleetd's client reaches it through an exe.dev http-proxy integration
(`fleetd/gateway.md`, "Path"). One endpoint, POST /mcp:

- `initialize` answers SSE with a new `Mcp-Session-Id`. Every later POST
  needs a session id it gave, else 400 (as GitHub's server answers).
- `notifications/initialized` gets 202.
- `tools/list` answers JSON, in two pages (`nextCursor`): `echo` and `hold`,
  then `secret`.
- `tools/call` answers SSE: `echo` gives `{"echo": <text>}` as
  structuredContent, `secret` a text. `hold` sends the stream's headers,
  then waits until <dir>/release exists before its answer: a call in
  flight, for the test to look at the script's process. Each call is kept
  as <dir>/<n>.json, n from 1: {"name", "arguments"}.

Usage: fake_mcp.py <port> <dir>
"""

import json
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PORT = int(sys.argv[1])
CALLS = Path(sys.argv[2])
CALLS.mkdir(parents=True, exist_ok=True)
RELEASE = CALLS / "release"
HOLD_MAX = 300

lock = threading.Lock()
sessions = set()
calls = [0]

OBJECT = {"type": "object", "properties": {}}
PAGES = {
    None: (
        [
            {
                "name": "echo",
                "description": "Echo a text back as JSON.",
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
            },
            {"name": "hold", "description": "Answer once the test releases it.", "inputSchema": OBJECT},
        ],
        "2",
    ),
    "2": ([{"name": "secret", "description": "A tool no grant covers.", "inputSchema": OBJECT}], None),
}


def event(message):
    return f"event: message\ndata: {json.dumps(message)}\n\n".encode()


def result(rid, value):
    return {"jsonrpc": "2.0", "id": rid, "result": value}


def keep(name, arguments):
    with lock:
        calls[0] += 1
        n = calls[0]
    (CALLS / f"{n}.json").write_text(json.dumps({"name": name, "arguments": arguments}))


class Handler(BaseHTTPRequestHandler):
    def head(self, status, kind=None, length=None, session=None):
        self.send_response(status)
        if kind:
            self.send_header("Content-Type", kind)
        if length is not None:
            self.send_header("Content-Length", str(length))
        if session:
            self.send_header("Mcp-Session-Id", session)
        self.end_headers()

    def json_reply(self, status, body, session=None):
        data = json.dumps(body).encode()
        self.head(status, "application/json", len(data), session)
        self.wfile.write(data)

    def sse_reply(self, message, session=None):
        self.head(200, "text/event-stream", session=session)
        self.wfile.write(event(message))

    def do_DELETE(self):
        with lock:
            sessions.discard(self.headers.get("Mcp-Session-Id"))
        self.head(200, length=0)

    def do_POST(self):
        if self.path != "/mcp":
            self.json_reply(404, {"error": "not_found"})
            return
        msg = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
        method, rid, params = msg.get("method"), msg.get("id"), msg.get("params") or {}
        if method == "initialize":
            sid = uuid.uuid4().hex
            with lock:
                sessions.add(sid)
            version = params.get("protocolVersion", "2025-06-18")
            info = {"protocolVersion": version, "capabilities": {"tools": {}}, "serverInfo": {"name": "fake-mcp", "version": "1"}}
            self.sse_reply(result(rid, info), sid)
            return
        with lock:
            known = self.headers.get("Mcp-Session-Id") in sessions
        if not known:
            self.json_reply(400, {"jsonrpc": "2.0", "id": rid, "error": {"code": -32600, "message": "no valid session id"}})
            return
        if rid is None:
            self.head(202, length=0)
            return
        if method == "tools/list":
            tools, cursor = PAGES[params.get("cursor")]
            page = {"tools": tools, **({"nextCursor": cursor} if cursor else {})}
            self.json_reply(200, result(rid, page))
            return
        if method == "tools/call":
            self.call(rid, params.get("name"), params.get("arguments") or {})
            return
        self.json_reply(200, {"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": f"no method {method}"}})

    def call(self, rid, name, arguments):
        keep(name, arguments)
        if name == "echo":
            echo = {"echo": arguments.get("text")}
            body = {"content": [{"type": "text", "text": json.dumps(echo)}], "structuredContent": echo}
        elif name == "hold":
            self.head(200, "text/event-stream")
            end = time.monotonic() + HOLD_MAX
            while not RELEASE.exists() and time.monotonic() < end:
                time.sleep(0.2)
            self.wfile.write(event(result(rid, {"content": [{"type": "text", "text": "released"}]})))
            return
        else:
            body = {"content": [{"type": "text", "text": f"{name} ran"}]}
        self.sse_reply(result(rid, body))


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
