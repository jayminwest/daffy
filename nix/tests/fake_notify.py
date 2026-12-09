"""The exe.dev `notify` integration as the fleet VM test sees it. As the
real one, it takes only Content-Type application/json with a JSON object
{"title": str, "body": str} (`fleetd/supervision.md`) and answers 400
"invalid JSON" to anything else. Each push goes to <dir>/<n>.json, n from
1, as json.dumps({"title": ..., "body": ...}), and gets 200.
Usage: fake_notify.py <port> <dir>."""

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Lock

PORT = int(sys.argv[1])
PUSHES = Path(sys.argv[2])
PUSHES.mkdir(parents=True, exist_ok=True)
lock = Lock()


def push(body: bytes, content_type: str) -> dict[str, str] | None:
    """The push in `body`, or None if the integration would refuse it."""
    if content_type.split(";")[0].strip() != "application/json":
        return None
    try:
        v = json.loads(body)
    except ValueError:
        return None
    if not isinstance(v, dict):
        return None
    title, text = v.get("title"), v.get("body")
    if not isinstance(title, str) or not isinstance(text, str):
        return None
    return {"title": title, "body": text}


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        got = push(body, self.headers.get("Content-Type", ""))
        if got is None:
            out = b"invalid JSON"
            self.send_response(400)
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)
            return
        with lock:
            n = len(list(PUSHES.glob("*.json"))) + 1
            tmp = PUSHES / f".{n}.tmp"
            tmp.write_text(json.dumps(got))
            tmp.rename(PUSHES / f"{n}.json")
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
