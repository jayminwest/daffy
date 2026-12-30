# agentd/git

## Purpose

How an agent's tools reach a private git repo with no credential on the VM
(D1, D2). The tool user's git talks to a loopback relay. The relay sends
git's requests to the exe.dev `github` integration, and to nothing else.
And how a child gets its own worktree of the parent's clone (M7, A12).

## Data

### Path of a request

```
git (uid agent) ──http──▶ 127.0.0.1:<daffy.git.port>  daffy-git-relay (uid daffy)
daffy-git-relay ──https, Host = upstream──▶ https://github.int.exe.xyz/<owner>/<repo>.git/...
exe.dev edge ──GitHub App token──▶ github.com
```

- exe.dev resolves every `*.int.exe.xyz` host to `169.254.169.254:443`
  and routes a request by its HTTP `Host` header, not by TLS SNI. Checked
  live (2026-10-28): a request with SNI `github.int.exe.xyz` and `Host:
  fleetd.int.exe.xyz` reached fleetd. So no nftables rule (by IP, port or
  SNI) can let the tool user reach GitHub and not fleetd, `llm` or another integration.
  The `agentd/vm.md` rule stays: uid `agent` reaches no integration host.
- The relay runs as `daffy`, which the rule lets reach integrations. It
  makes its own request to `daffy.git.upstream` and sets `Host` itself.
  What the client sends as `Host` has no effect.
- The exe.dev `github` integration holds the credential (the exe.dev
  GitHub App, linked to the operator's GitHub account). It serves only the
  repos of the `github` integrations attached to the VM. A `--readonly`
  integration rejects a push.

### Integration

One `github` integration per agent and repo, attached to the agent's VM:

```
ssh exe.dev integrations add github --name github-<agent> \
  --repository <owner>/<repo> --attach vm:<agent>
```

- No `--act-as-user`: a push shows as `exe-dev-github-integration[bot]`,
  so an agent's push is never the operator's.
- `--readonly` for a repo that the agent may read and not push.
- A second repo is a second integration (`github-<agent>-<repo>`). The
  aggregate host `github.int.exe.xyz` serves all of them.
- `daffy-builds` (`github --readonly`, `tag:daffy-agent`) serves the same
  repo on the same host for `daffy-deploy`. When a read-only and a
  read-write integration both cover the repo, a push goes through as the
  read-write one (D11, checked live on `daffy-pm`).

### Relay

`daffy-git-relay.service` (agent role): `User=daffy`, `Group=daffy`,
`Restart=always`, `RestartSec=2s`, no capability, `NoNewPrivileges`.
`ExecStart=agentd git-relay --listen 127.0.0.1:<daffy.git.port> --upstream
<daffy.git.upstream>`. It does not depend on `agentd.service`: a restart
of agentd does not cut a clone.

The relay forwards a request only if its method and path are one of git's
smart HTTP requests:

| method | path |
|---|---|
| `GET` | `/<owner>/<repo>.git/info/refs?service=git-upload-pack` |
| `GET` | `/<owner>/<repo>.git/info/refs?service=git-receive-pack` |
| `POST` | `/<owner>/<repo>.git/git-upload-pack` |
| `POST` | `/<owner>/<repo>.git/git-receive-pack` |

`<owner>` and `<repo>` are `[A-Za-z0-9._-]+`, and neither starts with
`.` (so no segment is `.` or `..`). The `.git` suffix is required, so the API paths
(`/api/v3/...`, `/repos/...`) never match.

For a forwarded request the relay:

- sends the method, the path and the query to `<upstream><path>`, over
  HTTPS, with `Host` = the upstream host;
- copies these request headers only: `Content-Type`, `Content-Encoding`,
  `Accept`, `Git-Protocol`, `User-Agent`. It drops every other header,
  `Authorization`, `Cookie` and `Proxy-*` with it;
- streams the request body and the response body. It holds no whole body
  in memory;
- passes the upstream status and these response headers only:
  `Content-Type`, `Content-Encoding`, `Cache-Control`. It drops
  `WWW-Authenticate`, so git does not prompt for a password.

Bounds, so that uid `agent` cannot hold the relay or the upstream open
without end:

- at most 32 connections at once (`CONNECTIONS`); one more waits in the
  kernel's backlog until one closes;
- a connection, git's or the upstream's, that has waited 10 minutes with
  no byte either way (`IDLE`) is closed;
- a request body is at most 2 GiB, GitHub's push limit (`UPLOAD`): one
  larger, by its `Content-Length` or by what it sent, gets `413`, and the
  upstream request is cut. The response body has no cap: `IDLE` bounds a
  stalled one.

Each request writes one journal line when it ends:

```
git-relay <method> <owner>/<repo> <service> <status> <bytes up> <bytes down> <ms>
```

A refused request has its path in place of `<owner>/<repo>` and `-` in
place of `<service>`. A line whose response did not reach its end adds
`error: <error>`: the upstream's, or `git closed the connection`.

### Git config

`/etc/gitconfig` (root, from the NixOS module):

```
[url "http://127.0.0.1:<daffy.git.port>/"]
	insteadOf = https://github.int.exe.xyz/
[credential]
	helper =
```

So `git clone https://github.int.exe.xyz/<owner>/<repo>.git` goes through
the relay, and the remote URL in the clone stays the integration URL. A
`https://github.com/...` URL goes out directly through open egress: it
reaches public repos only.

`daffy-provision` sets the tool user's commit author in
`/home/agent/.gitconfig` (`agent:agent`, `0644`, written as `agent`):
`user.name = <agent>`, `user.email = <agent>@<daffy.git.emailDomain>`,
where `<agent>` is the VM's name (fleetd serves the definition by it).
The agent can change it. It is not a control.

A tool's `HOME` is agentd's, `daffy`'s `/var/lib/daffy`, which `agent`
cannot read. So `agentd.service` sets `GIT_CONFIG_GLOBAL=/home/agent/.gitconfig`,
and every tool's git (`bash` steps and background jobs, which get
agentd's environment) reads and writes that file as its global config.
Its `ignore` and `attributes` files are under `XDG_CONFIG_HOME`, which
is `/home/agent/.config` on every agent VM (`agentd/vm.md`).

### Children's worktrees

A child spawned with `worktree = true` (the default, `children.worktree`)
works in its own git worktree of the parent's `tools.workdir` (M7, A12,
`core/children.md`, "Tools"). agentd runs, as the tool user,

```
git -C <tools.workdir> worktree add <tools.workdir>/.daffy/worktrees/<id> -b <branch>
```

| child | `<id>` | `<branch>` |
|---|---|---|
| subsession | `sub-<step_id>` | `agent/<parent>/sub-<step_id>` |
| subagent | `<name>` | `agent/<parent>/<name>/main` |

- `<parent>` is the parent's path, so a subagent's own subsessions branch
  under `agent/<agent>/<name>/sub-<step_id>`. git cannot have a branch
  `agent/<agent>/<name>` beside those, hence `/main`.
- The branch starts at the HEAD of `tools.workdir`. The child's
  `tools.workdir` is the worktree. It shares the clone's remote, so it
  fetches and pushes through the relay as the clone does.
- `tools.workdir` must be a git work tree: else the spawn fails with
  `tools.workdir <path> is not a git repository. Pass worktree = false to
  share it.` On a VM it is a clone in `/home/agent` (`agentd/vm.md`).
- The repo's `.gitignore` has `/.daffy/` (daffy's does, `agents/pm.md`),
  else the worktrees show as untracked files in the clone.
- A spawn's rerun (Verify) finds the worktree in `git worktree list` and
  uses it as it is. A taken branch with no worktree fails the spawn with
  git's text: `git worktree add <at> -b <branch> failed: <stderr>`.
- A subsession's result item names its worktree (`worktree` in its
  meta), so the parent can merge the branch. agentd removes no worktree
  and no branch, when a child ends or after: the parent does, with git.
- agentd itself never enters `tools.workdir` (`agentd/vm.md`): every git
  command runs as the tool user (`ToolUser::command`).

### NixOS options

In `nix/modules/daffy.nix`, beside `agentd/vm.md`, "NixOS options".

| option | default | meaning |
|---|---|---|
| `daffy.git.enable` | `true` on the agent role | run the relay and write `/etc/gitconfig` |
| `daffy.git.port` | `7418` | loopback port of the relay |
| `daffy.git.upstream` | `https://github.int.exe.xyz` | the integration host: `https://<host>[:<port>]`, no path (the type refuses `http`; `agentd git-relay` takes it only for its in-process tests) |
| `daffy.git.emailDomain` | `agents.daffy.invalid` | domain of the commit author's email |

### Who controls what

| control | where |
|---|---|
| which repos an agent can read or push | the `github` integrations attached to its VM (exe.dev) |
| which branches an agent can push | GitHub rulesets on the repo (D4) |
| which GitHub API calls an agent can make | gateway grants (`fleetd/gateway.md`) |
| what the agent ran | the `bash` step that ran git, in the log |

## Functions

- `agentd git-relay --listen <addr> --upstream <url>`: the relay. A thin
  binary front end. The request filter, `relay::allowed(method, path,
  query) -> Option<Forward>` (the `Service` and `<owner>/<repo>`), is a
  pure function in the core.

## Invariants

1. The relay listens on a loopback address only.
2. The relay sends requests only to `daffy.git.upstream`, with the
   upstream's own `Host`. No client header chooses the host.
3. The relay forwards only the four git smart HTTP requests in "Relay".
   Every other request gets `403` and reaches no upstream.
4. uid `agent` still cannot connect to any integration host
   (`agentd/vm.md`, invariant 4).
5. No file on the VM holds a GitHub credential (`agentd/vm.md`,
   invariant 1).

## Failures

| Failure | Behavior |
|---|---|
| Request the relay does not forward | `403`, body: `daffy git relay: only git clone, fetch and push go through. For the GitHub API use codemode and the github tools (search_tools "github").` |
| Upstream unreachable or TLS error | `502`, body: `daffy git relay: <upstream> unreachable: <error>`. The journal line has the error. |
| Upstream `403` or `404` (no integration covers the repo, or a push to a read-only one) | Passed through. The journal line adds `hint: attach a github integration for <owner>/<repo>: ssh exe.dev integrations add github --name github-<agent> --repository <owner>/<repo> --attach vm:<agent>`. |
| Push refused by a GitHub ruleset | Passed through: git prints GitHub's `remote:` lines. |
| Relay not running | git: `Failed to connect to 127.0.0.1 port <port>`. systemd restarts it. |
| Client closes mid-stream | The relay drops the upstream request. GitHub applies a push only when the whole pack arrived. |

## Tests

NixOS VM tests (`nix/tests/git.nix`) use a fake upstream
(`nix/tests/fake_git.py`): an HTTPS server on the edge node's
`169.254.169.254:443`, with a test CA's cert for `github.int.exe.xyz`,
that runs `git http-backend` and records each request's `Host` and
headers. The default `daffy.git.upstream` reaches it, and the agent's
nftables rule applies to it as to exe.dev's.

- Given a `bash` step, when it runs `git clone`, `git fetch` and `git push
  origin HEAD:refs/heads/agent/test` against
  `https://github.int.exe.xyz/o/r.git`, then each succeeds, the fake
  has the pushed ref, its author is `daffy-provision`'s, and the clone's
  remote is still the integration URL.
- Given a request to the relay with `Host: fleetd.int.exe.xyz`, then the
  fake sees its own host in `Host`.
- Given a request with `Authorization: Basic ...`, then the fake sees no
  `Authorization` header.
- Given `GET /api/v3/user`, `GET /o/r/info/refs?service=git-upload-pack`
  (no `.git`) or `POST /o/r.git/git-upload-pack/../x`, then the relay
  answers `403`, and the fake gets no request.
- Given the relay, then it listens on `127.0.0.1` only, and systemd
  starts it again after a `SIGKILL`.
- Given an upstream `404` (a repo no integration covers), then git fails
  with "not found" and the journal line has the hint.
- Given uid `agent`, when it connects to `169.254.169.254:443`, then the
  connection is refused (as before).
- Given a 200 MB push, then the relay's memory stays under 64 MB.
- Unit: with the relay's bounds lowered, a connection over `CONNECTIONS` gets
  no answer until one closes; an idle connection is closed and gives its
  place back; a body over `UPLOAD`, by `Content-Length` or chunked, gets
  `413` and its journal line says so.
- Unit: with the relay's idle lowered, a push whose body takes longer than
  it in all, a frame every 50 ms, still reaches the upstream; an upstream
  silent for it gets `502` with no byte either way before its headers, and
  one that goes silent in its body has that body cut (daffy-e0659f).
- Given uid `agent`, when it connects to `[::ffff:169.254.169.254]`, then
  the connection is refused; the rule has `fe80::/10`.
- Unit: `relay::allowed` for each row of "Relay", and for paths with `..`,
  `%2e`, a missing `.git`, an extra segment and an unknown `service`.
- Given two subsessions spawned with `worktree = true`, then each has its
  own worktree on `agent/<parent>/sub-<step_id>`; a subagent's is on
  `agent/<parent>/<name>/main`. Outside a git repository the spawn fails
  with the fix. A worktree already there is used; a taken branch fails
  with git's text.
- **live** `git-ls-remote`: on `daffy-pm`, as uid `agent`, `git ls-remote
  https://github.int.exe.xyz/<owner>/<repo>.git` succeeds (`<owner>/<repo>`
  is `vm-live --github-repo`).
- **live** `git-push` (`--write`): as uid `agent`, push a branch
  `agent/daffy-pm/live-<run>`, then delete it; GitHub shows the bot as
  the pusher.
- **live** `git-main-refused` (`--write`): a push to `main` is refused by
  the ruleset (D4). It skips while no rule on `main` refuses a push.
- Each live test finds the relay's journal line for its request.

## Config

No definition fields: an agent must not be able to change where its git
goes. The relay is set by NixOS options ("Data", "NixOS options").

## Not in scope

- The `gh` CLI. The GitHub API goes through the gateway (D3).
- SSH git, and forges other than GitHub.
- A repo allowlist in the relay. The attached integrations are the list.
- Building and testing Rust on an agent VM (`agentd/vm.md`, invariant 6).
  CI runs the gates on an agent's branch.
