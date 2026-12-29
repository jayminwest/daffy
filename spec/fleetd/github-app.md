# fleetd/github-app

**PROPOSED** (2026-11-30, ROADMAP R6, `open.md` Q1 option (b)).
`decisions.md` I1 and I2 decide it and close Q1; `README.md` and this
line have not caught up, and the operator moves both.

## Purpose

The fleet has one GitHub identity, the App `daffy-fleet[bot]` (App ID
6003610, installed on `jayminwest/daffy`). fleetd holds the App's
private key, mints 1 h installation tokens, and uses them for the
gateway's `github` backend and for every agent's git fetch and push.

exe.dev's `github` integration acts only as exe.dev's own App
(`exe-dev-github-integration[bot]`) or as the user, and no exe.dev
integration signs App JWTs. So this breaks R1 and gateway invariant 6
("fleetd holds no tool credential") for one credential, as P11 does for
the Slack secrets. Decided: I1 (`decisions.md`).

## Data

### The key

- `/etc/daffy/github-app.pem`, `root:root`, `0600`: the App's private
  key (PEM, RSA). `fleetd.service` (`User=fleetd`, uid 902,
  `fleetd/supervision.md`) gets `LoadCredential=github-app.pem:/etc/daffy/github-app.pem`
  and reads the key at start. At rest it is root's, so a fleetd bug
  cannot overwrite or move it.
- Not in `/var/lib/fleetd`: the key is not in `fleet.db`, a replica, a
  copy of fleetd's data, a `fleet_events` row, a journal line, an
  alert, a Slack message, the repo, the Nix store or any agent VM.
- Install and rotation: one command on the operator's machine,
  `daffy github key install <file.pem>`. It checks the file is an RSA
  private key in PEM, streams it over ssh's stdin to
  `exedev@my-fleet.exe.xyz` (the short name does not resolve off the
  VM), writes `/etc/daffy/github-app.pem` (`root`, `0600`, no temp file on
  the VM), restarts fleetd and prints `daffy github status`. The fleet
  NixOS module creates `/etc/daffy` (`systemd.tmpfiles.rules`: `d
  /etc/daffy 0755 root root -`). Requirement (2026-12-01): no hand step on
  the VM beyond delivering the key once. Rotation: a second key in the
  App's settings, the same command, then delete the old key on GitHub.
- Before that command (the first key, 2026-12-01): `scp` to
  `exedev@my-fleet.exe.xyz`, `sudo install -d -o root -g root -m 0755
  /etc/daffy`, `sudo install -o root -g root -m 0600 ~/key.pem
  /etc/daffy/github-app.pem && shred -u ~/key.pem`.

### Tokens

Mint: a JWT (RS256, `iss` = the App ID, `iat` = now - 60 s, `exp` = now
+ 9 min; GitHub's cap is 10 min), then the installation id (`GET
/repos/<owner>/<repo>/installation`, once per owner), then `POST
/app/installations/<id>/access_tokens` with `{"repositories",
"permissions"}`: a token and its `expires_at` (+1 h). All in memory.

fleetd keeps tokens in memory, keyed by (repositories, permissions). A
token with less than `github.refresh_before` (10 min) left is not used:
the request mints a new one. Mints of one key are single-flight. A failed
mint is remembered for 30 s for its scope: requests in that time get its
error with no GitHub call and no `github_mint_failed` row. A restart drops
every token and every remembered failure.

| use | repositories | permissions |
|---|---|---|
| git, read | the one repo | `contents: read`, `metadata: read` |
| git, write | the one repo | `contents: write`, `metadata: read` |
| gateway `github` backend | the installation's | `github.gateway_permissions` ("Config") |

The gateway's token is for the App's one installation (Q-B). An App with
no installation, or with more than one, mints none: a `github-app`
backend's refresh and calls fail, with a `github_mint_failed` row and the
`github_app_down` alert naming the installations for the operator; the
text an agent gets names none of them. While the list is not exactly one
installation, it is fetched again at most once a minute, so the fix (the
extra installation removed, or the App installed) needs no restart.

The App has no `administration` and no `workflows` permission. No token
can change a ruleset, and no push can change `.github/workflows/`
(GitHub refuses it without `workflows`; **to check live**). Both fit M3.

### Tables

```sql
CREATE TABLE git_grants (               -- which repos an agent's git reaches
  agent       TEXT NOT NULL,            -- the VM's agent; children share it (A11)
  repo        TEXT NOT NULL,            -- <owner>/<repo>
  access      TEXT NOT NULL,            -- `read` | `write`
  granted_at  INTEGER NOT NULL,  granted_by  TEXT NOT NULL,
  revoked_at  INTEGER,  revoked_by  TEXT,  reason  TEXT,
  PRIMARY KEY (agent, repo)
);
```

`git_grants` replaces the exe.dev `github-<agent>` integrations (D1): a
repo grant is fleet state, like a tool grant (G5). New `fleet_events`
kinds, each with its actor:

| kind | payload |
|---|---|
| `git_granted` / `git_revoked` | agent, repo, access, reason |
| `github_token_minted` | use (`git`, `gateway`), repositories, permissions, `expires_at`; never the token |
| `github_mint_failed` | status, GitHub's message |
| `git_pushed` | agent, repo, `[{ref, old, new}]`, status |

### Token delivery: the options

A token must reach (1) the gateway's `github` MCP backend, today the
`http-proxy` integration `github-mcp` with a fixed PAT, and (2) the
agents' git, today the relay to `github.int.exe.xyz` (D1, D2, D11).

**Option A: fleetd rotates exe.dev integrations.** Every ~50 min fleetd
mints a token and adds new `http-proxy` integrations through
`daffy-exe-api`: `github-mcp-<n>` (bearer) and `git-<agent>-<n>` per
agent and repo (target `https://github.com`, a Basic `--header`), then
points the backend and each relay at them.
- Cmds: P9/P11 allow `ls`, `ssh`, `integrations add`. With no
  `integrations rm`, old ones pile up (24 a day per agent and repo): a
  wider token, a new P9 row. An in-place update and exe.dev's rate
  limits are unknown (**to check live**).
- Gap: none if the swap ends before expiry, but each relay must learn
  its new host: a new channel from fleetd to each VM. Failure: a failed
  mint or add keeps the old token, then every call gets 401 within 1 h.
- Audit: fleetd sees no git request. Each token is stored at exe.dev,
  sent in `/exec`'s body as in P11. D4: no change.

**Option B: fleetd proxies git and calls the MCP server itself.**
- MCP: the `github` backend gets `auth = github-app`. fleetd sends its
  MCP requests to `https://api.githubcopilot.com/mcp/` with
  `Authorization: Bearer <gateway token>`. No integration in between.
- Git: fleetd serves `/v1/git/<owner>/<repo>.git/...` on port 8000.
  Each relay's `daffy.git.upstream` is `https://fleetd.int.exe.xyz/v1/git`,
  reached through the `fleetd` peer integration (P5) as `daffy`, as it
  reaches `github.int.exe.xyz` today. fleetd knows the agent from
  `X-Exedev-Source-Vm`, checks `git_grants`, and forwards to
  `https://github.com/<owner>/<repo>.git/...` with `Authorization:
  Basic base64("x-access-token:<token>")`.
- Gap: none: each request takes a token with at least 10 min left
  (whether GitHub checks it only at a request's start: **to check
  live**). Failure: mint fails → git 503, MCP `backend_failed`, alert
  `github_app_down`; GitHub down → 502, as today; fleetd down → git
  stops too (new; models already need fleetd).
- Audit: each git request is a journal line on the fleet VM, each push
  a `git_pushed` row, each API call a `gateway_calls` row (G1), each
  mint a row. A revoke holds from the next request.
- D4: no change. The token has no bypass: GitHub refuses a push to
  `main` (`GH013`), and the refusal comes back through fleetd. Cost: git
  bytes cross the fleet VM; the relay's bounds hold in fleetd too.

**Option C: fleetd mints, the relay injects.** The relay (uid `daffy`)
gets a token for the VM's granted repos from `POST /v1/github/token`
through the peer integration, keeps it in memory, and sends git straight
to `https://github.com`. MCP as in B. Gap and failure as B, but a fleetd
outage stops git, and a revoke holds, only when the token expires (≤ 1
h). fleetd sees mints only. The token is in a `daffy` process's memory
on the agent VM (uid `agent` cannot read it), so `agentd/vm.md`
invariant 1 becomes "no file". D4: no change.

**Recommendation: B.** No exe.dev command that may not exist, no
credential off the fleet VM, no rotation channel to VMs, revokes hold
at once, and fleetd records who pushed which ref. Its cost, git through
fleetd, is small for this fleet's repos. C is the fallback if git load
on the fleet VM, or git's new need for fleetd, hurts.

### Path (option B)

```
git (uid agent) ──http──▶ 127.0.0.1:7418  daffy-git-relay (uid daffy)
relay ──https, peer integration `fleetd`──▶ fleetd :8000 /v1/git/<owner>/<repo>.git/...
fleetd ──https, Basic x-access-token──▶ https://github.com/<owner>/<repo>.git/...
fleetd ──https, Bearer──▶ https://api.githubcopilot.com/mcp/   (gateway backend `github`)
```

- fleetd's filter is the relay's (`relay::allowed`), with the same
  header rules, streaming and bounds. `git-upload-pack` needs `read` or
  `write`; `git-receive-pack` (`info/refs` and `POST`) needs `write`.
  For a push, fleetd reads the command pkt-lines before the pack
  (`<old> <new> <ref>`, at most 64 KB, within 30 s) for `git_pushed` and
  forwards the bytes unchanged. The relay's upstream gets a path
  (`agentd/git.md`: `https://<host>[:<port>][/<path>]`).
- A repo is stored lowercase. A grant checks only that the App is
  installed on the owner (`GET /app/installations`), and only while
  the key is loaded; GitHub's 401/403/404 at the first git request
  names the rest.
- Before the grant check and before any mint, fleetd gates the caller
  as the model proxy and the gateway do: a VM that is not in `agents`
  gets the `404 not_found` of every agent route, and the gateway's gate
  (`gateway::gate`) refuses with `403` while the fleet kill switch is on
  (`kill_switch`) or the operator holds the agent or an ancestor
  (`agent_stopped`). The body is `daffy: <code>: <message>`, the
  gateway's message with its `daffy fleet unkill` or `daffy fleet
  release` fix. A refused request reaches GitHub not at all and mints no
  token; after `unkill` or `release` the next request goes through.
- Refusals before GitHub: 403 (not git's, no grant, read-only, revoked;
  the body is one `text/plain` line git prints as `remote:`), 503 (no
  key, or the mint failed), 413 (a body over the relay's upload bound,
  or no flush within 64 KB of a push's ref updates), 408 (no ref
  updates within 30 s), 400 (ref updates that are not pkt-lines, a
  `push-cert`, or a body that ends first). Each agent has at most 32
  requests in flight (the relay's connection bound); one more waits, and
  every request takes its slot before the gate and the grant check, so
  one that waited while its grant was revoked is refused with no token
  and no forward.
- The `git_pushed` row is written when GitHub's answer ends, by actor
  `agent:<agent>`; its status is GitHub's HTTP status (502 when GitHub
  gave no answer, 413 when the body passed the bound on the way).
- Each request is one fleetd journal line: `git <agent> <method>
  <owner>/<repo> <service> <status> <bytes up> <bytes down> <ms>`, then
  ` error: ...` or a hint when there is one. A refused path has `-` for
  its service.

### Commit identity

`daffy-provision` writes `/home/agent/.gitconfig` as today: `user.name =
<agent>`, `user.email = <daffy.git.email>`. The new agent-role option
`daffy.git.email` (default null: `<agent>@<daffy.git.emailDomain>` as
today) is set by the flake to
`6003610+daffy-fleet[bot]@users.noreply.github.com`: GitHub shows the
bot on each commit, the name shows the agent. The trailer `Daffy-Agent:
<agent>` is a convention in the agent's identity, not a hook: a global
`core.hooksPath` does not run in a repo that sets its own (daffy sets
`scripts/hooks`). The agent can change author and trailer, so neither
is a control: `git_pushed` records who pushed what. Each PR body names
the agent.

### Commands

| Command | Does |
|---|---|
| `daffy git grants [<agent>]` | one line per row: `<agent>  <repo>  <read\|write>  granted <time> by <actor>` or `revoked ...` |
| `daffy git grant <agent> <owner>/<repo> [--readonly]` | grants; a repo not in the installation exits 5 with the install hint |
| `daffy git revoke <agent> <owner>/<repo> --reason <text>` | revokes |
| `daffy github status` | App id, key loaded, installation ids, cached tokens (use, repos, `expires_at`), last mint error |
| `daffy github key install <file.pem>` | installs or rotates the App key on the fleet VM over ssh, restarts fleetd, prints `daffy github status`; never prints the key |
| `daffy tools backend set <name> --auth github-app --url <url>` | switches a backend to fleetd's token; name, catalog and grants stay |

## Functions

- `jwt(app_id, key, now)`, `receive_pack_commands(prefix)` and
  `git_access(rows, agent, repo, service)`: pure. `mint(use, repos,
  perms)`: cached, single-flight. `git_proxy(caller_vm, request)`.

## Invariants

1. fleetd reads the key only from `$CREDENTIALS_DIRECTORY`. No byte of
   the key or of a token is in `fleet.db`, a replica, a log, an alert or
   an answer to an agent.
2. No GitHub credential reaches an agent VM.
3. Every token used has at least `github.refresh_before` left at the
   start of the request.
4. A git request reaches GitHub only while the kill switch is off and
   no hold stops its agent, and only for a repo with a live `git_grants`
   row of the caller VM's agent; a push only with `write`.
5. Every push that reaches GitHub has a `git_pushed` row.
6. The App is not on the bypass list of the `main` ruleset (D4).
7. A backend has `auth = integration` and a URL in
   `gateway.backend_hosts`, or `auth = github-app` and a URL in
   `github.mcp_hosts`. This replaces gateway invariant 6.

## Failures

| Failure | Behavior |
|---|---|
| Key missing or unreadable at start | fleetd starts. Git 503, `github` calls `backend_failed`. Alert `github_app_no_key`: `no GitHub App key at /etc/daffy/github-app.pem. Copy it there (root, 0600) and restart fleetd.` |
| Mint fails (401: wrong key or App id; 404: not installed; 5xx) | 503 / `backend_failed`, a `github_mint_failed` row per 30 s while it fails, alert `github_app_down` once per outage with GitHub's status and message. |
| JWT refused for clock skew | As above; the alert adds `check the fleet VM's clock`. |
| Repo not granted | 403: `daffy: <agent> has no git grant for <owner>/<repo>. On the fleet VM: daffy git grant <agent> <owner>/<repo>`. The relay's hint names the same command. |
| Push to `main` | GitHub's `GH013` passes through; git prints its `remote:` lines. |
| GitHub down | Git 502; MCP `backend_failed` or `unknown`, as today. |
| fleetd down | The relay gets 502; git fails until fleetd is back. |

## Tests

NixOS VM test (`nix/tests/github-app.nix`): a fake GitHub (HTTPS, test
CA) that checks JWTs with a test key, mints 3 min tokens, serves `git
http-backend` behind Basic auth, and a fake MCP server that checks the
bearer. The git part runs today (daffy-4aa945): one fleet node, the
fake (`nix/tests/fake_github.py`) on plain http at 127.0.0.1 as both
`apiUrl` and `gitUrl`, and git on the node sending
`X-Exedev-Source-Vm` itself, since the relay's path to fleetd waits on
daffy-1884e6. It covers clone, fetch and push, no grant, read-only
push, revoke, a failing mint (503, one alert) and the leak grep; the
`refresh_before` and MCP cases come with their seeds.

- Given the test key, then `jwt` verifies (RS256, `exp - iat` ≤ 10 min,
  `iss` the App id).
- Given a `write` grant on `o/r`, when the agent's git clones, fetches
  and pushes `agent/<agent>/x`, then each succeeds, the fake saw a
  token, and `git_pushed` has the ref with old and new.
- Given no grant, then a clone gets 403 with the hint and the fake gets
  nothing. With `read`, a push gets 403. After a revoke, the next
  request is refused.
- Given a `write` grant, when the kill switch is on, the agent is held,
  or the VM is not an agent (with a `git_grants` row), then a fetch and
  a push get 403 `kill_switch`, 403 `agent_stopped` or 404 `not_found`,
  the fake gets nothing and nothing is minted; after the release both
  go through.
- Given `refresh_before` = 2 min, then a request 1 min after a mint
  uses a new token. Ten requests at once make one mint. A mint that
  gets 500 gives git 503 and one alert; a good mint 30 s later ends it.
- Given a push whose ref updates never arrive, then fleetd answers
  `408` at the deadline and the agent's slot is free again; a push whose
  body arrives a few bytes at a time still records its refs. Given a
  request queued behind the agent's 32 in-flight requests, when its
  grant is revoked during the wait, then it is refused with 403 once a
  slot frees, and nothing is minted or forwarded for it.
- Given a `github-app` backend, then MCP calls reach the fake with the
  bearer, and G1 records as before. After the tests, no journal line,
  `fleet.db` row or alert holds the test key or a token (grep).
- Unit: `receive_pack_commands` on real prefixes, a cut prefix and one
  over 64 KB; `git_access` for each row state.

**live** (`vm-live`, on daffy-pm):

- `github-app-mint`: `daffy github status` shows a token for
  `--github-repo`. `git-ls-remote`, `git-push` (`--write`): as today,
  and the activity API shows `daffy-fleet[bot]` as the pusher.
- `git-main-refused` (`--write`): as today (`GH013`, `main` does not
  move); it now checks invariant 6 too. `github-api-main-refused`
  (new): a gateway `github.create_or_update_file` on `main` is refused
  by the ruleset (today's PAT is the operator's, which may bypass).
- `gateway-get-me` calls `github.get_file_contents` instead (`GET /user`
  is not open to an installation token). `gateway-write`: the issue's
  author is `daffy-fleet[bot]`.

## Migration

From `exe-dev-github-integration[bot]` and the operator's PAT, one step
at a time, each with a rollback:

1. Operator: App permissions as in "Config"; no `administration`, no
   `workflows`; no App on the `main` ruleset's bypass list.
2. Install the key, deploy fleetd, run `github-app-mint`, then
   `daffy git grant` for each `github-<agent>` integration.
3. Deploy agent VMs with the new `daffy.git.upstream` and
   `daffy.git.email` (whether a deploy reruns `daffy-provision` is **to
   check**); run the live git tests. Rollback: the previous generation.
4. `daffy tools backend set github --auth github-app --url
   https://api.githubcopilot.com/mcp/`; run the gateway live tests.
   Rollback: back to `https://github-mcp.int.exe.xyz/mcp/`.
5. After a week: remove the `github-<agent>` and `github-mcp`
   integrations and revoke the PAT. `daffy-builds` stays (P7).
   `agentd/git.md` and `agentd/vm.md` change with the code.

## Config

No definition field: an agent must not change where its git goes.
### NixOS options

Settings of the fleet role:

| option | default | meaning |
|---|---|---|
| `daffy.fleet.githubApp.appId` | null (off) | the App id; the flake sets `6003610` |
| `daffy.fleet.githubApp.keyFile` | `/etc/daffy/github-app.pem` | `LoadCredential` source |
| `daffy.fleet.githubApp.apiUrl` | `https://api.github.com` | tests set the fake |
| `daffy.fleet.githubApp.gitUrl` | `https://github.com` | tests set the fake |
| `daffy.fleet.githubApp.refreshBefore` | `10m` | `github.refresh_before` |
| `daffy.fleet.githubApp.gatewayPermissions` | `{contents=write; pull_requests=write; issues=write; checks=read; statuses=read; actions=read; metadata=read}` | `github.gateway_permissions` |
| `daffy.fleet.githubApp.mcpHosts` | `["api.githubcopilot.com"]` | `github.mcp_hosts` |

Agent role: `daffy.git.email` (default null, "Commit identity").

## Not in scope

- An App per agent or a gateway token per agent (Q-B); a fleetd rule on
  pushed refs (Q-C); SSH git, other forges, GitHub Enterprise.

## Decisions

Decided 2026-12-01: rows I1-I4 in `decisions.md`, section "R6: fleet
GitHub identity". They closed Q1.

## Open questions

The operator said on 2026-11-30 to take the defaults on the questions he
did not answer. Defaults below are marked **Default**. Q-A and Q-D were
checked live on 2026-12-01 (`fleetd github-app check`, exit 0).

- Q-A: does `api.githubcopilot.com/mcp/` take an installation token
  (`ghs_`)? **Answered live (2026-12-01): yes.** `initialize` with a
  minted token gives HTTP 200, so the gateway's `github` backend can use
  fleetd's token (daffy-7e9313); no `github-mcp-server` on the fleet VM.
- Q-B: a gateway token per agent, scoped to its `git_grants` repos?
  **Default:** no. One installation token for the gateway first; per-agent
  scoping is a later step if grants need it.
- Q-C: should fleetd refuse pushes outside `refs/heads/agent/<agent>/`?
  A second guard beside D4, but `git-main-refused` would test fleetd.
  **Default:** no. D4 (the `main` ruleset) stays the guard, and
  `git-main-refused` keeps testing GitHub.
- Q-D: a request that outlives its token (a long push), and GitHub's
  limits on mints. **Answered live (2026-12-01):** a git fetch in flight
  when its token is revoked runs to the end (5990341 bytes after the
  revoke); a new request with the revoked token gets 401 from git and the
  API. So a token must be valid when a request starts, not for its whole
  length: `github.refresh_before` (10 m) is enough. Five mints back to
  back all gave 201, and the installation's rate limit is 5000/h with
  5000 left after them (that is the API limit; no mint limit showed).
- Q-E: no `workflows` permission, so agents cannot change CI files by
  git. The operator confirms (M3). With bot PRs, the operator can also
  approve them (today's PRs are the operator's own).
  **Default:** no `workflows` permission.
