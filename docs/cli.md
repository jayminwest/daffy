# CLI contract

`daffy` follows this contract so that people, scripts and agents can rely
on it. Breaking it is a breaking change. The normative source for every
Daffy binary is `spec/cli.md`; the `daffy` commands are in
`spec/agentd/channels/cli.md`.

## Global flags

| Flag | Effect |
|---|---|
| `-h, --help` | Help for the tool or a command |
| `-v, --version` | Bare semver (`0.1.0`). With `--json`: `{name, version, platform}` |
| `--json` | Exactly one JSON document on stdout, errors included. Streaming commands: see "Streams" |
| `-q, --quiet` | Silence progress and confirmations. Never silences errors or a command's main output |
| `--verbose` | Extra diagnostics on stderr |
| `--data <dir>` | The agent's data directory. Default `/var/lib/daffy` if that directory exists (an agent VM), else `~/.daffy`. The socket is `<dir>/agentd.sock` |
| `--fleet <dir>` | fleetd's data directory, for `daffy def`, `daffy proc`, `daffy fleet`, `daffy slack` and `daffy tools`. Default `/var/lib/fleetd`. The socket is `<dir>/fleetd.sock` |

No arguments prints help. Unknown commands and flags are usage errors with
a "did you mean" suggestion.

## Commands

Each agent command is one request on agentd's control socket.

| Command | Does | `--json` data |
|---|---|---|
| `daffy send <text>...` | sends one message (words joined with spaces) | `{seq}` |
| `daffy chat [--since <seq>] [--steps]` | sends each stdin line; prints each `cli` item and each reply to `cli`, in seq order. At the end of stdin it prints up to the last event, then exits | a stream |
| `daffy pause [reason]...` | pauses the agent | `{seq}` |
| `daffy resume` | resumes the agent | `{seq}` |
| `daffy status` | prints the status, one `name: value` line per field | the status fields |
| `daffy log [--since <seq>] [--kinds <k,...>] [--groups <g,...>] [--follow]` | prints events, one per line: `<HH:MM:SS>  <seq>  <kind>  <detail>`, in aligned columns (seq 7 wide, kind 22), the time in the definition's `timezone`. A date line `-- <YYYY-MM-DD> <weekday> --` goes before the first event and before the first event of each new day. `<detail>` is a one-line summary of the payload, at most 160 characters; `--json` has the whole event | `{events}`; a stream with `--follow` |
| `daffy compact [--emergency] [reason]...` | asks for a compaction: at the next step boundary, or with `--emergency` now (the agent must be paused) | `{seq}` |
| `daffy purge --reason <text>` | reads the text from stdin (one line; at a terminal it is not shown), then removes it from every event before the head and from the search index; the replica applies it. Prints `purged <n> events (events_purged at seq <seq>)` | `{seq, events}` |

`send`, `pause`, `resume` and `compact` print nothing on success.

`daffy log --kinds` and `--groups` keep only those events. A group is one of
the groups of kinds the dashboard's log filter offers (`lifecycle`, `steps`,
`gateway`, `trigger`, `context`, `children`, `app`, `other`); `--groups`
takes several, comma-separated or repeated (`--group` is the same flag).
Given both, the kinds are the union, each once. An unknown kind or group
exits 5, and its hint lists the valid names.

`daffy purge` never prints or logs the match text. A text that only the
tail holds (the model's cached context) exits 4 with a hint to run `daffy
compact` first; a text no event holds exits 3; an empty match or reason
exits 5, and so does a text that is also part of the log's structure (a
field value such as a policy name: give the whole secret). The match is
the text the agent saw, never a field name or JSON escaping. The match is
never an argument, so it stays out of `ps` and the shell's history: pipe
it in (`daffy purge --reason leak < key.txt`) or paste it at the prompt.
Only the line end is removed; other whitespace is part of the match.
JSON inside a tool output is matched as the agent saw it, escapes and all
(a `"` in a secret is `\"` there). Large tool output (a blob) is not
rewritten: it is the model's context, so a match in it exits 4, and the
`daffy compact` that moves the head past it deletes it from the agent and
the replica.

`daffy status` `activity` is `idle`, `step`, `compacting` or `paused`.
`paused` wins over all others, then `compacting`, then `step`: a paused
agent needs the operator. `compaction` is the seq of the open
`compaction_started` (`compaction: open since <seq>`), or null
(`compaction: none`).

`daffy chat` lines, times in the definition's `timezone`:

- an item sent from `cli`: `<HH:MM> you: <text>`; JSON `{seq, ts, from: "operator", text}`
- a reply to `cli`: `<HH:MM> <agent>: <text>`; JSON `{seq, ts, from: <agent>, text}`
- with `--steps`, each step: `<HH:MM> · <tool or model> <outcome> <duration>`;
  JSON `{seq, ts, step, outcome, duration_ms}`

`daffy log --json` events and `--follow` lines are `{seq, ts, kind, v,
source, step_id, payload}`.

A `send` that gets no answer in 5 s, or loses its connection, is sent again
with the same id, up to 3 times. agentd logs it once.

### Definitions (`daffy def`)

Run these on the fleet VM. Each is one request on fleetd's control socket
(`spec/fleetd/definitions.md`). fleetd checks each text, sets its
`version` line and keeps every version; the agent's VM syncs the latest.

| Command | Does | `--json` data |
|---|---|---|
| `daffy def add <agent> <file>` | adds the agent with the file as v1; prints `v1 (sha256:<12hex>)` | `{agent, version, sha256, saved_at, saved_by, comment, label, added}` |
| `daffy def push <agent> <file> [-m <comment>]` | saves the file as the next version; prints its label. A text equal to the latest saves nothing and says so on stderr. If the agent last started with an agentd older than fleetd (the `agentd_started` in its replica), it saves and prints `! <agent> runs <binary>, older than <fleetd>: …` on stderr, also with `--quiet` | as `add`, and `warning` (that text, or null) |
| `daffy def show <agent> [--version <n>]` | prints the text of version n (default: the latest) | `{agent, version, sha256, …, text}` |
| `daffy def log <agent>` | prints one line per version: `v<n>  <time UTC>  <by>  <comment>`, with `  (running)` after the version of the last `definition_loaded` in the agent's replica | `{agent, versions, latest, running}` |
| `daffy def diff <agent> <a> <b>` | prints `fields: <changed fields or none>`, then a line diff | `{agent, a, b, fields, diff}` |
| `daffy def revert <agent> <n> [-m <comment>]` | saves version n's text as the next version (`saved_by` is `revert`). Warns as `push` does when the agent runs an older agentd | as `push` |

`<agent>` can be a subagent's `<agent>/<name>` (M7): its versions are its
own, and each text must also be within its parent's running definition
(`spec/core/children.md`, "Subset"). A subagent's parent saves its first
version when it spawns it; `add` of one needs its parent in fleetd.

A text that fails a check exits 5 and names each field; no version is
saved. An agent or version that does not exist exits 3; a second `add`
exits 4.

### Procedures (`daffy proc`)

Run these on the fleet VM. Each is one request on fleetd's control socket
(`spec/fleetd/procedures.md`, "Commands"). fleetd checks each text and
keeps every version, byte for byte. Times print in UTC; a run prints as
its number.

| Command | Does | `--json` data |
|---|---|---|
| `daffy proc add <name> <file> [-m <comment>]` | adds the procedure with the file as v1; prints `v1 (sha256:<12hex>)`. A deleted name comes back with the file as its next version | `{procedure, version, sha256, saved_at, saved_by, comment, label, added}` |
| `daffy proc push <name> <file> [-m <comment>]` | saves the file as the next version; prints its label. A text equal to the latest saves nothing and says so on stderr | as `add` |
| `daffy proc show <name> [--version <n>]` | prints the text of version n (default: the latest) | `{procedure, version, sha256, …, label, text, meta, next_fire}` (`next_fire`: the procedure's next scheduled fire in ms, null with none or while disabled) |
| `daffy proc log <name>` | prints one line per version: `v<n>  <time UTC>  <by>  <comment>` | `{procedure, versions, latest}` |
| `daffy proc diff <name> <a> <b>` | prints `meta: <changed meta fields or none>`, then a line diff | `{procedure, a, b, fields, diff}` |
| `daffy proc revert <name> <n> [-m <comment>]` | saves version n's text as the next version (`saved_by` is `revert`), checked again | as `push` |
| `daffy proc rm <name>` | deletes it: no trigger starts it; its versions and runs stay readable. Prints nothing | `{procedure}` |
| `daffy proc ls` | one line per procedure not deleted: `<name>  v<n>  enabled\|disabled  <triggers>  <last status> <time>` (`manual` when it has no other trigger; `-` before its first run), then `  next <time>` when its schedule fires next (none while disabled) | `{procedures}`, each with `next_fire` (ms, or null) |
| `daffy proc enable\|disable <name>` | lets triggers start runs of it, or stops them. Prints nothing | `{procedure, enabled, changed}` |
| `daffy proc runs [<name>] [--status <s>] [--limit <n>]` | one line per run, newest first (default 20): `<id>  <name> v<n>  <trigger>  <status>  <queued>  <duration>  $<cost>` | `{runs}` |
| `daffy proc status <id>` | `name: value` lines, then one line per call of the current epoch: `<n>  <kind>  <name>  <state>  <outcome>  <duration>` | `{run, passes, journal}` (each pass: `pass, epoch, vm, runtime, created_at, first_seen, heartbeat, ended_at, end, vm_removed`) |
| `daffy proc logs <id> [--follow]` | the run's console lines, `<HH:MM:SS>  p<pass>  <line>` in UTC. `--follow`: prints new lines until the run has ended. A run keeps at most 10000 lines | `{run, lines}` (each line: `seq, pass, after, ts, stream, line`); with `--follow` a stream of line objects |
| `daffy proc run <name> [--args <json> \| --args-file <file>] [--wait]` | queues a run of the latest version with `input.args` (default `{}`); prints its number. `--wait`: polls until it ends and prints the result JSON; a failed or cancelled run exits 1 (`run_failed`, `run_cancelled`) with `run <id> <status>: <code>: <error>`; with `--json` that failure envelope also has `run, status, result, error_code` and `error` is the run's error. Refused: `disabled` (procedures off, or the procedure), `queue_full`, `too_deep`, `kill_switch` exit 1; an `--args` that is not JSON exits 5 | `{run}`; `--wait`: `{run, status, result, error_code, error}` |
| `daffy proc token add <name>` | adds a token for `POST /proc/<name>` on port 8001 and prints it, once (`dfp_` and 43 base64url characters). Past `daffy.fleet.proc.maxTokens` live tokens exits 4 | `{procedure, id, prefix, token}` |
| `daffy proc token ls <name>` | one line per token: `<prefix>  <created>  <by>  [revoked <time>]` | `{procedure, tokens}` |
| `daffy proc token rm <name> <prefix>` | revokes the token. Prints nothing; an unknown prefix exits 3 | `{procedure, prefix}` |
| `daffy proc cap <name> [--daily <usd>\|off] [--models <m,...>\|any]` | sets the operator's caps of a procedure: its model spend over a rolling 24 h, every run together, and the models its `agent()` calls may use. Prints nothing; with no flag prints `daily_cost: $<usd>\|none` and `models: <m, ...>\|any`. A bad `--daily` exits 5, an unknown procedure 3 | `{procedure, daily_cost, models}` |
| `daffy proc cancel <id> [--reason <text>]` | cancels a run not ended (`operator`, the reason as its error) and removes its VM. Prints nothing; a run that has ended exits 4 | `{run, changed}` |
| `daffy proc resume <id>` | queues a failed or cancelled run again (`lost`, `vm_failed`, `timeout`, `budget`, `kill_switch`, `operator`): a new pass on a new VM replays its journal; `limits.max_passes` and `limits.timeout` count from now. Prints nothing. A run not ended, one that succeeded, or one that failed with a code a fork must fix (`script_error`, `journal_diverged`, …) exits 4 with the fork hint; `kill_switch` and `disabled` exit 1 | `{run}` |
| `daffy proc fork <id> --at <n> [--version <v>]` | a new run of the parent's procedure at its version (or v), `trigger` `fork`, with its input and seed: calls before n are copied from the parent's journal, from n on they run fresh. Prints the new run's number. A parent not ended exits 4; an n outside 1 to its last call + 1 exits 5; a version the script's calls 1 to n-1 differ in fails the new run `journal_diverged` | `{run, parent_run, fork_at}` |

A text that fails a check exits 5 and names each field; no version is
saved. A name, version or run that does not exist, and a push or revert
of a deleted procedure, exit 3. A second `add` of a live name and `rm` of
a procedure with a run not ended exit 4.

### Replicas (`daffy restore`, `daffy replica`)

Run these on the fleet VM (`spec/agentd/replication.md`, "Restore" and
"Failures").

| Command | Does | `--json` data |
|---|---|---|
| `daffy restore <agent>` | step 1 of a restore: fleetd increments the replica's epoch. Prints `epoch <n>: the replica holds seq 1 to <seq> (<time UTC>); later events are lost.`, then the next step: `sudo daffy-restore` on the agent's VM | `{agent, epoch, replicated_seq, ts}` |
| `daffy replica rebuild <agent>` | replaces a corrupt replica with an empty one of the same epoch; the agent sends its whole log again. Prints `epoch <n>: the replica is empty; <agent> sends its log again` | `{agent, epoch}` |

An agent without a replica exits 3.

### Slack (`daffy slack`)

Run these on the fleet VM (`spec/fleetd/slack.md`, "Commands").

| Command | Does | `--json` data |
|---|---|---|
| `daffy slack config-token` | reads the Slack configuration refresh token from stdin (not shown at a terminal), checks it with one rotation and stores the next one. Prints nothing | `{}` |
| `daffy slack add <agent> [--name <n>]` | makes the agent's Slack app, prints the install link on stderr (also with `--quiet`/`--json`), waits for the click, registers the bot token in exe.dev as `slack-<agent>` and prints `slack-<agent> registered. Invite @<n> …`. A registered agent prints that at once | `{agent, message}` |
| `daffy slack status` | one line per agent: `<agent>  <app id>  <state>  bot <id>  last event <time>  queue <n>  bad signatures <n>` | `{apps}` |

An agent not in fleetd exits 3; a used configuration token exits 1 and says
how to make a new one; no click in 30 min exits 10. The app is kept: the
next `add` prints a new link.

### Fleet (`daffy fleet`)

Run these on the fleet VM (`spec/fleetd/supervision.md`, "Commands").

| Command | Does | `--json` data |
|---|---|---|
| `daffy fleet status` | `kill switch <on/off>  fleet budget <$usd/off>  alert lag <n>`, then one line per agent: `<agent>  <status>  lag <n>  v<running>/v<latest>  $<cost> 24h  alerts <codes>`. `alert lag` is the `alert` and `proc_push` rows past the pusher's cursor: a lag that stays up is a pusher that cannot push or record | `{kill_switch, fleet_budget, alert_cursor: {seq, lag}, agents}` |
| `daffy fleet children <agent>` | one line per child at every depth, a subagent's subsessions after it; running ones first, then newest first: `<path>  <kind> [fork/fresh]  <status>  <model>  <started>  <n> steps  $<cost>  [<worktree>]`, the worktree path only for a child that has one. `<status>` is `running`, `done`, `failed`, `ended` or `lost` for a subsession; `paused`, `working`, `idle` or `ended` for a subagent. `<cost>` is all its model calls and its children's. No child: `<agent> has no children.` | `{agent, children: [{path, kind, context, status, model, started_at, ended_at, steps, cost_micros, worktree}]}` |
| `daffy fleet status <agent>` | the agent's view: status, stop, hold, VM, last contact, seqs and lag, definition versions, last start, 24 h usage and cache hit rate, open alert codes | the view: `{agent, status, held, stopped, rejected, vm, unit, last_contact, agent_seq, replicated_seq, lag, running, latest, started, usage, alerts}` |
| `daffy fleet status <agent>/<child>` | one child's view (a path as `daffy fleet children` prints it, such as `pm/sub-12` or `pm/lead`): its `fleet children` line, then `24h: <calls> calls  $<cost>  <in> in  <out> out  cache hit <rate>` over its model calls and its children's, not its parent's. A path that is no child of the agent: exit 3, `not_found` | its `fleet children` row and `usage` (as the agent's view): `{path, kind, context, status, model, started_at, ended_at, steps, cost_micros, worktree, usage}` |
| `daffy fleet kill --reason <text>` | turns the kill switch on: every model call is refused and every agent pauses. Prints nothing | `{kill_switch, changed}` |
| `daffy fleet unkill [--reason <text>]` | turns it off; agents that are not held resume. Prints nothing | `{kill_switch, changed}` |
| `daffy fleet budget <usd>` / `--off` | sets the fleet budget (over all agents, last 24 h). Prints `fleet budget <old> -> <new>` | `{old, new}` |
| `daffy fleet hold <agent> --reason <text>` | holds one agent: it pauses, its children with it, and its model calls and its children's are refused. Prints nothing | `{agent, held, changed}` |
| `daffy fleet release <agent> [--reason <text>]` | releases it; it resumes unless the kill switch is on. Prints nothing | `{agent, held, changed}` |
| `daffy fleet pause\|resume\|compact <agent>[/<name>] [--reason <text>]` | the operator's pause, resume or compact of an agent or of a running subagent, through fleetd, as the dashboard's buttons. The agentd of that agent or subagent applies it at its next poll. A subagent that ended, a name its parent never started and a subsession are refused | `{agent, op, id}` |
| `daffy fleet stop <agent> --reason <text>` | kills one agent: holds it (it pauses, its model calls are refused, a reboot leaves it paused), then stops its agentd and its children's units (`daffy-child@*`, `daffy-sub-*`) through `daffy-exe-api`; their model calls are refused too. Its log, replica and definition stay. Prints nothing | `{agent, stopped, changed}` |
| `daffy fleet start <agent> [--reason <text>]` | starts a killed agent's agentd, then releases it. agentd starts its subagents again; a subsession the stop ended is lost. Prints nothing | `{agent, stopped, changed}` |
| `daffy fleet alerts [--since <duration> \| --open]` | one line per alert, oldest first: `<seq>  <time>  <agent/fleet>  <code>  <delivery>  <open/acked>  <first line>`, and `  [<error>]` after a failed or rejected push. A procedure run's push to the operator is a line too: `proc:<name>`, the run's status as the code, `-` for open/acked (it has no ack), the push's body. `<delivery>` is `pending` (not tried yet), `failed` (tried again with backoff), `rejected` (notify refused it for good: not tried again, and the rows after it are pushed), `pushed`, `quiet` (not pushed: `alert_quiet`) or `done` (handled before fleetd recorded it). Default `24h`; `--open`: the alerts not acknowledged, of any age (no push) | `{alerts: [{seq, ts, kind, actor, agent, code, text, agent_seq, delivery: {state, at, tries, error}, acked: {at, by, note} or null}]}`; `kind` is `alert` or `proc_push`, a push adds `procedure`, `run`, `title` |
| `daffy fleet ack <seq>... [--note <text>]` | acknowledges alerts: they are no longer open. Nothing changes in an agent. Prints nothing | `{acked: [seq], changed}` |
| `daffy fleet log [--agent <name>] [--after <seq>]` | fleetd's log, one line per event, the dashboard's Fleet events line: `<HH:MM:SS>  <seq>  <kind>  <actor>  <detail>` in aligned columns (seq 7 wide, kind 22, actor 23), the time in UTC; `<detail>` leads with the agent the event is about. A date line `-- <YYYY-MM-DD> <weekday> --` goes before each new day. At most 1000 events | `{events}` |
| `sudo daffy fleet edge-secret init` | makes the edge secret (`fleetd/auth.md`, "Edge secret"): 32 random bytes in hex in `/etc/daffy/edge-secret` (root, 0600). Refuses (`conflict`) if it holds a secret; an empty file is none and is replaced. Prints only the file name | `{file}` |
| `sudo daffy fleet edge-secret show` | writes the current secret to stdout and nothing else (no newline, no envelope also with `--json`), for `ssh exe.dev integrations edit fleetd --bearer -`. Prints nothing and fails unless it is exactly 64 lowercase hex digits (`not_found`, `invalid`) | none |
| `sudo daffy fleet edge-secret rotate` | checks that `fleetd.service` runs, moves the current secret to `/etc/daffy/edge-secret.previous` (still accepted), makes a new current one, restarts fleetd. Refuses (`conflict`) while a previous one exists. Prints the files and the next step, no secret | `{file, previous, restarted}` |
| `sudo daffy fleet edge-secret retire [--force]` | empties `/etc/daffy/edge-secret.previous` and restarts fleetd. Refuses (`conflict`) unless fleetd's records (`/var/lib/fleetd/edge-secret-matched-*`) show the current secret passed an agent request since `rotate` and the previous one none for 10 minutes; `--force` skips that check. None: says so on stderr, restarts nothing | `{removed, restarted}` |
| `daffy fleet send <to> <text>... [--file <path>]... [--msg-id <id>]` | sends one chat message as the operator (`spec/fleetd/chat.md`, "Callers and routes"): `<to>` is an agent's DM (`pm`), a room (`room:daffy`) or a thread in a room (`room:daffy/398`). Each `--file` goes with it (at most 10, at most 20 MB each) and fleetd stores it content-addressed. One `--msg-id` is one message, so a retry posts nothing new. Prints `sent <id> to <conv>`. A room that is not there exits 3 (`unknown_room`); a file that cannot be read exits 5 and posts nothing | `{id, conv, files}` |

A switch that is already set says so on stderr and exits 0 (also a stop of
a stopped agent, which stops its agentd again, and an ack of an
acknowledged alert). An agent not in fleetd, or a seq that is no alert,
exits 3; a bad `--since` exits 2; a bad budget exits 5. A stop or start
that `daffy-exe-api` cannot run exits 1 with code `exe_api_down` (a stop
still holds the agent; a start leaves it stopped): run it again. Each pause
or resume reaches agentd at once over its open request to fleetd; an
agent whose VM is down gets it when agentd starts.

### Tools (`daffy tools`)

Run these on the fleet VM (`spec/fleetd/gateway.md`, "Commands"). fleetd
keeps the tool backends (MCP servers behind exe.dev integrations), their
catalog and each agent's grants. Times are UTC.

| Command | Does | `--json` data |
|---|---|---|
| `daffy tools backends` | one line per backend: `<name>  <url>  [github-app  ]<n> tools  refreshed <time or never>  [<error>]` | `{backends: [{name, url, auth, tools, added_at, added_by, refreshed_at, error}]}` |
| `daffy tools backend add <name> <url>` | lists the backend's tools, then adds it with its catalog; a failed list keeps nothing. Prints `<name>: <n> tools` | `{name, url, tools}` |
| `daffy tools backend set <name> --auth <integration\|github-app> --url <url>` | lists the backend's tools at `<url>` with that auth, then switches it there; its name, catalog and grants stay, a failed list keeps it as it was. `github-app`: fleetd sends the GitHub App's token, the URL must match `github.mcp_hosts`. Prints `<name>: <n> tools` | `{name, url, auth, tools}` |
| `daffy tools backend rm <name>` | removes it; its tools are gone (a call answers `gone`), its grants stay. Prints nothing | `{name, gone}` |
| `daffy tools refresh [<backend>]` | lists one or every backend's tools again. Prints `<name>: <n> tools, <added> new, <gone> gone` per backend, or `<name>: refresh failed: <error>` | `{backends: [{name, tools, added, gone, error}]}` |
| `daffy tools list [<query>...] [--agent <a>]` | one line per catalog tool, gone ones too (BM25 order with a query, any word may match; else by name): `<tool>  <ro\|rw>  <first line of description>` (`ro`: the backend lists the tool with MCP `readOnlyHint` true), `  [gone <time>]` after a gone tool; with `--agent`, the agent's status as `search_tools` shows it after the name | `{tools: [{tool, backend, description, read_only, gone_at, status}]}` |
| `daffy tools grants <agent>` | one line per grant row: `<pattern>  granted <time> by <actor>` or `<pattern>  revoked <time> by <actor>: <reason>`; a row a child inherits ends `  (from <ancestor>)` | `{agent, grants: [{pattern, granted_at, granted_by, revoked_at, revoked_by, reason, from}]}` (`from` null for the agent's own row) |
| `daffy tools grant <agent> <pattern>` | lets the agent call a tool (`<backend>.<name>`) or every tool of a backend (`<backend>.*`). `<agent>` may be `proc:<name>`: a procedure's grants (exit 3 `no procedure <name>` when there is none). Prints nothing | `{agent, pattern, changed}` |
| `daffy tools revoke <agent> <pattern> --reason <text>` | revokes it; the agent sees the reason when it calls the tool. A revoke of one tool under `<backend>.*` holds. Prints nothing | `{agent, pattern, changed}` |

A subagent (`<agent>/<child>`) has its root agent's grants, less any
revoke of it or an ancestor: it needs no grant of its own, nor a
definition in fleetd before these commands name it. A revoke of a child
holds for it and its descendants; a grant to a child only lifts its own
revoke. A subsession path is not an agent here.
| `daffy tools calls <agent> [--limit <n>]` | the agent's last calls (default 20), oldest first: `<time>  <step_id>/<n>  <tool>  <outcome>  <ms>ms` (`sent` and `-` while in flight) | `{agent, calls: [{key, step_id, n, tool, started_at, state, outcome, duration_ms}]}` |

An agent, backend or catalog tool that does not exist exits 3 and lists
what exists; a backend name in use exits 4; a bad backend name
(`[a-z0-9-]+`), a URL whose host is not an integration's
(`gateway.backend_hosts`), a bad pattern or an empty reason exits 5. A
backend whose `tools/list` fails exits 1 with the error. A grant that
exists, or a revoke of a pattern that is not granted, says so on stderr
and exits 0. A refresh of one backend that fails exits 1 with the error;
`daffy tools refresh` with no backend reports each one's error in its line.
A removed backend can be added again; its tools come back with its next
refresh.

### Git (`daffy git`)

Run these on the fleet VM (`spec/fleetd/github-app.md`, "Commands"). fleetd
keeps which repos each VM's agent may reach through `/v1/git` (its
children share the grants). A repo is `<owner>/<repo>`, kept in
lowercase. Times are UTC.

| Command | Does | `--json` data |
|---|---|---|
| `daffy git grants [<agent>]` | one line per row: `<agent>  <repo>  <read\|write>  granted <time> by <actor>` or `...  revoked <time> by <actor>: <reason>` | `{grants: [{agent, repo, access, granted_at, granted_by, revoked}]}` (`revoked`: null or `{at, by, reason}`) |
| `daffy git grant <agent> <owner>/<repo> [--readonly]` | lets the agent's git clone and fetch the repo, and push unless `--readonly`. Prints nothing | `{agent, repo, access, changed}` |
| `daffy git revoke <agent> <owner>/<repo> --reason <text>` | revokes it; the agent's next git request is refused. Prints nothing | `{agent, repo, changed}` |

An agent that does not exist exits 3 and lists the agents. A bad repo, an
empty reason, or a repo whose owner does not have the GitHub App
installed (asked only while fleetd has the App's key) exits 5 with the
hint. A grant that exists, or a revoke of no live grant, says so on stderr
and exits 0.

### GitHub (`daffy github`)

`daffy github status` runs on the fleet VM (`spec/fleetd/github-app.md`,
"Commands"). It shows the App id, whether the key loaded, the installation
ids, the cached tokens (use, repos, `expires_at`) and the last mint error.

| Command | Does | `--json` data |
|---|---|---|
| `daffy github status` | one `name: value` line per field, then a line per cached token | `{app_id, key_loaded, installations: [{owner, id}], tokens: [{use, owner, repositories, permissions, expires_at}], last_error}` |
| `daffy github key install <file.pem> [--host <user@host>]` | on the operator's machine: checks the file is an RSA private key in PEM, streams it over ssh's stdin to `/etc/daffy/github-app.pem` (root, `0600`), restarts fleetd and prints `daffy github status`. The key is never an argument, a log line or an error | `{host, installed, status}` (`status_error` when the status call failed; the key is installed) |

A file that is not a readable RSA private key in PEM exits 2, naming the file
and never a byte of it. A failed `ssh`, or a failed restart, exits 1. A failed
`daffy github status` after a good install is a warning and exits 0: the key
is in.

### Files (`daffy files`)

Read-only, on the VM where it runs, as your user: no socket, no agentd.
fleetd runs it on an agent VM as `agent`, through `daffy-exe-api`, for the
dashboard's files page (`spec/fleetd/dashboard.md`, "Files"). The path is
absolute or starts with `~` (your home), as an argument or as base64 of its
bytes with `--path-b64 <b64>` (no shell quoting).

| Command | Does | `--json` data |
|---|---|---|
| `daffy files ls <path> [--limit <n>]` | one line per entry, by name: `<mode>  <size>  <mtime UTC>  <name>` (`/` after a directory, ` -> <target>` after a symlink). Default limit 1000; more entries say so on stderr | `{path, entries: [{name, kind, size, mtime, mode, target}], truncated}` |
| `daffy files cat <path> [--max <bytes>]` | the file's text, at most `--max` bytes (default 262144; a cut file says so on stderr). A binary file prints `<path>: binary, <size> bytes, <sha256>` | `{path, size, mtime, sha256, git: {commit, dirty} or null, binary, truncated, text}` |

`path` is resolved (symlinks followed). `kind` is `file`, `dir`, `symlink`
or `other`; `mtime` is unix ns; `mode` is octal (`0644`). `sha256` is of the
whole file; `text` is null for a binary file (a NUL, or not UTF-8). A path
that does not exist exits 3; a relative path, `ls` of a file, `cat` of a
directory or a FIFO exit 5; a path the user may not read exits 1 with code
`denied`.

## Output

- **stdout** carries the result and nothing else, so it pipes cleanly.
- **stderr** carries progress, diagnostics and human-readable errors.
- **Human errors:** `✗ message` and then an indented, dim hint that says
  what to do.
- **Color:** only when stdout is a TTY. `NO_COLOR` turns it off and
  `FORCE_COLOR` turns it on. `--json` never uses color.
- **Broken pipe** (`| head`) exits 0.

## JSON envelope

```json
{ "success": true,  "command": "status", "agent": "pm", "activity": "idle" }
{ "success": false, "command": "pause", "error": "already paused by operator since 14:02: testing", "code": "conflict", "hint": "run 'daffy resume' first" }
```

The data fields sit at the top level next to `success` and `command`. On
failure, `code` is stable and `error` is for people. Branch on `code`,
never on `error`.

## Streams

A command that streams (`daffy log --follow`, `daffy chat`) writes one JSON
object per line with `--json`, and no envelope. A failure ends the stream
with one envelope line with `success: false`.

## Exit codes

| Code | Name | Meaning |
|---|---|---|
| 0 | ok | Success |
| 1 | error | Unexpected or internal failure, `unavailable` (agentd is still starting), or `not_operator` (a command run as a user that is not the operator, e.g. with `sudo`, on agentd's socket or fleetd's) |
| 2 | usage | Bad arguments, unknown command or flag |
| 3 | not_found | A named thing does not exist |
| 4 | conflict | The thing exists or is in the wrong state (`already paused`, `not paused`, `compact --emergency` on an agent that is not paused) |
| 5 | invalid | Input was understood but rejected |
| 8 | agentd_down | agentd is not running, or did not answer. The hint names the socket and `agentd --data <dir>` |
| 9 | fleetd_down | fleetd is not running, or did not answer (`daffy def`, `daffy proc`, `daffy fleet`, `daffy slack`, `daffy tools`). The hint names the socket and `--fleet <dir>` |
| 10 | timeout | A wait ended with nothing done: `daffy slack add` after 30 min with no click |

Add a code only when a caller needs to tell the failure apart from the
others. Never renumber.

## Adding a command

1. Add the capability to `crates/core` with tests (for a socket op: a
   `control::Request` variant, served in `crates/agentd/src/channels/cli`).
2. Add a variant to `Command` in `crates/daffy/src/cli.rs`. Its doc comment is its help text.
3. Add a `name` arm, and an arm in `commands::execute` that returns `Output { data, human }`.
4. Add in-process tests to `crates/daffy/src/tests/`.

## daffy-tui

`daffy-tui` is a separate binary: the fleet dashboard in a terminal
(`spec/tui/tui.md`). It talks to fleetd's dashboard over HTTP, so it runs
on the operator's machine, not on a VM.

```bash
cargo install --path crates/tui
daffy-tui --url https://fleet.example:8000                    # the Fleet page; ? lists the keys
daffy-tui --url https://fleet.example:8000 /agents/pm/log     # any page by its path
daffy-tui --url https://fleet.example:8000 --print /alerts    # one page as text, for a pipe
```

Use `j`/`k` to select records (counts work), `h`/`l` to select actions
and `Enter` to open. `M` maximizes the inspector; `Esc` returns. Type a
label like `[ac]` directly as `ac`, or press `f` first to highlight hints.
Buttons still require `Enter`. `J`/`K` switch local buffers, including
Overview for forms and charts. `Space e` opens the explorer, `Space f`
finds destinations and `Space b` lists recent paths. The title strip maps
marked rows across the buffer; `n`/`N` jump between them. `/` previews a
search as you type, temporarily mapping hits instead. Pin a record with
`=`, move with `j`/`k` to compare fields, then `=` to unpin. `H`/`L` go
back/forward. `?` lists keys.

**Charts:** `C` expands the current page's plots to a full-width chart
buffer; `C` again returns to your record. Whole charts also fill spare
rows below the list or inspector, without displacing data.

**Quick feedback:** `F` opens a one-line prompt for the current agent or
one selected in Fleet. Check the recipient, then Enter sends to the
agent's dashboard inbox; Esc cancels. `Ctrl-u` clears the line.

**Neovim:** `V` opens the current source or follows a selected record's
link to its source. On Context this is the replica's full `state.md`;
in Files it is the displayed file at the selected line. Both are read-only.
On a procedure or Harness, `:wq` brings a JavaScript or TOML draft back
to the TUI. Use the normal Validate and Save controls to publish it.
`Space v` forces a read-only snapshot even for editable source. These
shortcuts run `nvim` from `PATH`; Enter on a text area still honors
`$VISUAL` / `$EDITOR`.

`DAFFY_DASHBOARD_URL` stands in for `--url`. Behind exe.dev's proxy the
dashboard needs a login: `--token-cmd <command>` (or
`DAFFY_TUI_TOKEN_CMD`) names a command that prints an exe.dev VM token,
and `daffy-tui` runs it again before the token expires. `--header 'Name:
value'` adds a header to every request.

Exit codes: 0, 1, 2 as above; 3 when `--print` gets a 404; 9
(`fleetd_down`) when the address does not answer. Errors are `✗ <code>:
<message>` and a hint on stderr.
