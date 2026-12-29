# fleetd/gateway

## Purpose

The only path from an agent to an external tool. fleetd keeps the tool
catalog and each agent's grants, checks each call against the agent's log
and grants, sends it to the tool's backend through an exe.dev integration
(or, for a `github-app` backend, straight to GitHub's MCP server with
fleetd's GitHub App token, `fleetd/github-app.md`), and records each call
by its key so that a repeated key never runs twice (G1). fleetd holds no
other tool credential.

## Data

### Path

```
agentd ──peer integration `fleetd`──▶ fleetd :8000 /v1/tools/...
fleetd ──http-proxy integration `<backend>`──▶ https://<backend>.int.exe.xyz/<path> ──▶ MCP server
fleetd ──Authorization: Bearer <gateway token>──▶ https://api.githubcopilot.com/mcp/   (auth = github-app)
```

- A backend's `auth` is `integration` (the default: fleetd sends no
  credential, the integration adds it) or `github-app`: fleetd sends
  `Authorization: Bearer <gateway token>` on `initialize`, `tools/list`,
  `tools/call` and the session DELETE. The token is the App's
  gateway-purpose installation token (`fleetd/github-app.md`), cached and
  minted again before `github.refresh_before`, for the App's one
  installation. No token is in fleet.db, a log, an event or an error
  text. No token → the call answers `backend_failed`. Before it takes the
  token, every request of a `github-app` backend checks its stored URL
  again, as `backend set` does: its host must match `github.mcp_hosts`
  and it must be `https`. A row that fails (a narrowed `mcpHosts`, a row
  kept by a rollback) is sent nothing and mints no token: a call answers
  `backend_failed` and a refresh fails with `tool_backend_down`, each with
  the refusal and a hint naming `daffy.fleet.githubApp.mcpHosts`.

- A backend is an MCP server over Streamable HTTP (G4), but one: the
  built-in backend `fleet`, which fleetd answers itself, with no
  integration (`fleetd/fleet-tools.md`, PROPOSED). The operator makes
  an exe.dev `http-proxy` integration for it with the credential
  (`--bearer -`), attaches it to `tag:daffy-fleet`, and adds the backend
  to fleetd with the integration's URL.
- The first backend is GitHub's MCP server: integration `github-mcp`,
  target `https://api.githubcopilot.com`, URL
  `https://github-mcp.int.exe.xyz/mcp/`.
- Checked live (2026-10-27, from the fleet VM, `daffy-51a9`), through an
  `http-proxy` integration:
  - MCP over Streamable HTTP works: `initialize`, `tools/list` and
    `tools/call` to a public MCP server (DeepWiki) gave the same
    `text/event-stream` answers as a direct call.
  - Passed unchanged: method (POST, DELETE), path, query string, request
    body (12 MB tested), status (404 passes), and the `Mcp-Session-Id`
    header in both directions. An `Authorization` that the VM sends
    reaches upstream as well; with `--bearer` the integration's value
    applies (a VM-sent `Authorization: Bearer bogus` still got 200 from
    GitHub).
  - `--header` adds the header upstream. The upstream sees no header that
    names the source VM.
  - `text/event-stream` streams event by event (about 0.1 s more latency
    than direct). Other content types are buffered until the body ends:
    fleetd must not rely on streaming them.
  - A stream with a 60 s gap between bytes, and a 10 s wait for the first
    byte, both completed. The proxy's idle limit above 60 s is not known
    (the test upstream closes at 60 s), so `gateway.call_timeout` is
    checked in the live test.
  - Both `http://` and `https://<name>.int.exe.xyz` work. fleetd uses
    `https://`.
  - `integrations add http-proxy` needs one of `--header`, `--bearer` or
    `--no-auth`.
- Checked live (2026-10-27) through `github-mcp` (a fine-grained PAT,
  attached to `tag:daffy-fleet`):
  - `initialize` answers SSE with an `Mcp-Session-Id`. `tools/list` is
    one page: 46 tools, 127 KB, largest input schema 3.7 KB, 28 with
    `readOnlyHint`. `get_me` and `get_file_contents` answer `ok`.
  - An unknown session id gets 400, not the 404 of the MCP spec.
  - `get_file_contents` answers a `text` block and an embedded `resource`
    block that holds the file: the result mapping must keep resource
    text (Call, table).
  - The server reads `X-MCP-Readonly`, `X-MCP-Toolsets` and `X-MCP-Tools`
    headers. A second integration with `--header X-MCP-Readonly:true`
    gives a read-only backend with no code in fleetd.

### Tables

```sql
CREATE TABLE tool_backends (
  name          TEXT PRIMARY KEY,      -- [a-z0-9-]+; the tool name prefix
  url           TEXT NOT NULL,         -- the integration URL, or the MCP URL of a github-app backend
  auth          TEXT NOT NULL DEFAULT 'integration', -- integration | github-app (migration 4)
  added_at      INTEGER NOT NULL,
  added_by      TEXT NOT NULL,         -- actor
  refreshed_at  INTEGER,               -- last good tools/list
  error         TEXT,                  -- last refresh error, or NULL
  removed_at    INTEGER,               -- backend rm: no backend now, the row stays
  removed_by    TEXT
);

CREATE TABLE tool_catalog (
  tool          TEXT PRIMARY KEY,      -- <backend>.<name>
  backend       TEXT NOT NULL REFERENCES tool_backends(name),
  name          TEXT NOT NULL,         -- the MCP tool name
  description   TEXT NOT NULL,
  input_schema  TEXT NOT NULL,         -- JSON
  read_only     INTEGER NOT NULL DEFAULT 0, -- 1 if MCP readOnlyHint is true; 0: it writes
  seen_at       INTEGER NOT NULL,      -- last refresh that listed it
  gone_at       INTEGER                -- first refresh that did not list it, or backend rm
);
-- tool_catalog_fts: FTS5 over tool, description and the schema's property names

CREATE TABLE tool_grants (
  agent         TEXT NOT NULL,
  pattern       TEXT NOT NULL,         -- <backend>.<name> or <backend>.*
  granted_at    INTEGER,               -- NULL: a revoke of one tool under a backend.* grant
  granted_by    TEXT,
  revoked_at    INTEGER,
  revoked_by    TEXT,
  reason        TEXT,                  -- revoke reason
  PRIMARY KEY (agent, pattern)
);

CREATE TABLE gateway_calls (
  key           TEXT PRIMARY KEY,      -- <agent>/<epoch>/<step_id>/<n>; <agent> is the caller's path (M7)
  agent         TEXT NOT NULL,         -- the caller's path (x-daffy-agent, M7)
  step_id       INTEGER NOT NULL,
  n             INTEGER NOT NULL,
  tool          TEXT NOT NULL,
  args_hash     TEXT NOT NULL,
  started_at    INTEGER NOT NULL,
  state         TEXT NOT NULL,         -- sent | done | unknown
  outcome       TEXT,                  -- core/codemode.md, "Call results"
  result        TEXT,                  -- capped at gateway.max_result
  duration_ms   INTEGER
);
CREATE INDEX gateway_calls_agent_time ON gateway_calls(agent, started_at);
```

- A grant again after a revoke clears `revoked_*` and sets `granted_*`.
  Every grant, revoke, backend change and refresh is a `fleet_events` row
  with its actor (`fleetd/supervision.md`): `tool_granted`,
  `tool_revoked`, `tool_backend_added`, `tool_backend_set`, `tool_backend_removed`,
  `tool_catalog_refreshed`.
- The row for a tool is the agent's `<backend>.<name>` row, else its
  `<backend>.*` row: the most specific row wins. No row → not granted.
  A row with no `revoked_at` → granted. A row with `revoked_at` → revoked
  at that time. A revoke of one tool that only a `<backend>.*` row grants
  inserts a `<backend>.<name>` row with only `revoked_*` set.

### Call

```
POST /v1/tools/call
x-daffy-step: <step_id>
x-daffy-attempt: <attempt>
x-daffy-call: <n>
x-daffy-agent: <path>
content-type: application/json

{"tool":"github.create_issue","args":{...}}
```

fleetd runs these checks in order. The first that fails decides.

1. **Caller.** As model proxy check 1 (`fleetd/model-proxy.md`), with
   `x-daffy-agent` (M7): `wrong_agent` for a path outside the VM's agent.
   "The agent" below is the caller's path, and its replica the caller's.
   A run's VM: as model proxy check 1 for a run, and `run-<id>` itself is
   also a path, for the script's `execute` (`x-daffy-step: 0`). That
   call's check 2 is the run's journal: entry `n` of the current epoch
   is a `Started` `Execute` with the body's tool and `args_hash`, else
   `not_logged`, with no wait. Its key is `run-<id>/<epoch>/0/<n>`. A
   run skips the hold of check 5; check 7 uses only `proc:<name>`'s
   rows; an agent call's path (`run-<id>/c<n>-<k>`, or
   `run-<id>/e<epoch>-c<n>-<k>` from epoch 2) may call only
   `read_only` tools, else `writes` (`fleetd/procedures.md`, "Model
   proxy and gateway").
2. **Logged call.** fleetd waits until `replicated_seq` covers the
   agent's `gateway_call_started` for `(x-daffy-step, x-daffy-call)`, for
   at most `proxy.replica_wait`. That event belongs to an open `codemode`
   step, and its `tool` and `args_hash` match the body. A wait that times
   out → 503 (unreachable). A mismatch, or no such open step → refuse
   `not_logged`.
3. **Record.** The key is `<agent>/<epoch>/<step_id>/<n>`, with `epoch`
   from the replica.
   - `done` → answer the stored `outcome` and `result`. Nothing else runs.
   - `unknown` → answer `unknown`.
   - `sent` (the same key in flight, for example a retry after a broken
     connection) → wait for it, at most `gateway.call_timeout`, then
     answer as above.
   - another `args_hash` for the key → refuse `not_logged`.
4. **Kill switch.** Off. On → refuse `kill_switch`.
5. **Agent hold.** As model proxy check 3, for the caller and each
   ancestor → refuse `agent_stopped`.
6. **Tool.** In `tool_catalog` with no `gone_at` → else answer `gone` or
   `unknown_tool`.
7. **Grant.** Granted → else answer `revoked` or `not_granted`. The check
   uses the grants at this moment, not at step start. A child inherits
   its root agent's grants, checked here (A9): a call is granted when the
   root grants the tool and neither the caller nor an ancestor revokes
   it. A subsession has no rows of its own. A subagent's own rows only
   narrow: a revoke holds for it and its descendants, a grant lifts its
   own revoke, and a grant its root lacks gives nothing. So a new
   subagent needs no definition or grant before its first call.
8. **Reads only** (M7, A19). A caller whose path ends in `sub-<step_id>`
   (a subsession) may call only a tool with `read_only` → else answer
   `writes`. A subsession spawned again after a loss has new step ids, so
   a write could run twice; the parent makes every outward effect. A
   subagent keeps its writes: it is durable, so its keys are stable.
   fleetd decides by the verified path alone (`gateway::reads_only`):
   agentd does not refuse the call first, so this check is the only one.

Answers from checks 6-8 are stored as `done` rows with that outcome, so a
replay of the key gets the same answer even after a later grant.

Then fleetd inserts the row as `sent` and commits, sends MCP `tools/call`
to the backend, and stores the answer. The `tools/call` POST carries two
headers (not `initialize` or `tools/list`: a session is shared by every
caller):

```
x-daffy-agent: <path>                         # the caller's verified path (check 1)
idempotency-key: <agent>/<epoch>/<step_id>/<n> # the record's key (check 3)
```

A backend may scope names by the path (the lab names a job
`<agent>/<name>`, so `researcher` and `researcher/verifier` do not
collide) and tell a repeat of one logged call by the key: the same call
has the same key on every send, including the resend after a stale
session.

| backend answer | `state` | `outcome` |
|---|---|---|
| a result, `isError` false | `done` | `ok`: `structuredContent` if present, else the content blocks joined by newlines: a `text` block's text, a `resource` block's `text`, and `[<mimeType> <uri>, <n> bytes not shown]` for a binary block |
| a result, `isError` true | `done` | `tool_error`: the text |
| connect failure (nothing sent) | `done` | `backend_failed` |
| HTTP error, broken stream, or no answer in `gateway.call_timeout` | `unknown` | `unknown` |

On start, fleetd sets every `sent` row to `unknown`: fleetd stopped with
the call in flight.

Answer to agentd: `200 {"outcome":…,"value":…}`. A refusal is the model
proxy's 403 form (`x-daffy-refused: 1`) with code `wrong_agent`,
`kill_switch`, `agent_stopped` or `not_logged`. agentd handles answers and refusals as
in `core/codemode.md`.

### Search

```
GET /v1/tools/search?q=<query>&limit=<n>
```

Check 1 only. BM25 over `tool_catalog_fts`, entries with no `gone_at`,
every backend. For each hit, fleetd renders the status for the caller
(`core/codemode.md`, "`search_tools` output"): `granted`, `not granted`
with the grant command, or `revoked at <time> by <actor>: <reason>`.
Times are UTC RFC 3339. For a caller with reads only (check 8: a
subsession, or a run's agent call), a granted tool without `read_only`
shows `writes: granted, but you have gateway reads only`.

### Refresh

`refresh(backend)`: MCP `initialize`, then `tools/list` (all pages).
Upsert each tool with `seen_at` and `read_only` (1 if its
`annotations.readOnlyHint` is `true`, else 0). A tool not in the list
gets `gone_at` if it has none. A tool in the list again clears
`gone_at`. A failure sets
`tool_backends.error` and raises `tool_backend_down` (once per outage,
as other fleetd alerts) and leaves the catalog as it was. The alert's
hint names the credential of the backend's `auth`: an exe.dev
integration, or for `github-app` the App's key and installation
(`daffy github status`).

Runs when a backend is added, on `daffy tools refresh`, from the
dashboard, and every `gateway.refresh_every`.

fleetd keeps one MCP session per backend and starts a new one when the
backend answers 404 or 400 to its session id (GitHub answers 400). A
session that a new one replaces while the backend still has it (a
refresh) ends with an HTTP DELETE of its `Mcp-Session-Id` once no
request runs in it; the DELETE's answer is ignored.

### Commands

Run these on the fleet VM. Each is one request on fleetd's control socket.
Output follows `spec/cli.md`; the rows are in `docs/cli.md`, "Tools".

| Command | Does | `--json` data |
|---|---|---|
| `daffy tools backends` | one line per backend: `<name>  <url>  [github-app  ]<n> tools  refreshed <time or never>  [<error>]` | `{backends: [{name, url, auth, tools, added_at, added_by, refreshed_at, error}]}` |
| `daffy tools backend add <name> <url>` | adds the backend (`auth = integration`) and refreshes it. Prints `<name>: <n> tools` | `{name, url, tools}` |
| `daffy tools backend set <name> --auth <integration\|github-app> --url <url>` | lists the backend's tools at `<url>` with that auth, then switches it there; its name, catalog and grants stay, and a failed list keeps it as it was. Prints `<name>: <n> tools` | `{name, url, auth, tools}` |
| `daffy tools backend rm <name>` | removes it; its tools get `gone_at`. Prints nothing | `{name, gone}` |
| `daffy tools refresh [<backend>]` | refreshes one or every backend. Prints `<name>: <n> tools, <added> new, <gone> gone` per backend | `{backends: [{name, tools, added, gone, error}]}` |
| `daffy tools list [<query>] [--agent <a>]` | one line per catalog tool (BM25 order with a query, else by name): `<tool>  <ro\|rw>  <first line of description>`; with `--agent`, the status of `search_tools` after the name | `{tools: [{tool, backend, description, read_only, gone_at, status}]}` |
| `daffy tools grants <agent>` | one line per grant row: `<pattern>  granted <time> by <actor>` or `revoked <time> by <actor>: <reason>` | `{agent, grants}` |
| `daffy tools grant <agent> <pattern>` | grants a tool or `<backend>.*`. `<agent>` may be `proc:<name>`, a procedure in `procedures` and not deleted (`fleetd/procedures.md`, "Model proxy and gateway"); `grants`, `revoke`, `list --agent` take it too. Prints nothing | `{agent, pattern, changed}` |
| `daffy tools revoke <agent> <pattern> --reason <text>` | revokes it. Prints nothing | `{agent, pattern, changed}` |
| `daffy tools calls <agent> [--limit <n>]` | the last calls (default 20): `<time>  <step_id>/<n>  <tool>  <outcome>  <ms>ms` | `{agent, calls}` |

- An agent, backend or catalog tool that does not exist exits 3 and lists
  what exists. A backend name in use exits 4. A URL that fails
  `gateway.backend_hosts` exits 5 with the integration hint below. A
  first refresh that fails exits 1, names the error and keeps nothing.
- A grant that exists, or a revoke of a revoked pattern, says so on
  stderr and exits 0.
- `backend add` refuses a URL whose host does not match
  `gateway.backend_hosts`: `<url> is not an exe.dev integration
  (https://<name>.int.exe.xyz/...). fleetd holds no tool credential: make
  an http-proxy integration with the credential and attach it to
  tag:daffy-fleet.`
- `backend set --auth github-app` refuses a URL whose host does not match
  `github.mcp_hosts` (exit 5): `<url> is not a GitHub App MCP host
  (github.mcp_hosts: <hosts>)`, with the hint `a github-app backend gets
  fleetd's GitHub App token, so its URL must match
  daffy.fleet.githubApp.mcpHosts (https://api.githubcopilot.com/mcp/); any
  other MCP server is an exe.dev http-proxy integration with --auth
  integration`. A URL that is not `https` exits 5 too: `<url> is not https:
  fleetd sends the GitHub App token over https only`, with the hint `a
  github-app backend gets fleetd's GitHub App token, so its URL must be
  https and match daffy.fleet.githubApp.mcpHosts
  (https://api.githubcopilot.com/mcp/)`. On a fleetd with no App it exits 5
  and names `daffy.fleet.githubApp.appId`. `--auth integration` holds the
  `gateway.backend_hosts` rule above.
- `backend rm` revokes nothing: its tools get `gone_at`, so calls answer
  `gone`. Its row stays with `removed_at` (`tool_catalog` references it);
  a removed backend is in no list, no refresh and no new grant, but its
  grants can be revoked. `backend add` of its name brings the row back.

### Dashboard

New pages (`fleetd/dashboard.md`):

| path | page | parts |
|---|---|---|
| `/tools` | Tools | backends (URL, tool count, refreshed, error, Refresh, Remove), add-backend form, catalog with search, who has each tool |
| `/agents/<a>/tools` | Agent: tools | grants (pattern, by, when, Revoke with reason), grant form with a catalog picker, recent calls from `gateway_calls` |

The agent sub-menu gets `Tools`. Every action is a POST with the
dashboard's checks (`fleetd/auth.md`) and a `fleet_events` row. The
exe.dev integration itself is made with the exe.dev CLI: `/exec` takes no
stdin, so the dashboard cannot pass a secret safely.

## Functions

- `call(caller, headers, body) -> Answer | Refusal`: checks 1-8, record,
  send, store.
- `search(caller, query, limit) -> Vec<Hit>`
- `refresh(backend) -> Result<Counts>`
- `grant(agent, pattern, actor)`, `revoke(agent, pattern, actor, reason)`
- `status(rows, tool) -> Granted | NotGranted | Revoked{at, by, reason}`:
  pure over one agent's grant rows (the most specific row wins). The
  caller reads the rows at the moment of the call (check 7).
- `status_for(lineage, tool) -> (agent, status)`: the nearest
  `Revoked` among the caller and each ancestor (a subsession has no rows
  of its own), with that agent's name; else the root's status: `Granted`,
  or `NotGranted` with the root's name (A9).

## Invariants

1. Every call that reaches a backend has a `gateway_call_started` in the
   agent's replica, with the same `tool` and `args_hash`, at or below
   `replicated_seq` when the call starts.
2. A key reaches a backend at most once.
3. A key's answer never changes once it is stored.
4. No call reaches a backend while the kill switch is on or the agent is
   held.
5. No call reaches a backend for a tool that is not granted to the agent
   at the time of the call.
6. A backend has `auth = integration` and a URL that matches
   `gateway.backend_hosts` (fleetd sends no credential), or
   `auth = github-app` and a URL that matches `github.mcp_hosts` (fleetd
   sends its GitHub App gateway token, `fleetd/github-app.md` invariant
   7). fleetd holds no other tool credential, and no token is in
   fleet.db, a log, an event or an error text.
7. Every grant change has a `fleet_events` row with its actor.
8. No call of a subsession reaches a backend for a tool without
   `read_only` (M7, A19).

## Failures

| Failure | Behavior |
|---|---|
| fleetd crashes after it sent a call | The row is `sent`. On start it becomes `unknown`. The replay gets `unknown`. |
| agentd retries a key while fleetd still runs it | Check 3 waits for the first, then answers its result. |
| Backend down | Connect failure: `backend_failed`, the call did not run. Refresh failure: `tool_backend_down` alert. |
| Backend slow | `unknown` after `gateway.call_timeout`. |
| Backend drops a tool | Next refresh sets `gone_at`. Calls answer `gone`. |
| Replication behind | Check 2 waits, then 503. agentd retries. |
| Kill switch during a script | Refused. The step is `Blocked`, the agent paused (`core/codemode.md`). |
| A result over `gateway.max_result` | Cut with the marker of `core/log.md`, "Blobs". |

## Tests

- Given a key that is `done`, when agentd sends it again, then the backend
  gets no call and agentd gets the stored answer (M5 test 1).
- Given fleetd killed after it sent a call, when it starts, then the row
  is `unknown`, and the same key answers `unknown` with no backend call.
- Given two requests with one key at once, then the backend gets one call
  and both get its answer.
- Given a grant revoked at 14:00, when the agent calls the tool at 14:05,
  then the answer is `revoked` with `14:00`, the actor and the reason, and
  the backend gets no call (M5 test 2).
- Given a tool with no grant, then search returns it as `not granted` with
  `daffy tools grant`, and a call answers `not_granted` (M5 test 3).
- Given `github.*` granted and `github.delete_repository` revoked, then
  the agent may call every github tool but that one, and that one answers
  `revoked`.
- Given a call with no `gateway_call_started` in the replica, then fleetd
  refuses `not_logged` after `proxy.replica_wait`, and the backend gets
  no call.
- Given the kill switch on, then a call is refused `kill_switch`; a `done`
  key still answers its stored result.
- Given a backend that drops a tool, when fleetd refreshes, then the tool
  has `gone_at`, and a call answers `gone`.
- Given `backend add` with `https://example.com/mcp`, then it fails with
  the integration hint.
- Given a grant from the dashboard, then `fleet_events` has `tool_granted`
  with `dashboard:<email>`.
- Given the fake MCP backend over Streamable HTTP with SSE answers, then
  `tools/list` and `tools/call` work, and a session 404 or 400 starts a
  new session.
- Given a `tools/call` answer with a `text` block and a text `resource`
  block, then the stored result has both texts.
- Given a call of `researcher/verifier`, then its `tools/call` POST has
  `x-daffy-agent: researcher/verifier` and the call's
  `idempotency-key`, also when resent in a new session; `initialize`
  and `tools/list` have neither.
- Given a subsession whose script calls a granted tool that writes, then
  the answer is `writes` with the A19 text, and the backend gets no
  call. A granted read-only tool answers `ok`. A subagent's call of the
  same writing tool reaches the backend (M7).
- Given a call whose `x-daffy-agent` names an agent of another VM, then
  fleetd refuses `wrong_agent`, and the backend gets no call.
- Given a subagent with a grant that its root lacks, then its call
  answers `not_granted`, and the hint names the root.
- Given `pm` granted `github.*` and a subagent `pm/verifier-3` with no
  definition and no grant, then its call reaches the backend, and
  `daffy tools grants pm/verifier-3` lists `github.*` from `pm`.
- Given a revoke of a tool for `pm/qa`, then calls of `pm/qa` and its
  subsessions answer `revoked`, and `pm/lead` still reaches the backend.
  A grant to `pm/qa` lifts the revoke; a revoke for `pm` holds for every
  child.
- **live**: through the `github-mcp` integration, refresh lists the
  GitHub tools, and a granted read-only call (`github.get_me`) answers
  `ok` (`gateway-refresh`; the call needs a model step, so it is
  `gateway-get-me`, `--write`, after a `search_tools` step).
- **live**: a request through an http-proxy integration that its upstream
  holds idle for over 60 s, up to just under `gateway.call_timeout`,
  gets its answer (`gateway-idle`).
- **live** (`--write`): a codemode call that writes (a GitHub issue)
  answers `ok`, the issue exists once, and fleetd's record of its key is
  `done` (`gateway-write`).
- NixOS VM test (`nix/tests/fleet.nix`): through the stand-in edge,
  `daffy tools backend add` lists a fake MCP backend, `daffy tools grant`
  grants two of its tools, `search_tools` shows the agent's grants,
  and a codemode script's calls reach the backend only when granted,
  while the script's child runs as the tool user.

## Config

The definition has no gateway field: grants are fleet state, changed at
any step boundary (human-spec). fleetd's settings are NixOS options of the
fleet role.

### NixOS options

Each sets the fleetd flag of the same name (`--gateway-call-timeout`, ...).

| option | default | meaning |
|---|---|---|
| `daffy.fleet.gatewayCallTimeout` | `120s` | `gateway.call_timeout`: wait for a backend answer before `unknown` |
| `daffy.fleet.gatewayMaxResult` | `256KB` | `gateway.max_result`: cap of a stored result |
| `daffy.fleet.gatewayRefreshEvery` | `24h` | `gateway.refresh_every`: catalog refresh |
| `daffy.fleet.gatewayBackendHosts` | `["*.int.exe.xyz"]` | `gateway.backend_hosts`: hosts a backend URL may have, `*.<suffix>` for any under it; tests add the fake backend |

`gateway.call_retention` (`30d`: the age at which a `gateway_calls` row of
a completed step is removed) gets its option with the pruning
(`daffy-9668`).

## Not in scope

- Backends that are not MCP over HTTP (plain HTTP APIs, stdio MCP).
- Making the exe.dev integration from the dashboard.
- Budgets or rate limits per tool.
- Per-call arguments in grants (a tool is granted or not).
- MCP resources, prompts and sampling. Only tools.
