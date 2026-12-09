"""exe.dev's `/exec` as fleetd reaches it through `daffy-exe-proc`
(`fleetd/procedures.md`, "Run VMs"), for the proc VM test. It runs
`ls --json` ({"vms": [{"vm_name", "status", "tags"}]}), `new --name <vm> ...
--tag <t>` (exit 1 for a flag exe.dev's `new` does not have) and `rm <vm>` (exit 1 for a VM it does not have) over the VMs of
<vms.json> ([[name, tag], ...]), and answers in ndjson as exe.dev does with
Accept: application/x-ndjson. Each command line goes to <log>, one a line.
Usage: fake_exe.py <port> <vms.json> <log>."""

import base64
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Lock

PORT = int(sys.argv[1])
with open(sys.argv[2]) as f:
    VMS = [(name, [tag]) for name, tag in json.load(f)]
LOG = sys.argv[3]
lock = Lock()
NEW_FLAGS = {"--name", "--image", "--registry-auth", "--tag", "--cpu", "--memory", "--disk"}


def run(cmd: str) -> tuple[str, int]:
    """The stdout and exit code of `cmd`."""
    words = cmd.split(" ")
    if words == ["ls", "--json"]:
        vms = [{"vm_name": n, "status": "running", "tags": t} for n, t in VMS]
        return json.dumps({"vms": vms}), 0
    if len(words) > 2 and words[0] == "new" and words[1] == "--name":
        flags = words[1::2]
        if len(words) % 2 == 0 or not set(flags) <= NEW_FLAGS:
            return "", 1
        tags = [words[i + 1] for i, w in enumerate(words[:-1]) if w == "--tag"]
        VMS.append((words[2], tags))
        return "", 0
    if len(words) == 2 and words[0] == "rm":
        before = len(VMS)
        VMS[:] = [v for v in VMS if v[0] != words[1]]
        return "", 0 if len(VMS) < before else 1
    return "", 1


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        cmd = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
        with lock:
            with open(LOG, "a") as log:
                log.write(cmd + "\n")
            out, code = run(cmd)
        b64 = base64.b64encode(out.encode()).decode()
        body = f'{json.dumps({"stdout": b64})}\n{json.dumps({"exit_code": code})}\n'.encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/x-ndjson")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
