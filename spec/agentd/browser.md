# agentd/browser

Status: **PROPOSED** (draft 2026-12-09, seed daffy-e31115, related
daffy-db597a). Nothing here is built. The operator decided on 2026-12-08
that every agent VM carries a headless browser (PR #76) and that an agent
may use it only through a granted catalog tool. One point is open: where
the binary lives. The operator chose **(a)** on 2026-12-08 21:15 (in chat):
the binary stays in /nix/store, off PATH, and the tool runs it as the
tool user.

## Purpose

PR #76 (seed daffy-db597a) puts Google's `chrome-headless-shell` and a
prebuilt `xtask` in the agent closure with `daffy.agent.extraPackages`
(`agentd/vm.md`, "NixOS options"), on the PATH of agentd and every tool. A
UX agent needs them: a screenshot of a page it wrote, and `xtask
dash-audit --url` on a page it serves on loopback.

The operator's decision (2026-12-08): every VM carries the browser, but
not every agent may use it. The use is a grant: a catalog tool, granted
with `daffy tools grant` and shown by `search_tools` (G5, G6). The gap:
`/nix/store` is world-readable and world-executable, so a path on PATH is
not a gate — a tool user with `bash` (which runs as `agent`, P6) execs the
store path with no grant at all.

## Data

### Tools

| tool | input | output |
|---|---|---|
| `browser.screenshot` | `{url, width?, height?, theme?, timeout?}` | `{path, width, height, bytes}` |
| `browser.audit` | `{url, pages?, open?}` | `{findings: [Finding], more: bool, path}` |

- `url` must pass the allowlist ("Limits"). `width` and `height` default
  `1440` and `900` (a page with no artboard, `dash-shots`), at most
  `tools.browser.max_window`. `theme` is `auto` (default), `dark` or
  `light`: `auto` screenshots with `--screenshot` as `xtask/src/shots.rs`
  does; a named theme needs CDP (`Emulation.setEmulatedMedia` with
  `prefers-color-scheme`), the client `xtask/src/audit/cdp.rs` already is.
- The PNG goes to `<tools.workdir>/.daffy/browser/<step_id>.png`, with its
  own `--user-data-dir` beside it, removed after the call. `read` refuses
  a PNG as a binary file (`core/tools.md`), so the model gets a path it
  cannot look at (open question 2).
- `browser.audit` runs `xtask dash-audit --url <url> [--pages <file>]
  [--open] --json` as the tool user in `tools.workdir`, so it reads
  `audit-pages.txt` and `measure.js` from the clone there (`DAFFY_REPO`
  names another clone). Exit 1 (findings) is `ok`; exit 2 (cannot
  measure) is `tool_error` with xtask's text. The findings are cut at
  `gateway.max_result` with `more: true` and the whole list in
  `<step_id>.audit.txt`, which the model `read`s with `offset`/`limit`.

### Where the tool lives: a built-in backend of agentd

`browser` is a backend like `fleet`: fleetd owns the catalog rows and the
grants and answers no call itself. Its URL is `agentd:builtin` (exempt
from `gateway.backend_hosts`, reserved as `fleetd:builtin` is), and the
caller's own agentd runs the effect. Not a built-in agentd tool: a name
there is `[a-z_]+` (`core/tools.md`), and the operator's decision is a
grant, which lives in `fleet.db` (G5) and is shown with its grant command
by `search_tools` (G6); `tools.enabled` would be a second gate no agent
can see. Not a backend of fleetd either: it has no route into an agent
VM, and the call must run as that VM's tool user. No agent has a grant by
default: `daffy tools grant <agent> 'browser.*'` (G5), and
`search_tools "browser"` shows `not granted` with that command until it
does (G6).

```
codemode child (`agent`) ──execute("browser.screenshot")──▶ agentd
agentd ──POST /v1/tools/call──▶ fleetd: checks 1-8 and the `gateway_calls`
        row `sent`; then, for backend `browser`, `200 {"outcome":"local"}`
agentd ──daffy-tool-exec chrome-headless-shell | xtask──▶ as `agent`
agentd ──POST /v1/tools/result {"key","outcome","value"}──▶ fleetd: `done`
```

New and small: one gateway answer (`local`) and one endpoint
(`/v1/tools/result`), which takes only a key whose row is `sent` with a
`browser` tool and the same `args_hash`, from the caller's own VM (check
1). A row left `sent` by a crash mid-effect becomes `unknown` at fleetd's
start: a replay answers `unknown`, and the browser does not run again
(G1). Both tools are `read_only = 1`, so a subsession may call them (A19).

### Limits

| limit | value | why |
|---|---|---|
| URLs | `tools.browser.allow`: `file://` under `tools.workdir`, `http://127.0.0.1:<port>`, `http://[::1]:<port>` | the pages an agent has: its own HTML, the clone's mocks, a snapshot fleetd on loopback (`fleetd/ux-snapshot.md`). Not `169.254.169.254`, not `*.int.exe.xyz`, not the public web (the fleet's fetcher is websearch, R2) |
| timeout | `tools.browser.timeout` `60s`; `tools.browser.audit_timeout` `240s` | under `tools.codemode.timeout` (300s): the script waits |
| window | `tools.browser.max_window` `2560x1600` | one PNG, bounded |
| PNG | `tools.browser.max_png` `8MB`; larger is a `tool_error` with its size | disk, not the gateway |
| findings | `gateway.max_result` (256KB), the rest in the file | as `fleet.*` |
| processes | one browser per call, its profile removed after | a 285 MB binary's memory on a small VM |

A `file://` URL is checked lexically after `..` is resolved, and again
through a `tool-io` `realpath` as `agent` (`agentd/files.md`).

## How it runs

- Through `daffy-tool-exec` (P6, G3), as the tool user `agent`, with the
  cwd `tools.workdir` and the environment of every tool (`agentd/vm.md`,
  "How a tool runs as `agent`"). Never as `daffy`.
- Its profile is an explicit `--user-data-dir`, because `HOME` is
  `daffy`'s `/var/lib/daffy`, which `agent` cannot enter; Chrome would
  otherwise fail to make one.
- No network beyond what P6 gives the tool user (below): no proxy, no
  `--proxy-server`. The browser's stderr and exit code go into the
  `tool_error` text, its last 20 lines.

## Where the binary lives

### The reach fact

A tool user who execs the browser from `bash` reaches nothing that `bash`
and `curl` do not already reach. `agentd/vm.md`, "Network": an nftables
`output` rule opens `169.254.169.254` port 53 to every uid, every other
port only to uid `0` and `daffy`, and "Other egress: open (exe.dev egress
policy `all`)". So `agent` (O14) reaches DNS and the public internet and
no integration host (`fleetd/auth.md`: "tool user on an agent VM, uid
`agent`, reaches no integration"). It reaches loopback, and already does:
the git relay listens on `127.0.0.1:7418` for the tool user's git,
forwards only git's smart HTTP requests and sets `Host` itself (D2,
`agentd/git.md`). It cannot reach `<data>`, the definition or the socket:
`/var/lib/daffy` is `0710 daffy:daffy-op`, and `agent` is in neither
group. A page in a browser as `agent` thus fetches the public web and the
relay's git paths — what `curl` from `bash` fetches today.

The delta is the uid, not the tool. Run as `daffy`, the same browser
reaches `169.254.169.254:443`, where exe.dev routes by `Host` (D2): it
would reach fleetd's `/v1/…` as the agent (model calls, gateway calls,
messages), the agent's chat channel, and the agent's GitHub integration — the
last past the relay's allowlist. That must never happen, so under either
option the tool runs the browser as the tool user through
`daffy-tool-exec`.

### The two options

| | (a) store only | (b) outside the store |
|---|---|---|
| where | `/nix/store/…-chrome-headless-shell`, in the closure (PR #76) | `/var/lib/daffy/browser/`, `daffy:daffy`, `0700`, unpacked by `daffy-deploy` |
| disk | +328 MB on the closure (decided) | a second ~285 MB; the closure keeps or drops its copy |
| deploy | nothing new | a fourth release artifact, ~285 MB per deploy, and an activation step before agentd starts |
| `bash` without a grant | execs the store path | cannot — as long as the tool can |

(b) as stated does not work. `daffy-tool-exec` drops only to `agent` (P6;
the uid comes from `/etc/daffy/tool-user`, never from the caller), and
`bash` runs as `agent` too. So a file the tool can exec is a file `bash`
can exec, and a `0700 daffy` directory is a file the tool cannot exec
either; an fd agentd opens does not help, because `exec` checks the
inode's mode for the process that execs it. (b) hides the binary only if
the tool runs it as another uid: `daffy`, which reaches more (above), or a
third uid — call it (b′): a second tool user in `daffy-tool-exec`, a
second nftables identity, and a group shared with `agent` so the PNG is
`agent`'s. That is a change to O14 and P6, not a deploy step.

### Decision: (a) (operator, 2026-12-08)

Recommendation: **(a)**. The reach fact shows nothing more than `bash`
and `curl`, so hiding the binary buys no reach, and the grant still does
what the operator asked: `search_tools` shows the tool with its grant
command, and every call is one `gateway_calls` row and two log events.
(b′) buys real containment at the price of a third uid; (b) as written
buys nothing and cannot be built.

## Tests

- VM test `browser` (`nix/tests/browser.nix`), no grant: `search_tools
  "browser"` shows `browser.screenshot: not granted` with `daffy tools
  grant <agent> browser.screenshot`; a codemode script's `execute`
  answers `not_granted`; `pgrep -u agent chrome-headless-shell` finds
  nothing (no effect ran). After a grant, a revoke makes the next call
  `not_granted` again (check 7 at call time, not at step start).
- With `daffy tools grant <agent> 'browser.*'`: a screenshot of
  `file:///home/agent/daffy/spec/fleetd/dashboard-mocks/Agent.dc.html` at
  1280x800 answers its path and size, `file <path>` says `PNG image data,
  1280 x 800`, and the PNG and its profile are `agent`'s.
- The browser runs as the tool user: during a screenshot, `ps -o uid= -C
  chrome-headless-shell` is `901`, and no browser runs as `daffy`.
- `browser.screenshot {url: "http://169.254.169.254/"}` is a
  `tool_error` naming the allowlist, and no process starts.
- `browser.audit` against a `fleetd --snapshot` on loopback
  (`fleetd/ux-snapshot.md`) answers findings and a file with the whole
  list; exit 1 is `ok`, exit 2 is `tool_error`.
- A VM without the binaries (a `proc` VM) answers `tool_error` naming the
  VM, not a crash.
- A crash between `sent` and `/v1/tools/result`: after a fleetd restart
  the call answers `unknown` and the browser does not run again (G1).
- For (b), the test that decides it: an agent without the grant runs
  `bash` with the binary's absolute path and expects exit 126. It cannot
  pass: `bash` and the tool are both `agent` (P6), so the mode that lets
  the tool exec the file lets `bash` exec it. For (b′): `bash` gets
  `Permission denied` and the tool answers.

## Open questions

1. Decided: (a) (operator, 2026-12-08).
2. The picture. `read` refuses a binary file and no part of the spec sends
   an image block, so the model gets a path it cannot look at. Is an image
   content block wanted? PR #75 (daffy-ef887f) adds it to `read`.
3. Chrome's sandbox in a container. If `boot.isContainer` and no user
   namespaces stop the zygote as `agent`, the tool passes `--no-sandbox`:
   acceptable here, because the browser already runs as `agent`, the uid
   whose `bash` the VM trusts.
4. Public URLs. Should `tools.browser.allow` ever hold one? That is a
   fetcher, and the fleet's fetcher is websearch (R2).
5. `read_only = 1` lets a subsession call the tool (A19) and a run's agent
   call on a `proc` VM, which has no binary; `browser.*` has no glossary
   entry yet.
