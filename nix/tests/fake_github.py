"""GitHub as the github-app VM test sees it (fleetd/github-app.md, "Tests"):
plain http on 127.0.0.1:<port>, both githubApp.apiUrl and gitUrl.
- The App API: `GET /app/installations` and `POST
  /app/installations/<id>/access_tokens`, each with the App's JWT, which it
  checks (RS256 with <public.pem>, `iss` = <app id>, at most 10 minutes).
  Each mint's body is recorded to <dir>/mints/<n>.json, n from 1; its token
  is `ghs_fake<n>` and expires in 3 minutes (under refresh_before, so each
  git request mints). While <dir>/fail exists a mint gets 500.
- Any other path is git: `git http-backend` on the bare repos under
  <root>, behind Basic auth `x-access-token:<a token it minted>`: an
  unknown token gets 401, a push with a token whose contents is not
  `write` gets 403. Each request is recorded to <dir>/git/<n>.json as
  {"method", "path", "query", "user", "token"} before it answers.
Usage: fake_github.py <port> <public.pem> <app id> <root> <dir>."""

import base64
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import BinaryIO
from urllib.parse import urlsplit

PORT = int(sys.argv[1])
PUBLIC = sys.argv[2]
APP_ID = int(sys.argv[3])
ROOT = sys.argv[4]
DIR = Path(sys.argv[5])
MINTS = DIR / "mints"
GIT = DIR / "git"
MINTS.mkdir(parents=True, exist_ok=True)
GIT.mkdir(parents=True, exist_ok=True)
CHUNK = 64 * 1024
lock = threading.Lock()
# Each minted token's `permissions.contents`.
tokens: dict[str, str] = {}


def record(where: Path, seen: dict) -> int:
    """`seen` as <where>/<n>.json, n the next number; n."""
    with lock:
        n = len(list(where.glob("*.json"))) + 1
        tmp = where / f".{n}.tmp"
        tmp.write_text(json.dumps(seen))
        tmp.rename(where / f"{n}.json")
        return n


def unb64(s: str) -> bytes:
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


def jwt_ok(auth: str) -> bool:
    """`Authorization: Bearer <jwt>` holds the App's JWT."""
    if not auth.startswith("Bearer "):
        return False
    parts = auth[len("Bearer "):].split(".")
    if len(parts) != 3:
        return False
    try:
        claims = json.loads(unb64(parts[1]))
        sig = unb64(parts[2])
    except ValueError:
        return False
    if claims.get("iss") not in (APP_ID, str(APP_ID)):
        return False
    if int(claims.get("exp", 0)) - int(claims.get("iat", 0)) > 600:
        return False
    with tempfile.TemporaryDirectory() as tmp:
        data, signature = Path(tmp) / "in", Path(tmp) / "sig"
        data.write_bytes(f"{parts[0]}.{parts[1]}".encode())
        signature.write_bytes(sig)
        verify = ["openssl", "dgst", "-sha256", "-verify", PUBLIC, "-signature", str(signature), str(data)]
        return subprocess.run(verify, capture_output=True).returncode == 0


def fixed(rfile: BinaryIO, n: int) -> Iterator[bytes]:
    """A body of `n` bytes (Content-Length), as it arrives."""
    while n > 0:
        data = rfile.read(min(n, CHUNK))
        if not data:
            return
        n -= len(data)
        yield data


def chunked(rfile: BinaryIO) -> Iterator[bytes]:
    """A `Transfer-Encoding: chunked` body, as it arrives."""
    while True:
        size = int(rfile.readline().split(b";")[0].strip() or b"0", 16)
        if size == 0:
            while rfile.readline() not in (b"\r\n", b"\n", b""):
                pass
            return
        yield from fixed(rfile, size)
        rfile.readline()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.serve()

    def do_POST(self):
        self.serve()

    def body(self) -> Iterator[bytes]:
        if "chunked" in self.headers.get("Transfer-Encoding", "").lower():
            return chunked(self.rfile)
        return fixed(self.rfile, int(self.headers.get("Content-Length") or 0))

    def reply(self, status: int, body: object, extra: list[tuple[str, str]] | None = None):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        for name, value in extra or []:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(data)

    def serve(self):
        url = urlsplit(self.path)
        if url.path == "/app/installations" and self.command == "GET":
            self.installations()
        elif url.path.startswith("/app/installations/") and url.path.endswith("/access_tokens"):
            self.mint()
        else:
            self.git(url.path, url.query)

    def installations(self):
        if not jwt_ok(self.headers.get("Authorization", "")):
            self.reply(401, {"message": "A JSON web token could not be decoded"})
            return
        self.reply(200, [{"id": 42, "account": {"login": "o"}}])

    def mint(self):
        asked = json.loads(b"".join(self.body()) or b"{}")
        if not jwt_ok(self.headers.get("Authorization", "")):
            self.reply(401, {"message": "A JSON web token could not be decoded"})
            return
        n = record(MINTS, asked)
        if (DIR / "fail").exists():
            self.reply(500, {"message": "boom"})
            return
        token = f"ghs_fake{n}"
        with lock:
            tokens[token] = asked.get("permissions", {}).get("contents", "")
        expires = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 180))
        self.reply(201, {"token": token, "expires_at": expires})

    def git(self, path: str, query: str):
        user, token = "", ""
        auth = self.headers.get("Authorization", "")
        if auth.startswith("Basic "):
            user, _, token = base64.b64decode(auth[len("Basic "):]).decode().partition(":")
        record(GIT, {"method": self.command, "path": path, "query": query, "user": user, "token": token})
        with lock:
            contents = tokens.get(token)
        push = "git-receive-pack" in path or "git-receive-pack" in query
        refused = None
        if user != "x-access-token" or contents is None:
            refused = (401, [("WWW-Authenticate", 'Basic realm="GitHub"')])
        elif push and contents != "write":
            refused = (403, [])
        if refused is not None:
            for _ in self.body():
                pass
            self.reply(refused[0], {"message": "refused"}, refused[1])
            return
        self.backend(path, query, user)

    def backend(self, path: str, query: str, user: str):
        env = {
            "PATH": os.environ["PATH"],
            "GIT_PROJECT_ROOT": ROOT,
            "GIT_HTTP_EXPORT_ALL": "1",
            "REQUEST_METHOD": self.command,
            "PATH_INFO": path,
            "QUERY_STRING": query,
            "REMOTE_ADDR": self.client_address[0],
            "REMOTE_USER": user,
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
        }
        for name in ("Content-Encoding", "Git-Protocol"):
            value = self.headers.get(name)
            if value is not None:
                env["HTTP_" + name.upper().replace("-", "_")] = value
        length = self.headers.get("Content-Length")
        chunks = "chunked" in self.headers.get("Transfer-Encoding", "").lower()
        if length is not None and not chunks:
            env["CONTENT_LENGTH"] = length
        body = self.body()
        proc = subprocess.Popen(
            ["git", "http-backend"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )
        assert proc.stdin is not None and proc.stdout is not None
        stdin, stdout = proc.stdin, proc.stdout

        def feed():
            try:
                for data in body:
                    stdin.write(data)
            except (BrokenPipeError, ValueError):
                pass
            finally:
                try:
                    stdin.close()
                except BrokenPipeError:
                    pass

        feeder = threading.Thread(target=feed)
        feeder.start()
        status, headers = 200, []
        for line in iter(stdout.readline, b""):
            line = line.rstrip(b"\r\n")
            if not line:
                break
            name, _, value = line.decode().partition(":")
            if name.lower() == "status":
                status = int(value.split()[0])
            else:
                headers.append((name, value.strip()))
        self.send_response(status)
        for name, value in headers:
            self.send_header(name, value)
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Connection", "close")
        self.end_headers()
        while data := stdout.read1(CHUNK):
            self.wfile.write(b"%x\r\n%s\r\n" % (len(data), data))
        self.wfile.write(b"0\r\n\r\n")
        self.close_connection = True
        feeder.join()
        proc.wait()


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
