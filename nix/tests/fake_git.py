"""The exe.dev `github` integration as the git VM test sees it
(agentd/git.md, "Tests"): an HTTPS server that runs `git http-backend` on
the bare repos under <root>, push included, and records each request
before it answers: <dir>/<n>.json, n from 1, as {"method", "path",
"query", "headers"}, each header as [lowercase name, value], in order.
Bodies stream through in chunks, chunked requests (git's large pushes)
included. Every answer also carries `WWW-Authenticate`, which the relay
must drop. Usage: fake_git.py <port> <cert> <key> <root> <dir>."""

import json
import os
import ssl
import subprocess
import sys
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import BinaryIO
from urllib.parse import urlsplit

PORT = int(sys.argv[1])
CERT, KEY = sys.argv[2], sys.argv[3]
ROOT = sys.argv[4]
REQUESTS = Path(sys.argv[5])
REQUESTS.mkdir(parents=True, exist_ok=True)
CHUNK = 64 * 1024
lock = threading.Lock()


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
            # The trailer, up to its blank line.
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

    def serve(self):
        url = urlsplit(self.path)
        seen = {
            "method": self.command,
            "path": url.path,
            "query": url.query,
            "headers": [[k.lower(), v] for k, v in self.headers.items()],
        }
        with lock:
            n = len(list(REQUESTS.glob("*.json"))) + 1
            tmp = REQUESTS / f".{n}.tmp"
            tmp.write_text(json.dumps(seen))
            tmp.rename(REQUESTS / f"{n}.json")
        # The CGI environment of git http-backend. A REMOTE_USER enables
        # receive-pack, as the integration's own credential does upstream.
        env = {
            "PATH": os.environ["PATH"],
            "GIT_PROJECT_ROOT": ROOT,
            "GIT_HTTP_EXPORT_ALL": "1",
            "REQUEST_METHOD": self.command,
            "PATH_INFO": url.path,
            "QUERY_STRING": url.query,
            "REMOTE_ADDR": self.client_address[0],
            "REMOTE_USER": "exe-dev-github-integration[bot]",
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
        }
        for name in ("Content-Encoding", "Git-Protocol"):
            value = self.headers.get(name)
            if value is not None:
                env["HTTP_" + name.upper().replace("-", "_")] = value
        length = self.headers.get("Content-Length")
        if "chunked" in self.headers.get("Transfer-Encoding", "").lower():
            body = chunked(self.rfile)
        else:
            body = fixed(self.rfile, int(length or 0))
            if length is not None:
                env["CONTENT_LENGTH"] = length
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
        # A chunked answer: it streams with no length, and ends before the
        # connection closes (which sends no TLS close_notify).
        self.send_response(status)
        for name, value in headers:
            self.send_header(name, value)
        self.send_header("WWW-Authenticate", 'Basic realm="fake github"')
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Connection", "close")
        self.end_headers()
        while data := stdout.read1(CHUNK):
            self.wfile.write(b"%x\r\n%s\r\n" % (len(data), data))
        self.wfile.write(b"0\r\n\r\n")
        self.close_connection = True
        feeder.join()
        proc.wait()


server = ThreadingHTTPServer(("0.0.0.0", PORT), Handler)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(CERT, KEY)
server.socket = tls.wrap_socket(server.socket, server_side=True)
server.serve_forever()
