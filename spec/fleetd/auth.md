# fleetd/auth

## Purpose

Decides who can use fleetd's port 8000. An agent gets the agent API
(`/v1/…`) only. A person gets the dashboard only, and only with an exe.dev
login that the operator allowed. A request with no valid login gets no data.

For self-hosted deployments (three listeners `:8000`/`:8001`/`:8081`,
per-machine Ed25519 auth on `:8081`, and reverse-proxy identity with
`X-Daffy-Proxy-Secret` on `:8000`), see `fleetd/self-hosted.md`.

## Data

### Path of a request

```
browser ──https://<fleet>.exe.xyz:8000──▶ exe.dev proxy (login) ──▶ fleetd :8000
agentd  ──peer integration `fleetd`─────▶ exe.dev edge ──────────▶ fleetd :8000
```

- Port 8000 is private (`fleetd/supervision.md`). The exe.dev proxy sends
  a person with no exe.dev login to the exe.dev login page. fleetd never
  sees that request.
- The proxy sets `X-Exedev-Userid` and `X-Exedev-Email` from the login,
  or from an exe.dev bearer token for the VM. A token also sets
  `X-Exedev-Token-Ctx`. A request with no login gets a 307 to
  `/__exe.dev/login` and never reaches fleetd, also when it sends a
  forged `X-Exedev-Userid` or `X-Exedev-Source-Vm` (checked live
  2026-10-27). Whether the proxy replaces a forged `X-Exedev-Userid`
  from a logged-in user is not checked yet (**live**: `vm-live`
  auth-forged-user).
- The peer path sets `X-Exedev-Source-Vm` and also the VM owner's
  `X-Exedev-Userid` (`fleetd/model-proxy.md`, "Path").
- Port 8001 (public) serves only `POST /proc/<name>`, no dashboard path and
  no `/v1/…` path (`fleetd/chat.md`, "Port 8001 and the two releases").
- fleetd listens on `0.0.0.0:8000` (see "Loopback listener"; the edge
  arrives over loopback from `exe-init`), and the fleet VM's firewall opens
  port 8000. fleetd trusts the `X-Exedev-*` headers only because exe.dev
  networking lets nothing but the edge reach that port: an agent VM that
  asks the fleet VM's port 8000 directly, by its name or by a global
  address of the fleet VM that is not also its own (exe.dev gives every
  VM the same address, so that one is skipped), with a forged
  `X-Exedev-Source-Vm` or an operator's `X-Exedev-Userid`, gets no
  connection or no 2xx answer (**live**: `vm-live` fleet-port-direct).

### Caller identity on port 8000

This file owns it: "Caller" below is the one sort of every request on
port 8000, made before any route answers, `/v1/git` and `/v1/messages`
among them. `fleetd/model-proxy.md` check 1 and `fleetd/github-app.md`
only take its `Agent(name)`. fleetd itself verifies nothing about
`X-Exedev-Source-Vm`: it takes any one non-empty value that is a VM
name. It listens on `0.0.0.0:8000`, and the firewall opens 8000 to
every source (`nix/modules/daffy.nix`). So the name is only as good as
the path the request came by. With `/v1/git`, a forged name pushes as
the fleet's GitHub App within that agent's grants.

| path to :8000 | who can use it | `X-Exedev-Source-Vm` | known by |
|---|---|---|---|
| exe.dev edge, through the fleet VM's in-VM agent `exe-init` over loopback: the peer integration `fleetd` and the web proxy `https://<fleet>.exe.xyz:8000` | peer: uid `0` and `daffy` on a VM the integration is attached to; web: a browser, a VM token | peer: the edge replaces it with the source VM; web: the proxy removes it, no login gets a 307 | checked live 2026-10-26 and 2026-10-27 (`fleetd/model-proxy.md`, "Path"); every connection to :8000 from `exe-init` on `127.0.0.1`, 2026-12-01 (below); vm-live peer-header, inbound-peer-header, web-proxy-header, auth-login-redirect, auth-forged-user |
| tool user on an agent VM | uid `agent` | reaches no integration (nftables, `agentd/vm.md`, "Network"); the git relay passes only its request allowlist, no `X-Exedev-*` | NixOS VM tests; vm-live llm-direct-refused |
| direct TCP to the fleet VM's address or name | any host exe.dev routes there | nothing sets or removes it | no such path found live 2026-12-01 (below); not proven closed, hence the loopback listener and the edge secret |
| another local process on the fleet VM | any uid there | the client sets it | shares the edge's socket path, so peer address cannot tell it from the edge; the edge secret can |

Checked live 2026-12-01 at main `11af4db` (the operator's assistant):

- 11:42 PT, fleetd `11af4db00e4a`: `sudo ss -Htnp state established
  "( dport = :8000 )"` gave 20 sockets, all from `exe-init` (exe.dev's
  in-VM agent), and fleetd saw peer `127.0.0.1` for every one (six
  samples over 6 s). So the edge's requests, agents' long polls among
  them, reach fleetd over loopback. A peer address cannot tell the edge
  from any other local process.
- 10:58 PT: `vm-live` fleet-port-direct passed from both agent VMs and
  proved nothing. Every exe.dev VM has the same address,
  `10.42.0.42/16`, gateway `10.42.0.1` (seen on daffy-fleet,
  daffy-agent-1 and two unrelated VMs), so its global-address target
  dialed the agent VM itself. Seed daffy-d4f081 fixes the test.
- From two other VMs of the same owner, a forged request got no
  connection at `10.42.0.42` (the VM itself), no name resolution for
  bare `daffy-fleet`, and HTTP 400 at `my-fleet.exe.xyz:8000`.
- `my-fleet.exe.xyz` resolves to `161.210.92.188`, the shared edge,
  from the internet and from inside VMs. Plain http to it gets 400 (an
  HTTPS server); https with no credentials gets 401, realm `exe.dev`.
- So no address was found that reaches port 8000 except through the
  edge. Not proven: that the per-VM `10.42.0.0/16` networks are isolated
  from each other in every case.

What the exe.dev docs say (architecture.md, proxy.md,
integrations-vm-to-vm.md, integrations-http-proxy.md, `integrations
edit --help`):

- IPs are pooled; a TLS proxy routes by SNI and `Host`.
- `X-Exedev-Source-Vm`: "The platform sets (never appends) this header
  after stripping anything the source VM sent." The peer integration
  carries a short-lived signed attestation bound to the target VM in a
  reserved internal header; every other path strips the header.
- The edge's source addresses are not documented. Its traffic arrives
  over loopback from `exe-init`, so an nftables address allowlist is
  moot and is not proposed.
- An integration takes `--header` and `--bearer` alongside `--peer`;
  `integrations edit <name>` changes one in place. `--header` replaces
  all existing headers. Credential flags "accept - to read from stdin";
  the help lists bearer tokens among them, not `--header`.

#### Loopback listener (daffy-435929)

The edge reaches fleetd over loopback, so fleetd does not need
`0.0.0.0`. Option `daffy.fleet.listenAddress` (default `0.0.0.0` until
checked, then `127.0.0.1`) sets `--listen <addr>:8000` and
`--public-listen <addr>:8001`. Set to `127.0.0.1`, the firewall opens
neither port, and no direct-TCP path is left to rest an assumption on.

- **Check first**: a NixOS VM test that fleetd answers on
  `127.0.0.1:8000` and `:8001` and refuses on the VM's own address. Then
  a staged deploy (the operator's assistant): `listenAddress = "127.0.0.1"` and the firewall
  closed, then `vm-live` peer-header, web-proxy-header and public-port (8001)
  pass. That shows `exe-init`
  still reaches a loopback-only listener. A sample at 11:44 PT showed 3
  sockets on 8001, all from `exe-init` at `127.0.0.1`, as on 8000; the
  runbook repeats `ss -Htnp state established "( dport = :8001 )"` right
  before the deploy.
- **Rollback**: `listenAddress = "0.0.0.0"` and deploy.
- The edge secret stays. It covers the one unknown left: another local
  uid or exe.dev path that reaches loopback.

#### Edge secret (daffy-435929)

fleetd does not rest `Agent(name)` on exe.dev's network alone. The
`fleetd` peer integration adds `Authorization: Bearer <secret>`, which
only root on the fleet VM and exe.dev hold.

- **Where**: required on every request that carries
  `X-Exedev-Source-Vm`, on any path, from any peer address, loopback
  included. That is exactly the set sorted `Agent(name)`, the one
  identity that rests on the header. A `/v1/…` request without
  `X-Exedev-Source-Vm` is no agent and already gets nothing. The check
  runs in "Caller", before any route. No local tool on the fleet VM
  sends `X-Exedev-Source-Vm` today: in production code only the edge
  sets it; tests, the kill harness and the NixOS fake edge set it, and
  they run with `enforce = false` or send the secret. A local client
  that must act as an agent reads the secret as root.
- **Header**: `Authorization: Bearer <secret>`, because `--bearer -`
  reads stdin and `--header` puts the value in argv. The peer
  attestation travels in a reserved internal header, so
  `Authorization` is free on this integration. The rollout's step 3
  confirms that fleetd sees it. fleetd uses `Authorization` on port 8000
  for nothing else today. The edge **replaces** an `Authorization` that
  the VM sends through the integration with its own bearer: checked live
  2026-12-01 (runbook A3 step 2, from an agent VM with its own `Bearer`:
  200, `matched=current values=1`, no refused line).
- **Answer**: a missing secret, a wrong one, or more than one
  `Authorization` value gets 401 `edge secret missing or wrong: see
  docs/runbooks (daffy fleet edge-secret)`. The compare is constant-time
  against each accepted secret. The secret is never logged; a refusal
  is logged as `edge_secret_refused` with the claimed VM name and the
  peer address.
- **Secret**: `sudo daffy fleet edge-secret init` writes 32 random bytes
  (hex) to `/etc/daffy/edge-secret` (root, 0600) and prints only the
  file name. fleetd reads the file through systemd `LoadCredential`, as
  it reads the App key. `init` refuses (`conflict`) only if the file
  holds a secret; a blank file (as systemd-tmpfiles makes it) is no
  secret, and `init` replaces it. `sudo daffy
  fleet edge-secret show` writes the current secret to stdout and
  nothing else: no other command prints it.
- **Install at exe.dev** (the operator's assistant, without reading it): one command that
  takes `sudo daffy fleet edge-secret show` from the fleet VM, checks it
  is 64 lowercase hex digits and only then pipes it to `ssh exe.dev
  integrations edit fleetd --bearer -`; a failed `show` pipes nothing
  (`docs/runbooks/edge-secret.md`, A2). The `fleetd` integration injects no header today
  (`integrations list`, 2026-12-01 11:44 PT: target
  `https://<fleet>.exe.xyz:8000/`, `peer=<fleet>`, `tag:daffy-agent`),
  so a first edit loses nothing; the `lab` peer integration already
  carries `Authorization: Bearer`. The runbook records the headers
  before each edit. The secret is in no argv, no agent's context, no
  log and no chat.
- **Rotation**: `sudo daffy fleet edge-secret rotate` writes a new
  current secret, keeps the old one as previous and restarts fleetd;
  fleetd accepts both. Then the install runs again. Once fleetd has
  seen the agents send the new one and not the old one for 10 minutes,
  `sudo daffy fleet edge-secret retire` drops the previous one and
  restarts fleetd; before that it refuses. At most two secrets exist.
- **Not covered**: the dashboard and web-proxy paths
  (`X-Exedev-Userid`) stay on the exe.dev login. A local process can
  forge that header too, over the same loopback socket. That is
  unchanged by this design (seed daffy-8783e7).
- **P5**: no agent VM ever holds the secret; the edge adds it after the
  request leaves the VM. A per-agent secret on the VM would break P5
  and is not proposed.
- **Rollout**: (1) deploy fleetd with the check and
  `daffy.fleet.edgeSecret.enforce = false`: it logs
  `edge_secret_refused` but answers. (2) `init`, then the install pipe,
  so the secret is at exe.dev first. (3) `vm-live` edge-secret passes,
  and the log shows no refusal from an attached VM, which confirms the
  bearer arrives. (4) set `enforce = true` and deploy. Rollback:
  `enforce = false` and deploy; the bearer at exe.dev is harmless and
  can stay.
- **Tests**: unit: missing, wrong, duplicate and right secret; the
  previous one during a rotation, and refused after `retire`; a request
  over loopback with `X-Exedev-Source-Vm` and no secret gets 401 under
  enforce; a request without `X-Exedev-Source-Vm` is unaffected;
  `enforce = false` answers but logs; the secret is in no log line;
  `init` and `rotate` print no secret; `retire` refuses a fleetd that
  started before the current secret was made; a start removes the match
  records; past 256 journal keys an attached agent keeps its own and
  the rest say `vm=*`. `vm-live` edge-secret: from an
  agent VM, the `fleetd` integration gets 2xx; on the fleet VM, a
  request to `127.0.0.1:8000` with a forged `X-Exedev-Source-Vm` and no
  or a guessed bearer gets 401 (the case that a loopback exemption would
  have missed); an `Authorization` that the VM sends through the
  integration does not replace the edge's.
- **Implementation** (pinned by daffy-435929):
  - Files: `/etc/daffy/edge-secret` (current) and
    `/etc/daffy/edge-secret.previous` (during a rotation), each root's,
    0600, 64 lowercase hex digits and a newline. `fleetd.service` always
    loads both with `LoadCredential=edge-secret:…` and
    `edge-secret.previous:…`. `LoadCredential=` fails the start on a
    missing file, so systemd-tmpfiles makes both, empty, and `retire`
    empties the previous one instead of removing it. fleetd reads
    `$CREDENTIALS_DIRECTORY/edge-secret` and `edge-secret.previous` at
    start (flags `--edge-secret <file>` and `--edge-secret-previous
    <file>` override them); an empty, missing or unreadable file is no
    secret. Every `daffy fleet edge-secret` command reads a blank file
    as no secret too: `init` replaces it, `show` and `rotate` say
    `not_found`.
  - `daffy.fleet.edgeSecret.enforce` sets fleetd's
    `--edge-secret-enforce`.
  - No secret loaded: fleetd starts and writes one journal line `fleetd:
    no edge secret loaded …`. Under enforce it fails closed: every request
    with `X-Exedev-Source-Vm` gets the 401, the dashboard still answers.
    Without enforce nothing is checked and no request line is written.
  - More than one `Authorization` value: two headers, or one header
    with comma-joined values (`Bearer guess, Bearer <secret>`), each
    part counted in `values=<n>`. Both are `reason=duplicate`: fleetd
    cannot tell which value is the edge's (fail closed).
  - With enforce on, a request with both `X-Exedev-Source-Vm` and
    `X-Exedev-Userid` and no right secret gets the 401 JSON of the edge
    check, which runs first, not the 403 `agent_not_allowed` of
    "Answers"; with the right secret it gets that 403 as before.
  - Journal lines (fleetd's stderr), never a secret or an `Authorization`
    value: `edge_secret_refused vm=<name> peer=<addr:port>
    reason=<missing|wrong|duplicate|no_secret_loaded> values=<n>
    enforce=<bool>` for a refusal; `edge_secret_ok vm=<name>
    peer=<addr:port> matched=<current|previous> values=<n>
    enforce=<bool>` for a pass, without enforce for every pass, with
    enforce only for a pass of the previous secret, so a rotation shows
    who still sends it. A pass of the current secret under enforce
    writes no line. Lines are coalesced per (claimed VM, outcome): the
    first is written, then at most one a minute, ending `repeats=<n>`,
    the like lines not written since; past 256 keys, a new VM that is no
    attached agent (no row in `agents`) shares one key per outcome, and
    that key's lines say `vm=*`, so a flood of forged
    `X-Exedev-Source-Vm` cannot fill the journal. A claimed value that is
    no VM's name (`[a-z0-9-]+`) is no name: its line says `vm=-`, so only
    fleetd writes `vm=*` and a forged value forges no field. An attached
    agent always keeps its own key (fleetd reads the names from `agents`
    at most once a minute, off its async threads, and does not cache a
    failed read, so the next request asks again), so a flood cannot hide
    its first refused line; any `vm=*` line fails the runbook's check. A
    refusal writes no `fleet_events` row.
  - Match records: on each pass fleetd writes the unix time (seconds)
    to `edge-secret-matched-current` or `edge-secret-matched-previous`
    in its data directory (`/var/lib/fleetd`), at most once a minute
    each, through a temp file and a rename. No secret is in them.
    fleetd removes both at start, so a record is always of the secrets
    the running fleetd loaded, never of an older fleetd's.
  - The 401 body is `{error, code: "edge_secret", hint}`.
  - `rotate` refuses (`conflict`) while `edge-secret.previous` holds a
    secret, so at most two secrets exist. `rotate` and `retire` check
    first that `fleetd.service` is loaded and active (else they change
    nothing and say how to start it), fsync `/etc/daffy` after their
    renames, and after the restart check again that fleetd runs; a
    failed restart says what changed on disk and the next step.
  - `retire` refuses (`conflict`, exit 4) unless `fleetd.service`'s
    `ActiveEnterTimestamp` is at or after the current file's time (an
    older fleetd, say one left by a failed restart, holds the old secret
    as its current one), and fleetd's records show the
    current secret passed a request since the current file was written
    (by `rotate`) and the previous one passed none in the last 10
    minutes: else exe.dev may still send the previous one, and retiring
    it would refuse every agent. `retire --force` skips the check (for
    a fleet with no agent requests); the refusals' hints do not offer
    it. `retire` with no previous one
    restarts nothing.
  - `show` writes the secret with no newline, also with `--json`, and
    only when it is exactly 64 lowercase hex digits; else it prints
    nothing and fails (`invalid`, `not_found`), so the install pipe
    never sends another text. Runbook: `docs/runbooks/edge-secret.md`.
- daffy-1884e6 stays held until enforcement is live.

### Caller

fleetd sorts each request on port 8000 into one caller, in this order:

| caller | when | may use |
|---|---|---|
| `Run(run, pass)` | `X-Exedev-Source-Vm` is `<fleetVm>-r<run>-pass<pass>`, a run VM of this fleet (`fleetd/procedures.md`, "Run VMs"; `daffy.fleet.proc.fleetVm` set) | `/v1/proc/…`, `/v1/replica…`, `/v1/messages`, `/v1/tools/…` only |
| `Agent(name)` | `X-Exedev-Source-Vm` is set | `/v1/…` only |
| `Operator(user)` | no `X-Exedev-Source-Vm`, and `X-Exedev-Userid` is an operator (see "Operators"); `user.read_only` is `true` if listed with `ro` | dashboard paths only (`GET`/`HEAD` only when `read_only`) |
| `Stranger(user)` | no `X-Exedev-Source-Vm`, and `X-Exedev-Userid` is set but not in the list | nothing |
| `Anonymous` | neither header | nothing |

```rust
struct User {
    id: String,      // X-Exedev-Userid
    email: String,   // X-Exedev-Email; "" if not sent
    read_only: bool, // true when listed as "<id> ro"
}
```

`Run` is sorted before `Agent`: a run VM's name is never taken as an
agent's. Whether the run and pass are live is each route's check
(`fleetd/procedures.md`, "Model proxy and gateway"). `Agent` takes
precedence over the user header. An agent VM thus never
reaches the dashboard, even if its owner is an operator. An agent that
could use the dashboard could resume itself, or edit its own definition.

### Answers

| caller | path | answer |
|---|---|---|
| `Agent`, `Run` | dashboard path | 403 `agent_not_allowed`, JSON |
| `Run` | any other `/v1/…` path | 403 `run_not_allowed`, JSON |
| `Operator` | `/v1/…` | 401, as `fleetd/model-proxy.md` check 1 |
| `Operator` (`read_only`) | non-`GET`/`HEAD` on any dashboard path | 403 `read_only` page, see below |
| `Stranger`, `Anonymous` | `GET` or `HEAD` of `/static/…` | the file |
| `Stranger`, `Anonymous` | `GET` or `HEAD` of `/theme` | the theme cookie (`fleetd/dashboard.md`) |
| `Stranger` | any other | 403 page, see below |
| `Anonymous` | any other | 401 page, see below |

The 401 and 403 pages hold no fleet data: no agent name, no count, no
status. They have the same header as every page, with no menu and no
`live`, and look like artboard `Login` (`fleetd/dashboard.md`, "Look").
They link `/static/daffy.css`, so `/static/…` is open to every person:
its files are built into the binary and hold no fleet data. Their theme
link goes to `/theme`, so `/theme` is open to every person too: it sets
only the `theme` cookie, and goes back to `/`, so the page does not
repeat the path asked for. An agent VM still gets 403 on both.

- 401: `No exe.dev login. Open https://<fleet>.exe.xyz:8000/ in a
  browser that is logged in to exe.dev.`
- 403 (`not_operator`): `exe.dev user <id> (<email>) is not a daffy
  operator. To allow this user, add "<id>" to /var/lib/fleetd/operators
  on the fleet VM and restart fleetd.`
- 403 (`read_only`): `exe.dev user <id> (<email>) is a read-only daffy
  operator and cannot make changes.`

fleetd appends one `fleet_events` row `login_refused {user, code, path}` per
user and code per `supervision.alert_quiet` for `no_login` and `not_operator`
(not for `read_only`). A request cannot make `fleet.db` grow without bound.

### Operators

The operators are the exe.dev user ids of `/var/lib/fleetd/operators`
on the fleet VM and of `daffy.fleet.operators` (fleetd `--operators`),
both together. The file keeps real user ids out of git: the flake is in
the repo, the file only on the VM.

- Each line of the file (and each item of `daffy.fleet.operators` /
  `--operators`) is either `<id>` (full operator) or `<id> ro`
  (read-only operator), with ASCII whitespace trimmed and one or more
  spaces or tabs between `<id>` and `ro`. Blank lines and lines that
  start with `#` are skipped.
- Any other token or extra field (for example `<id> readonly` or extra
  words) fails fleetd's start (exit 2) with the offending entry and a
  hint, so a typo never silently grants write access or drops a line.
- If the same `<id>` appears more than once across `--operators` and
  `/var/lib/fleetd/operators` with conflicting roles (one plain, one
  `ro`), `ro` wins (fail-closed).
- fleetd reads the file at start. A change needs `systemctl restart fleetd`.
- No file means no ids from it. A file fleetd cannot read stops the
  start (exit 2) with its path and a hint.
- The operator writes it as root, mode `0644`, for example
  `echo <id> | sudo tee -a /var/lib/fleetd/operators` or
  `echo "<id> ro" | sudo tee -a /var/lib/fleetd/operators`.

### Writes

Every request that changes state is a `POST`. A `GET` changes no state.

- A read-only operator (`<id> ro`, `daffy-980b67`) may send `GET` and
  `HEAD` to every dashboard path (including SSE streams, `/theme` and
  `/static/…`) and may sign out (`POST /__exe.dev/logout` is answered
  by the exe.dev proxy before fleetd). Any method other than `GET` or
  `HEAD` on a dashboard path is refused by the auth layer with the
  plain 403 `read_only` page before any handler or the `Origin` check
  runs. The site bar marks the user `(read-only)` beside their
  name/email.
- A read-only operator's pages draw no action form and no write button
  (`daffy-ffed93`): no Control fieldset, kill switch, budget, bulk or Ack
  form or checkbox (the tables lose their select column), no send box, no
  backend, grant or revoke form, and no Save, Validate, Revert, Enable,
  Disable, Delete, Run, Cancel, Resume or Fork. A definition's and a
  procedure's source is shown in a textarea they cannot edit. Links, tabs,
  the menus, `GET` forms (a search, a filter) and copy controls stay, as
  does the site bar's sign out. The live patches carry none of these
  either. The 403 `read_only` page stays the second line of defence: a
  `POST` from a page rendered before the operator became read-only
  changes nothing.
- For a full operator, fleetd refuses a `POST` with 403 `cross_site` when:

1. `Origin` is missing, or differs from the origin of
   `daffy.fleet.dashboardUrl`, or
2. `Sec-Fetch-Site` is set and is not `same-origin`.

All `*.exe.xyz` hosts are one site to a browser. A page on another VM
could thus post a form with the operator's exe.dev cookie. The `Origin`
check stops that. fleetd needs no form token.

### Sessions

fleetd keeps no session, no password, no API key and no auth cookie. The
exe.dev login is the session. Its length is exe.dev's. "Sign out" is a
form that posts to `/__exe.dev/logout`. The exe.dev proxy answers it and
removes its cookie for the fleet's host. The only cookie that fleetd sets is `theme`
(`fleetd/dashboard.md`).

human-spec asks for an API key in a cookie. This spec uses the operator
list instead. The list gives the same protection against a VM share
(Web share, team access, a link), and fleetd has no secret to keep or
rotate.

### Response headers

Every dashboard answer has:

| header | value |
|---|---|
| `Cache-Control` | `no-store` |
| `Content-Security-Policy` | `default-src 'self'; frame-ancestors 'none'; form-action 'self'` |
| `X-Content-Type-Options` | `nosniff` |
| `Referrer-Policy` | `same-origin` |

### Actor

Each change from the dashboard records its actor as
`dashboard:<email>`, or `dashboard:<id>` if the email is empty. This value
goes in `fleet_events.actor` (`fleetd/supervision.md`) and, for a save,
in `definition_versions.saved_by` (`fleetd/definitions.md`). A revert's
version has `saved_by = revert`, from the dashboard as from the CLI; its
actor is only in the `definition_saved` row of `fleet_events`.

### NixOS options

Options of the fleet role (`fleetd/supervision.md`, "NixOS options"). No
definition field: an agent must not change who can control it.

| option | default | meaning |
|---|---|---|
| `daffy.fleet.operators` | `[]` | exe.dev user ids (`"<id>"` or `"<id> ro"`) that may use the dashboard, with those of `/var/lib/fleetd/operators` ("Operators"); keep real ids in the file, not in git |
| `daffy.fleet.dashboardUrl` | `https://<daffy.fleetVm>.exe.xyz:8000` | the dashboard's origin, for the `Origin` check |
| `daffy.fleet.listenAddress` | `0.0.0.0` (then `127.0.0.1` once "Loopback listener" is checked live) | the address of `--listen` (:8000) and `--public-listen` (:8001); at `127.0.0.1` the firewall opens neither port (daffy-435929) |
| `daffy.fleet.edgeSecret.enforce` | `false` | refuse a request with `X-Exedev-Source-Vm` and no right edge secret (401); `false` answers it and logs `edge_secret_refused` (daffy-435929, "Edge secret") |

## Functions

In `fleetd`, one module, `features/auth`.

- `caller(headers, operators, fleet_vm) -> Caller`: the table in "Caller";
  `fleet_vm` empty: no request is a run's. Pure.
- `allow(caller, path, method, headers, origin) -> Result<(), Refusal>`:
  the tables in "Answers" and "Writes". Pure.
- One axum layer that calls both before any handler. A handler gets an
  `Operator(user)` or an `Agent(name)`, never a raw header.

## Invariants

1. A request with no `X-Exedev-Userid` and no `X-Exedev-Source-Vm` gets
   no fleet data (M4 test 7).
2. A request with `X-Exedev-Source-Vm` never reaches a dashboard handler.
3. A request from a user not in `daffy.fleet.operators`, or with no
   login, never reaches a dashboard handler but the `/static/…` files
   and `/theme`.
4. A `GET` never changes `fleet.db`, a replica or an agent, except the
   `login_refused` row.
5. A `POST` without the dashboard's own `Origin` changes nothing.
6. A read-only operator's non-`GET`/`HEAD` request never reaches a
   dashboard handler and changes nothing.
7. fleetd stores no credential for a person.

## Failures

| Failure | Behavior |
|---|---|
| `daffy.fleet.operators` empty | Every person gets the 403 page with their own id. The page names the option. |
| Malformed operator entry (e.g. `<id> readonly`) | fleetd refuses to start (exit 2) with the offending entry and a hint. |
| The operator's exe.dev login expires | The exe.dev proxy sends the browser to the exe.dev login. An open SSE stream ends. The page shows `live: disconnected` until a reload. |
| The VM gets a link share | A person with the link but not in the list gets 403. |
| The exe.dev proxy stops setting `X-Exedev-Userid` | Every person gets 401. No data leaks. |
| An agent VM asks for a dashboard path | 403 `agent_not_allowed`. |

## Tests

- Given no `X-Exedev-Userid` and no `X-Exedev-Source-Vm`, when the client
  asks for `/`, `/agents/pm`, `/agents/pm/stream` or
  `/agents/pm/files?path=/home/agent`, then each answer is 401 and its
  body has no agent name (M4 test 7).
- Given no login, or a user id not among the operators, when the
  client asks for `/static/daffy.css`, then 200 with the stylesheet, and
  no `login_refused` row; for `/theme?set=light`, then 303 with the
  cookie, and no `login_refused` row. Given `X-Exedev-Source-Vm`, then
  403.
- Given a user id not among the operators, then every dashboard path
  answers 403, and the body names the user id and the file.
- Given `--operators "usr-a,usr-ro ro"` and an operators file with a
  comment, a blank line, `usr-b` and `usr-c ro`, then `usr-a` and
  `usr-b` are full operators and `usr-ro` and `usr-c` are read-only.
  Given an entry with an unknown role (`usr-x readonly`), then the start
  fails (exit 2). Given `usr-a` in one source and `usr-a ro` in the
  other, then `usr-a` is read-only. Given no file, then only `--operators`.
  Given a file fleetd cannot read, then the start fails.
- Given an operator's user id, then `/` answers 200 with the fleet table.
- Given a read-only operator (`usr-ro ro`), then `GET` on `/` and
  `/theme?set=light` answers 200 (303 for `/theme`), and the site bar
  marks the user `(read-only)` while keeping the sign-out form.
- Given a read-only operator, when a `POST` (for example `POST /fleet/kill`
  or `POST /agents/pm/pause`, with or without a valid `Origin`) or
  `DELETE` is sent, then fleetd answers with the 403 `read_only` HTML
  page (no fleet data), changes no state, and appends no `login_refused`
  row.
- Given a read-only operator, when it gets `/`, `/alerts`, `/agents/<a>`
  and its Harness, Trigger and Tools pages, `/tools` and a procedure's
  page, then each answers 200 with no action form, no checkbox and
  no write button (the site bar's sign out is the only post), and a
  definition's or a procedure's source is shown in a textarea with
  `readonly`; its links, tabs and `GET` forms stay. Given a full
  operator, then the same pages have their action forms. A read-only
  operator's stream (`/stream`, `/agents/<a>/stream`) patches no form and
  no Control fieldset.
- Given `X-Exedev-Source-Vm: pm` and an operator's user id, when the
  request asks for `/agents/pm`, then 403 `agent_not_allowed`.
- Given an operator, when a `POST /fleet/kill` has `Origin:
  https://other.exe.xyz`, then 403 `cross_site`, and the kill switch stays
  off.
- Given an operator, when a `POST` has no `Origin`, then 403 `cross_site`.
- Given 50 refused requests from one user within `alert_quiet`, then one
  `login_refused` row.
- Given a client with no login that sends `X-Exedev-Userid` of an
  operator, then the proxy answers 307 to `/__exe.dev/login` (checked
  live 2026-10-27).
- Given a request with a VM token of a user who is not an operator, and
  a forged `X-Exedev-Userid` of an operator, then fleetd sees the token's
  user and answers 403 (**live**: `vm-live` auth-forged-user).
- Given a browser with no exe.dev login, when it opens the dashboard URL,
  then it gets the exe.dev login page (**live**: `vm-live`
  auth-login-redirect).
- Given an agent VM, as uid `agent` or `daffy`, when it asks the fleet
  VM's port 8000 directly (`<fleet>.exe.xyz` and each global address of
  the fleet VM that the agent VM does not also have, plain HTTP) with a
  forged `X-Exedev-Source-Vm` of the other agent or an operator's
  `X-Exedev-Userid`, then the request does not connect or gets no 2xx
  answer (**live**: `vm-live` fleet-port-direct).

## Config

No definition fields. The options of the fleet VM are in "Data", "NixOS options".

## Not in scope

- Per-agent or per-action roles. An operator is either full or read-only
  across the whole dashboard.
- An API key or a token for scripts. Scripts use `daffy` on the fleet VM.
- Auth for `/v1/…`: `fleetd/model-proxy.md`, check 1.
