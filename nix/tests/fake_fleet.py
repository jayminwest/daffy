"""A fake fleetd for the NixOS VM tests: the agent API that `agentd --fleetd`
uses, and POST /messages, a model in the Anthropic shape (core/provider.md).

Agent API, as fleetd answers it for the one agent:
- GET /v1/definition?after=&wait= (fleetd/definitions.md): the latest
  version with its `version` line, or 204 after `wait`.
- GET /v1/control?after=&wait=, POST /v1/control/ack
  (fleetd/supervision.md, "Commands to agentd").
- GET /v1/inbound?wait=: no Slack in the tests, so 204 after `wait`.
- GET /v1/replica/state, POST /v1/replica, GET /v1/replica/restore
  (agentd/replication.md): the replica is the rows in memory. Each push's
  `after.hash` must equal the hash of the fake's row, so the test fails on
  a row hash that is not agentd's (`Row::hash`).

Test-only routes (`/fake/...`), the operator's side of fleetd:
- POST /fake/definition: the body is a new version's text (`daffy def push`).
- POST /fake/control: {"op", "reason"} queues a command (`daffy fleet hold`).
- POST /fake/restore: a new epoch (`daffy restore`). The fake is not a real
  replica: it copies <agent.db> now, with that epoch and a `restores` row,
  and the download is that copy. It answers 409 while <agent.db> has events
  that the replica lacks, so the copy is the replica, as fleetd's is. The
  old agentd's pushes after it get `stale_epoch`, and its alert stays in
  its own log, not in the copy.
- GET /fake/state: {epoch, replicated_seq, agent_seq, restore_pending,
  acked, rejected}; each rejection is {code, epoch}, the push's epoch.

The model is scripted by the operator's message: the last user message's text
holds `TOOL:<urlsafe base64 of {"name", "input"}>` and the answer is that one
tool_use. Any other turn (a tool result, a background job's item) ends with
"done". Every model request body is kept in <requests>/<n>.json.

Usage: fake_fleet.py <port> <definition.toml> <requests dir> <agent.db>
"""

import base64
import hashlib
import json
import re
import sqlite3
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

PORT = int(sys.argv[1])
REQUESTS = Path(sys.argv[3])
REQUESTS.mkdir(parents=True, exist_ok=True)
AGENT_DB = sys.argv[4]
MARKER = re.compile(r"TOOL:([A-Za-z0-9_-]+)")
BARE_KEY = re.compile(r"\s*([A-Za-z0-9_-]+)\s*=")
NONE_HASH = "sha256:" + hashlib.sha256(b"[]").hexdigest()

# Every piece of state, behind one lock; `changed` wakes the long-polls.
lock = threading.Lock()
changed = threading.Condition(lock)
definitions = []  # texts; version n is definitions[n - 1]
commands = []  # {"id", "op", "reason"}
acked = []  # {"id", "seq"}
# `pending`: the restore file's bytes from `daffy restore` until a push with its epoch.
replica = {"epoch": None, "rows": [], "agent_seq": 0, "pending": None, "rejected": []}


def sha(text):
    return "sha256:" + hashlib.sha256(text.encode()).hexdigest()


def root_lines(text):
    """Each top-level line of `text` (before the first table header, outside
    multi-line strings) as (offset, line, bare key or None), as core's
    `fleet::definitions::text::root_lines`."""
    out, offset, open_ = [], 0, None
    for line in re.findall(r"[^\n]*\n|[^\n]+\Z", text):
        start, offset = offset, offset + len(line)
        if open_ is None:
            if line.lstrip().startswith("["):
                break
            m = BARE_KEY.match(line)
            out.append((start, line, m.group(1) if m else None))
        rest = line
        while True:
            if open_ is not None:
                at = rest.find(open_)
                if at < 0:
                    break
                rest, open_ = rest[at + len(open_):], None
            else:
                found = [(rest.find(d), d) for d in ('"""', "'''") if d in rest]
                if not found:
                    break
                at, delim = min(found)
                rest, open_ = rest[at + len(delim):], delim
    return out


def stamp(text, n):
    """fleetd's `stamp` (core `fleet::definitions::text::stamp`): the
    top-level `version` line set to n, else `version = n` after the `name`
    line (at the start when there is none). No other byte changes."""
    lines = root_lines(text)
    line = f"version = {n}"
    for at, old, key in lines:
        if key == "version":
            body = old.rstrip("\r\n")
            return text[:at] + line + text[at + len(body):]
    for at, name, key in lines:
        if key == "name":
            end = at + len(name)
            if name.endswith("\n"):
                return f"{text[:end]}{line}\n{text[end:]}"
            return f"{text[:end]}\n{line}{text[end:]}"
    return f"{line}\n{text}"


def row_hash(row):
    """`Row::hash`: sha256 of the compact JSON array of the row's columns."""
    cols = [row["seq"], row["ts"], row["kind"], row["v"], row["source"], row["step_id"], row["payload"]]
    return sha(json.dumps(cols, separators=(",", ":"), ensure_ascii=False))


def hash_at(seq):
    return NONE_HASH if seq == 0 else row_hash(replica["rows"][seq - 1])


def cursor():
    seq = len(replica["rows"])
    return {"replicated_seq": seq, "last_hash": hash_at(seq)}


def refuse(why):
    """A 409 body (`Refusal`)."""
    hint = "send the events after replicated_seq" if why == "behind" else "run daffy restore"
    return {"error": why, "code": why, "hint": hint, **cursor()}


def accept(push):
    """fleetd's checks of a push, then its write: (status, body)."""
    if replica["epoch"] is not None and push["epoch"] < replica["epoch"]:
        replica["rejected"].append({"code": "stale_epoch", "epoch": push["epoch"]})
        return 409, refuse("stale_epoch")
    after = push["after"]["seq"]
    if after > len(replica["rows"]):
        return 409, refuse("behind")
    if push["after"]["hash"] != hash_at(after):
        replica["rejected"].append({"code": "diverged", "epoch": push["epoch"]})
        return 409, refuse("diverged")
    replica["epoch"] = push["epoch"]
    replica["pending"] = None
    for row in push["events"]:
        if row["seq"] == len(replica["rows"]) + 1:
            replica["rows"].append(row)
    replica["agent_seq"] = push["agent_seq"]
    changed.notify_all()
    return 200, cursor()


def restore_file(epoch):
    """`restore_file`: a copy of the log with `epoch` and a `restores` row,
    or None while the log has events after `replicated_seq`."""
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "restore.db"
        src = sqlite3.connect(f"file:{AGENT_DB}?mode=ro", uri=True)
        src.execute("VACUUM INTO ?", (str(path),))
        src.close()
        db = sqlite3.connect(path)
        (last,) = db.execute("SELECT COALESCE(MAX(seq), 0) FROM events").fetchone()
        if last != len(replica["rows"]):
            db.close()
            return None
        with db:
            db.execute("UPDATE agent SET epoch = ?", (epoch,))
            db.execute(
                "INSERT INTO restores (epoch, replicated_seq, agent_seq, restored_at) VALUES (?, ?, ?, ?)",
                (epoch, len(replica["rows"]), replica["agent_seq"], int(time.time() * 1000)),
            )
        db.close()
        return path.read_bytes()


def wait_for(ready, query):
    """A long-poll: waits up to `wait` seconds (held by `lock`) for `ready()`."""
    end = time.monotonic() + float(query.get("wait", ["0"])[0])
    while not ready():
        left = end - time.monotonic()
        if left <= 0:
            return False
        changed.wait(left)
    return True


def texts(content):
    if isinstance(content, str):
        return [content]
    return [b.get("text", "") for b in content if b.get("type") == "text"]


def answer(req, n):
    last = req["messages"][-1]
    blocks = last["content"] if isinstance(last["content"], list) else []
    if last["role"] == "user" and not any(b.get("type") == "tool_result" for b in blocks):
        found = MARKER.findall("\n".join(texts(last["content"])))
        if found:
            pad = "=" * (-len(found[-1]) % 4)
            call = json.loads(base64.urlsafe_b64decode(found[-1] + pad))
            block = {"type": "tool_use", "id": f"toolu_{n}", "name": call["name"], "input": call["input"]}
            return block, "tool_use"
    return {"type": "text", "text": "done", "citations": []}, "end_turn"


def sse(block, stop):
    usage = {"input_tokens": 100, "output_tokens": 10, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}
    events = [
        ("message_start", {"type": "message_start", "message": {"id": "msg_fake", "type": "message", "role": "assistant", "content": [], "usage": usage}}),
        ("content_block_start", {"type": "content_block_start", "index": 0, "content_block": block}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": stop}, "usage": usage}),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join(f"event: {e}\ndata: {json.dumps(d)}\n\n" for e, d in events).encode()


class Handler(BaseHTTPRequestHandler):
    count = 0

    def reply(self, status, body=b"", kind="application/json"):
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        url = urlsplit(self.path)
        query = parse_qs(url.query)
        with lock:
            status, body, kind = self.get(url.path, query)
        self.reply(status, body, kind)

    def get(self, path, query):
        """(status, body, content type) of a GET, with `lock` held."""
        json_kind = "application/json"
        if path == "/v1/definition":
            after = int(query.get("after", ["0"])[0])
            if not wait_for(lambda: len(definitions) > after, query):
                return 204, b"", json_kind
            text = definitions[-1]
            return 200, {"version": len(definitions), "sha256": sha(text), "text": text}, json_kind
        if path == "/v1/control":
            after = int(query.get("after", ["0"])[0])

            def todo():
                done = {a["id"] for a in acked}
                return [c for c in commands if c["id"] > after and c["id"] not in done]

            if not wait_for(todo, query):
                return 204, b"", json_kind
            return 200, todo(), json_kind
        if path == "/v1/inbound":
            wait_for(lambda: False, query)
            return 204, b"", json_kind
        if path == "/v1/replica/state":
            return 200, {"epoch": replica["epoch"], **cursor()}, json_kind
        if path == "/v1/replica/restore":
            if replica["pending"] is None:
                return 409, {"error": "no_restore", "code": "conflict", "hint": "run daffy restore <agent> first"}, json_kind
            return 200, replica["pending"], "application/vnd.sqlite3"
        if path == "/fake/state":
            body = {
                "epoch": replica["epoch"],
                "replicated_seq": len(replica["rows"]),
                "agent_seq": replica["agent_seq"],
                "restore_pending": replica["pending"] is not None,
                "acked": acked,
                "rejected": replica["rejected"],
            }
            return 200, body, json_kind
        return 404, {"error": "not_found"}, json_kind

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        path = urlsplit(self.path).path
        if path.endswith("/messages"):
            Handler.count += 1
            n = Handler.count
            (REQUESTS / f"{n}.json").write_bytes(body)
            block, stop = answer(json.loads(body), n)
            self.reply(200, sse(block, stop), "text/event-stream")
            return
        with lock:
            status, out = self.post(path, body)
            changed.notify_all()
        self.reply(status, out)

    def post(self, path, body):
        """(status, JSON body) of a POST, with `lock` held."""
        if path == "/v1/replica":
            return accept(json.loads(body))
        if path == "/v1/control/ack":
            a = json.loads(body)
            if not any(c["id"] == a["id"] for c in commands):
                return 404, {"error": "not_found"}
            acked.append({"id": a["id"], "seq": a["seq"]})
            return 200, {}
        if path == "/fake/definition":
            definitions.append(stamp(body.decode(), len(definitions) + 1))
            return 200, {"version": len(definitions)}
        if path == "/fake/control":
            c = json.loads(body)
            commands.append({"id": len(commands) + 1, "op": c["op"], "reason": c["reason"]})
            return 200, {"id": len(commands)}
        if path == "/fake/restore":
            if replica["epoch"] is None:
                return 409, {"error": "the agent never sent its log"}
            data = restore_file(replica["epoch"] + 1)
            if data is None:
                return 409, {"error": "agent.db has events the replica lacks: wait until they are replicated"}
            replica["epoch"] += 1
            replica["pending"] = data
            return 200, {"epoch": replica["epoch"], "replicated_seq": len(replica["rows"])}
        return 404, {"error": "not_found"}


class Server(ThreadingHTTPServer):
    """The HTTP server, quiet about a client that hung up: agentd that
    restarts mid long-poll (the daffy-deploy subtest) is no error. Any other
    error still prints its traceback."""

    def handle_error(self, request, client_address):
        if isinstance(sys.exc_info()[1], (BrokenPipeError, ConnectionResetError)):
            return
        super().handle_error(request, client_address)


definitions.append(stamp(Path(sys.argv[2]).read_text(), 1))
Server(("127.0.0.1", PORT), Handler).serve_forever()
