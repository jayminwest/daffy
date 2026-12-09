# fleetd/ux-snapshot

Status: **Accepted 2026-12-08 (the operator; seed daffy-1eb064).** Nothing here
is built. Nothing here changes `fleetd/auth.md`: port 8000 on the fleet
VM still refuses every agent VM on every dashboard path.

## Purpose

A UX agent on an agent VM (first: the UX lead on daffy-pm's VM) must
review the dashboard with data that looks like the live fleet: real agent
names, statuses, costs, alert counts, event mixes and text lengths. It may
not use the live dashboard (`fleetd/auth.md`: "An agent that could use the
dashboard could resume itself, or edit its own definition"). The fixture
fleets of `tests::dash_shots` and `tests::dash_stress` are too regular to
show the layouts that real data breaks.

So, once a night:

1. fleetd on the fleet VM writes a **snapshot**: a point-in-time copy of
   `fleet.db` and of each replica, **scrubbed**: secrets gone, every free
   text replaced with placeholder text of the same shape.
2. The operator's assistant copies the snapshot to the agent VM over
   ssh, as it does deploys and live checks today.
3. On the agent VM, the UX agent runs `fleetd --snapshot <dir>`: a
   read-only fleetd that serves only the dashboard, on loopback, with no
   workers, no outbound calls and no fleet actions.
4. `cargo xtask dash-shots --url` and `cargo xtask dash-audit --url` point
   at `http://127.0.0.1:<port>`.

The snapshot is a fixture made from live data, nothing more. It gives the
agent no power over the fleet: the agent can only read a scrubbed copy.

## Data

### What a snapshot holds

A directory `snapshots/<taken_at>/` (taken_at as `YYYYMMDDTHHMMSSZ`):

| file | from |
|---|---|
| `fleet.db` | `fleet.db`, scrubbed (below) |
| `replicas/<path>.db` | each replica, children's too (`agentd/replication.md`), scrubbed |
| `manifest.json` | `taken_at` (ms), fleetd's `BINARY`, the scrub rules version, the `fleet_schema` rows, per replica its `replicated_seq` and `PRAGMA user_version`, the sha256 and size of every file, and the in-memory supervision view at `taken_at` (VM state, unit probe and last contact per agent, `fleetd/supervision.md`), so statuses render as they were |

Every table keeps its schema, so the snapshot migrates and opens with the
same code as `fleet.db`. A **dropped** table keeps its schema and loses
its rows. Names below are those of the migrations in `crates/core` and
`crates/fleetd` at `d0f65bff`.

### Scrub rules

- **copy**: kept as is.
- **drop**: every row deleted.
- **text**: the column is replaced with placeholder text of the same
  shape (below).
- **json**: the column is JSON. Keys, numbers, booleans and nulls stay.
  A string stays only under a key of the closed **token** list (enum-like
  values: `kind`, `code`, `status`, `state`, `outcome`, `op`, `model`,
  `upstream`, `tool`, `backend`, `family`, `source`, `trigger`, `stream`,
  `end`, `agent`, `procedure`, `actor`, `access`), and only when it is at
  most 64 chars of `[A-Za-z0-9_.:/@-]`; every other string is **text**.
  The token list is per event kind in code (Functions, `classify`), not a
  global guess.
- **id**: a value that names a person or an outside account (exe.dev
  user id, email, Slack user/channel/team id, Slack app or client id) is
  replaced with a stable fake of the same form, the same within one
  snapshot: `user1@example.invalid`, `U0000000001`, `C0000000001`. Inside
  `actor` (`dashboard:<email>`) only the email part changes.
- **hash**: a hash or token prefix is replaced with a random value of the
  same format.
- **derived**: deleted and rebuilt from the scrubbed rows with the code
  that builds it (FTS indexes, projections). Never scrubbed in place: an
  FTS index keeps every token of the original text.

**Placeholder text of the same shape**: each run of letters or digits is
replaced, left to right, with the same number of chars from a fixed lorem
stream (letters for letters, digits for digits). Whitespace, line breaks,
punctuation, symbols and emoji stay. So the char count, the line count,
the word lengths and the break points stay, and wrapping, clamping
(`dashboard.clamp_lines`), `show all` and column widths are tested as
live. A non-ASCII letter becomes an ASCII one (a known gap: CJK widths).
A secret inside text (`xoxb-…`, a bearer token in a pasted log) is
letters, digits and `-`, so it is gone. Deterministic, so two nights of
the same row give the same text.

### fleet.db

| table | rule | why |
|---|---|---|
| `fleet_schema` | copy | migration state |
| `fleet_events` | `payload` json; `actor` id | alert texts, reasons, notes |
| `fleet_state` | copy | kill switch, fleet budget |
| `holds` | `reason` text | operator text |
| `commands` | `reason` text | operator text |
| `alert_cursor`, `alert_pushes`, `rejections` | copy | codes and times |
| `alert_deliveries` | `error` text | may echo an upstream body |
| `stops` | `reason` text | |
| `alert_acks` | `note` text; `by` id | |
| `agents` | copy | names and parents: the layout needs them |
| `definition_versions` | `text`: TOML keys, numbers, booleans and the token-like values (`model`, tool patterns, durations, sizes) stay, every other string is text; `sha256` recomputed; `comment` text | identity and prompts are private |
| `procedures` | `created_by`, `deleted_by` id | |
| `procedure_versions` | `text`: JS string literals, template literals and comments are text, code stays; `meta` copy; `sha256` recomputed; `comment` text; `saved_by` id | prompts in the source |
| `procedure_tokens` | `hash`, `prefix` hash; `created_by`, `revoked_by` id | a token's prefix is part of it |
| `proc_follow`, `schedule_state` | copy | |
| `procedure_caps` | copy; `set_by` id | |
| `runs` | `input`, `result` json; `error` text; `seed` zeros of the same size | arguments and outputs |
| `run_calls` | `args`, `result` json; `error` text; `args_hash` hash | |
| `run_passes` | copy | VM names, times |
| `run_logs` | `line` text | script output |
| `git_grants` | copy; `granted_by`, `revoked_by` id; `reason` text | |
| `tool_backends` | `url`: scheme and host stay, path and query become text; `error` text; `added_by`, `removed_by` id | a URL may carry a key |
| `tool_catalog` | copy | public tool descriptions |
| `tool_catalog_fts` | derived | |
| `tool_grants` | copy; `granted_by`, `revoked_by` id; `reason` text | |
| `gateway_calls` | `result` json; `args_hash` hash | tool outputs |
| `model_calls` | copy | ids, tokens, costs; no body is stored |
| `budget_waits` | copy | |
| `slack_config` | **drop** | `refresh_token` |
| `slack_apps` | `client_secret`, `signing_secret` hash; `app_id`, `client_id`, `bot_user_id`, `installed_by` id; `state` copy | secrets; the page shows install state |
| `inbound` | `item` json | Slack message text |
| `slack_seen` | copy | event ids, times |
| `slack_threads` | `channel` id; `thread_ts` copy | |
| `slack_links` | **drop** | `state` is a live OAuth state |
| `slack_installs` | `outcome` text | |

Not in `fleet.db`, never in a snapshot: the edge secret
(`/etc/daffy/edge-secret`), the GitHub App key (`fleetd/github-app.md`:
not in `/var/lib/fleetd`), `operators`, integration tokens (exe.dev holds
them).

### Replicas

| table | rule |
|---|---|
| `events` | `payload` json, per kind; `source` id where it names a person (`slack:@U…`) |
| `agent`, `restores`, `replica` | copy |
| `blobs` | `bytes`: valid UTF-8 is text, anything else zeros; `size` and `hash` stay, so references still resolve |
| `events_fts` | derived |
| every projection (`steps`, `state_versions`, `archive`, `background_jobs`, `files`, `projection_versions`, any later one) | derived: dropped and rebuilt from the scrubbed `events` (`core/log.md`, "Projection tables": a projection may be dropped and made again from the log at any time) |

Event payloads hold the inbox items, model replies, tool calls and
outputs, `state.md` versions and messages: all text.

A scrubbed log no longer matches its row hashes. The snapshot fleetd
never checks the chain (it never accepts a push); nothing else reads a
snapshot.

### Fail closed

A table, column, event kind or payload field that the rules do not name
is scrubbed as text (a string) or zeroed (a blob) and named in the
manifest's `unclassified` list. A test fails on any name in that list for
the code at hand (Tests 1), so a new migration cannot ship without a
rule.

## Functions

### Make (fleet VM)

`daffy fleet snapshot [--json]` on the fleet VM, as `exedev`: a new
control-socket op `snapshot` (`fleetd/supervision.md`, the socket's peer
check unchanged). fleetd does the work itself, because only `fleetd` may
read `fleet.db` and the replicas (`0600`):

1. Into `/var/lib/fleetd/snapshots/.tmp-<taken_at>/` (`fleetd`, `0700`):
   `VACUUM INTO` of `fleet.db`, then of each replica. Each is one read
   transaction: a consistent copy, with no WAL, and writers go on.
2. Scrub each copy in one transaction (`daffy_core::snapshot::scrub`),
   with `PRAGMA secure_delete = ON`, then rebuild the derived tables, then
   `VACUUM` so no freed page keeps old text.
3. **Canary scan**: read the raw bytes of every output file and refuse
   the snapshot (`snapshot_leak`, the tmp dir removed) if any holds a
   value fleetd knows is secret: the Slack refresh token, each client and
   signing secret, each live procedure token prefix, each operator id and
   email, the edge secrets fleetd loaded.
4. Write `manifest.json`, rename the tmp dir to `snapshots/<taken_at>/`
   (`fleetd:daffy-op`, dir `0750`, files `0640`: `exedev` reads it, as
   it reaches the socket today; `/var/lib/fleetd` is `0710`). Keep the
   newest two; remove older ones.
5. Answer `{path, taken_at, bytes, files}`; log `snapshot_taken` (path,
   bytes, the counts of rows per rule) in `fleet_events`.

The work runs on fleetd's blocking pool; it never holds the writer lock
longer than a `VACUUM INTO` read needs. One at a time: a second call while
one runs gets `snapshot_busy`.

### Move (operator's agent)

The operator's assistant runs one script nightly, at 21:30 America/Los_Angeles (before
daffy-pm's 22:00 nightly check), from `docs/runbooks/ux-snapshot.md`:

```sh
p=$(ssh <fleet>.exe.xyz daffy fleet snapshot --json | jq -r .path)
t=$(basename "$p")
ssh <fleet>.exe.xyz tar -C "$p" -cz . \
  | ssh <agent-vm>.exe.xyz sudo -u agent ux-snapshot-unpack "$t"
```

`ux-snapshot-unpack <taken_at>` is a few lines of shell in the runbook:
read a tar from stdin into `/home/agent/ux-snapshot/<taken_at>/`, point
the `current` symlink at it, keep the newest two.

Then it checks the sha256 of each file against the manifest on the agent
VM and reports a failure to the operator as any failed job of the operator's assistant.

Why this, the least new machinery:

- **Not a procedure.** A procedure runs on a throwaway VM with gateway
  tools only (`core/procedure.md`, `fleetd/procedures.md`); it has no path
  to `fleet.db`, and every result it got would be journaled in
  `run_calls`. It would need a new fleet tool that hands out fleet data,
  and a way to write onto another VM.
- **Not an agent API path** (`/v1/snapshot`): that is a new way for an
  agent VM to read fleet data, the thing `fleetd/auth.md` keeps closed.
- **Not git**: history keeps every night forever.
- **Not fleetd pushing through `daffy-exe-api`'s `ssh`**: it could
  (Decision 4 says no), but `/exec` carries a command, not a file of
  megabytes, and it would add a deploy-like write from fleetd to an agent
  VM.
- What is new: one socket op and CLI command, the scrub module in
  `daffy-core`, the `--snapshot` mode below, the xtask `--url` changes,
  one runbook. The operator's assistant already has ssh to both VMs as `exedev`.

### Serve (agent VM)

`fleetd --snapshot <dir> [--listen 127.0.0.1:8700] [--live-clock]`,
built from the agent's own checkout (`cargo run -p fleetd --`), as user
`agent`. No fleetd mode does this today (`crates/fleetd/src/lib.rs` has no
read-only or fixture flag), so `--snapshot` is new. With it:

- **Data**: copies `<dir>` into a fresh private temp dir (`0700`),
  removed on exit, so the bundle is never changed. Checks the sha256s of
  the manifest (`snapshot_corrupt`, exit 7). Migrates the copy if its
  schema is older than the binary (so a UX branch reads last night's
  snapshot), refuses one that is newer (exit 6, as `check_versions`),
  rebuilds stale projections, then opens every DB with
  `PRAGMA query_only = ON`. `Fleet::write` answers `snapshot_read_only`
  without opening a transaction.
- **Features**: no `recover`, no task of any feature (supervision watch,
  VM poll, alert push, proc runner and schedule, gateway refresh, GitHub
  App load, Slack), no op. Only the dashboard's routes and the live
  updates (`live/`: watches that never fire) are mounted. The supervision
  view is the manifest's, fixed.
- **Listeners**: one, `--listen`, which must be a loopback address
  (else exit 2, usage). No public port, no control socket, no lock in
  `/var/lib/fleetd`, no `operators` file, no edge secret.
- **Caller**: every request is the operator `snapshot` (id `snapshot`,
  empty email), with no login. A request with any `X-Exedev-*` header
  gets 403 `snapshot_local_only`: it came through exe.dev's proxy, not
  from this VM. `/v1/*` gets 404. Every `POST` gets 403
  `snapshot_read_only` before any handler: forms render, so their layout
  is reviewed, and do nothing.
- **Outbound**: none. No HTTP client is built; every URL flag is ignored.
  The Files page (`daffy files` through `daffy-exe-api`) shows its error
  box with code `snapshot` ("Files are not in a snapshot"), the same box a
  live outage shows.
- **Clock**: fixed at `taken_at`, so "3h ago", charts and windows read as
  they did that night. `--live-clock` uses the real clock.
- **Mark**: `<title>` starts with `snapshot <taken_at> · `. No banner,
  so no layout differs from the live dashboard.

### Review

- `cargo xtask dash-audit --url http://127.0.0.1:8700`: changed: with a
  loopback base (`127.0.0.1`, `localhost`) it signs no VM token; today
  `audit::Token` signs one for every `--url`.
- `cargo xtask dash-shots --url <base>`: new. The page side of each pair
  comes from `<base><path>` (the `path` of each `shots.json` entry)
  instead of the fixture test; the artboard side as today. Loopback only,
  no token.

## Invariants

1. A snapshot holds no value from `slack_config`, `slack_links` or a
   secret column, and no free text of the live fleet: the raw bytes of
   every file pass the canary scan.
2. Every table of every fleetd `Schema`, of the log `MIGRATIONS` and of
   every projection has a rule; the manifest's `unclassified` is empty.
3. A scrubbed text has the char count, the line breaks and the
   whitespace of its source.
4. `fleetd --snapshot` writes nothing to the bundle, makes no outbound
   connection, starts no task, and changes nothing on any VM.
5. `fleetd/auth.md` is unchanged; the fleet VM's port 8000 refuses agent
   VMs on dashboard paths as before.

## Failures

| case | outcome |
|---|---|
| canary found | `snapshot_leak`; no snapshot; alert `snapshot_leak` to the operator (the field's table and column, never the value) |
| disk low on the fleet VM | `snapshot_disk`, before step 1, when free space is under twice the size of `fleet.db` plus replicas |
| ssh or tar fails | The operator's assistant reports it; the agent VM keeps `current` (yesterday's) |
| snapshot newer than the UX binary | exit 6; the agent pulls main |
| snapshot older than 26 h | `fleetd --snapshot` serves it, and logs its age at start |

## Tests

1. **Classification** (unit, `daffy-core`): every table in every
   `Schema`'s migrations, in `log::MIGRATIONS` and of every projection is
   in the rules; every string field of every event kind (agent log and
   `fleet_events`) is token or text. A new name fails the test, naming it.
2. **Canary** (fleetd): the `dash_stress` fixture fleet, with a unique
   canary in every text column, every payload string, every blob, the
   Slack secrets and a procedure token. After `snapshot`, no canary is in
   the raw bytes of any file (free pages and FTS shadow tables included),
   and the canary scan of step 3 refuses a planted leak.
3. **Shape**: for each scrubbed cell, char count, line count and
   whitespace positions equal the source; JSON keys and token values
   equal the source.
4. **Render**: `fleetd --snapshot` over that snapshot answers 200 on
   every page of `dashboard-mocks/audit-pages.txt`, with no error box but
   the Files page's `snapshot` one.
5. **Read only**: every `POST` route gets 403 `snapshot_read_only`; a
   request with `X-Exedev-Userid` gets 403 `snapshot_local_only`;
   `--listen 0.0.0.0:8700` exits 2; after a full `dash-audit` run the
   bundle's sha256s are unchanged; with every URL flag pointed at a
   recording server, it gets no request in 60 s of fake time; no feature
   task is spawned.
6. **Migrate**: a snapshot made at the previous schema opens; one with an
   unknown migration exits 6.

## Done when

- Tests 1-6 pass in the verify gate.
- `daffy fleet snapshot` runs on the live fleet VM; its canary scan
  passes.
- The operator's assistant's nightly job has moved a snapshot to daffy-pm's VM three nights
  running; `/home/agent/ux-snapshot/current` is under 26 h old.
- On daffy-pm's VM, `fleetd --snapshot ~/ux-snapshot/current` serves the
  dashboard, and `cargo xtask dash-audit --url http://127.0.0.1:8700`
  and `cargo xtask dash-shots --url http://127.0.0.1:8700` both finish
  (exit 0 or 1, not 2).
- The operator reads one night's Overview, Inbox and an agent's Log on
  the snapshot and finds no real text.
- `docs/runbooks/ux-snapshot.md` holds the script, the retention and how
  to stop it.

## Config

### NixOS options

| option | default | meaning |
|---|---|---|
| `daffy.fleet.uxSnapshot.keep` | `2` | snapshots kept on the fleet VM |
| fleetd `--snapshot <dir>` | none | the read-only mode above |
| fleetd `--live-clock` | off | with `--snapshot`: real time, not `taken_at` |

## Decisions (operator, 2026-12-08)

The operator took the proposed defaults (2026-12-08) for 1-5
and 7. Question 6 had no proposed default, so its row is provisional.

1. **Replicas are in**, scrubbed. Agent pages, the Log, the Inbox and
   Context are most of the dashboard.
2. **Names are kept verbatim**: agent, child, procedure, tool, model and
   repo names. People and outside-account ids are replaced.
3. **Definition and procedure text is scrubbed** (identity and prompts).
4. **Transport is the operator's assistant's ssh pipe.** fleetd does not push snapshots
   itself through `daffy-exe-api`.
5. **No size cap.** If replicas grow large, a cap (for example the last
   30 days of events per replica) is a later change.
6. **Provisional: only daffy-pm's VM** gets a snapshot, until the operator
   decides. Adding another VM is a later
   change.
7. **The clock is fixed at `taken_at`**; `--live-clock` gives real time.

## Not in scope

- Any change to `fleetd/auth.md`, a read-only operator session, or an
  agent login to the live dashboard.
- Writing back: the snapshot fleetd is never a source for anything.
- Snapshots of agent VMs' own logs or files.
