# Runbook: the edge secret and the loopback listener

For seed `daffy-435929` (`spec/fleetd/auth.md`, "Edge secret" and
"Loopback listener"). Two **separate** deploys, in this order:

- **Deploy A, the edge secret**: fleetd checks `Authorization: Bearer
  <secret>` on every request that carries `X-Exedev-Source-Vm`, and the
  `fleetd` peer integration at exe.dev adds that bearer. First with
  `daffy.fleet.edgeSecret.enforce = false` (fleetd logs and answers), then
  `true` (fleetd refuses with 401).
- **Deploy B, later, the loopback listener**: `daffy.fleet.listenAddress
  = "127.0.0.1"`, so fleetd listens on loopback only and the firewall
  opens neither 8000 nor 8001.

Never change both in one deploy: if agents lose fleetd, you must know
which change did it.

What fleetd logs (its journal, `journalctl -u fleetd -o cat`). No line
holds a secret or an `Authorization` value:

| line | when |
|---|---|
| `fleetd: no edge secret loaded (...)` | at start, when `/etc/daffy/edge-secret` is missing or empty |
| `fleetd: edge secret: the current and the previous one are accepted; ...` | at start, during a rotation |
| `edge_secret_refused vm=<name> peer=<addr:port> reason=<missing\|wrong\|duplicate\|no_secret_loaded> values=<n> enforce=<bool>` | a request with `X-Exedev-Source-Vm` and no right secret (with no secret loaded and enforce off: no line) |
| `edge_secret_ok vm=<name> peer=<addr:port> matched=<current\|previous> values=<n> enforce=<bool>` | a request that passes: with enforce off every one; with enforce on only `matched=previous` |

`values=<n>` is how many `Authorization` values fleetd got on that
request; a header with comma-joined values counts each part
(`reason=duplicate`). The edge's bearer alone is `values=1
matched=current`.

The lines are **coalesced** per claimed VM and outcome: the first is
written, then at most one a minute, which ends with `repeats=<n>`, the
like requests not logged since. So count by `vm=`, not by lines, and
wait a minute for a fresh line. A claimed name that is no VM's name
(`[a-z0-9-]+`) is journaled as `vm=-`: fleetd keeps none of its bytes,
so a forged value can forge neither a field nor the `vm=*` line below.

fleetd keeps at most 256 such keys a minute. Past them, a VM that is no
attached agent (not in fleetd's `agents`) shares one key per outcome,
and its lines say `vm=*`: so a flood of forged `X-Exedev-Source-Vm`
names stays a few lines. An attached agent always keeps its own key, so
its first line is never lost in the flood. A `vm=*` line means fleetd
got requests under many names that are no agent: during a check, it is
a **fail**: find their source before you go on.

fleetd also records, in `/var/lib/fleetd/edge-secret-matched-current`
and `edge-secret-matched-previous`, the unix time of the last request
each secret passed (at most once a minute). `retire` reads them. fleetd
removes both at start, so they are always of the secrets the running
fleetd loaded; `retire` also refuses while fleetd has been running since
before the current secret was made.

`/etc/daffy/edge-secret` and `edge-secret.previous` always exist
(systemd-tmpfiles makes them empty; empty is no secret): fleetd's
`LoadCredential=` fails its start on a missing one. **Never `rm`
them**; `retire` empties the previous one.

## Shell on the fleet VM

As in `docs/runbooks/github-app-deploy.md`: every command on the fleet
VM starts with `PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH`.
Below, `ssh fleet '...'` stands for:

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; ...'
```

Deploys work as in that runbook ("How a deploy works", "3. Deploy"):
`sudo daffy-deploy <sha12>` of a `main` commit whose CI passed. Note
`readlink /nix/var/nix/profiles/system` and `fleetd --version` before
each deploy: that is the rollback.

## Deploy A: the edge secret

### A1. Deploy fleetd with the check, enforce off

The flake keeps `daffy.fleet.edgeSecret.enforce = false` (the default).
Deploy the `main` commit that holds this change. Right after the deploy,
check that the secret files exist and that fleetd runs: with
`LoadCredential=`, a missing file stops fleetd's start, and every agent
loses fleetd.

```sh
ssh fleet 'ls -l /etc/daffy/edge-secret*'
```

Want: two files, `/etc/daffy/edge-secret` and
`/etc/daffy/edge-secret.previous`, each `-rw------- 1 root root`
(systemd-tmpfiles made them; size 0 before `init`). If one is missing,
run `sudo systemd-tmpfiles --create`, then `sudo systemctl restart
fleetd`; if that does not fix it, roll back.

```sh
ssh fleet 'systemctl is-active fleetd'
```

Want: `active`. Anything else (`failed`, `activating`): `journalctl -u
fleetd -n 50`; a `LoadCredential` error names the missing file (fix as
above), else roll back.

Then:

```sh
ssh fleet 'systemctl cat fleetd | grep LoadCredential; tr "\0" "\n" < /proc/$(systemctl show -p MainPID --value fleetd)/cmdline | grep -c -- --edge-secret-enforce; journalctl -u fleetd -o cat -n 50 | grep "edge secret"'
```

Want: the `LoadCredential=` lines (`systemctl show` prints them as
`[unprintable]` on this systemd) name `edge-secret:/etc/daffy/edge-secret` and
`edge-secret.previous:/etc/daffy/edge-secret.previous`; the count is
`0`; the line `fleetd: no edge secret loaded (...): no request is
checked`. Agents run as before.

### A2. Make the secret and install it at exe.dev

On the fleet VM, as root:

```sh
ssh fleet 'sudo daffy fleet edge-secret init'
```

It prints only `/etc/daffy/edge-secret`. A blank file (as tmpfiles
makes it) is no secret, and `init` replaces it. It refuses (exit 4,
`exists`) only if the file already holds a secret: then keep that
secret, and go on.

`init` itself restarts nothing (`crates/daffy/src/edge_secret.rs`,
`init`); fleetd loads the secret at the restart below. On 2026-12-01
(times on the fleet VM) the install returned `Updated integration` at
about 23:51:43 UTC and the restart came at 23:51:47, yet each agent VM
still logged one `edge_secret_refused reason=missing values=0` at
23:51:47-48, then only `ok`. So for a few seconds after the edit
returns, requests can reach fleetd without the new bearer: either
exe.dev applies an edit with a delay or the edge replays requests in
flight (not yet known which). With enforce off this is harmless. In a
rotation the previous secret covers the gap, so never retire within
the first minute (the 10-minute gate of `retire` already ensures it).

The operator's assistant, before the edit, records the integration as it is (today the
`fleetd` integration injects no header: target
`https://<fleet>.exe.xyz:8000/`, `peer=<fleet>`, `tag:daffy-agent`):

```sh
ssh exe.dev integrations list
```

Then installs the secret without reading it, with this **one command**
(the secret goes from root's file through ssh into a shell variable,
then to exe.dev's stdin; it is in no argv, no shell history, no chat).
It pipes only a secret of exactly 64 lowercase hex digits: if `show`
fails (no secret, not root, ssh down) or prints anything else, it stops
with an error that holds no secret and runs no `integrations edit`.
`show` itself also prints nothing and exits non-zero unless the file
holds such a secret.

```sh
bash -euo pipefail <<'INSTALL'
s=$(ssh -n exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; sudo daffy fleet edge-secret show')
[[ $s =~ ^[0-9a-f]{64}$ ]] || { echo "edge secret: show failed or gave no 64-hex secret; nothing installed" >&2; exit 1; }
printf %s "$s" | ssh exe.dev integrations edit fleetd --bearer -
echo "edge secret: installed"
INSTALL
ssh exe.dev integrations list
```

Want: `edge secret: installed`; the `fleetd` integration now shows a
bearer (exe.dev shows it masked), and its target, peer and tag are
unchanged.

What exe.dev does with `integrations edit <name> --bearer -`, as the operator's assistant
tested on a throwaway integration (2026-12-01, never on `fleetd`):

- Empty stdin: exit 1, `reading --bearer: stdin was empty`, the
  integration is unchanged. The 64-hex check above stays anyway.
- A value: exit 0, `Updated integration`; `integrations list` shows
  `header=Authorization:Bearer ***` (masked).
- `--bearer` **replaces every header** on the integration. `fleetd` has
  no other header today; if one is ever added, pass it again in the
  same edit, or it is lost.
- A trailing newline is accepted, and whether exe.dev trims it is not
  visible, so the command sends none (`printf %s`); fleetd trims the
  value it reads from its file.
- ssh exits with the remote exit code, so `bash -e` stops on a failed
  `show` and on a failed `integrations edit` alike.

Restart fleetd so it loads the secret:

```sh
ssh fleet 'sudo systemctl restart fleetd; sleep 3; journalctl -u fleetd -o cat -n 50 | grep "edge secret"'
```

Want: no `no edge secret loaded` line after the restart.

### A3. Check from fleetd's own log, enforce still off

1. **The edge's bearer arrives on agent requests.** Wait a minute for
   the agents' polls, then:

   ```sh
   ssh fleet 'journalctl -u fleetd -o cat --since -2min | grep -E "^edge_secret_(ok|refused)" | sort | uniq -c | sort -rn | head -n 20'
   ```

   Want: for each attached agent VM, an `edge_secret_ok vm=<agent>
   peer=127.0.0.1:<port> matched=current values=1 enforce=false` line
   (coalesced: about one a minute per VM, with `repeats=<n>`; the peer
   port differs per connection: count by vm), and **no**
   `edge_secret_refused vm=<agent>` line.

2. **A bearer the agent VM sends itself does not reach fleetd as the
   only value.** No `edge_secret_refused vm=daffy-agent-1` line in the
   last 2 minutes first (else wait: a like line within a minute is
   coalesced). Then from agent-1, as agentd's user, through the
   integration, with its own `Authorization`:

   ```sh
   ssh fleet 'journalctl -u fleetd -o cat --since -2min | grep -c "^edge_secret_refused vm=daffy-agent-1 "'
   ssh my-agent-1.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; sudo -n -u daffy curl -sS -o /dev/null -w "%{http_code}\n" -H "Authorization: Bearer daffy-runbook-guess" "https://fleetd.int.exe.xyz/v1/definition?after=0&wait=0"'
   ssh fleet 'journalctl -u fleetd -o cat --since -1min | grep "^edge_secret_refused vm=daffy-agent-1 " | tail -n 5'
   ssh fleet 'journalctl -u fleetd -o cat --since -2min | grep -c "^edge_secret_[a-z]* vm=\* "'
   ```

   Want `0` from the first and from the last. **Any `vm=*` line (the last
   count above 0) is a fail**, whatever the third shows: fleetd got
   requests under many names that are no agent (see "coalesced" above),
   so a refused line may be hidden; stop, find their source, and run
   this step again once it reads `0`. Else read what the third shows:

   | fleetd's line | means | next |
   |---|---|---|
   | none, and curl printed `200` (the request was a coalesced `edge_secret_ok ... matched=current values=1`) | the edge replaced the VM's header with its bearer | go on |
   | `edge_secret_refused ... reason=duplicate values=2` | **the edge appends**: fleetd got the VM's and the edge's, as two headers or comma-joined in one | see "If the edge appends" |
   | `edge_secret_refused ... reason=wrong values=1` | the VM's header won over the edge's bearer: the secret protects nothing | stop: do not enforce; keep enforce off and report to exe.dev |

   A comma-joined `Authorization: Bearer <vm's>, Bearer <edge's>` is
   `values=2 reason=duplicate`, never `wrong values=1`: fleetd counts
   each part.

3. `cargo xtask vm-live --only edge-secret` skips with "fleetd runs
   without --edge-secret-enforce": expected now. `--only peer-header`
   still passes.

#### If the edge appends

With two `Authorization` values fleetd refuses (`reason=duplicate`):
that is fail-closed, and right, since fleetd cannot tell which value is
the edge's. No agent sends `Authorization` to fleetd today (agentd does
not, and the git relay passes no `Authorization`), so the agents keep
working under enforce; only a client that adds its own would be refused.
Note it in `spec/fleetd/auth.md` ("Edge secret", "Header"), and before
enforcing, check that the lines of step 1 still show `values=1` for
every attached VM. If some agent request does show `values=2`, do not
enforce: find the sender of the second header first.

### A4. Enforce

Set `daffy.fleet.edgeSecret.enforce = true` in the flake (the fleet
role's site settings), merge, and deploy that commit. Then:

```sh
ssh fleet 'tr "\0" "\n" < /proc/$(systemctl show -p MainPID --value fleetd)/cmdline | grep -c -- --edge-secret-enforce; journalctl -u fleetd -o cat --since -5min | grep -c "^edge_secret_refused vm=daffy-agent"'
cargo xtask vm-live --only edge-secret,peer-header,inbound-peer-header,fleet-up
```

Want: `1`; `0` refusals of an agent; every test passes. `edge-secret`
shows 2xx from both agent VMs, also with their own bearer, and 401 for
a forged `X-Exedev-Source-Vm` on the fleet VM's `127.0.0.1:8000`.

**Rollback**: `daffy.fleet.edgeSecret.enforce = false` and deploy. The
bearer at exe.dev is harmless with enforce off and can stay.

### Rotation (any time later)

```sh
ssh fleet 'sudo daffy fleet edge-secret rotate'
```

It checks that fleetd runs (else it changes nothing), moves the current
secret to `/etc/daffy/edge-secret.previous`, writes a new one and
restarts fleetd, which accepts both. Then the operator's assistant runs `ssh exe.dev
integrations list` and the one install command of A2 again.

**The gate before retire is fleetd's own record**, not a reading of the
log: `retire` refuses (exit 4, `conflict`, no change) unless

- fleetd (`fleetd.service`'s `ActiveEnterTimestamp`) has run since
  `rotate` wrote the current secret: an older fleetd, say one left
  running by a failed restart, holds the old secret as its current one,
  so its records say nothing of the new one,
- the current secret has passed an agent request since `rotate` wrote
  it (`/var/lib/fleetd/edge-secret-matched-current`), and
- the previous one has passed none for 10 minutes
  (`edge-secret-matched-previous`).

So a failed install (the old bearer still at exe.dev) cannot be
retired into a 401 for every agent. To see who still sends the old one
(also under enforce, coalesced):

```sh
ssh fleet 'journalctl -u fleetd -o cat --since -15min | grep "^edge_secret_ok .* matched=previous" | tail -n 5'
```

Once that shows nothing for 10 minutes, retire:

```sh
ssh fleet 'sudo daffy fleet edge-secret retire'
```

Want: `emptied /etc/daffy/edge-secret.previous: ...`. If it refuses,
read its error: `fleetd.service has been active since ... before the
current secret was made` means fleetd did not restart onto the new
secret (`sudo systemctl restart fleetd`, check `systemctl is-active
fleetd`, wait a minute); `no record ... with the current secret` means exe.dev
does not send the new one (run the install of A2 again, wait a minute);
`the previous secret passed an agent request <n>s ago` means some
request still carries the old one. `retire --force` skips the gate:
only for a fleet with no agent requests at all, since with enforce on a
wrong retire refuses every agent (then: run the install of A2 again,
which sends the current secret, or set `enforce = false` and deploy).

`rotate` refuses while a previous secret exists: retire it first.

## Deploy B: the loopback listener (later, its own deploy)

Only after Deploy A is enforced and stable.

### B1. Right before the deploy: who connects to 8001

```sh
ssh fleet 'sudo ss -Htnp state established "( dport = :8001 )"; sudo ss -Htnp state established "( dport = :8000 )" | head -n 5'
```

Want: every socket from `exe-init` at `127.0.0.1` (11:44 PT on
2026-12-01: 3 sockets on 8001, all `exe-init`). A socket from any other
address means something reaches fleetd directly: stop and find it first.

### B2. Deploy

Set `daffy.fleet.listenAddress = "127.0.0.1"` in the flake, merge,
deploy. Then:

```sh
ssh fleet 'systemctl show fleetd -p ExecStart | grep -o -- "--[a-z-]*listen [0-9.:]*"; sudo nft list ruleset | grep -E "dport.*800[01]" || echo "no 8000/8001 rule"'
cargo xtask vm-live --only peer-header,web-proxy-header,public-port,edge-secret,fleet-port-direct
cargo xtask vm-live --write --only slack-mention
```

Want: `--listen 127.0.0.1:8000`, `--public-listen 127.0.0.1:8001`, `no
8000/8001 rule`; every test passes. `peer-header` shows `exe-init` still
reaches a loopback-only 8000, `web-proxy-header` the web proxy, and
`slack-mention` the Slack events path on 8001 (`fleetd/slack.md`). Open
the dashboard in a browser too.

**Rollback**: `daffy.fleet.listenAddress = "0.0.0.0"` and deploy.
