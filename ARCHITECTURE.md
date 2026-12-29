# Architecture

Read this before you change a contract. Update it in the same commit.

## Layers

```
crates/core    daffy-core: domain logic, typed errors. No terminal, process or front-end deps.
crates/agentd  agentd: the daemon that runs one agent. Owns the IO the core leaves out
               (real Clock, files, processes, startup). Thin main over its library.
crates/daffy   daffy: argv -> control socket requests -> output contract (docs/cli.md). No domain logic.
crates/fleetd  fleetd: the daemon on the fleet VM. Owns fleet.db's IO, the two HTTP ports,
               the control socket and the start sequence. One module per feature.
crates/kill-harness  the kill harness (test tool, not shipped): kills a test build of agentd
               at failpoints during a scripted run and checks the log after each restart.
crates/tui     daffy-tui: a native keyboard workspace over fleetd's dashboard components;
               no dependency on the core and no code for any one page (spec/tui/tui.md).
xtask          quality gates. Not shipped. `check-all --linux` runs them in xtask/linux.Dockerfile.
               Also `vm-live`: the live tests against exe.dev VMs, never a gate.
flake.nix, nix/  the VM (spec/agentd/vm.md): x86_64-linux build, NixOS roles, images, VM tests.
```

### The VM flake

`flake.nix` builds `agentd`, `daffy` and `fleetd` with the toolchain of `rust-toolchain.toml` (`nix/package.nix`,
crane: the dependencies are their own derivation, built from the Cargo
manifests and `Cargo.lock` only, so `commit` and code changes do not rebuild them),
the systems `nixosConfigurations.agent` and `.fleet`, and one OCI image
per role (`nix/image.nix`). The binaries use the one `[profile.release]` of the root
`Cargo.toml` (thin LTO, one codegen unit), so the VM tests run the binaries
that the images ship. `nix/modules/daffy.nix` is the one module (it imports
`nix/modules/children.nix`: the agent role's `daffy-child@` units for
subagents, the `daffy-sub-start@` / `daffy-sub-thaw@` root helpers of
subsession units, their `sub/` and `children/` paths and polkit rule): the
`daffy.*` options, users and paths, `agentd.service` (ambient caps, restart
policy, `--fleetd` from `daffy.fleetdUrl`, `XDG_CONFIG_HOME` in the tool
user's home), `fleetd.service` (each fleetd
setting flag from a `daffy.fleet.*` option, `fleetd/supervision.md`; ports
8000 and 8001 open in the firewall), the polkit rule and the `daffy-bg-start@` / `daffy-bg-thaw@` / `daffy-bg-clean@` helper units for background jobs, the nftables `output` rule,
the git relay of the agent role (`daffy.git.*`, `agentd/git.md`:
`daffy-git-relay.service` as `daffy` on `127.0.0.1:<port>`, `/etc/gitconfig`
through `programs.git.config` with the `insteadOf` and the empty credential
helper, and `GIT_CONFIG_GLOBAL` in `agentd.service`, since a tool's `HOME`
is `daffy`'s), and the role's `daffy-deploy` (`--reboot` waits up to
`daffy.deploy.subsessionWait` for running subsessions first) / `daffy-provision` (which
also writes the tool user's git author, as that user) / `daffy-restore` (`nix/scripts/`).
`nix/exe-dev.nix` holds only the exe.dev boot settings, so the NixOS VM
tests (`nix/tests/`, `nix flake check`) use the module unchanged. A test
drives agentd's real tools through a fake fleetd and scripted model
(`nix/tests/fake_fleet.py`: the operator's message names the tool call;
it serves the agent API of `agentd --fleetd`, replica restore included,
and `/fake/*` routes stand in for the operator's `daffy` on the fleet VM).
The fleet test (`nix/tests/fleet.nix`) runs the real `fleetd.service` and
an agent VM with the default `daffy.fleetdUrl` against it; an `edge` node
stands in for exe.dev's integration host (DNS, and nginx that sets
`X-Exedev-Source-Vm` by source address), with the scripted model of
`fake_fleet.py` as the `llm` integration and a recorder of pushes
(`fake_notify.py`) as `notify`, and a fake MCP server
(`fake_mcp.py`) as the `mcp` integration: `daffy tools backend add`
lists it as a tool backend, `daffy tools grant` grants two of its tools,
`search_tools` shows the agent's grants, and a codemode script's
calls reach it only when granted, while the script's child runs as the
tool user. It checks that every `daffy.fleet.*`
option reaches fleetd's `ExecStart` (`operators` as one comma-separated
`--operators`, left out when empty), and the dashboard's auth on port
8000: 401 with no user, 403 for a user not in `operators`, 200 for one
in it, 403 `agent_not_allowed` with `X-Exedev-Source-Vm`, and a post from
another origin refused `cross_site`.
The git test (`nix/tests/git.nix`) puts the `github` integration on the
edge's `169.254.169.254:443`: `fake_git.py`, `git http-backend` over https
with a test CA, recording each request's headers. A `bash` step clones,
pushes and fetches through the relay; the test checks the `Host` and the
dropped headers the fake sees, the `403`s that reach it not, the `404`
hint, that uid `agent` still cannot connect there, and the relay's peak
RSS (`VmHWM`) through a 200 MB push.
The children test (`nix/tests/children.nix`) has the fleet test's three
nodes (the edge's test CA and cert are `nix/tests/edge-tls.nix`): pm spawns
the subagent `lead` and subsessions, lead its own, all scripted by the
items they get; it checks the units' users and paths, the polkit rule,
items to each parent, the pause and hold cascade (frozen units, a paused
lead, fleetd's `agent_stopped` for each child's path) and A20.
The github-app test (`nix/tests/github-app.nix`) is one fleet node with
`daffy.fleet.githubApp` set and `fake_github.py` on 127.0.0.1:9100 as
GitHub (the App API, checking JWTs, and `git http-backend` behind the
tokens it minted): git on the node clones, fetches and pushes through
fleetd's `/v1/git`, and is refused with no grant, a read-only grant, a
revoke and a failing mint.
A new fleetd flag gets a `daffy.fleet.*` option in the same commit.
CI: `.github/workflows/ci.yml` is one workflow. On every pull request and
push to `main`, its jobs `check-all` and `vm-tests` start together; on
`main`, `vm-tests` then waits for `check-all` to pass and, in the same job
and store, so nothing is built twice, pushes the images and publishes
`build-<sha12>` (a failed `check-all` fails `vm-tests` there). A commit whose
`.github/workflows` differ from `main`'s head by then is skipped with a
warning (`GITHUB_TOKEN` cannot tag it; the newer commit publishes). One
run per ref (`concurrency`): on a pull request a newer push cancels the
older run; on `main` a started run is never cancelled, so its publish steps
never stop part-way (a partial `build-<sha12>` release, images with no
release), and a newer push waits, replaced while it waits by an even newer
one, so a superseded waiting `main` commit has no `build-<sha12>`
(`check:ci-parity` holds the `cancel-in-progress` expression); a push or
pull request that changes only `.seeds/` starts no run
(`paths-ignore`; no gate or VM test reads them). `vm-tests` restores a Nix store
cache (`cache-nix-action`, the GitHub Actions cache; no secret) keyed on
`flake.lock`, `rust-toolchain.toml`, the Cargo manifests, `Cargo.lock` and
`nix/package.nix`; only `main` saves it, with the dependencies rooted, so a
run rebuilds only the workspace crates and what depends on them. Cachix
is opt-in: the operator creates a cache on cachix.org, then sets the
repository variable `CACHIX_CACHE` to its name and the secret
`CACHIX_AUTH_TOKEN` to a token that can write it (Settings, "Secrets and
variables", Actions). With both set, `vm-tests` substitutes from it
(`cachix/cachix-action`, pinned by commit) instead of the GitHub Actions
cache, and pushes what it builds but the images; with either unset, or on a
fork's pull request, nothing changes. A self-hosted Attic cache is the
other opt-in: with the variables `ATTIC_CACHE`, `TS_CLIENT_ID` and
`TS_AUDIENCE` (a Tailscale workload identity federation credential for
this repository that can create `tag:ci` keys; no Tailscale secret) and
the secrets `ATTIC_ENDPOINT` (its URL on the tailnet; a secret so that
logs mask it, and the step masks its bare host too) and `ATTIC_TOKEN` (push and pull on that cache only) set, and Cachix not, `vm-tests` joins the tailnet
as an ephemeral `tag:ci` node, substitutes from it and pushes the build closures of the
flake checks; an unreachable server falls back to the GitHub Actions cache
with a warning. `check:ci-parity` holds only the `check-all` job to
`cargo xtask check-all`; the VM tests cannot run on macOS, so they are not
a gate.
What fails a VM test before a VM boots fails the gate `check:vm-script`
first (`xtask/src/vm.rs`): `nix flake check --no-build --all-systems`, then
`checks.<host>.vm-script` (`nix/tests/lint.nix`), the test driver's own
`ty check` and `ruff check --select F` of each test's script at the
`flake.lock` versions, on the gates' host, plus ruff on the Python helpers.
`lint.nix` copies the steps of nixpkgs `nixos/lib/testing/driver.nix` and
fails to evaluate when a `flake.lock` bump changes them. A new VM test goes
in `vmTests` in `flake.nix`, so both CI and the gate see it. check-all starts
`check:vm-script` before the first gate and runs it alongside the cargo gates
(`CONCURRENT` in `xtask/src/main.rs`; it never touches `target/`); its line
still prints in gate order, with its own run time. It runs in its own process
group (`xtask/src/ahead.rs`), so when `--bail` stops it, or check-all exits
or is interrupted, the whole group gets SIGTERM, then SIGKILL after 2s: nix
and its builds end with the gate.

Dependencies: `agentd -> core`, `daffy -> core`, `fleetd -> core`. No
binary crate depends on another; only `daffy`'s tests dev-depend on
`agentd`'s and `fleetd`'s libraries, to run against real control sockets. The end-to-end
tests (`crates/daffy/src/tests/e2e/`, one file per behaviour) run the real
loop and the real CLI with `Replay` fixtures from
`crates/daffy/fixtures/<scenario>/`; `DAFFY_RECORD=1` with
`OPENROUTER_API_KEY` records them again.

Shared test helpers live in `daffy_core::testing`, behind the core's
`test-support` feature, which only `[dev-dependencies]` turn on, so no
release build has it. A test that needs a port it frees and uses later (a
closed URL, a fake started late, a port kept across a restart) takes
`testing::unused_port()`, never a port from a bind to port 0: it is outside
the ephemeral ranges and locked per process under `<tmp>/daffy-test-ports/`,
so no other test binary gets it. Test worlds point every integration URL at
such a port or at a fake; none reaches `*.int.exe.xyz`.

The kill harness (`spec/milestones.md`, "Test setup"; gate `check:kill`,
`cargo xtask kill`) builds `agentd` and `daffy` with the `failpoints`
feature into `target/failpoints`; a release build has no failpoints.
`core::failpoint` has twelve: `before_commit` and `after_commit` around the
`COMMIT` in `Store::transaction`, `before_effect` and `after_effect` around
each tool effect (`Runner::effects`) and each model call, `before_plugin`
and `after_plugin` around each JS plug-in run (a JS hook in
`hooks::Hooks::run_gate`; the scripted definition has a JS `pre_step`
hook on every step and a JS `post_step` hook on `bash`, so kills land
between a plug-in and the commit of its verdict), and `before_call`
(its `gateway_call_started` committed) and `after_call` (fleetd answered,
before `gateway_call_completed`) around each `codemode` gateway call. The
harness arms the last two only in a run with a fleetd, where gateway calls
go out. The four of a procedure runner (`failpoint::RUNNER`, in
`agentd proc`): `before_report`, `after_report` (the decision committed,
before the effect), `before_done` and `after_done` (the call `Done`,
before the script gets the answer). After the agent's kills the harness
kills procedure runs (`crates/kill-harness/src/proc/`, `--proc-kills`,
20 by default): `agentd proc` and `agentd proc-call` of the test build
against a fake fleetd on the real `fleet::procedures::runner`, gateway
record and replica core; each pass arms one failpoint in the runner or in
its first agent call (`DAFFY_CALL_FAILPOINT`); a killed pass is lost
(its calls' process groups killed, as its VM's death would) and the next
resumes on a new root. After each stop no `Done` entry changed, no
`execute` reached the backend twice in one epoch or before its entry was
`Started`, and no `Done` agent call has a second log; each run ends with
the result of the first, unkilled one.
`DAFFY_FAILPOINT=<name>:<n>` makes agentd `SIGKILL` itself at the `n`th hit;
`DAFFY_EFFECTS_LOG` gets the `step_id` of each `Surface` effect started and
each `Verify` effect done; `DAFFY_SCRIPT` replaces the model with
`provider::Script`, whose step order survives restarts. Before the harness
resumes an agent that a poisoned model step paused, it moves that step's
lines out of the step order (to `script.json.poisoned`), so the next model
step gets its response and the script stays in step. The harness picks
failpoints from a seeded RNG, drives the scripted run with `daffy`, and
after each stop opens the DB as agentd does (`startup::open_checked`) and
asserts the invariants of `core/log.md`, `core/step.md` and
`core/compaction.md` (one compaction open at most; each completed one has
the archive items of its final message and a new head at a cut), that no
effect line repeats, and that `build(head)` (`compaction::fork_request` for
a fork step) hashes to the in-flight model step's `request_hash`. The
script crosses `compaction.compact_at` once, so kills land in a fork.
Every second run has replication on (`agentd/replication.md`, "Tests"):
agentd gets `--fleetd` of a fake fleetd in the harness (`fleet.rs`: the
replica routes on `core::replica::Replica`, the gateway's call route,
503 for every other route), which outlives each kill. After each stop the
checker asserts that the
replica is a gapless prefix of the log with the agent's row hash, that
`replicated_seq` never decreases and that its projections equal a
rebuild; a run ends only after the replica caught up. The script has two
`codemode` steps (3 and 4 calls: in sequence, `Promise.all`, a
`ToolError`). The fake gateway (`gateway.rs`) runs fleetd's core:
`fleet::gateway::logged` on the replica as each call arrives (codemode
invariant 1) and `claim`/`finish` on its own `fleet.db`, with a fake
backend whose answers depend on the args alone. The checker
(`check/codemode.rs`) asserts codemode invariants 2-5 (5 not for a
poisoned step: `recover()` does not close its calls), that each logged
result is the gateway's answer, that each script that ended `Ok` printed
what a run with no kill prints (`script::SCRIPTS`), that one in a fork
ended `Revoked` with no call (`core/compaction.md`, "Fork tools"), and that no key and no
`(step, tool, args)` reached the backend twice. The script spawns a
subagent and two subsessions (a fork and a fresh one) and ends the
subagent (`core/children.md`). A `failpoints` agentd given `DAFFY_UNITS`
starts each child's unit as a process of its own binary that outlives
agentd (`agentd::processes`, in place of systemd; its stdin is a lock
file, held while the unit runs), on a script of its own.
`DAFFY_SUB_FAILPOINT` arms the first subsession it starts, and
`DAFFY_CHILD_FAILPOINT` (a list) its starts of the subagent in turn. A
subagent unit that a `SIGKILL` ended starts again at once unless a stop
ended it, as `daffy-child@` has `Restart=always`. Each run loses its first
subsession to a failpoint that every subsession reaches, and kills the
subagent's agentd at a commit of its startup, then at any point of its
next life (`rng.rs`); after that one life in two arms each. The gate
fails if no run lost a subsession or killed the subagent. The
fleetd routes the replicas of children by `x-daffy-agent`. After each
stop the checker (`check/children.rs`) asserts children invariants 1, 3,
4, 5, 6 and 8, that only a subsession whose own process was killed is
`lost`, with the item its log gives; a run ends only after every
subsession has its item. Whenever the subagent's unit is stopped, and
after the run's end stops it, a checker of its own asserts on its log
the invariants the agent's log gets (`check::Checker::subagent`); those
of a clean stop only when its last life ended with one. Each run first
kills an `agentd init` and then an `agentd subsession` of the new agent
at a commit, in turn (`subsession.rs`), and checks that each left no
`agent.db` or a whole one (`check/init.rs`). It depends on `agentd`'s
library, and no crate depends on it.

`cargo xtask vm-live` (`xtask/src/live/`) runs the tests the specs mark
**live** against real exe.dev VMs (P8): `daffy-fleet`, `daffy-agent-1`,
`daffy-agent-2` and `daffy-pm`, or the VMs `--fleet`, `--agent-1`,
`--agent-2`, `--pm` or `DAFFY_LIVE_*` name (exe.dev VM names are global: `fleet` is taken). It is
not a gate: check-all and CI never run it, because it needs live VMs. It
reaches them only over `ssh <vm>.exe.xyz` as the operator, plus `curl`
and `gh` from the operator's machine for the public URL and the release;
it never reads a stored token (`auth-forged-user` signs a 5-minute VM
token with the operator's ssh key and uses it only in that one command). exe.dev runs a remote command in busybox `sh`
without NixOS's `PATH`, so `remote::Ssh` puts `/run/wrappers/bin` and
`/run/current-system/sw/bin` first in every VM command. Each test is one function with a stable name
(`--list`, `--only <name,...>`), text output or `--json`, exit 1 on a
failure. Tiers: read-only by default; `--write` adds the tests that post
(notify, model calls, Slack, where the operator posts the message the
test prints); `--destructive` adds the kill switch (always turned off
again), a restore of agent-2, a pause and hold of daffy-pm with a child
(`child-cascade`) and `--deploy <sha12>` with a reboot. Every
VM a selected test needs must answer ssh first, else the run stops with
the hint. A check sees only `remote::Shell`; the parsers (`parse.rs`)
and every check's logic are tested offline against a scripted shell.
The dashboard's tests are in `dashboard.rs`: `auth-login-redirect` and
`auth-forged-user` go through the exe.dev proxy to port 8000 from the
operator's machine; `dashboard-files`, `dashboard-live-event` (`--write`:
pauses and resumes agent-1, with both SSE streams captured in the
background on the fleet VM) and `dashboard-stop` (`--destructive`, in
`destructive.rs`: Kill agent and Start agent of agent-2, started again
after a failure) ask `127.0.0.1:8000` on the fleet VM as the first id of
fleetd's own `--operators` (from `/proc/<pid>/cmdline`), else of
`/var/lib/fleetd/operators`, and skip when there is none. `fleet-port-direct`
(`direct.rs`) asks the fleet VM's port 8000 from each agent VM, as uid
`agent` and `daffy`, at `<fleet>.exe.xyz` and each global address of the
fleet VM (`ip -o addr`) that is not also the agent VM's own (exe.dev gives
every VM the same address, and that target would be the agent), with a
forged `X-Exedev-Source-Vm` and, when fleetd has an operator, that
operator's `X-Exedev-Userid`; a 2xx answer fails it. The gateway's tests are
in `gateway.rs`: `gateway-refresh` and
`gateway-idle` (an http-proxy request held idle just under fleetd's
`--gateway-call-timeout`; skipped without `--slow-url`), and with
`--write` `gateway-get-me` and `gateway-write` (a GitHub issue in the
repo `--github-repo` names, closed again; skipped without it), which go
through a model step of agent-1. `gateway-get-me` first reads agent-1's
prefix (the `compaction_completed` of its head) and fails before the
model step, with the hint `daffy compact`, when its tools lack
`search_tools` or `codemode`: a deploy's new tools reach an agent only
at its next compaction. The PM agent's tests (`agents/pm.md`)
are in `pm.rs` (`pm-up`: fleetd's definition against `agents/pm.toml` at
the commit agentd runs, read with `git show` from the operator's
checkout; `pm-assign`), `nightly.rs` (`pm-nightly`) and `quiz.rs`
(`--write`: `pm-quiz-plant`, `pm-quiz`, with the 20 facts in
`facts.rs`). They read daffy-pm's log; preflight does not ask for
daffy-pm, and they skip while it does not answer ssh. The quiz keeps no
state of its own: the facts planted, and so the day, are the `cli` items
in the log. The git relay's tests (`agentd/git.md`) are in `git.rs`:
as uid `agent` on daffy-pm, `git-ls-remote` of the `--github-repo` repo,
and with `--write` `git-push` (a commit pushed to
`agent/<pm>/live-<run>` and deleted again, the delete run before any
check; GitHub's activity API, read with `gh`, must show a bot as the
pusher) and `git-main-refused` (skipped until `gh` shows a rule on
`main` that refuses a push; a push GitHub accepts is put back with
`--force-with-lease` and fails). Each finds the relay's journal line for
its request. The children's tests (`core/children.md`, M7) are in
`children.rs` and `cascade.rs`, on daffy-pm as the parent, and skip
unless fleetd's definition of it enables `spawn_subsession`. Each asks
daffy-pm with `daffy send` for one subsession with `worktree` false and
reads the child from the parent's log, `daffy fleet children` and the
dashboard, never from the child's answer. With `--write`,
`child-fork-cache` (a forked child's first model step reads the cache,
from its log page; `daffy fleet status <pm>/sub-<id>` gives exactly
the cache reads of its log, and the roll-up of `model_calls` holds them
beyond the parent's own) and `child-trace` (a fresh child: the children
page lists every child with its status, and its page its steps); with
`--destructive`, `child-cascade` (a fresh child whose `bash` step counts
in a file in `/home/agent`: an operator pause and a fleetd hold of
daffy-pm freeze its unit and stop the count, the hold refuses its model
calls 403 `agent_stopped`, and resume and release thaw it). A test
always undoes its pause or hold, stops a child that has no result item
and removes a worktree the parent made anyway. The primitive pages' tests
(M9, `fleetd/dashboard.md`, "Tests") are in `primitives.rs` and only
read: `dashboard-primitives` asks daffy-pm's Overview and five pages and
checks its seq, running version, model and pending items against
`daffy fleet status`, `daffy def show --version` and daffy-pm's own
`daffy status`, read while the replica's lag is 0 and the agent's last
seq is fleetd's `agent_seq`; `child-primitives` takes the first child
`daffy fleet children` lists (none: a skip; `child-trace` leaves one)
and checks its seven pages: no form that writes, no link to daffy-pm's
`state.md` or definition outside the `Read only` lines, and its status,
steps and model as `daffy fleet status <pm>/<c>`, its Log ending at the
seq its Harness says its replica holds. A fact that moves while a test
reads makes it read again, up to `--wait`. A new live test is a
function in `read.rs`, `write.rs`, `destructive.rs`, `dashboard.rs`,
`gateway.rs`, `git.rs`, `pm.rs`, `nightly.rs`, `quiz.rs`, `children.rs`,
`cascade.rs`, `primitives.rs`, `procs.rs` or `procs_resume.rs` and a row in `TESTS` (`registry.rs`).
The procedure tests (`proc-*`, M10) save a throwaway procedure from
`xtask/src/live/procs/*.js` under a name of their own (the run's nonce),
run it on a real run VM, and cancel its runs and delete it after, a
failure too; `proc-url` posts to the trigger URL from the operator's
machine (Q9), `proc-resume` stops `daffy-proc.service` on the run VM over
ssh (`--destructive`). `crates/core/tests/procedures.rs` parses and
compiles those files and the project's own `procedures/*.js` with
`procedure::parse` and `check_script`, so a broken procedure fails
`cargo test`, not a save on the fleet.

`cargo xtask dash-shots` (`xtask/src/shots.rs`; `fleetd/dashboard.md`,
"Look") is not a gate either: it needs a local Chrome. It runs the fleetd
test `tests::dash_shots` with `DASH_SHOTS_OUT`, so the fixture fleet's
pages that `spec/fleetd/dashboard-mocks/shots.json` names land as HTML
files, then has headless Chrome screenshot each page and its artboard (from
disk, through `support.js`) at the artboard's size, and the two side by
side, into `target/dash-shots/`. Chrome runs as `dash-audit` runs it,
driven over its debugging protocol (`xtask/src/audit/cdp.rs`), and each
PNG comes back over that socket: one `CHROME` wrapper contract serves
both tools. The test runs in every gate run too, so
the fixture and the shot list cannot rot. A new dashboard page is a row
in `shots.json`'s `shots`, beside its artboard if it has one. A page a
spec names before it is built is a row of `planned` (its artboard, and
`replaces` when it takes the place of a shot); neither the test nor
`dash-shots` reads `planned`, and the seed that builds the page moves
its row into `shots` and drops the row `replaces` names. A milestone's
pages are done when `planned` holds none of them (M9 left it empty).

`cargo xtask dash-audit` (`xtask/src/audit/`; `fleetd/dashboard-design.md`,
"Invariants") is not a gate either (decision L5). The fleetd test
`tests::dash_stress` builds the stress fixture fleet (the live extremes:
long tool descriptions, a 9 KB identity, 166 versions, a 10 KB event, an
18 KB blob, 300 inbox items, 60 children; with `dash_stress_log` pm's
log: 14 files in view and, the newest item, a procedure's notice with a
6 KB JSON result; with `dash_stress_charts` the
chart history: 39 days in a range of 44 with one day 100 times the median, 30 agents of
which most have no step, ten inbox source families, alerts of 14 codes)
and, with `DASH_AUDIT_OUT`,
writes each page of `dashboard-mocks/audit-pages.txt` in both themes and
a `manifest.json`. One headless Chrome, driven over its debugging protocol
(`cdp.rs`, a minimal WebSocket client; scripts off), loads each page at
390, 700, 850, 1024, 1150, 1280 and 1440 px (the breakpoints are judged on that window width,
not the layout's, which a scroll bar narrows); `measure.js` only measures and `rules.rs`
(invariants 1 to 7), `charts.rs` (11 to 15: charts and the page
frame, nothing on a page with none) and `craft.rs` (17 to 24: marks
drawn and stacked to their shares, framed cards and plot wells, chart
tables in their figure, whole x labels and one-line phone tabs,
key-value values beside their labels, the computed gaps of the rhythm,
a heatmap's columns equal, the plots of a chart row's line level)
hold every threshold, so a rule is a unit test; `craft-good.html` and
`craft-bad.html` are markup written to 17 to 24 and the breaches of
each, measured in Chrome by an ignored test (`cargo test -p xtask --
--ignored craft`). `--open` measures each page a second time with every
`<details>` open and keeps the findings that pass adds, marked
`opened`. On each child page of the list (the child sub-1001's Overview,
primitives and Log) `child.rs` runs `vm-live`'s read-only check
(`live::child_faults`: no form that writes, no link to the parent's
`state.md` or definition outside its `Read only` lines) over the page's
HTML, one line a fault, so that check also runs offline. `--url <base>` measures a
running fleet instead. The test runs in every gate run, so the fixture
cannot rot; a page whose layout the design system covers is a line of
`audit-pages.txt`.

A dashboard page's layout follows `spec/fleetd/dashboard-design.md`: its
components, and one content kind per value that sets how the value wraps.
The `ui` module (`crates/fleetd/src/features/dashboard/ui/`) builds
them; the layout audit `cargo xtask dash-audit` came with daffy-78449c.
The gate `check:dash-ui` (`xtask/src/dashui/`, daffy-a34cf4) holds the
source to the spec's invariants 8 to 10 and 16: `rust.rs` reads the string
literals of fleetd's production code with `check:size`'s scanner
(`size/sloc.rs`, which records each literal and the comments and test
blocks), `css.rs` the rules of `daffy.css`, `spec.rs` the "Class
vocabulary" table. A page's markup literals and `Html::trusted(` calls are
counted per file, and the classes off the spec, the `ui` classes with no
rule, the dead rules, the rules keyed by a page id, the spacing off the
tokens and the wrapping set outside a component's rule are listed by key,
in `budgets/dash-ui-budgets.json`; a finding the budget does not hold
fails with its file, line and the component to use, and an entry with
nothing left passes and is reported for `cargo xtask dash-ui --tighten`.
No `ui` builder takes markup as a string (daffy-cf6a6d): a form's or a
bar's body, a cell, a `Line`'s inner markup and a tile's action are
`Html`, which a page gets only from the builders (its form controls from
`ui::control`) or from `Html::text`, so a page has no way to put markup
of its own in. The gate holds it (daffy-c8bb45, `dashui/inlets.rs`): a
page literal that writes any element counts as markup, an `Html(` or
`Html::trusted(` outside `ui/` counts (`Html::trusted` is private to
`ui`), and a `pub` `ui` function returning `Html` or `Self` with a
string parameter named for markup or put in its markup unescaped fails
outright. The frame's `render` takes the page's `<main>` as the string
`page.rs` assembles from builders' output; it returns the document, not
a component. An indent of monospace text is the `--indent` token, not a literal `ch`
length. A `style` attribute fails
outright. The same file holds the page
frame, the rules for a page's text (every word carries value; a value is
shown once) and the charts: a chart is a `ui` builder too, with no script
and no `style` attribute (daffy-2a82b6). Which chart is on which page,
and its source, is in `spec/fleetd/dashboard.md`, "Charts".

### Local and CI parity

One command, one environment. CI's `check-all` job (`ci.yml`, and `release.yml`'s) runs `cargo xtask check-all`; the pre-push
hook runs `cargo xtask check-all --linux`, and skips it when every pushed
commit touches only `.seeds/` files. The gates check the
checkout, so it refuses a gated push when a pushed ref is not `HEAD` or the
checkout has changes not in `HEAD` (tracker files aside). Commits are not gated.
`xtask/src/pins.rs` owns the environment: the runner (`ubuntu-24.04`), the
versions of `cargo-machete`, `cargo-deny`, `cargo-llvm-cov` and
`cargo-nextest`, and Nix
(check:vm-script; the linters it runs come from `flake.lock`); the toolchain
is `rust-toolchain.toml`. The gates fail when an installed tool is not its
pin. `check:ci-parity` fails when a `uses:` in any workflow is not a full
40-hex commit SHA with a `# <version>` comment (local `./` actions and
`docker://` excepted), when `ci.yml` or `release.yml` (which runs the gates
before it tags) has no `check-all` job, when such a
job runs any other step, or when its `runs-on`, toolchain version
(the comment after the `dtolnay/rust-toolchain` SHA), components, `tool:` list or Nix `install_url:` differ from the pins (the
workflows' other jobs are not held), when a `ci.yml` step that publishes
(it names `gh release`, `ghcr.io` or `NIX_SIGNING_KEY`) is outside
`vm-tests`, comes before its `Wait for check-all` step or has an `if:` with
`always()`, `cancelled()` or `failure()`, when `Wait for check-all` may
continue on error, when a `cancel-in-progress:` would cancel a started `main` run, when
`xtask/linux.Dockerfile` is not `FROM` the runner's release by digest, and
when a hook does not run its command. `check-all --linux` (`xtask/src/linux.rs`)
is check-all on a Linux host; elsewhere it builds the image (tag = hash of
the Dockerfile and pins) and runs check-all in it as uid 1001, as CI does,
with the checkout read-only, `target/`, the cargo registry and the Nix
store in docker volumes, and a worktree's git directory mounted read-only.
Before each run it removes (`xtask/src/linux/prune.rs`) a `daffy-check:<tag>`
image that is not this checkout's tag, that no container uses and that was
built more than 3 days ago (another clone's pins can need a recent one; an old
one is only rebuilt), and the cache volumes no checkout can use again: a
`daffy-check-target-<fnv(path)>` volume whose labelled checkout
(`daffy.checkout`) does not exist or, unlabelled, whose hash is no path in
`git worktree list`; a `daffy-check-nix[-cache]-<tag>` volume of a removed
image. It never removes a volume a container mounts, the registry or git
volumes, or any other name. It then stops with `disk_low` when the Docker disk
has under 10% free (agentd's `disk_alert`) and warns under 15%. A pin changes in one commit with `pins.rs`, the workflow and, for a
new runner release, the Dockerfile's `FROM`.

### Core foundations

Every core module builds on these. Reuse them; do not add parallel types.

- `types`: `Seq` (log position, `u64`) and `Timestamp` (unix ms, UTC, `i64`).
- `hash`: `Hash`, always `sha256:<64 lowercase hex>`; `Hash::of(bytes)`.
- `clock`: the `Clock` trait (`now()`), the real `SystemClock` that the
  binaries construct, `FakeClock` for tests. Core logic never reads the
  system time: it takes a `Clock`.
- `error`: `Error`, `Result`, and `source_chain(e)`, an error and its
  sources in one line (`a: b: c`) for transport errors that hide the cause.
- `units`: definition formats: `parse_duration`, `units::duration` (serde),
  `Size`, `Percent`, `UnitError`.
- `wire`: payload encoding rules (`core/log.md`, "Wire encoding"),
  `wire::duration_ms`, `wire::option_duration_ms` and `null_path` for tests.

- `definition`: the agent definition (`agentd/definition.md`). `parse(text)`
  gives a `Definition` with every default filled, or every `FieldError`;
  `version(text)` (`v<n> (sha256:<12hex>)` when the text has fleetd's
  integer `version`, else `sha256:<12hex>`), `number(text)`, `diff(old, new)`.
  `Definition::upstream_for(model)` is the one place that maps a model to
  its OpenRouter pin (`provider.upstream`, or a child model's
  `children.upstreams` entry, A25). Pure: checks that need the binary or
  the disk (tools, channels, hook paths, `name` vs the `agent` table) are
  agentd's startup. A new field is a row in the spec's "Fields" table, in
  `definition/schema.rs` `FIELDS`, and a struct field; tests enforce all three.
- `tools` (`spec/core/tools.md`): `Tool` trait, `ToolDef`, `EffectPolicy`,
  `StepCtx`, the `Files` trait (`view`, `header`, `guard` for the tools;
  `observe(tx, step_id, view)` for the step runner, in the `step_completed`
  transaction; agentd gives the tracker, `PlainFiles` is a pass-through),
  and `Registry`: the tools array (`array()`, independent of
  `tools.enabled`), `permit`, `validate` and `call`. `permit` and `call`
  take the log's `children::Kind`; the step runner gives
  `Kind::of(def.name)` (a child's `name` is its path), and a child is
  refused what `children::permit_child` refuses. Built-ins `read`,
  `write`, `edit`, `bash`. `bash` is the one process the core runs. Later
  tools join with `Registry::add`. `Tool::policy(input)` (default: the
  def's) is the policy a `step_started` stores; a `bash` background start
  is `Verify`. `Tool::effect` (default: `run`, an error `Ended::Failed`)
  is what the step runner calls; a tool that can end another way returns
  `Ended::Interrupted` (`Interrupted`) or `Ended::Refused` (`Blocked` by
  `fleetd`, and `agent_paused` by `Fleetd` in the `step_completed`
  transaction). `ToolUser` (`agentd/vm.md`) is who
  runs the built-ins' effects, given to `Registry::builtin`: `command`
  runs a program through `daffy-tool-exec` (the helper that drops to the
  uid; `spawn` moves the command's `current_dir` to `DAFFY_TOOL_CWD`,
  which the helper enters after the drop, so agentd never enters
  `tools.workdir`), and each file effect is one `FileOp` request that
  `daffy-tool-exec <agentd> tool-io` serves (`serve_io`) as that uid;
  `Agentd` (no `--tool-user`) runs both in place. A tool's own process or
  file IO goes through it, never around it, and so do the file tracker's
  reads and the kill of a `bash` group (`kill_group`): agentd holds no
  capability. The core changes no uid.
- `children` (`spec/core/children.md`, M7): the pure parts of children.
  `ChildPath` (`<agent>`, `<agent>/<name>`, `<agent>/sub-<step_id>`,
  `<agent>/<name>/sub-<step_id>`; depth 3, A3) with `kind()`, `parent()`,
  `is_within()`; `check_name` (A24: no `sub-`). `Kind {Agent, Subagent,
  Subsession}`, `Kind::of(name)`. `permit_child(kind, tool)`,
  `permit_send(kind, to)` and the A19 `gateway_write` text are the
  "Permit" table. `subset(parent, child)` gives one `FieldError` per field
  past the parent's (name, tools, model, each model's upstream pin (A25),
  limits, the A21 caps, `children.models`, channels, operator); `tools_for` and `model_for` are
  a spawn's tools and model (A23). `seed(store, def, spawn)` is a
  subsession's `Seed`: `fork` is the parent's last request
  (`context::build_before` up to the spawn's model step, the bytes
  `compaction::fork_request` reads) then `role_block`; `fresh` is the
  parent's tools array, `compaction::identity`, the empty state and
  handoff, then `role_block`. `Seed::blob` is the `subsession_seeded`
  prefix blob, `Seed::request` the first request. `result_item(step_id,
  outcome, def)` is the one `subsession:<step_id>` item (`cut_tokens`, the
  A22 marker); `lost(store, running)` lists the started subsessions with
  no item and no unit. `subsession::open` writes a subsession's first
  events (the seed, an empty `state_changed`, the task item and its wake),
  `subsession::definition` its definition text (the parent's with the
  spawn's tools and model, no channel, the role block after the identity
  so a compaction keeps the task), and `subsession::Summary` reads its end
  off the log. Spawn tools, units and the cascade are agentd's (later M7
  seeds).
- `operator`: `uid(--operator)`, the one peer uid of agentd's and fleetd's
  control sockets (a user name, else the daemon's own uid), and `usage`, the
  exit-2 text. Each daemon's socket compares `peer_cred` to it.
- `exit` (`agentd/startup.md`, "Exit codes"): agentd's exit codes 0-7 and
  `name(code)`, the one table agentd exits with and fleetd names in alerts.
- `background` (`spec/core/step.md`, "Backgrounded tools"): the `Units`
  trait hides the service manager (start a job, a subsession or a
  subagent, running or gone, how a failed job unit ended (`outcome`:
  `Result=` and the main process's end, the item's body when the job
  wrote no exit code), freeze/thaw, stop, discard);
  agentd's `systemd.rs` is the real one, `FakeUnits` the tests'. `Jobs`
  (given to `Registry::builtin`; `None` refuses background runs) owns
  `<data>/bg/<step_id>/` and `<output>/<step_id>/{output,exit_code}`
  (`<output>` is `<data>/bg`, or root's `JOB_OUTPUT` with a tool user), `bash`'s start and verify
  check, and the `tool:<step_id>` item. `JobsTable` (`background_jobs`) is
  a built-in projection; `running(store)` lists started jobs with no item.
  `Watch::poll(&Mutex<Store>, now)` gives the items of ended jobs, sets
  each job's hold from `control::paused`, and removes a job's files
  (`Jobs::discard`; root's through `Units::discard`) once its item is in
  the log, or (first poll of a start) once its start step completed
  without `Ok` and no unit runs. `Outputs::gc` keeps the
  directory of a job with no item or a kept item.
- `provider`: the model call (`core/provider.md`). The `Provider` trait
  (async `call(req, step_seq)`) with `OpenRouter` (HTTP, reqwest + tokio),
  `Faux`, `Record` and `Replay`. `serialize(req, &def.provider)` owns the
  request bytes and cache breakpoints; the SSE join, the status-to-class
  map (`ProviderError::class`) and the upstream pin live here and nowhere
  else. Timeouts use tokio's timer, so tests run them on tokio's paused
  clock: no event for `provider.idle_timeout` is `Transport`, and a call
  still open at `provider.total_timeout` is `TotalTimeout`, whose phase says
  whether its stream had started; that class is upstream fails, so
  `limits.model_retries` bounds it. `ApiKey::take_from_env` reads and
  removes `OPENROUTER_API_KEY`.
  `OpenRouter::new(cfg, None)` is the path through fleetd (M3): no
  `Authorization`, `x-daffy-step: <step_id>`, `x-daffy-attempt:
  <attempt>` (`Provider::call(req, step_id, attempt)`), and
  `ProviderError::from_fleetd` (502-504 without `x-daffy-upstream` are
  `Transport`); `x-daffy-refused: 1` is `Refused` before any status check.
  `for_agent(path)` adds `x-daffy-agent` through fleetd (agentd: the
  log's `agent` row name). `takes_key(base_url)`: only OpenRouter's own host gets the key; agentd's
  `Model::provider` sends none elsewhere.
- `timefmt`: the one time format the model sees (`core/context.md`, "Time
  format"): `Zone::named(timezone)`, `absolute`, `relative`, `both`,
  `day`, `weekday`, `duration`; `Zone::parse_local` and `Zone::add_days`
  (calendar days, DST-safe). `clock_secs` is a log line's `HH:MM:SS`.
- `logline` (`fleetd/dashboard.md`, "Log lines"): the one line format of
  `daffy log`, `daffy fleet log`, the dashboard's agent log and its fleet
  events.
  `agent(&WireEvent, zone)` and `fleet(&FleetEvent, zone) -> LogLine
  {time, seq, kind, by, detail, tone}`; `text()` = `head()` + seq +
  `rest()`, so the dashboard can link the seq; `LogLine::header(by)`;
  `Tone::class()` (`""`, `gray`, `redb`). The detail of each kind is one
  exhaustive match (agent kinds) or one match on `FleetKind::KIND`: a new
  event kind adds its summary there, or it shows its payload JSON.
  `Days::new(zone).before(ts)`: the text log's date line
  (`-- YYYY-MM-DD Wed --`) when `ts` starts a new day.
- `relay` (`agentd/git.md`, "Relay"): the git relay's request filter.
  `allowed(method, path, query) -> Option<Forward>` passes only git's four
  smart HTTP requests; `Forward` is the `service` (`Service::UploadPack`,
  `ReceivePack`; `name()` is `git-upload-pack` / `git-receive-pack`) and
  the `repo` (`<owner>/<repo>`, a slice of the path). The one place that
  reads the path. Pure: `agentd git-relay` does the IO.

- `hooks` (`spec/core/hooks.md`): build a `Hooks` from the definition loaded
  at each step boundary. `run_gate(point, &Subject) -> Gate` runs the chain
  and returns the decision, the new output of a `replace` and one
  `HookVerdict` per hook; it never writes the log. The caller appends
  `Gate::events(StepLink::Of(step_id))` in the transaction the commit order
  names, and raises `Gate::alert` (`idle_continue_cap`). `logged(store,
  step_id, attempt, point)` + `Gate::from_logged` serve reruns (R13).
  `run_notify` does not wait. `check_paths(&def.hooks, &Trust)` is the
  startup writability check. Hooks are the second process the core runs;
  `process::wait_or_kill` (group kill) is shared with `bash`. A hook
  table with `js` (a gate point only) runs in the `plugin::Runtime` that
  `Hooks::with_plugins(runtime, plugins.memory_max)` gives (`js.rs`;
  without one it fails `runtime` and `on_error` applies): the same input
  and reply as a `cmd` hook, one chain, and its `HookVerdict.js` holds the
  `PluginRun`.
- `plugin` (`spec/core/harness.md`): what a plug point and agentd's
  sandbox share. `Runtime::run(source, input, timeout, memory_max) -> Ran`
  (the output or a `PluginError` of one `ErrorKind`, and always the
  `PluginRun` the event stores), `seed` and `now_ms` (functions of the
  input alone), `Logs` and `cut` (4 KB). The core runs no plug-in: agentd
  gives the runtime (`agentd::plugin::Sandbox`); a test gives a fake.
  `check(source)` and `check_definition(def) -> Vec<FieldError>`
  (`plugin/check.rs`) compile in the caller's process with `rquickjs`
  (64 MB, 1 s interrupt) and run nothing: agentd's `definition::validate`
  and fleetd's save checks (`fleet::definitions::check`) share them. The
  core's one use of `rquickjs`; the sandbox that runs plug-ins stays in
  agentd.
- `procedure` (`spec/core/procedure.md`): `call::call_definition` (the
  procedure profile over the base agent's text; `Opts` from an agent
  call's args) and `wire` (the runner API's bodies, `random_seed`,
  `cut_line`). `parse(text) -> Procedure
  {meta, script, pos(field)}` reads the `export const meta = <literal>;`
  header with a parser of its own (`literal.rs`: JSON plus identifier
  keys, single quotes, trailing commas, comments; any expression is a
  `MetaError` at its line and column) and never runs JS (K1). `fields.rs`
  checks every meta field (unknown keys with "did you mean", ranges,
  `cron.rs`'s 5-field form, IANA `tz`, agent names, notify targets) and
  applies the defaults; `Meta` serializes as the `meta` column. Pure: the
  fleet's options and its agents are checked by `fleet::procedures`.
  `cron.rs` also has `Cron` (each field as a bit set) and
  `next_fire(cron, tz, after) -> Option<Timestamp>`: the next matching
  minute in the zone (Vixie day rule; a DST gap fires after the change,
  a repeated time once; `None` when it never fires).
- `inbox` (`spec/core/inbox.md`): `Inbox::receive` (source family check
  via `Source::is_item`, dedupe, body caps, `allow_from`, `on_receive`
  hooks outside the transaction, then one transaction), `Inbox::deliver`
  (the envelope; the loop appends it with `step_started`), `Inbox::fire_due`,
  `Inbox::open` (R14 gate). `pending`, `should_wake`, `ambient_wake`,
  `next_fire`, `set_timer`, `cancel_timer`, `timers` are free functions on
  a `Store`. An item an adapter marks `ambient` gets `Defer` from
  `wake_policy`; `channels.ambient_wake` makes `should_wake` true that
  long after the newest deferred ambient item (the agent loop passes the
  definition's value and the clock's time).
  `unsent_reply(store)` (`inbox/unsent.rs`): the `unsent_reply` alert of
  the tail's last turn when it answered a `REPLY_FAMILIES` item with text
  and no `Ok` `send` to its conversation; agentd raises it at `GoIdle`
  step 0 (`agent/idle.rs`). A pure function of the log, so a restart does
  not raise it twice.
  The `inbox` and `timers` tables are built-in projections. A `system`
  item has one path: `Tx::receive_system(about, body)` in its cause's
  transaction (verdict from `inbox::system_verdict`); `Tx::raise` uses it;
  bodies are in `inbox::text`. Timer tools: `inbox::add_tools(registry,
  book)`, where a `TimerBook` (`Book` over `Arc<Mutex<Store>>`) is the
  tools' only access to the log.

- `channels` (`spec/core/channels.md`): the `Channel` trait (one adapter
  per medium), `Address` (`<family>[:<detail>[/<thread>]]` or `operator`;
  the definition checks addresses with it) and the `Router`: the adapters
  of the binary plus the channel fields of the loaded definition
  (`Router::load` at each boundary). `resolve` maps `operator`, checks the
  allowed addresses (from the `inbox` projection: each delivered source,
  its threads and its conversation without a thread) and finds the enabled
  adapter; `send`/`verify` pass the step's `step::IdemKey`, and `verify`
  also the `ts` of the key's `step_started` (a medium that searches its
  history starts there). `add_tool`
  registers `send` (Verify). `check_enabled` and `start_all(inbox, started)`
  are startup's. `Downtime` gives `channel_down` once per outage.
  Inbound items reach `Inbox::receive` through an `InboxHandle`
  (`StoreInbox` over a shared `Store`). Every adapter passes
  `channels::contract::run(fixture)` against a fake of its medium.
  `channels.<family>.allow_from` matches a sender whole or by its id part
  (`U0123` of `U0123 (Sam)`); `inbox::AGENTS` (`agents`) matches an item
  whose `meta.agent` is set (by an adapter, from fleetd's data).

- `slack` (`agentd/channels/slack.md`, `fleetd/slack.md`): the pure rules
  of both sides. `verify_signature`/`sign` (HMAC-SHA256 over `sha2`, 5 min
  skew), `route(event, bot, in_thread)` ("Addressed": `Own`, `Skip`,
  `Deliver(Addressed)`; a top-level message for no one is `Ambient`),
  `manifest`/`authorize_url`/`redirect_url`,
  `item(event, agents, names) -> InboxItem` and `meta_schema`. `tables`:
  the feature's `SCHEMA` (`slack_config`, `slack_apps`,
  `slack_seen`, `slack_threads`, `slack_links`, `slack_installs`) and its
  reads and writes; `receive` is
  step 5 of "Event requests" in one transaction. No bot token is ever
  written. The queue left this module (`fleet::inbound`, below).
- `fleet::inbound` (`fleetd/chat.md`, "Inbound queue"): the queue on its own,
  not Slack's (daffy-4d0fb9). `enqueue`, `pending`, `ack` scoped to the
  agent, `depth`, its `SCHEMA` (`inbound`: `kind` is the item's family,
  `chat`, `dashboard`, `procedure`, `slack` in Release 1), its wire types
  (`Item`, `Batch`, `Ack`), and `answered`, the error text of a poll or ack
  that came back with a status (the exe.dev integration proxy's for 502,
  503 and 504, fleetd's own otherwise).
- `fleet::chat` (`fleetd/chat.md`, `agentd/channels/web.md`): the `web`
  family's rules for both sides. `post(place, caller, body, key, at)`:
  `may_post` (`ChatCaller` -> `Sender`), `check_attachments`, then one
  transaction that inserts `chat_messages` and `inbound::enqueue`s one `chat`
  item per `route` delivery; `idem_key` is unique, so a retry answers the
  first id. `verify(key)`, `create_room`/`set_room_members` (`RoomRefused`),
  `mark_read`/`unread` (`chat_reads`), `store_blob`/`fetch_blob`
  (`chat_blobs` over `<data>/chat/<hh>/<hash>`, `blob_display` picking inline
  image or download), `redact` (`StoredBody::Redacted` in place, then
  `sweep` of the blobs no live message names) and `messages(conv, thread,
  before, limit)`. Pure: `route`/`room_delivery` (self-delivery suppression,
  `Mention`/`Broadcast`/`Thread`/`Ambient`, `Ambient` -> `Defer`, S3),
  `check_attachments` (10 files, 20 MB), `tolerates_legacy_slack` and
  `public_port_routes` (O13). The `ui` for `/chat/*` is the dashboard's
  (`features/dashboard/chat/`, above).
- `fleet::dashboard_channel` (`fleetd/dashboard.md`, "The dashboard
  channel"): the `dashboard` family's rules for both sides. `send(db,
  replica, &Post {agent, user, msg_id, text}, max_text, now) ->
  Result<Result<i64, SendRefusal>>` checks, then `inbound::enqueue`s an
  `Event {msg_id, text, user, email, sent_at}`; it refuses with no row
  (`dashboard_not_enabled` when the last `definition_loaded` in the
  replica lacks `dashboard`, `bad_msg_id`, `empty_message`,
  `message_too_long`). `item(event)` (sender: email, else user id;
  dedupe key `dashboard:<msg_id>`; meta `{user}`), `meta_schema`, and
  `transcript(replica, before, limit) -> Transcript`: one page (the
  newest `limit` before seq `before`), the total and whether older ones
  are left, of the `inbox_received` with source `dashboard` and `send`
  steps to `dashboard` (or to `operator` whose output says `sent to
  dashboard`), with their `Delivery`.

- `step` (`spec/core/step.md`): the loop builds a `Runner` per step
  boundary (the writer `&Mutex<Store>`, locked once per transaction and
  never across an effect, hook or model await; definition, registry, `Enabled`, hooks, files, outputs,
  clock, zone, provider, `Sleep`, source, stderr sink).
  `run_parallel(&[ToolRequest])` and `run_model(ModelRequest).await` own
  the commit order: `step_started` commits first; `pre_step` (`logged` on a
  rerun), permit, validate, effect, `post_step`, `cap_step`, then verdicts +
  `files.observe` + `step_completed` in one transaction. Model call classes
  and backoff live here (`Sleep`: `TokioSleep`, `FakeSleep` for tests). A
  non-`Ok` model step appends `agent_paused` (and `paused` for `Agentd`) in
  its `step_completed` transaction, and a response cut at `max_tokens`
  adds its `system` item there. `step::text` has the outcome texts.
  `StepsTable` is the `steps` projection; `in_flight(store)` is for recovery.
  `Runner::recover(down, &remodel).await -> Recovered` runs once at startup
  (step 9): each in-flight step, in `seq` order, by its stored policy and
  source; `attempt >= limits.poison` → `step_poisoned` +
  `step_completed{Poisoned}` + `poisoned` (a model step also pauses);
  `Rerun` → a new `step_started` with the same `step_id`; `Verify` →
  `Tool::verify` (happened → `{Ok, verified}`, not → rerun, cannot tell →
  `Interrupted`); `Surface` → `Interrupted` with the down time. A model
  rerun gets its request from the caller's `remodel` (`Remodel`).
- `context` (`spec/core/context.md`): `build(store, head, max_tokens) ->
  Request`, a pure function of the DB. `build_with(.., next)` adds events
  not yet committed (the envelope the model step commits with
  `step_started`). The prefix (model, thinking, TTL,
  tools bytes, identity, state snapshot, handoff) comes only from the
  event that set `head` (`start_at` -> `Start`): the `compaction_completed`
  (`completed_at`), or, in a subsession before its first compaction, its
  `subsession_seeded` (`Store::head` falls back to it), whose seed is the
  first request, with the task's envelope joined to the role block; empty state and
  handoff get the `EMPTY_STATE` / `EMPTY_HANDOFF` placeholders; a handoff
  gets the `GENERATED_HANDOFF` label line (R16). These texts are frozen (a
  test pins them).
  `render_tail` renders only model `step_completed{Ok}`, tool
  `step_completed` (blob text via `Store::get_blob`) and `inbox_delivered`,
  skips `compaction:<seq>` sources, and merges user blocks (tool results
  first). Breakpoints are `provider::serialize`'s. `size(store, head, def)
  -> u64`: the last `Ok` model step's usage (input + cache read + cache
  write + output) plus `provider::estimate` of the messages rendered after
  it; only steps after the head's `compaction_completed` and not fork steps
  count; with none, the estimate of the whole serialized request.
  Compaction's `should_compact` compares it with `compact_at`.
  The context function (`context.js`, `context::function`): a prefix's
  system blocks are `Prefix.system` when set (1-3 blocks), else the three
  defaults. `Render { prefix, function: Option<ContextFn> }` is what
  `compaction::run_direct`, `complete` and `trigger::emergency` take
  (`impl Into<Render>`; a bare `Prefix` has no function);
  `Render::render(&Parts)` runs the function once, stores its blocks and
  `PluginRun` in the prefix, and on any `PluginError` gives the defaults
  and a `Failed` whose `context_plugin_failed` alert the caller raises in
  the compaction's transaction (H9); `run_direct` and `emergency` take
  the stderr sink (`&mut dyn Write`) for its line after the commit. A fresh
  subsession seed renders with reason `Seed`: `children::seed` returns
  the seed and, on a failure, the `context_plugin_failed` alert that the
  spawn tool raises in the parent's log (`Store::raise`). `build` never
  runs it (H5).
- `plugin` (`spec/core/harness.md`): `PluginRun`, `PluginError` /
  `PluginErrorKind` and the `Runner` trait, the one way the core reaches
  a JS runtime; agentd's `plugin::Plugins` implements it. `NoRuntime`
  fails every run.
- `compaction` (`spec/core/compaction.md`): `identity(def, slack_bot)`
  (with a spawn tool enabled, it ends with the A18 "Choosing a kind"
  text and the A21/A22 caps),
  `prefix(def, version, registry, slack_bot)` (agentd re-renders the
  identity at a boundary once `SlackChannel::bot()` learns its id) and `run_direct(store, Direct, prefix, stderr)`
  (`Init` from `agentd init` after `state::init`; `Emergency` with its
  handoff). `trigger`: `should_compact` (ModelSwitch, Operator, Threshold;
  after a compaction that left the context over `compact_at`, Threshold
  waits for `rearm_at`), `after_compaction` (the size right after the head's
  `compaction_completed`), `idle_due`, `emergency` (fails an open fork, then
  `run_direct`). `fork`:
  `start` appends `compaction_started`; `open` finds an unfinished one;
  `plan` reads the fork's steps (source `compaction:<started>`) and says
  what is next (`Tools`, `Model{request}`, `Complete`, `Fail`);
  `fork_request` is `build_before(old_head, started)` + the fork prompt +
  the fork's own steps (recovery uses it too); `complete` writes archive
  items, `compaction_completed`, `state_over_cap`, `compaction_ineffective`
  and `gc_blobs` in one
  transaction, then checkpoints the WAL; `fail` counts failures in a row
  and pauses at `max_failures`. `output::check_output` parses
  `<archive>`/`<handoff>`; `head::choose_head` picks the new head.
  The loop owns no compaction logic: agentd's `agent/compact.rs` runs
  `plan`'s answer with the step runner.

- Fleet data (`core::fleet`, `fleetd/supervision.md` "Data"): `FleetDb`
  (`open` makes an empty `fleet.db` 0600 on first start; `check_integrity`,
  `migrate(&[Schema])`, `transaction` -> `FleetTx` (`append`, `db()`),
  `append`, `events`, `last_event`, `find(&Query {after, since, kind,
  agent, limit})`, `newest(before, limit)` (newest first, for `/events`)), `FleetError` (codes `conflict`,
  `db_corrupt`, `disk_full`, `error`). `Schema {feature, migrations}`: each
  feature's own additive list, counted per feature in `fleet_schema`, so
  list order never changes a schema; `BASE` holds `fleet_events`,
  `fleet_state` (one row), `holds`, `commands` (`by`: `fleetd` or
  `operator`, migration 2); `Schema::non_additive` for
  tests. `FleetKind` (`KIND`, `V`) is a `fleet_events` payload type, defined
  in the file of the feature that appends it; `FleetEvent::payload::<K>()`
  decodes a row; `Actor` is the `actor` column. `caller(values)` is the
  caller check: the one `X-Exedev-Source-Vm` value as an `AgentName`
  (`[a-z0-9-]+`), else `CallerError` (`no_caller` -> 401, `not_found` ->
  404). Whether the name is in `agents` is the definitions feature's check.
- `fleet::auth` (`fleetd/auth.md`): `Operators` (the ids of the
  `OPERATORS_FILE` in fleetd's data directory and `daffy.fleet.operators`,
  each with a `Role` of `Full` or `ReadOnly`; an entry is `"<id>"` or
  `"<id> ro"`, `add`/`add_items`/`add_text` parse it and an `EntryError`
  fails the start, and an id listed twice with different roles is
  read-only), `caller_of(&Headers, operators, fleet_vm) ->
  Caller {Run{run, pass}, Agent, Operator(User), Stranger(User), Anonymous}`
  (source VM first, a run VM of `fleet_vm` before an agent; a header
  sent twice counts as absent; `Run` only on `RUN_PATHS`, else
  `run_not_allowed`; `User.read_only` comes from the list), `allow(caller, path,
  method, headers, dashboard_url) -> Result<(), Refusal>` (codes
  `no_caller`/`not_found` on `/v1`, `agent_not_allowed`, `no_login` 401
  page, `not_operator` 403 page, `read_only` 403 page (a read-only
  operator's non-GET/HEAD, before the `Origin` check; no `login_refused`
  row), `cross_site`: a non-GET/HEAD needs the
  dashboard's `Origin` and `Sec-Fetch-Site` absent or `same-origin`),
  `origin(url)` (WHATWG parse, as reqwest and browsers; `None` matches no `Origin`), `User::actor()` (`Actor::Dashboard`,
  `dashboard:<email or id>`), and `refused` (kind `login_refused {user,
  code, path}`, one row per user and code per `alert_quiet`). A `GET` or
  `HEAD` under `STATIC` (`/static/`) or of `THEME` (`/theme`) is allowed
  to every person, login or not (built-in files and a cookie, no fleet
  data; the 401/403 pages need the stylesheet and have the theme link);
  an agent still gets 403 there.
- `fleet::dashboard` (`fleetd/dashboard.md`, "Pages"): the reads every
  page shares. `counts(db, data) -> Counts {inbox, alerts}` for the menu:
  `inbox_pending(replica)` (the replica's `inbox` rows `pending` or
  `deferred`, read-only; no file is 0) summed over `agents`, and
  `open_alerts(db)` (the `alert` rows with no `alert_acks` row:
  `supervision::acks::open(db, None)`). `agent_head(replica) ->
  AgentHead {role, running, state, inbox}` for the heading and menu of
  an agent's pages: the running definition
  (`replica::running_text`) parsed for its `role`, version and
  `files::state_path`, and `inbox_pending`. Called as
  `agent_head(data, agent)`, it also counts the running children
  (`supervision::children::running`).
  The primitive pages' reads (M9, "Primitive pages", V5) live in its
  submodules, one per primitive, as pure functions of the replica
  (`&Store`), `fleet.db` and a `now`: `Subject {agent, child}` (whose
  pages; `path()` is the `model_calls` key; `Subject::call(&RunPath)` is
  a procedure run's agent call as a child of its reserved agent name
  `run-<id>`, and `run_call()` gives it back), `Primitive`,
  `primitive_of(field)` and `fields(running, latest, primitive) ->
  Vec<FieldRow>` (the map is a table in `fields.rs`, checked against
  "Fields" of `agentd/definition.md` and the table of `dashboard.md`
  by a test: a new field fails it until it has a row), `effective(subject,
  data) -> Option<Effective>` (the running definition; a subsession's is
  its parent's at the spawn step through `subsession::definition`, with
  the `Narrowed` fields), `context_view` (the request's parts as
  `context::build` gives them at the head, `size`, the head's compaction,
  the prefix inputs the next compaction changes, `state.md`, the files in
  view) and `tail` (its blocks, newest first, paged), `model_view`,
  `trigger_view` (what woke it, what waits, timers, channels with their
  open `channel_down` alerts; a subsession's task only), `tools_view` and
  `harness_view`; `overview(Views)` builds the Overview's cells from the
  five views, so the Overview cannot disagree with a page. Errors are
  `ViewError` (log, context or `fleet.db`). A view of a replica needs its
  `steps` projection (`replica::Replica` registers it).
  `charts` holds the chart reads (`fleetd/dashboard.md`, "Charts"):
  `Range::parse(?days)` (never fails: default 14, clamped 1 to 90, or
  `all`) and `Range::window(now, first_event(db)) -> Window` of UTC
  `Day`s; `model_days(db, path?, window) -> Vec<DayUsage>` (steps, calls,
  failed, tokens by kind, cost; a path with its descendants, or the
  fleet), `agent_days(db, window) -> DaySeries` (every top-level path's
  steps per day in one read: the Fleet page's heatmap and spark column), `events_days` and `inbox_days`/`fleet_inbox_days` (a
  `DaySeries` of `Series` by actor or source family), `events_by_kind`,
  `alerts_by_kind`, `ack_times` (`Bucket`s), `request_bytes(replica)`
  (model steps with the compactions among them), `model_steps(replica)`
  (a subsession with fewer than two has no charts) and `latency(db, path)`
  (the last `STEPS` finished calls); `steps_by_model`, `tool_steps`
  (replica) and `gateway_calls` (`Ranked` rows: name, ok, failed),
  `last_calls` (the Model page's Calls table, oldest first),
  `waiting_by_age`/`fleet_waiting_by_age` (`AgeBucket`s by state, now),
  `wake_decisions` (verdict counts and delay `Bucket`s, all time),
  `arrivals` (weekday x hour, UTC), `steps_per_child(&[Child])` (the
  last `CHILDREN` of the Children table), and the timelines: `lanes`
  (a replica's working spans, pauses, agentd down, marks), `fleetd_lane`
  (kill switch, fleetd starts, alerts) and `fleet_timeline`. Each sums in
  SQL, one row a day and series, or is capped (`STEPS`, `SPANS`,
  `MARKS`); `fleet_events` has an index on `ts` for it (base migration 3).
- `files` (`fleetd/dashboard.md`, "Files"): `daffy files`'s reads, as
  the user that runs it. `ls(path, limit) -> Listing {path, entries:
  [Entry {name, kind, size, mtime (ns), mode ("0644"), target}],
  truncated}` (by name, `lstat`), `cat(path, max) -> Content {path, size,
  mtime, sha256 (whole file), git, binary, truncated, text}` (opens
  `O_NONBLOCK`, refuses a non-regular file; git as agentd's views, with
  no optional locks and no fsmonitor). A path is absolute or starts with
  `~` (the euid's home); answers name it with symlinks resolved.
  `encode`/`decode` are `--path-b64`. `FilesError` codes: `not_found`,
  `invalid`, `denied`, `error`. `context(replica) -> Context {views,
  workdir, state}`: the last view of each path at or after the head and
  the running definition's paths, read-only; `mark(view, size, mtime,
  sha256)` is `current`/`stale` (by hash when both have one, else by size
  and mtime).
- `fleet::definitions` (`fleetd/definitions.md`): `SCHEMA` (`agents`,
  `definition_versions`), `add`/`save`/`revert` (one transaction: stamp,
  `check`, insert, `DefinitionSaved`; a text equal to the latest adds
  nothing), the dashboard's `save_on(base, by: &Actor)` (`DefError::Stale`,
  `conflict`, when `base` is not the latest; `saved_by` and the event's
  actor are `by`), `revert_by(by)` (`saved_by` stays `revert`) and
  `validate` (the save checks, no row: the version a save would add, or
  `None` for a text equal to the latest),
  `latest`/`get`/`list`/`newer`/`is_agent`, the pure `stamp`,
  `check` (parse, `name`, hook paths in `/nix/store`, `provider.base_url`
  = `PROXY_URL`, JS plug-ins that compile: `plugin::check_definition`), `changed_fields`, `line_diff`. `DefError` has the codes.
  Every function takes an `impl Into<ChildPath>`: a subagent's versions
  are keyed `<agent>/<name>` (its `agents` row has `parent`; a subsession
  path is `invalid`), and every save of one also runs `children::subset`
  against the parent's running definition (its replica's last
  `definition_loaded`, else its latest version). `save_child(parent,
  name, text)` is the parent's save (`saved_by` `agent:<parent>`).
  The lock is `log::Lock` on `fleet::LOCK` (its error maps to `FleetError`).
- `fleet::procedures` (`fleetd/procedures.md`): `SCHEMA` (`procedures`,
  `procedure_versions`; later tables are later migrations),
  `add`/`save`/`revert(by: &Actor)` (one transaction: `check`, insert with
  the meta JSON, `ProcedureSaved`; a text equal to the latest adds
  nothing; a revert's `saved_by` is `revert` and is checked again),
  `latest`/`get`/`list`, and `check(db, name, text, &Rules)`: the save
  checks (`maxFile`, `procedure::parse`, meta `name`, `vm.size` in
  `sizes`, `limits.timeout` within `maxTimeout`, each named agent in
  `agents`, each `trigger.slack` agent with a `registered` row in
  `slack_apps`, and `procedure::check_script`: the file compiles in
  `QuickJS` as a module with a default export, none of it run; field
  `script`), every error a `MetaError`. fleetd never edits the text.
  `remove` (`rm`: `deleted_at`, `ProcedureDeleted`; `Busy`, `conflict`,
  while a run has not ended) and `set_enabled` (an event only on a
  change); a deleted procedure stays readable, refuses saves (`Deleted`,
  `not_found`), and `add` restores it (`ProcedureRestored`) with its next
  version. Reads for `daffy proc`: `procedures` (`ls`: the live ones,
  latest version, trigger kinds, last run, `next_fire`: the earliest
  schedule entry's next fire, none while disabled), `runs(RunFilter)`
  (newest first), `run`, `journal` (the current epoch's calls) and
  `meta_fields` (the changed meta paths). For the dashboard: `save_on`
  (a save only while `base` is the latest; `Stale`, `conflict`), and
  `spend`: `run_costs(run)` and `cost_since(procedure, since)` (the
  proxy's `model_calls` rows of `run-<id>` and its call paths, any epoch;
  `runs.cost_micros` is the budgets'); `logs::tail(run, limit)` (the
  newest lines, the run page's). `ProcedureError` has the codes.
  `queue`: `queue(db, Start, max_depth)`, the one check of a trigger
  (kill switch, deleted, disabled, `queue_max`, `maxDepth`; `run_queued`
  or `run_refused` in one transaction), `manual_input`, `startable`
  (oldest first within each version's `concurrency`) and `starting`.
  `schedule`: `SCHEMA` (feature `procedure_schedules`: `schedule_state`),
  `due(db, now)` (pure over the latest versions and `schedule_state`: per
  entry the on-time run, the missed fires (`ON_TIME` 90 s) and the new
  `last_fire`; nothing under the kill switch; a disabled procedure's fires
  pass; a save that changed the entry restarts it at the save, found from
  the versions), `mark` (`last_fire`, `schedule_missed`) and
  `schedule_input`.
  `runner`: one transaction per runner API answer (`take`, `beat`,
  `report`, `call_done`, `end`; `current` refuses `stale_pass`,
  `run_ended`), `finish` (terminal status, live passes ended,
  `run_ended`), `lose`/`settle` (K5: requeue, new epoch or fail, within
  `max_passes`), `time_out` and `cancel`; each returns the `Freed` VMs.
  `caps` (feature `proc_caps`, `procedure_caps`): `caps`, `set_caps(CapChange)`
  (`ProcCapSet` only on a change) and `model_refusal`/`call_refusal`
  (`runner::report` answers an agent call outside the caps' `models`
  `Done` `model_not_allowed`; no row is no caps, a failed read is
  `ProcedureError::Caps`, never a refusal: a 500 the runner retries, a
  503 `unavailable` at the proxy). `budget` (`fleetd/procedures.md`,
  "Budgets"): `check(db, run, model, now)`, the model proxy's checks 5-6
  for a `Call.run` (caps' models, `run_budget` over the run's calls all
  time against the latest version's `limits.cost`, `proc_budget` over 24 h
  of the procedure's runs, `fleet_budget`; no agent's `daily_cost`),
  `ends_run(code)`, `fail` (the run fails `budget`, K11) and `roll_up`
  (`runs.cost_micros`).
  `redo`: `resume` (a failed or cancelled run with a code in `RESUMABLE`
  queued again on its epoch, new `queued_at` and no `started_at`;
  `run_resumed`) and `fork` (a new run, `trigger = fork`, the parent's
  input, seed and depth, its journal `runs::copy_fork` up to `at`;
  `run_queued`); both refuse under the kill switch and for a disabled or
  deleted procedure.
- `core::proxy` (`fleetd/model-proxy.md`): `SCHEMA` (`model_calls`,
  `budget_waits`), `Code` (the 13 refusal codes), `Refusal` (`body()` is
  the 403 JSON), `Body::parse` (only `model`, `max_tokens`, `provider`;
  bad JSON has none), `AGENT` (`x-daffy-agent`, the caller's path, M7)
  and `lineage(path)` (the path, then each ancestor): every `agent` below
  is a path, a hold or a budget of an ancestor refuses it, and a path's
  sums hold its descendants' rows. `gate(db, agent)` (checks 2-3), `replicated(replica)`
  and `check(db, replica, agent, step, attempt, bytes, now)` (checks 4-6
  on a replica connection: the replicated `step_started` of `step` with
  the body's sha256 and no `step_completed`, of `attempt` when the call
  names it (another hash there is `not_logged`); the last `definition_loaded`
  before it; the head's prefix model for a model-switch fork; the 24 h
  sums of the caller and of each ancestor's latest saved `[limits]`) -> `Checked` or `Stop` (`Refused`, `Failed` = 503, or `Pending`:
  no `step_started` of `attempt` yet, or without `attempt` an open step
  with only other hashes: maybe a rerun not yet replicated). `Meter`
  reads usage, id and served upstream from a copy of the SSE stream and
  never fails. `calls`: `start`/`refused`/`finish` (one row per request
  past check 1; a budget refusal adds its fleet `alert` and, for `auto`,
  a `budget_waits` row), `recover`, `spent`, `room_at`, `fleet_budget`,
  `set_fleet_budget` (`FleetBudgetSet`), `resume_due` (queues a `resume`
  with `supervision::queue`; supervision delivers it).
- `core::codemode` (`core/codemode.md`, `fleetd/gateway.md`): the data
  agentd's `codemode` tool and fleetd's gateway share. `CallOutcome` (the 8
  outcomes, never renamed) and `CallError` (its `Display` is the
  `ToolError` text, rendered once and stored). `args_hash` (sha256 of the
  canonical args). `gateway`: `CALL_PATH`/`SEARCH_PATH`, header `CALL`
  (`x-daffy-call`; `STEP`/`ATTEMPT` are the proxy's), `Call`, `Answer`
  (`ok`/`failed`, `completed()` is its `gateway_call_completed`, `From`
  a logged one), `Search` (`limit()` 8, at most 50), `Found`, and
  `render` (the `search_tools` text). `Journal` (`read(db, step_id)` on a
  log or a replica, `from_events`, `apply`; a second start or completion
  of one `n` is `LogError::Corrupt`): `check_runtime` (`RuntimeChanged`,
  step 2), `decide(n, tool, args_hash)` -> `Replay` (`Logged`, `Resend`,
  `New`, `Diverged`), `open()` (calls to close before the step
  completes), `ran()`. `grants`: `Pattern`, `GrantRow`, and the pure
  `status(rows, tool)` (the tool's row, else its `<backend>.*` row) ->
  `GrantStatus` with `text(agent, tool)`. The call key is
  `IdemKey::call(n)`.
- `core::procedure` (`core/procedure.md`, `fleetd/procedures.md`):
  `journal` is a run's journal and the pure replay decision: `RunId`,
  `CallKind` (`agent`/`step`/`execute`, never renamed), `Call` (`new`
  hashes `[kind, name, args]` with `call_hash`), `Entry` (`done: None` is
  `Started`), `Done`, `Outcome`; `decide(logged, now, max_calls)` ->
  `Decision` (`Run`, `TooMany`, `Diverged` with `message(run)`,
  `Answer`, `RunAgain{tries}`, `Resend`; `code()` is the runner API's
  word) and `fork(journal, at, parent)` (`ForkError`). `runs`: `SCHEMA`
  (feature `procedure_runs`: `runs`, `run_calls`), `insert`, `epoch`,
  `journal`, `report` (decide, then the write the decision needs, in
  fleetd's transaction, before the runner acts: invariant 2),
  `complete` (a `Done` row never changes: `RunError::NotStarted`) and
  `copy_fork`. Property tests (`journal_props.rs`, a seeded splitmix64)
  replay random scripts after random kills, changes and forks. `vms`
  (pure): a run VM's name `<fleetVm>-r<run>-pass<pass>` (`vm_name`,
  `parse_name`: exact form only), `TAG` (`daffy-proc`), `listed(ls --json)`,
  `VmSize` (one of `daffy.fleet.proc.sizes`: `parse` of `--proc-sizes`'s
  `<name>[:cpu=<n>][:memory=<n>GB][:disk=<n>GB]`; exe.dev's `new` has no
  size flag), `new_command` (the size's `--cpu`/`--memory`/`--disk`; every
  value one word; errors never hold the credential),
  `rm_command`, `sweep(fleet_vm, listed, live)` (only tagged VMs of the
  form with no live pass) and `unlisted`. `passes`: `SCHEMA` (feature
  `procedure_vms`: `run_passes`), kinds `run_pass_started`,
  `run_pass_ended`, `proc_vm_removed`; `start` (the row before the VM,
  and the fleet-wide cap in the same transaction: `Full::Cap`), `seen`,
  `end` (once), `removed` (`orphan` when no row named it), `live`,
  `overdue(now, boot_timeout)`, `beat` and `silent(before)`. `attribution` (`fleetd/procedures.md`,
  "Model proxy and gateway"): `RunPath` (`run-<id>`, `run-<id>/c<n>-<k>` in epoch 1,
  `run-<id>/e<epoch>-c<n>-<k>` from epoch 2, exact form; the one place that
  writes and reads a call's path; a path of an earlier epoch is `wrong_agent`), `check(db, run, pass, x-daffy-agent, script)` -> `RunCaller`
  {path, procedure, epoch} or `RunRefused` (`Stale`: 409 `stale_pass`;
  `run_ended`, `wrong_agent`), `check_log(db, run, pass, x-daffy-agent)`
  (a `/v1/replica…` request: an agent call's log, `Started` or `Done`, of
  the live pass, also after the run ended), `is_run_name` (`run-<digits>`:
  `fleet::definitions::add` refuses a new agent so named), `execute_logged`
  (a script's check 2 on the journal). `gateway::admin` takes grantee
  `proc:<name>` for a procedure not deleted (`NoProcedure` else). The proxy's `Call.run` and the gateway's `Claim.run`
  (`RunClaim`: proc grants) switch the checks for a run; `gateway::reads_only(path, run)`
  is check 8 for every caller (a subsession, a run's agent call), in the
  claim and in search's `writes` status:
  `kill_switch` without holds, no agent budget.
- `fleet::gateway::builtin` (`fleetd/fleet-tools.md`; `fleetd/procedures.md`, "Agent tools"): the
  built-in backend `fleet` (`NAME`, `URL` = `fleetd:builtin`), pure. `catalog()` is the compiled
  tool list (`status`, `alerts`, `children`, `events` and the nine `proc_*` tools;
  `proc_run|cancel|save|revert|delete` have `read_only` false); `parse(tool, args, max_rows)` gives
  a `Call` or the `tool_error` text (`max_rows` is `fleet_tools.max_rows`; `Since` is a parsed
  `since`, `READABLE_KINDS` the 20 kinds `events` answers); `render` turns an op's JSON into the
  tool's (ms to RFC 3339, `cost_micros` to `cost`, `dashboard:<email>` to `dashboard`);
  `ensure(db)` is the start upsert and refresh, `refresh(tx, actor)` any later one.
  `admin::remove` refuses the name (`GatewayError::Builtin`).
- `fleet::gateway` (`fleetd/gateway.md`): `SCHEMA` (`tool_backends`,
  `tool_catalog`, `tool_catalog_fts` (FTS5: tool, description, the input
  schema's property names; rowid = the catalog row's), `tool_grants`,
  `gateway_calls`; migration 2: `tool_backends.removed_at`/`removed_by`;
  migration 4: `tool_backends.auth`, `backends::Auth` integration | github-app);
  kinds `tool_granted`, `tool_revoked`, `tool_backend_added`, `tool_backend_set`,
  `tool_backend_removed`, `tool_catalog_refreshed`. `logged(replica, agent,
  step, n, call)` is check 2 (`Yes{epoch}`, or `NotYet(Missing)` whose
  `stop()` is 503 while the replica is behind agentd's report or the step,
  else `not_logged`; a mismatch or no open `codemode` step refuses at
  once); `gate` checks 4-5. `grants::lineage_rows(db, path)` and
  `status_for` are check 7 for a path: the root's grants, less the
  nearest revoke of the caller or an ancestor; a subsession has no rows
  (`grantee(path)` is the root, named in a `not_granted` hint). `claim(tx, Claim)` runs checks 3-7 on one
  transaction: a stored key answers from its row (`InFlight` while
  `sent`; another `args_hash` is `not_logged`), a refusal writes nothing,
  checks 6-7 store `done`, a pass stores `sent` and returns the `Target`.
  `finish(db, claim, target, Reply, ms, max_result)` stores the backend's
  answer only over `sent` (invariant 3) and caps a result with the cut
  marker; `recover` sets every `sent` row `unknown`; `answer_of`.
  `catalog`: `add_backend` (also brings a removed row back), `url` and
  `backends` (a removed backend is none), `refreshed` (upsert,
  `gone_at` set and cleared, the index, `Counts`), `refresh_failed`,
  `entry`, `search` (any word, BM25; no word lists by name) -> `Found`.
  `grants`: `rows`, `grant`, `revoke` (a revoke of one tool under
  `<backend>.*`, or of a tool a child inherits, inserts a revoke-only
  row; a no-op is `false`).
  `backends`: `allowed(url, hosts)` (the `gateway.backend_hosts` check:
  the host as `reqwest` parses the URL (WHATWG), `http`/`https`, no user info, `*.<suffix>` or the exact host; default
  `HOSTS` = `*.int.exe.xyz`), `not_integration` and
  `NOT_INTEGRATION_HINT`, `due(db, before)` (backends with no good
  refresh since `before`), `failed` (`refresh_failed`, true when the
  backend had no error before: an outage starts). `mcp`: the pure half of
  the MCP client: `initialize`/`initialized`/`list`/`call` (JSON-RPC,
  `PROTOCOL` 2025-06-18), `agreed`, `answer(message, id)` (one message or
  a batch; an `error` as text), `page` (tools and `nextCursor`), `reply`
  (`isError` → `ToolError`; else `structuredContent`, else the blocks
  joined by newlines: text, resource text, `[<mimeType> <uri>, <n> bytes
  not shown]`), and `Sse` (bytes in, each event's `data` out).
  `admin` (`daffy tools`, the dashboard): every name checked, refusals
  `GatewayError` (`not_found` listing what exists, `invalid`);
  `transaction(db, f)` rolls a refusal back; `backends` (views with the
  tool count), `remove` (tools get `gone_at`, the row `removed_at`; adding
  is fleetd's `backends::add`), `tools(query, agent)` (gone ones too,
  each with the agent's status text), `catalog(query)` (the Tools page:
  `tools` with each tool's input schema and the agents whose status of it
  is `granted`), `grants` (a child's with the rows it inherits, each with
  `from`), `grant`/`revoke` (an agent, or a subagent path whose root is
  one; the
  pattern names a backend or a catalog tool; a removed backend only for a
  revoke), `calls` (the last rows, oldest first).
- `fleet::supervision` (`fleetd/supervision.md`): `SCHEMA`
  (`alert_cursor`, `alert_pushes`, `rejections`, `alert_deliveries`,
  `stops`, `alert_acks`); the switches `kill`/
  `unkill`/`hold`/`release` (by an `Actor`; one transaction: event, state,
  a `pause` or `resume` queued per agent; a no-op answers `false`); `queue` (by
  `fleetd`), `pending`, `ack` (`CommandApplied`) of `commands`.
  `operator` (`fleetd/dashboard.md`): `command` (a `pause`, `resume` or
  `compact` by `operator`, its reason prefixed with the `Actor`; a resume
  under the kill switch, a stop or a hold is a `SupError` with the fix, a
  compact while the replica says paused `SupError::Paused`),
  `stop`/`start` (the `stops` row; a stop is also a hold, a start also a
  release; `AgentStopped`/`AgentStarted`), `stopped`. `acks`: `ack` (every
  seq checked before the first write; `AlertAcked`), `open` (alerts with
  no ack, of one agent or all), `acks`. `listing`: `rows(db, Which {since,
  open, limit})`, the `alert` and `proc_push` rows with their delivery
  and ack, the one read of `fleet_alerts` and the Alerts page
  (daffy-e0d2d1). `poisoned`: `poisoned` (a
  replica's poisoned steps), `alerts` (each with its `poisoned` alert's
  replica seq, `Alert::seq`), `clear_poisoned` (the operator resume when
  the last pause is agentd's for that step, and the ack of its `poisoned`
  alert, in one transaction; every check before the first write).
  `children` (M7): `read` (one replica's starts, result items, subagents,
  steps), the pure `children` (each child at every depth, its status and
  cost) and `list(data, db, agent, since)` (both, over `<data>/replicas/`
  and `model_calls` after `since`: all-time for the CLI, 24 h for the
  dashboard), `running` (the children with no end, from the `events` of
  each replica only, for the menu count), `last_step` (a replica's last own
  `step_completed`, not one a fork copied); `agents()` lists root agents
  only. `status`: the pure `status(&Inputs)`
  in spec order, `Unit::parse` (`systemctl show`), `vms` (tolerant `ls
  --json`), `exit_code` (`core::exit` name and the operator action), `agent_down` text,
  `replica_view` (read-only) and `usage` (24 h `model_calls`, the agent's
  and its descendants'). `alerts`:
  `raise`/`raise_quiet` (a row always; a push unless the same agent and
  code were pushed within `alert_quiet`), `scan` (a replica's
  `alert_raised` after the last copied agent seq, up to `replicated_seq`),
  `next`/`done` (the push cursor), `failed` and `deliveries` (each row's
  `Delivery`: `pending`, `failed` with the error and tries, `pushed`,
  `quiet`; `done` for rows handled before migration 2). fleetd's pusher
  has no log: a failed push is recorded there, never dropped.
- `core::replica` (`agentd/replication.md`): the wire types of `/v1/replica`
  (`Push {epoch, agent, after, events: Vec<Row>, blobs, rewrites,
  agent_seq}`, `Accepted`/`Refusal` both with `last_hash`, `State`,
  `Reject`). fleetd's side is `Replica` (a log `Store` with the `steps`
  projection and a `replica` row): `accept` runs the checks in spec order
  (`wrong_agent`, `stale_epoch`, `behind`/`diverged` with an overlap check
  of resent rows, contiguous seqs, rewrites = the `events_purged` seqs,
  blob hash and size) and writes all in one transaction; `check_new` runs
  checks 1-3 against no replica, so fleetd makes a replica file only for a
  push that passes them; `restore` bumps
  the epoch; `restore_file(dest)` is `VACUUM INTO` with the new epoch and a
  `restores` row. agentd's side is `check_start` (before the first push),
  `batch` (rows, base64 blobs and rewrites after the cursor, within
  `batch_bytes`) and `resume` (after `diverged` to a resend: `check_start`
  against the refusal's row, so a purge since the first send is not a
  divergence). `file(data, agent)` is the replica's path, `running(path)`
  the definition version of its last `definition_loaded`, `binary(path)`
  the binary of its last `agentd_started`. `replica::read` is the
  dashboard's read-only reads of a replica file (no file: empty):
  `log_page(path, &LogFilter {kinds, text}, before, limit)` (newest first;
  `text` through `events_fts`), `event(path, seq, max)` (with each blob's
  head), `last`, `waiting` (inbox `pending`/`deferred`), `timers`.

`lib.rs` has one `pub mod` line per module, in alphabetical order. A new
module adds its own line.

### Log (`core::log`)

- `Store`: one agent's SQLite DB (`create`, `open`, `check_integrity`,
  `check_versions`, `migrate`, `append`, `append_all`, `transaction`, `read`,
  `tail`). `Lock` is the exclusive `flock` on `<data>/agentd.lock`.
- `EventKind`: every event kind with its typed payload (`log::payloads`). A
  payload change bumps its `v` in `kinds!` and adds an `Upcast`; rows are never
  rewritten. A new kind names its `KindGroup` there too (`in Steps`; none is
  `Other`): the dashboard log filters by group (`?group=`). `schema::MIGRATIONS` only add (a test enforces it). Payloads
  reuse `tools::{EffectPolicy, FileView, GitInfo}`; do not redefine them.
- `LogError::code()` is stable; agentd maps `not_found` 3, `conflict` 4,
  `log_too_new` 6, `db_corrupt` 7, others 1.
- Extension points: a `Projection` runs in each event's transaction;
  `Store::transaction` + `Tx::db()` write other tables (blobs) in the same
  transaction as events.
- Tool output (`log/outputs.rs`, `log/blobs.rs`): the step runner caps every
  tool result with `Outputs::cap_step` (full text to `<data>/outputs/`), then
  stores it with `Tx::output_body` in the `step_completed` transaction.
  Compaction calls `Tx::gc_blobs(new_head)` with `compaction_completed`, then
  `Outputs::gc` after the commit. `blob_ref` is the one place that knows which
  payloads refer to a blob (`step_completed` bodies, and the
  `subsession_seeded` prefix).
- Children (`core/children.md`, "Events"): the kinds `subsession_started`,
  `subsession_seeded`, `subagent_started`, `subagent_ended`
  (`log::payloads::children`); a log migration adds `agent.parent`
  (`Agent::parent`, `None` for an agent and for a log from before it).
  `Store::create_child(path, name, parent, clock)` writes it; a child's
  `name` is its path. `PauseBy::Parent` is the cascade's pause. Item
  families `subsession`, `subagent` and `parent` are in `ITEM_FAMILIES`.
- Projections (`log/projection.rs`): a `Projection` has a name, a version,
  its tables and their schema; `Store::add_projection` registers it. Projection
  tables are not migrations: `open_projections()` (startup step 6, and run
  before the first write after any `add_projection`) drops and rebuilds every
  projection from the log when a version differs (`projection_versions`).
  `rebuild_projections()`, and `projections_match_rebuild()` for invariant 9.
  Bump a projection's version whenever its schema or `apply` changes.
- Search (`log::fts`): the built-in `SearchIndex` projection, FTS5 table
  `events_fts` (rowid = seq). `fts::indexed_text` names, per kind, the text
  that is indexed. `Store::search(query, limit)`: every word must match, BM25 order.
- Alerts (`log/alerts.rs`): one `AlertRaised::<code>(..)` constructor per
  spec text. `Tx::raise` appends `alert_raised` and its `system` item in a
  caller's transaction; `Store::raise(alert, stderr)`
  commits it alone, then writes `AlertRaised::line()`. `DiskCheck` is
  `check_disk` (once a minute; `disk_low` once an hour, counted from the log;
  measured by a `Measure`: `DiskSpace::of` in agentd, a fixed value in tests).
- System items (`log/system.rs`): `Tx::receive_system(about_seq, body)`
  appends the `system` item for an event and its `wake_decided` (the
  verdict of `inbox::system_verdict` for the event's kind) in the caller's
  transaction. It is the only path for a `system` item.
- State (`core::state`, `core/state.md`): `state_versions` is a built-in
  projection, so every `Store` has it. `state::changed(db, hash, text,
  cause)` builds `state_changed` and leaves `text` out when an earlier
  version has the hash; `state::text(db, version)` resolves it. `init(tx,
  path)` is `agentd init`'s first version; `restore(db, path)` rewrites a
  missing file (startup only). `last(db)` is the newest version.
- Archive and search (`core::state`, M2): `Archive` is the built-in
  `archive` projection. Compaction appends items with
  `state::archive::add(tx, ArchiveAdded, source)` in its
  `compaction_completed` transaction. `state::search::search(db,
  &SearchQuery)` labels hits (`search::label`: `archive_added` → Archive,
  `compaction_completed` or an event whose source or step source has family
  `compaction` → Generated, R16), drops Generated unless
  `include_generated`, and folds every matching `state.md` version into one
  hit with `Earlier {count, first}`. `search::render` is the tool text
  (absolute + relative times). The `search` tool is `state::add_tool(registry,
  Arc<dyn Recall>, zone, limits.search_results)`; agentd passes
  `StoreRecall` over the shared store. Fork steps must use source
  `compaction:<started>` or their text is not labeled Generated.
- Control protocol (`core::control`, `agentd/channels/cli.md`): `Request`
  (NDJSON, tagged by `op`), `Answer {seq}`, `ErrorBody {error, code, hint}`,
  `Status`, `WireEvent` (the `follow` line; `event()` upcasts it back;
  `line(&zone)` is the `daffy log` line, `logline::agent`, also the
  dashboard's log),
  `paused(store)` (the pause state the loop also reads), `purge(store,
  match, reason)` (the `purge` op's checks over `Store::purge`, answer
  `Purged {seq, events}`) and `Chat` (followed events -> `daffy chat`
  lines). The server is agentd's, the client daffy's. The parent link's
  ops (`link_send`, `link_verify`, `link_hold`) are agentd's to agentd's:
  `control::apply_parent` is the `link_hold` pause by `Parent` (A13), which
  leaves an operator's pause alone.
- Rows (`log/row.rs`): `Row` is an `events` row as stored; `Row::hash` is
  the replication row hash. `Tx::insert_row` (a replica's write, with its
  own seq and ts), `Tx::rewrite`, `Store::rows(after, max_bytes)`.
  `Store::on_commit(f)` runs `f` after each commit (the replication wake).
  `Store::purge(match, reason)` (`log/purge.rs`, O16) rewrites payloads
  before the head, rebuilds every projection and appends `events_purged`
  in one transaction; it matches decoded string values only and fails with
  `PurgeError::Structure` when a rewrite would not decode.
  `Store::in_tail(match)` says whether the tail (its blobs too) still
  holds it; no blob is rewritten, and the replica's push runs
  `Tx::gc_blobs_at_head` when it brings a `compaction_completed`. Log migration 3 adds `restores`; `Store::restored()`
  is the restore the `system` item of the next start names.
- Readers (`guard`, `follow`, `status`) open their own `Store` and read
  projection tables through `Store::db()`. Only the writer writes.

### agentd

- `lib.rs`: the flags (`Cli`), and `BINARY` = `agentd <semver> (<commit>)`
  for `--version`, `agentd_started` and `status`. `build.rs` sets the
  commit: `DAFFY_COMMIT` (the flake passes `self.rev`; the Nix sandbox has
  no `.git`), else `git rev-parse --short=12 HEAD`, else `unknown`.
- `files` (`agentd/files.md`): `Tracker` implements `tools::Files`,
  `check(tx)` (step boundary) and `check_startup(tx)` (startup step
  "Files": `state::restore`, then `check`). `FilesTable` is the `files`
  projection; register `tracker.projection()` with `Store::add_projection`.
  `guard` reads through the tracker's own read `Store`. Every read of a
  tracked file (stat, hash, `state.md`'s bytes) is the tool user's:
  `ToolUser::stats`/`seen`/`bytes` (core `tools/disk.rs` holds the reads),
  never a read as agentd. Git info comes from the `git` binary; a missing
  or failing git is `git: None`.
- `channels::cli` (`agentd/channels/cli.md`): `CliChannel` is the `cli`
  `Channel` and the control socket (tokio; `Channel::start` binds
  `<data>/agentd.sock` 0660 (the unit sets group `daffy-op`), replaces a
  stale socket, checks the peer uid: `--operator`, else agentd's own; a
  peer with agentd's own uid that is not the operator may send only the
  link ops, and any other peer gets one `not_operator` line before the
  close).
  `send` goes to the `InboxHandle` given to `start`; `pause`, `resume`,
  `compact` go to the `Control` trait, which the loop implements through
  its writer task (`StoreControl` is the direct form over a shared store);
  `status` and `follow` read on their own `Store`. Startup step 8 builds it
  with `Config::of(data, binary, operator_uid)`; the loop calls `load(def)` at each
  boundary and `committed()` after each commit to wake `follow` streams
  (else they poll every `POLL`).
- `channels::slack` (`agentd/channels/slack.md`): `SlackChannel`. Slack
  calls go to `Config.slack_url` (`https://slack-<agent>.int.exe.xyz`, the
  integration adds the token; `web.rs`: form posts, 404 = no integration,
  429 retried after `Retry-After` up to 3 times). `send` resolves
  `#name`/`@U…`, checks the operator is a member (cached 60 s), posts with
  the key in `metadata`; `verify` reads `conversations.history`/`replies`
  from 1 min before `started`. The trait is sync: each call runs its
  future on a scoped thread with `Handle::block_on`, so it works from a
  tool thread and from recovery inside `block_on`. `start` spawns
  `inbound::run`: `auth.test` until it gives `bot()` (no item needed),
  long-poll `<fleetd>/v1/inbound`, `users.info` names
  (1 h), receive on a blocking thread, then ack; backoff 1 s to 60 s and
  `Downtime` → `channel_down` through `Config.alert`. Startup step 8
  (`channels()`) adds it to the router (fleetd URL from `--fleetd`; `slack`
  enabled without it exits 2 there; `Options.slack` replaces `slack_url`,
  so tests reach a fake or a closed port, never DNS); the loop calls
  `load(def)` at each boundary, which never stops the inbound task:
  startup step 15 starts it for every agent with `--fleetd` (not a
  child) whatever `channels.enabled` says, because the queue carries
  `procedure` notices too (daffy-fe3145). The task serves the kinds of
  the queue: `chat` items through `chat::item`, `slack` items through
  `slack::item`, `dashboard` items through
  `fleet::dashboard_channel::item`, `procedure` items through
  `fleet::procedures::notify::item`; an item of another kind is acked
  unread. `channel_down` names the first queue family enabled, none if
  neither is. `auth.test` waits while `slack` is not enabled. From
  daffy-4d0fb9 the task is `channels::inbound`, shared by the adapters that
  receive through fleetd (`fleetd/chat.md`, "Inbound queue").
- `channels::web` (`agentd/channels/web.md`): `WebChatChannel`. Addresses
  are `chat:dm/<agent>`, `chat:<room>` and `chat:<room>/<thread>`, and
  `operator` is `chat:dm/<this agent>`. `send` uploads each file to
  `POST /v1/chat/blob` and posts `POST /v1/chat/send` with the step's
  `IdemKey`, answering `SentId` `chat:<id>`; `verify` is
  `POST /v1/chat/verify`. Both go through the `fleetd` peer integration, so
  the VM holds no credential. `start` uses the shared inbound task, which
  downloads each attachment to `<data>/chat-in/<msg>/` before
  `inbox::receive`, so `read` in the same wake finds it, and acks after the
  commit. `files()` is true. Release 1 tolerates legacy `slack` fields
  (`tolerates_legacy_slack`).
- `channels::dashboard` (`fleetd/dashboard.md`): `DashboardChannel` over
  the `SlackChannel`, whose inbound task it starts (`SlackChannel::inbound`;
  no `--fleetd` exits 2 at step 8 as for `slack`). `send` is a no-op that
  returns the idempotency key as `SentId`; `verify` is `NotHappened`, so
  recovery reruns it (policy rerun). It does not run the contract suite:
  its medium is the agent's own log.

- The writer (`agentd/loop.md`, "one writer"): agentd opens one write
  `Store` and shares it as `Arc<Mutex<Store>>`. Every writer (the loop,
  `Inbox::receive` from a channel or the socket, `Control`, the timer
  tools' `Book`, the `Router`) locks it for one read or one transaction
  and never across an await, a tool effect or a hook. So an item, a pause
  or a timer commits while a step runs, also during model backoff; they
  wait at most one transaction. All projections live on that `Store`, so
  every write goes through it. Readers (`status`, `follow`, the tracker's
  guard) open their own connections.
- `definition` (`agentd/startup.md`, "Definition source"):
  `<data>/definition.toml`; `read`/`validate` add the checks the core
  leaves out (`name` vs the `agent` row, tools and channels of this binary
  (`TOOLS`, `CHANNELS`; a test matches `TOOLS` to the registry), hook
  paths, a `tools.workdir` and a `state.path` directory that
  `Env::tool_user` can write). `--tool-user`
  resolves to a `ToolUser` in `lib.rs` (with `TOOL_EXEC` and agentd's own
  binary for `tool-io`) and reaches the tools through `Env` and
  `defined::Parts`. `src/bin/tool_exec.rs` is `daffy-tool-exec`: the
  drop to the user of `/etc/daffy/tool-user`, then a change into
  `DAFFY_TOOL_CWD` as that user, then `exec` with the
  environment agentd passed in `DAFFY_TOOL_ENV` (secure-exec drops
  `TMPDIR` and the like); it shares only those two variables, the core's
  `tools::tool_env`, with agentd. `~` resolves to `HOME`; a relative `state.path` is under
  `tools.workdir`.
- `codemode` (`core/codemode.md`, "Process"): the child `agentd codemode`
  that runs one script, which agentd starts as `daffy-tool-exec <agentd>
  codemode`. `protocol` is its JSON lines (`start`/`result` in,
  `call`/`log`/`done` out; a `result` is `protocol::Answer::new(n,
  gateway::Answer)`, its `outcome` the core's `CallOutcome`). `sandbox::run` drives QuickJS (`rquickjs`) over
  a `Wire`: `prelude.js` adds only `execute`, `ToolError` and `console`,
  freezes `Date` at `now_ms`, seeds `Math.random` and drops the
  non-deterministic globals; the answer to call `n` settles only after
  calls `1..n-1`, each followed by every job it enabled, so the script
  sees the same order whatever order agentd answers in. `memory::Limited`
  (an allocator) holds `memory_max` and an interrupt stops the script on
  it or after `timeout_ms` of JavaScript. `done` goes out once the body
  settled and every call is answered. `RUNTIME` names the runtime for
  `gateway_call_started`; bump its `sandbox-<n>` with any change to the
  prelude or the order of answers. A start line with `plugin` in place of
  `script` runs a JS plug-in: the prelude with an empty script, then
  `plugin.js` (drops `execute` and `ToolError`, calls the source as a
  function of `input`, refuses a returned promise). `plugin::check` (the
  core's) compiles in agentd's process under a memory limit and a 1 s
  interrupt. The parent side: `tools` adds
  `codemode` and `search_tools` (`add_tools`, over a `Reach`: the
  `Gateway`, `None` without `--fleetd`, and the `Launch` of the child,
  `Env::codemode`; tests use `Launch::Thread`). `script::Script::run` reads
  the journal, starts the `child` (`TZ=UTC`, its own process group, killed
  at `tools.codemode.timeout`), decides each `call` by `Journal::decide`,
  commits `gateway_call_started` before the send and
  `gateway_call_completed` before the answer, keeps at most `parallel` in
  flight, and closes every call with no answer as `unknown` (invariant
  5). `gateway::Gateway` sends `POST /v1/tools/call` and `GET
  /v1/tools/search` and classes fleetd's answers (`core/step.md`, "Calls to
  fleetd"): it retries an unreachable fleetd with the timeout paused and
  raises `fleetd_unreachable` once per outage. A call waits until the
  replication task has pushed its `gateway_call_started` (a `watch` of
  the last seq fleetd accepted, from `replication::start`): fleetd's check
  2 takes a step it cannot find in an up-to-date replica for
  `not_logged`.
- `plugin` (`core/harness.md`, "Sandbox"): `Sandbox` is the core's
  `plugin::Runtime`: one codemode child per run (`Launch`, so
  `daffy-tool-exec <agentd> codemode` as the tool user), the console lines
  into `PluginRun.logs`, the `done` line to an output or a `PluginError`
  by its text, a `call` line or a crash as `runtime`, and a kill at the
  timeout counted from the spawn. `check_definition` gives the core's
  `plugin::check_definition` as lines (`definition::validate`, next to `check_paths`).
  `defined::hooks` gives the `Hooks` of each definition a `Sandbox` over
  `Env::codemode` and `plugins.memory_max`; `defined::context_fn`
  gives the context function (`context.js`) one too.
- `init` and `startup` (`agentd/startup.md`): `init(data)` makes the DB
  (exit 4 if it exists; no DB is left on failure). `start(Options,
  runtime)` runs the steps in order and returns the `Agent` or the failed
  step's `Exit` (`exit.rs`: code, check, error, hint; codes from `core::exit`). Step 0,
  the key, is `main`'s, before any thread. Step 9 (`startup/recover.rs`)
  runs `Runner::recover` with the last logged definition after the control
  socket starts and before `Inbox::open` (R14): items are received and
  wait. It runs in `block_in_place`, so `start` needs a multi-thread
  runtime. `down` is measured from the last event before this start.
- `subsession` (`core/children.md`, "Subsession"): `agentd subsession
  --data <dir>`. `create` refuses a directory with `agent.db` (exit 3,
  `not resumable`), reads the parent's `job.json` (`Job`, the contract
  with the start step), and makes the log (`Store::create_child`,
  `children::subsession::open`). `startup::start` then runs on
  `Options::subsession`: the job's definition in place of the file, the
  subsession's path as `name` (so `permit_child` applies), no
  `state::restore`, no background jobs (their units are named by step
  id), no definition sync. `agent/end.rs`: at the first `GoIdle`, or a
  pause by `Agentd`, the loop writes `result.json` (`children::Outcome`),
  waits until fleetd has every event, and `run()` returns (`Tick::Ended`).
- `proc` (`core/procedure.md`, "The runner"): `agentd proc --fleetd <url>
  [--tool-user <u>] [--root <dir>]` runs one pass. `fleet::Fleet` is the
  runner API (`Http`: blocking, retries unreached/5xx with no bound, but
  fleetd's own 5xx (its `{code}` body) only for `Backoff::give_up`
  (`GIVE_UP`, 5 min) in a row, then `Failure::Unavailable`, which stops
  the pass as `Failure::Stop` does on 409 `stale_pass`/`run_ended`); `runner::pass` drives the codemode child
  in procedure mode (`codemode/procedure.rs` + `procedure.js`: `agent`,
  `step`, `execute`, the run clock and seeded `Math.random`), reports each
  call and acts on fleetd's `Decided`, reports each outcome before the
  child's answer, holds console lines while replaying, heartbeats, and
  reports the run's end (`RunEnd`). `call::Calls` runs an agent call
  (`Processes`: `agentd proc-call --data <dir>`, hidden, in a process
  group of its own, whose `call::create` makes the log as `init::child`
  and runs the subsession loop on `Options::subsession` with
  `Ending::new`, the procedure profile: `next()` with `Now::procedure`
  compacts on `Threshold` only, and its `PauseFull` at
  `compaction.max_tokens` fails the call; once it exits, `call::push_log`
  drains the rest of its log to fleetd with `replication::Link::drain`
  before the call's end is reported); a crash reports the call again for
  `RunAgain`, a second is `call_failed`. `Calls::stop` at the pass's
  end kills every running call's group and refuses new ones; a call it
  killed is not reported. Tests: `agent/tests/procedure.rs` (a fake
  fleetd on core `decide`), `agent/tests/proc_call.rs` (the profile's
  compaction), `proc/call.rs` (the kill).
- `children` (`core/children.md`, "Tools", "Subsession"): a parent's
  subsessions. `Subsessions` owns `<data>/sub/<step_id>/` and the units
  `daffy-sub-[<name>-]<step_id>` (`Units::start_subsession`; with a tool
  user through the root helper `daffy-sub-start@<instance>`, which runs
  `agentd sub-start`, `systemd/sub.rs`); `on_vm()` counts the running
  subsessions of the whole VM for the A21 cap. `tools`: `spawn_subsession`
  (Verify: its unit or its `job.json`; checks, cap, `git worktree add` as
  the tool user, under a `.daffy/` that ignores itself (`children/worktree.rs`), seed, `subsession_started`, then the unit), `end_child`
  (writes `ended.json`, then stops the unit) and `list_children`.
  `watch`: one poll gives each `subsession_started` whose spawn step
  completed and whose unit is gone its one `subsession:<step_id>` item
  (`result.json`, else `ended.json`, else `lost`; one of those files or
  the log there but unreadable is a line, and the item waits for a poll
  that reads them) and freezes or thaws the
  running units from `control::paused`; `clean` removes a data directory
  whose item is in the log once fleetd's `GET /v1/replica/state` for the
  child's path reaches its last seq (no fleetd: it stays). Only no
  `agent.db` is no log (`children::log_of`: `Store::open`'s `not_found`);
  a log that is there but does not open or read keeps the directory and
  is a line with its code. Startup step 11
  polls once, then a thread polls every `POLL` and cleans every
  `CLEAN_EVERY` polls.
- `children` (`core/children.md`, "Subagent"): a parent's subagents.
  `children::subagent` (core) makes the definition (`<parent>/<name>`,
  defaults `operator.address = "parent"`, `channels.enabled = ["parent"]`,
  `state.path` `state-<name>.md` beside the parent's; a limit or
  `children.max_*` left out whose default is over the parent's gets the
  parent's value, from `subset::over`, written into the text that fleetd
  checks; then `subset`), reads
  `subagent_started`/`subagent_ended` (`subagents`, `running`) and builds
  the link's items (`link_item`: a subagent's text cut at
  `children.result_max`, A22). agentd's `children/spawn.rs` is
  `spawn_subagent` (Verify: the `subagent_started` of its step): checks,
  cap (`children.max_subagents`), a worktree on branch
  `agent/<parent>/<name>/main` (not `agent/<parent>/<name>`, which would
  clash with its own subsessions' `.../sub-<n>` branches), the save in
  fleetd (`children::subagent::save`, `PUT /v1/children/<name>/definition`),
  `<data>/children/<name>/` (0710) with `definition.toml`, the seeded
  `state.md`, the log (`init::child`, with the `prompt` as its first
  item), `subagent_started`, then
  `Units::start_subagent` (`daffy-child@<name>`, which runs `agentd
  --parent <agent>` on that directory: `check_parent` holds the log's
  `agent.parent` to it). A spawn on a running name saves a new version,
  which the subagent's sync loads. `end_child <name>` stops the unit and
  appends `subagent_ended`. `watch` restarts a running subagent whose unit
  is gone at startup, cascades the parent's pause to each subagent's
  socket (`link_hold`), and removes an ended one's directory once fleetd
  has its log and none of its subsessions is left.
- `channels::link` (`core/children.md`, "Parent link"): `LinkChannel` is
  both ends of the link, the `parent` adapter of a subagent (its parent's
  socket is `<data>/../../agentd.sock`) and the `subagent` adapter of an
  agent (`<data>/children/<name>/agentd.sock`). A `send` is one blocking
  `link_send` line; the receiving socket server makes one item with
  `link::receive`, deduped by the step's key, and `link_verify` finds it.
  The link's addresses need no `channels.enabled` entry
  (`subagent::links` adds them to the allowed addresses).
- Background jobs: `Env::units` is `Systemd` on Linux, `None` elsewhere;
  `Env::jobs(data)` and the `Subsessions` reach the registry through
  `defined::Effects` (built once at startup, kept in `Agent::effects`). Startup
  step 11 runs one `agent::jobs::poll` (items wait for `Inbox::open`), then
  a thread polls every `POLL` and receives items through `Shared` like a
  channel; it ends when the agent stops or is dropped.
- `agent` (`agentd/loop.md`): `next(store, def, version, file)` is the
  pure decision over `Facts::of(store)` (one scan of the head's tail).
  A `Compact` or `CallModel` (and the `Idle` compaction) on a context at
  `compaction.max_tokens` becomes `PauseFull`: `agent_paused{Agentd}`,
  with `paused` for a durable agent in the same transaction, none for a
  procedure call (`next::at_max` is the one test).
  `Agent::tick()` is one boundary (pre-checks, `next()`, the action);
  `run()` ticks and, when idle or paused, waits for a wake (`Shared`:
  item, control op, stop), the next timer, or `POLL` (1 s: the definition
  file and the clock). `Defined` is everything built from the definition
  in effect; `LoadDefinition` replaces it at a boundary. `Shared` is the
  half that other tasks hold: `InboxHandle`, `Control`, `request_stop`
  (SIGTERM; after `loop.stop_grace` with a step still running it writes
  `agentd_stopping` and ends the process).
- `agent::sync` (`fleetd/definitions.md`, "The sync task in agentd"):
  with `--fleetd <url>`, startup spawns one task that long-polls
  `GET <url>/definition?after=<n>`, writes each new text atomically (0640)
  for the loop's file check to load, and every `definition.check_every`
  rewrites a file that differs from the last synced text
  (`definition_overwritten`). Its first request asks `after=<n-1>`, so the
  text of the version in effect is synced and checked at start too.
  fleetd down keeps the file and retries.
  `sync::spawn_all` also spawns `agent::commands`: it long-polls `GET
  <url>/v1/control?after&wait`, applies each command with
  `control::apply_command` (a pause or resume by `fleetd`, whose resume
  never clears an operator's pause, or by `operator`, as `daffy pause` /
  `daffy resume`) or, for `compact`, `Control::compact(false)` (an
  `Operator` compaction at the next boundary), and acks it with the seq of
  its effect.
- `relay` (`agentd/git.md`, "Relay"): `agentd git-relay --listen
  <loopback addr> --upstream <url>`, its own process (no agent, no DB).
  `Relay::new(upstream, agent, journal)` + `serve(listener, relay)`: an
  axum fallback asks `core::relay::allowed`, then sends the request with
  reqwest to `<upstream><path>?<query>` (no redirects, no proxy; `Host`
  from the URL), copying only the `REQUEST` headers and passing back only
  the `RESPONSE` ones. `body.rs`: `Upload` (axum's body made `Sync` for
  reqwest) and `Download` stream frame by frame and count bytes; the
  journal line is written when `Download` drops (end, or git gone);
  `Upload` fails past `UPLOAD` (2 GiB) and the request gets `413`.
  `limit.rs`: the listener takes a connection only with one of
  `CONNECTIONS` (32) semaphore permits, and `Idle` fails a read or write
  once it waited `IDLE` (10 min); reqwest has the same `read_timeout`.
  Tests run `git http-backend` behind a fake upstream.
- `replication.rs` (`agentd/replication.md`): with `--fleetd <url>`,
  startup step 8 spawns the replication task. It reads on its own `Store`,
  is woken by `Store::on_commit` and the heartbeat, pushes `batch`es and
  takes fleetd's answer as its cursor, backs off 1 s to 60 s, raises
  `replication_lag` and `replication_rejected` (after which it never sends,
  also across restarts), and ends with the agent (`Weak<Shared>`). It
  publishes the last seq fleetd accepted on a `watch` channel, which
  `codemode`'s gateway calls wait on.

### fleetd

- `start(Options) -> Fleetd` (`start.rs`, `fleetd/supervision.md` "Start"):
  1 lock (no data dir 3, held 4), 2 open + `check_integrity` + migrate
  every feature's `Schema` (fail 7), 3 each feature's `recover`, 4
  `fleetd_started{binary, down_ms}`, 5 mount the features, bind the socket
  and both ports, 6 spawn the features' tasks. `Fleetd::stop` starts the
  stop (`Fleet::stop`) and drains the ports (`serve.rs`, "Stop": no new
  connection, requests in flight get `Settings::drain`, then cut), then
  aborts the socket and the tasks. A wait that would outlast the drain
  ends on `Fleet::stopping`: each long-poll waits through `Fleet::wait`
  (false at its deadline or the stop: 204), and a dashboard stream's
  loop returns on it.
  `exit.rs` has the codes. Flags: `--data` (default
  `/var/lib/fleetd`), `--listen` (`0.0.0.0:8000`), `--public-listen`
  (`0.0.0.0:8001`), `--operator <user>` (the socket's one peer uid;
  default fleetd's own), and `Settings`: `--public-url` (default
  `https://<hostname>.exe.xyz`), `--slack-url`, `--exe-api-url`,
  `--upstream` (the `llm` integration's `/openrouter/v1/messages`),
  `--replica-wait` (`5s`), `--vm-poll` (`60s`), `--silent-after` (`90s`),
  `--alert-quiet` (`10m`), `--notify-url` (the `notify` integration),
  `--disk-alert` (`10%`), `--operators <id,...>` (`daffy.fleet.operators`,
  default none; `settings` merges in `<data>/operators` at start through
  `fleet::auth::Operators`, an entry `<id>` or `<id> ro`, `ro` winning),
  `--dashboard-url` (default
  `https://<hostname>.exe.xyz:8000`), and the dashboard's
  `--dashboard-page-events` (`200`), `--dashboard-ping` (`15s`, over 0),
  `--dashboard-file-max` (`256KB`), `--dashboard-dir-max` (`1000`),
  `--dashboard-max-text` (`64KB`), `--dashboard-clamp-lines` (`12`, 3 or
  more), `--dashboard-page-rows` (`50`), `--dashboard-json-collapse`
  (`1KB`) (`Settings::page_events`, `ping`, `file_max`, `dir_max`,
  `max_text`, `clamp_lines`, `page_rows`, `json_collapse`), and chat's
  `--chat-max-text` (`64KB`, `daffy.fleet.chatMaxText`, `Settings::chat_max_text`;
  `fleetd/chat.md`, "post"), and the gateway's
  `--gateway-call-timeout` (`120s`, over 0), `--gateway-max-result`
  (`256KB`), `--gateway-refresh-every` (`24h`, over 0) and
  `--gateway-backend-hosts <host,...>` (`*.int.exe.xyz`)
  (`Settings::call_timeout`, `max_result`, `refresh_every`,
  `backend_hosts`), and the `fleet` backend's `--fleet-tools-max-rows`
  (`200`, `fleet_tools.max_rows`; `fleetd/fleet-tools.md`, "Config";
  `Settings::fleet_tools_max_rows`).
  The GitHub App's flags (`fleetd/github-app.md`, "NixOS options"):
  `--github-app-id` (none: no App), `--github-api-url`, `--github-git-url`,
  `--github-refresh-before` (`10m`), `--github-gateway-permissions
  <name=read|write,...>` and `--github-mcp-hosts` (`Settings::github`, a
  `github_app::Config`; its `credentials` is `$CREDENTIALS_DIRECTORY`).
- `github_app/` (`fleetd/github-app.md`): `Key` (PKCS#1 or PKCS#8 PEM,
  ring; its `Debug` is `<redacted>`), `jwt(app_id, key, now)` (RS256,
  `iat` now - 60 s, `exp` now + 9 min), `GitHub` (installation ids from
  `GET /app/installations`, `access_token(scope)`, `revoke`), `Tokens`
  (the cache by `Scope`, single-flight per scope, `refresh_before`) and
  `App` (the cache over `Recorded`, which writes `github_token_minted` /
  `github_mint_failed` and raises `github_app_down` once per outage).
  `features/github.rs` loads the key at start (else `github_app_no_key`)
  and keeps the one `App` (`features::github::app(fleet)`).
  `github_app/check.rs` is `fleetd github-app check` (Q-A, Q-D live):
  `run` sends argv to it when the first argument is `github-app`.
- `notify.rs`: `Notify::push(text)` posts one alert as text to the
  `notify` integration. Tests point it at a fake.
- `exe_api.rs`: `ExeApi::exec(command)` posts a command line to the
  `daffy-exe-api` integration's `/exec` with `Accept: application/x-ndjson`
  and returns stdout if it exited 0; else `ExecError::Exit` (code, stderr
  tail) or `ExecError::Api` (no answer, refused, cut off). Its error text
  never holds the command (it may hold a secret). `ExeApi::run(command)
  -> Exited {code, stdout, stderr}` keeps the stdout of a non-zero exit
  (for `daffy files --json`'s error envelope). exe.dev's exec shell
  has no NixOS `PATH`: a command on a VM names its binary under
  `exe_api::SW` (or `/run/wrappers/bin` for `sudo`).
- `Fleet` (`fleet.rs`): what a feature gets at mount. `write(f)` runs `f`
  on the one writer (`Mutex<FleetDb>`; never across an await: wrap it in
  `blocking`), `reader()` opens a connection of its own (long-polls),
  `clock()`, `data()`, `settings()`, `shared::<T>(init)` (one `Arc<T>`
  per type for the process: state a feature's mount and its dashboard
  pages share, such as `supervision::Sup::of`), `changes()` (`changes.rs`:
  a `watch` for `fleet.db`, set after a `write` that changed a row, one
  per replica, set by replication after an accepted push moves
  `replicated_seq`, and one per agent's tree, set by the same commits of
  the agent and its children; `wake(Reads::One | Tree | All)` waits on
  `fleet.db` and that replica, that tree or any).
  `error_body(&FleetError)` is the `{error, code, hint}`.
- `http.rs`: port 8000 nests every feature's agent routes under `/v1` and
  merges their dashboard routes (`Parts::dashboard`) at the root. The
  `features/auth` layer runs on every path before routing, so no path,
  known or not, answers the wrong caller: no `X-Exedev-Source-Vm` on `/v1`
  is 401, an agent on a dashboard path 403 `agent_not_allowed`, a person
  not in `--operators` a 401/403 page. Agent handlers take
  `http::Caller(AgentName)`, dashboard handlers `auth::Operator(User)`;
  `attribution::path(vm, headers)` is the caller's `x-daffy-agent` path
  (the VM's agent or a descendant, else the `wrong_agent` text); the
  model proxy, the gateway and the replica routes take `http::Vm`, an
  agent's VM or a run's;
  `http::error(status, &body)` answers errors. Port 8001 serves only public routes; every other path,
  `/v1` too, is 404. Live proof of the edge header is `vm-live`'s.
- `socket.rs`: `<data>/fleetd.sock`, 0660 (the unit sets group
  `daffy-op`), stale socket replaced, peer uid = `--operator`, else one
  `not_operator` line (hint: run daffy as the operator, without sudo) and a
  close, unread. NDJSON as agentd's socket; each line's `op` picks a feature's
  handler, `{error, code, hint}` otherwise.
- `features/auth.rs`: not a `Feature` (no table, no route): the layer
  `http::private` puts on port 8000. It sorts the caller, asks
  `fleet::auth::allow`, puts the `AgentName` or `User` in the request,
  appends `login_refused` for a refused login before it answers, and adds
  `Cache-Control: no-store`, the CSP, `nosniff` and `Referrer-Policy` to
  every answer outside `/v1`. Its 401/403 page is the dashboard's frame
  with no menu (`dashboard::page::render(head, None, ..)`: its theme link
  goes back to `/`) around artboard `Login`'s box (`.login`). `html.rs` has
  `escape`: every text from the DB, a header or a request goes through it.
- `features/dashboard/` (`fleetd/dashboard.md`): no table. `ui/`
  (`fleetd/dashboard-design.md`, "Components") is the one place that
  writes the components' markup and class names: a page gives data and
  each value's `ui::Kind` (`Ident`, `Num`, `Time`, `Status`, `Prose`,
  `Code`, which sets the class and so the wrapping) and gets `ui::Html`
  back, escaped inside. `ui::Value` is text, markup or absent (`-`
  gray). Builders: `table::Table` (`.col(head, kind)`, `.wide_col`,
  `.rows([Row::new().id(..).state(..).cell(..)])`, `.empty(text)`;
  striped past three rows, no rows one gray line with the table's id),
  `kv::KeyValues` (`Item::new(label, kind, value).note(..).changed(..)`,
  `dl.kv`), `two_pane(main, side)` (`.cols`; both panes `Html`, so a pane is builders' markup only), `block::{section, heading, h2, title, h1, list}` (a page with no agent head titles itself with `h1`), `text::{prose, code,
  code_whole}` and `clamp(text, kind)` (`dashboard.clamp_lines`), `json::{view, raw, blob}` (the JSON
  view), `log::LogBlock` (the log block), `log::TextBlock` (plain text lines: a run's log), `inline::opens` (a value that opens to its whole), `notice::{note, alert, error,
  status}` over a `notice::Line` (text escaped part by part, with bold,
  the red lead, code, links and a list: the notices `div.box` and the
  status line `p.status`; `error_box` and `alert_box` are its alert)
  and `frame` (the page frame:
  the site bar of `page::render`, and `title`, `tabs`, `count`, `note`
  for the title line and tabs of a page under an agent, a child or a
  procedure). The builders read `dashboard.clamp_lines` and
  `dashboard.json_collapse` from `ui::limits`, a task-local that
  `dashboard::limits` (a layer on every dashboard route in
  `http::private`) sets from `Settings`; the dashboard's own `blocking`
  and `limits::spawn` (a live stream's task) carry it on: the raw
  `crate::blocking`, `tokio::spawn`, `spawn_blocking` and
  `thread::spawn` are `clippy::disallowed_methods` in the dashboard
  module tree (`clippy.toml`; the lint is off elsewhere in the workspace); outside a request the
  defaults hold. `ui::page_rows(settings)` is `dashboard.page_rows`
  capped by `page_events`. `daffy.css` holds the layout tokens
  (`--s1`…`--s5`, `--measure`, the pane minimums) and one rule group per
  component after the page rules. `ui::chart` holds the chart builders
  (`columns::Columns`, `bars::Bars`, `heat::Heat`, `timeline::Timeline`,
  `xy::{Line, Scatter}`, `parts::{Segments, meter}`, `spark::spark`,
  `range::range_line`) on
  one `Frame` (`figure.chart`, `.mini`, its span of the twelve-column
  `row`): a page gives `Series` and what each stands for (`Ent`: the
  measure, a status, or an entity of a `Family`, whose hue is fixed); the
  builder picks the scale, labels, hues and every mark's `title`; marks
  are SVG attributes in percent, never a `style` attribute. Pages move onto it one at a time (plan
  pl-a3042e): `primitives::fields` and the Tools page's `tools-recent`
  and `tools-enabled` so far. The dashboard's `charts` module draws the
  chart rows of `/`, `/alerts`, `/inbox` and `/events` from the core's
  reads (`Ranged`: a page's `?days=` and window); their streams carry
  the range, so a live patch of the agents table keeps its spark. A
  primitive page's rows are `charts::primitive(.., replica, (tab, range),
  rows)` with the page's own `charts/<page>.rs` (`context`, `model`,
  `trigger`, `tools`, `harness`; `children` has no range), under the
  page's notices and status line, above its tables; chart rows are no
  live part. `page.rs` is the request's part of
  the frame of every page: `render(&Head {settings, now, theme, user},
  Option<&Nav {path, counts}>, title, main)` gives the site bar (the fleet
  name from `--dashboard-url` as a link to `/`, with `Nav` the menu Fleet |
  Inbox (n) | Alerts (n) | Events | Definitions | Procedures | Tools, the
  counts as badges, then host, time, `live` with `data-ping-ms`, the theme
  link, user, sign-out form to `/__exe.dev/logout`; `dashboard-design.md`,
  "Page frame"). Only a page of the menu itself marks its item;
  `heads.rs`: `agent_head(agent, &AgentHead, &Status, Tab)` starts each agent page's `<main>`
  with the title line (Fleet, the agent, its status from
  `views::agent_status`, its role) and the tabs (Overview … Children (n),
  from `views::agent_head`), `child_head` a child page's (Fleet > `<a>` >
  Children > each segment of `<c>`, then its status and kind, its own
  tabs); a procedure's pages have the same layers (`procs::head`);
  `Theme::of(headers)` reads the `theme` cookie (default dark); `html()`
  answers it. A page renders only its `<main>` and calls `Dash::page`,
  which reads `fleet::dashboard::counts` (`?` when they fail). Routes:
  `GET /` (`fleet_page.rs`: summary, kill switch, budget, open alerts, the
  agents table in `Status::rank` order, row and status tones by
  `fleet_page::tone`),
  an agent's pages (M9), each an `AgentPage` (`pages.rs`: its `Tab`, its
  `main`, its live parts, its controls, the list it follows) in a module
  of its own, listed in `pages::ALL`, which mounts `GET
  /agents/{agent}<tab path>` and its `…/stream`: `overview/` (`GET
  /agents/{agent}`: alert boxes, the summary and the Control fieldset,
  one cell per primitive from `fleet::dashboard::overview` over the five
  views, all or none with one error box, the last 10 log lines, the
  phone's send box), `agent.rs` (`/log`: the log by
  `replica::read::log_page` with `kind`/`q`/`before`, and
  `/events/{seq}`: the `WireEvent` JSON and blob heads), `context.rs`
  (`/context?before`: the request by part from `context_view`, a
  context function's blocks as their own rows, the tail by
  `dashboard::tail`, compaction, the next compaction, `state.md` from the
  replica, the files in view), `model.rs` (`model_view`: the running
  model, the last 24 h by path, the budget, the agent's calls) and
  `tools/agent.rs` (`/tools`: `tools_view`'s steps in flight,
  background jobs, recent tool steps and enabled tools, then the
  gateway's grants, grant form and calls). `trigger.rs` adds the Trigger
  page's own parts (the "Woke on" status line, timers, channels, fields, from
  `trigger_view`) to the inbox page that `inbox.rs` serves at
  `/trigger`. `primitives.rs`
  opens a subject's replica and effective definition for them, reads the
  five views and renders the "Definition fields" (a `ui` key-value list). A new page is one module with
  its `AgentPage` and one entry in `pages::ALL` (and `heads::Tab`); a
  child's too when the page renders for any `Subject` (`pages::CHILD`).
  `moved.rs`: the M4 paths answer 301 to their page with the query kept
  (`/inbox` → `/trigger`, `/definition` → `/harness`, `/files` →
  `/context/files`, `/agents/{agent}?kind|q|before` → `/log`), their
  streams 204; posts keep their paths. An agent not in `agents` is
  `not_found`. `lists.rs`: `GET /inbox`,
  `/alerts`, `/events?before`, `/definitions`. `chat/` is the web UI of
  `fleetd/chat.md` (`fleetd/dashboard.md`, "Chat (`/chat/*`)"): `GET /chat`
  (the DM and room lists with unread counts), `/chat/dm/{agent}`,
  `/chat/rooms/{room}`, `/chat/rooms/{room}/{thread}` and
  `/chat/blobs/{hash}` (inline image or download, by `chat::blob_display`),
  each with its `…/stream`; the composer posts to its page, `read.rs` moves
  `chat_reads`, and the redact form answers with the `daffy purge` reminder.
  A body is `chat::render` (`TextRender::SafeMarkdown`): server-side, every
  value escaped, no raw HTML, no `Html::trusted`. The menu's `Chat (n)` is
  `chat::unread` for the operator. The agent log, a child's
  log, a procedure call's log and `/events` are `ui::log::LogBlock`s
  (`logline` lines, each a grid row whose detail wraps in its own column,
  the column titles on top, the lines in the element the stream follows). `views.rs` gathers each
  value from its one source (supervision's `View`, the replica, `fleet.db`,
  `calls::daily_cost`). `GET /static/daffy.css`
  (`daffy.css`, `include_str!`: dark/light on `<html data-theme>`, under
  700 px `.wide` columns hide, `.cols` stack, buttons 40 px), `GET
  /theme?set&back` (303 to `back` if it is a local path, else `/`, with
  `theme=<t>; Path=/; Max-Age=31536000; SameSite=Strict`).
  `definition/` is the Harness page, `/agents/<a>/harness` (`view.rs`:
  `harness.rs`'s parts from `harness_view` (runtime, loop with Clear per
  poisoned step, one row per hook with its last verdict, a JS hook's
  source and run, the `context.js` source; a failed read is an error box
  above a working editor), a
  note of the running and latest versions, then one column: the
  "Definition fields", the other agents' running and latest versions,
  the latest text with `base`, the diff running to latest and the
  versions with revert buttons) and
  its posts `…/validate` (200 with the result), `…/definition` (`save_on`
  by `User::actor()`: 303, or 409 with the text kept, the error box and,
  for a stale `base`, the diff from `base` and `base` = the latest) and
  `…/revert` (`revert_by`); a textarea's CRLF is saved as LF. The
  definitions feature mounts it, so a save wakes the sync long-polls.
  `dashboard::not_found` is port 8000's fallback for an operator on a
  dashboard path: 404 with the menu, `There is no agent <a>.` (or `page`)
  and the list of agents; every other unmatched request gets the JSON 404.
  `children.rs` (M7): `GET /agents/{agent}/children` (the table of
  `supervision::children::list` over 24 h, a subagent's subsessions under
  it, lost and failed rows `bad`) and `/agents/{agent}/children/{*rest}`,
  which routes a child's pages (M9, "Child pages"): `<c><tab path>` is
  an `AgentPage` of `pages::CHILD` rendered for the child's
  `Subject` (Context, Model and Tools are the agent's modules; Overview,
  Trigger, Harness and Log are `child/`'s), `<c>/context/files` the
  files page (`files::show` over a `Subject`), `<c>/events/<seq>` (as
  the agent event page), `<c>?before` a 301 to `<c>/log`, and each
  `…/stream`; no form. `who.rs` is whose page it is: a subject's paths,
  its head (an agent's, or a child's breadcrumb and own menu) and the
  `Read only: act through <a>.` line a child page has in place of each
  of the agent's forms; for a run's agent call (`Subject::run_call`) its
  paths are under `/runs/<id>/calls/<c>`, its head is `procs::call_head`,
  and it has no files page. A page's `main` answers `None` for a child the
  agent does not have, or a call not in its run's journal (404).
  `inbox.rs`: `GET /agents/{agent}/trigger` (the `transcript` and the send
  box with a fresh `msg_id`, disabled with the fix while the running
  definition lacks `dashboard`, the items and the timers) and `POST
  /agents/{agent}/send` (`Form`: `dashboard_channel::send` on the writer,
  then `Fleet::queued()` wakes the agent's `/v1/inbound` long-poll; 303 to
  the Trigger page, or 409 with the
  page, an error box and the text and `msg_id` kept).
  `live/`: each page's SSE stream, `<path>/stream` (`/stream` for `/`),
  and `GET /static/dash.js` (`dash.js`, `include_str!`, loaded by every
  page with `Nav`). A stream renders the whole page with the page's own
  `main` and `page::render` on each wake (at most every 250 ms), finds its
  parts by `id` in that HTML (`live/parts.rs`) and sends a `patch`
  (`replace`, `prepend`, `remove`) per changed part: fixed ids, tables by
  row (`agent-`, `item-`, `alert-`, `def-`, `tool-`), and the `data-follow` list
  (`log` `ev-<seq>`, `events` `event-<seq>`) whose new items are
  prepended with `id: <seq>`; `Last-Event-ID` or `?after=` resumes, and
  `?before=` follows nothing. Each agent page also replaces its title line's
  and tabs' live parts, `heads::LIVE` (status, role, Trigger (n), Harness
  vN, Children (n)). A new live part needs only an `id` in the page's HTML and
  an entry in `Page::spec` (for an `AgentPage`, in its `parts`).
  Actions (`fleetd/dashboard.md`, "Actions"): `forms.rs` renders each
  form, pure (each carries `back`); the pages put them in their `<main>`:
  the Fleet page the kill switch, budget and bulk (each row's checkbox),
  the Overview its controls and, in a poisoned step's alert box, its
  clear (`views::AgentView` reads `paused` and `poisoned::alerts`), Alerts
  the ack form (each open row's checkbox). `post.rs` is the machinery of
  every POST: `Post` (the operator and the form's fields),
  `see_other(back)` (303 to a local path) and `conflict` (409: the page).
  A refusal renders the real page of what it is on (`fleet_page::main`,
  `overview::main`, `lists::alerts_main`, each taking `top`, the error box
  under the title; if that read fails, the box, the read's error and a
  Back link). `actions.rs`
  serves `POST /fleet/{kill,unkill,budget,bulk}`,
  `/agents/{agent}/{pause,resume,compact,hold,release,stop,start}`,
  `/agents/{agent}/poisoned/{step}/clear` and `/alerts/ack`, each by
  `User::actor()`; the supervision feature mounts them with its
  `Control` (the `Sup` of `stop`/`start`, and the wake of the long-polls).
  `files/` is `GET /agents/{agent}/context/files?path=<p>` on its own state
  (`Dash`, `ExeApi`; an unknown agent is `agent::known`'s `not_found`):
  `run.rs` runs `ssh <a> /run/wrappers/bin/sudo -n -u agent
  .../daffy files ls --path-b64 <b64> --limit <dir_max> --json` (on
  `invalid`, `cat ... --max <file_max>`) and maps a failure to `daffy
  files`'s code, `exe_api_down`, `vm_<state>` (asks `ls --json` after a
  command that did not run) or `error`; the page marks each viewed file
  from `files::context` and has no form.
  `tools/` (`fleetd/dashboard.md`, "Tools"): `GET /tools?q` (backends
  with Refresh and Remove, the add-backend form, the catalog by
  `gateway::admin::catalog`) and `GET /agents/{agent}/tools` (grants with
  Revoke, the grant form with a `<datalist>` picker, the last 50 calls),
  and their posts (`tools/actions.rs`): `/tools/backends` and
  `/tools/backends/{b}/refresh` through the gateway feature's
  `backends::add`/`refresh`, `/tools/backends/{b}/remove` and
  `/agents/{agent}/tools/{grant,revoke}` through `gateway::admin`, each by
  `User::actor()`; a refusal is 409 with the page and the error box, the
  hints in the page's words (`tools::refusal`). The dashboard mounts them:
  a write wakes the streams through `fleet.db`'s watch.
- `features/definitions.rs`: the `agents` table's owner. `GET
  /v1/definition?after&wait` (200 the newer latest of the
  `x-daffy-agent` path, 204 at `wait` or the stop, 404 for a name not in `agents` or a
  subsession path, 403 `wrong_agent`), `PUT /v1/children/{name}/definition`
  (the VM's agent only, 403 otherwise; 422 `invalid` with `errors`), ops `def_add`, `def_push`, `def_revert`,
  `def_show`, `def_log`, `def_diff`, and the dashboard's editor routes
  (`dashboard::definition::routes(fleet, saved)`, which share the
  long-polls' `Notify`). `definitions::unknown(fleet, agent)`
  is the 404 for other features' agent routes. `def_log`'s `running` is
  `replica::running` of the agent's replica file; `def_push` and
  `def_revert` answer `warning`, which is
  `definitions::older_binary(agent, replica::binary(..), BINARY)`.
- `features/procedures.rs` (`fleetd/procedures.md`): two features.
  `FEATURE` owns `procedures::SCHEMA` and the ops `proc_add`, `proc_push`,
  `proc_revert`, `proc_show`, `proc_log`, `proc_diff`, `proc_rm`,
  `proc_ls`, `proc_enable`, `proc_disable`, `proc_runs`, `proc_status`
  (the run, its passes and its journal), `proc_logs` (`{run, after}` →
  `{lines, next, more, ended}`, at most 1000 lines an ask), by `operator`, over `fleet::procedures` with the default `Rules`.
  `RUNS` owns `procedure::runs::SCHEMA` and mounts nothing; it starts
  after `FEATURE` because `runs.procedure` refers to `procedures(name)`.
  Nothing here queues a run or makes a VM.
- `features/replication/` (`agentd/replication.md`): one `Replica` per
  log in `<data>/replicas/<path>.db`, the `x-daffy-agent` path (a child's
  under `replicas/<agent>/`; dirs 0700, files 0600), each with
  its own mutex on a blocking thread. `POST /v1/replica` (200, 409
  `Refusal`, 400 `invalid`, 507 disk full), `GET /v1/replica/state`, `GET
  /v1/replica/restore` (the file once `restore` ran, else 409); callers
  not in `agents` get 404. Ops `restore` (`restore_started`, then the new
  epoch) and `replica_rebuild` (`replica_rebuilt`, an empty replica with
  the same epoch). A task raises, through `supervision::raise`,
  `replication_lag` once per episode for an agent not heard from, or
  behind in time (`ops::Behind`, a lower bound kept in memory), for its
  `replication.lag_alert` (from its latest saved definition; 2 minutes if
  that does not parse), and `replica_corrupt` once per episode for
  a replica that fails to open or read (`replica::is_corrupt`; the handle
  is closed so the next look opens it again).
- `features/proxy/` (`fleetd/model-proxy.md`): `POST /v1/messages`.
  `definitions::unknown` (404, no row), `proxy::gate` on a reader, then
  polls the replica file read-only (its writer is replication) every 20 ms
  until `replicated_seq` >= `x-daffy-step` or `replica_wait` (503, no
  `x-daffy-upstream`), then `proxy::admit` (with `x-daffy-attempt`, if
  sent): `proxy::check` and `calls::start` in one write transaction on
  the writer, so a call in flight counts `calls::IN_FLIGHT` against the
  next calls' budgets (daffy-088544); again every 20 ms while it is
  `Pending`, until the same deadline
  (then 503). A refusal is 403 with
  `x-daffy-refused: 1` and `Refusal::body()`. `forward.rs` takes the body
  as `Bytes` and sends those bytes (never a re-encoded value) with only
  `proxy::FORWARDED` headers; a pump task tees each chunk into a `Meter`
  and an mpsc channel that is the response body, then `calls::finish`
  before the stream ends. It stops at once when agentd goes away, and the
  row's guard (`forward::Row`) finishes a row whose request is dropped
  before the upstream answers.
  Errors pass through with `x-daffy-upstream: 1` (502 when unreachable).
  `recover` is `calls::recover`. Op `fleet_budget {usd|null}`; a task runs
  `calls::resume_due` every 500 ms.
- `features/gateway/fleet/` (`fleetd/fleet-tools.md`): the built-in backend `fleet`. The gateway's
  `send` answers a `Target` whose URL is `builtin::URL` with `fleet::call` instead of the `Backend`
  seam, under the same `call_timeout`; `FEATURE.recover` runs `builtin::ensure` after
  `gateway::recover`. `mod.rs`: `status` and `children` through `supervision::status_of` and
  `children_of`; `reads.rs`: `alerts` on `sup::acks::open` (newest first, `more`) and on the
  `alert` rows since a `since`, each with its delivery and ack, and `events` on the
  `fleet_events` rows of the call's kinds after a seq (oldest first, `last_seq`); `procs.rs`: the
  `proc_*` tools on `fleet::procedures` and
  `proc_runner::start_run`/`cancel_run`, the caller an agent (a child is its root) or a run's
  script. A refusal is `Reply::ToolError` (error, then hint); a DB failure `Reply::NotSent`.
  `backends::add|set` refuse the name `fleet`; `backends::refresh` of it writes the compiled list.
- `features/gateway/` (`fleetd/gateway.md`): `POST /v1/tools/call` and
  `GET /v1/tools/search`. `definitions::unknown` (404); the call needs
  `x-daffy-step` and `x-daffy-call` (400), then polls the replica
  read-only every 20 ms with `gateway::logged` until it has the call or
  `replica_wait` (then `Missing::stop`), then `gateway::claim` in one
  transaction on the writer. `Answered` is 200 `Answer`, `Refused` 403 as
  the proxy's, `InFlight` polls `answer_of` up to `call_timeout` (then
  `unknown`), `Send` runs in a spawned task (so a request that goes away
  never leaves its row `sent`): `Backend::call` bounded by `call_timeout`
  (`Reply::Unknown` past it), then `gateway::finish`. `backend.rs` is the
  seam to the MCP servers: trait `Backend` (`list`, `call` with an
  `Origin`: the caller's path and the record's key), the fleet's
  one slot (`Fleet::shared`) read by `backend(fleet)` and set by
  `use_backend(fleet, b)`; with no MCP client (`daffy-6bf9`) it is
  `NoClient` (lists fail, calls `backend_failed`); `mount` installs
  `mcp::Client`. `mcp/`: the Streamable HTTP client: one session per
  backend URL (`initialize`, `notifications/initialized`, then
  `Mcp-Session-Id` and `MCP-Protocol-Version` on each POST; `tools/call`
  alone adds `x-daffy-agent` and `idempotency-key` from its `Origin`); a 404 or 400
  to the session id opens a new session and resends once; JSON or SSE
  answers (`post.rs` reads a stream only until its answer); `list` opens a
  new session and reads at most 100 pages; a replaced session the backend
  still has gets a DELETE of its id once no request holds it
  (`session.rs`, `Live`: an `Arc` per request, the DELETE in `Drop`); a connect failure (or no
  session) is `NotSent`, an HTTP error or broken stream `Unknown`; every
  request ends within `call_timeout`; an `Endpoint` with a `Bearer` (a
  `github-app` backend) sends `Authorization: Bearer` on every POST and
  the DELETE, and redacts it from each error text and each tool result.
  `auth.rs`: `endpoint`
  (no bearer for `integration`; for `github-app` the App's
  `gateway_token`, cached, through the `Credential` seam), `NO_APP`.
  `backends.rs`: `check_url(url, auth)`
  (`invalid` with the integration, MCP-host or no-App hint), `add` (name, hosts, name in use
  → `conflict`, then `tools/list` before any write, then `add_backend` and
  `refreshed` in one transaction: a failed first refresh keeps nothing),
  `refresh(fleet, backend, actor)` (`catalog::refreshed`, or
  `backends::failed` and `tool_backend_down` once per outage through
  `supervision::raise_every`), `refresh_all`, and the task: each minute,
  every backend `due` by `refresh_every` and not tried by this fleetd
  within it is refreshed by `fleetd`. `set` (`backend set`: the URL for
  its auth, `tools/list` with that auth first, then `set_backend` and
  `refreshed` in one transaction; name, catalog and grants stay).
  `recover` is `gateway::recover`.
  `admin.rs`: ops `tools_backends`, `tools_backend_add`, `tools_backend_set`
  (`backends::add`, `backends::set`), `tools_backend_rm`, `tools_refresh` (one backend:
  its error fails the op; all: each row has its `error`), `tools_list`,
  `tools_grants`, `tools_grant`, `tools_revoke`, `tools_calls`, by
  `operator`, over `gateway::admin`.
- `features/slack/` (`fleetd/slack.md`): public `POST /slack/events/{agent}`
  (`events.rs`: challenge during create, app row, signature, then
  `tables::receive`; a DB error is 500 so Slack retries) and `GET
  /slack/oauth` (`install.rs`); ops `slack_config_token`,
  `slack_add` (steps 1-3, answers the link), `slack_wait` (until the
  install ends; `timeout`), `slack_status`. `api.rs` is the three Slack
  methods fleetd calls. Install links and outcomes are rows
  (`slack_links`, `slack_installs`), so they survive a restart; a watch
  wakes `slack_wait` after each outcome is stored. The bot token lives only between `oauth.v2.access` and `ExeApi::exec`. 10 bad
  signatures in 10 min raise `slack_bad_signature` (once per crossing).
  The two `/v1/inbound` routes left this feature for `features/inbound/`,
  and its `SCHEMA` lost `inbound` (daffy-4d0fb9). Release 2 deletes the
  whole feature (`fleetd/chat.md`, "Port 8001 and the two releases").
- `features/inbound/` (`fleetd/chat.md`, "Inbound queue"): the queue's own
  feature, not Slack's (daffy-4d0fb9): agent routes `GET /v1/inbound?wait`
  (`Fleet::queued()`, a `Notify` every enqueuing feature wakes) and `POST
  /v1/inbound/ack`, over `fleet::inbound`'s table and wire types.
- `features/chat/` (`fleetd/chat.md`): agent routes `POST /v1/chat/send`
  (`http::Caller(AgentName)` -> `Sender::Agent`), `POST /v1/chat/blob`,
  `GET /v1/chat/blob/{hash}` and `POST /v1/chat/verify`; operator routes
  `POST /chat/send` (the host-agnostic API) and the blob upload; ops
  `chat_send` (the control socket, behind `daffy fleet send`) and
  `chat_redact`. `recover` is `chat::sweep` of the blobs no live message
  names. The pages are `features/dashboard/chat/` (above).
- `features/supervision/` (`fleetd/supervision.md`): agent routes `GET
  /v1/control?after&wait` (an agent's unacked commands; a switch wakes it;
  204 at `wait` or the stop) and `POST /v1/control/ack {id, seq}` (404: not its
  command). `supervision::raise` (`raise_every`: about the fleet, or
  another quiet time) is the alert path of every feature.
  `watch.rs` (1 s tick): copies replica alerts, probes a silent agent's
  unit over `ExeApi` (`ssh <agent> systemctl show agentd`), raises
  `agent_down` once per episode (with `journalctl` lines for `failed` and
  `crash_loop`) and `exe_api_down` once per outage (`raise_every`, at most
  once per `alert_quiet`), and every `vm_poll`
  runs `ls --json`; `View` is one agent's status (the `fleet_status` JSON
  and the dashboard's), `supervision::view(fleet, db, agent)` reads it
  through `Sup::of(fleet)` (the in-memory VM states, contacts and probes). `push.rs` sends
  each due alert through `Notify` (backoff 1 s to 60 s; the cursor moves
  only on success; after a push arrives, a failed `done` write is retried,
  never the push). `disk.rs` (once a minute): `disk_low` on the fleet
  under `--disk-alert` free, once an hour (`raise_every`, quiet time from the log).
  `ops.rs`: `fleet_status`, `fleet_children` (`supervision::children::list`), `fleet_kill`,
  `fleet_unkill`, `fleet_hold`, `fleet_release`, `fleet_alerts` (`open`:
  only unacked; each row's `kind`, `delivery` and `acked`, through
  `supervision::listing`), `fleet_ack`,
  `fleet_log`. `stops.rs`: `fleet_stop`/`fleet_start` and the `stop`/`start`
  the dashboard calls (kill: the rows, then `ssh <agent>
  /run/wrappers/bin/sudo -n .../systemctl stop agentd 'daffy-child@*'
  'daffy-sub-*'`, its children's units too; an exe-api failure
  keeps the hold and answers `exe_api_down`; start: `systemctl start`
  first, the rows after). Replication records `rejections` for `supervision::rejected`
  (a `diverged` to a resend only after `RACE_GRACE`, 2 s, with no accepted push).
- `features/procedure_vms/` (`fleetd/procedures.md`, "Run VMs"): owns
  `run_passes`; `ProcVms::new(fleet)` is the handle the procedures
  feature's dispatch and watch use: `create(run, epoch)` (row, then `new`
  through `ExeApi::named(proc.exe_proc_url, "daffy-exe-proc")`;
  `disabled`, `no_slot`, `vm_failed` naming the image), `seen`,
  `overdue` (past `bootTimeout`; the watch ends each `vm_failed`),
  `free`, `finish(run, pass, end)` (end, then `rm`; a failed `rm` is the
  sweep's) and `sweep()` (`ls --json`, live passes read after it, `rm`
  of each doomed VM; `Swept {removed, unlisted}`). The task sweeps at
  start and every `proc.sweep_every`, only with `proc.enable`. Alerts:
  `proc_vm_orphan` per removed VM no row named, `exe_proc_down` once per
  outage (on the third call in a row that cannot reach it; a sweep's `ls`
  is tried three times first, and fleetd acks the alert on the first
  answer). Settings: `settings.rs` (`ProcArgs`, flattened into `Cli`;
  `ProcSettings` in `Settings.proc`). Each sweep's `unlisted` also waits
  in `ProcVms::unlisted()` for the watch; `remove_ended(run, pass, vm)`
  removes the VM of a pass a core transaction ended.
- `features/proc_runner/` (`fleetd/procedures.md`, "Runner API", "Run
  lifecycle", "Lost passes"): `FEATURE` has no table; `LOGS` owns
  `fleet::procedures::logs::SCHEMA` (`run_logs`, after the runs) and
  mounts nothing. `api.rs`: the runner API under
  `/v1/proc/…` for the `http::Run {run, pass}` caller, each answer one
  call of `fleet::procedures::runner` (409 `stale_pass`, `run_ended`,
  `diverged`, `too_many`). `watch.rs`: one task with `proc.enable`, each
  second or on a wake: the kill switch (`procedures::kill::cancel_all`:
  every run not ended `cancelled` `kill_switch`), lost passes (`unlisted`, `overdue` → `vm_failed`,
  no heartbeat for `lostAfter` counted from fleetd's start), timeouts,
  then the dispatch (`startable` → `ProcVms::create` → `starting`).
  Ops `proc_run`, `proc_cancel`; `redo.rs`: `proc_resume`, `proc_fork`
  (`fleet::procedures::{resume, fork}`, then a wake). `start_run(fleet, procedure, trigger,
  actor, input, depth)` is the one entry of every trigger (schedule,
  events, Slack, the agent tool and the URL call it too). `schedule.rs`:
  its own `FEATURE` (table `schedule_state`) and, with `proc.enable`, a
  look every 15 s: `schedule::due`, `mark` each entry, then `start_run`
  (trigger `schedule`, by `fleetd`); marked first, so a crash loses a
  fire rather than running it twice. `cancel_run(fleet, run, actor,
  reason)` cancels and removes the freed VMs (`proc_cancel`, the
  dashboard's Cancel). It mounts the dashboard's procedures pages,
  `dashboard/procs/` (`fleetd/dashboard.md`, "Procedures (M10)"): `mod.rs`
  (routes, `Live`: each page and its stream's parts, the heading, Run),
  `list.rs`, `editor.rs` (the editor and its posts), `run.rs` (runs,
  a run), `act.rs` (Cancel, Resume, Fork through `cancel_run`,
  `resume_run`, `fork_run`), `lines.rs` (the run's own `run_logs` lines,
  cut marker in red), `tokens.rs` (the trigger tokens by prefix) and
  `call.rs` (an agent call's replicated log at its `RunPath`'s tail,
  `c<n>-<k>` or `e<epoch>-c<n>-<k>`, with its epoch's journal entry; links
  come from `call_href`; its head and menu, `call::head`, start the
  call's Context, Model and Tools pages too: `pages::CALL` rendered for
  `Subject::call`, mounted under the log page, streamed by
  `live::subject_stream`). The
  stream is `live::procs_stream` (`Page::Procs`, every replica). `budget.rs`:
  `budget::fail(fleet, run, message)`, which the model proxy calls on a
  run's budget refusal (`fleet::procedures::budget::ends_run`): the run
  fails `budget`, its VM goes, the dispatch wakes. The proxy's `forward`
  rolls a run call's cost up into `runs.cost_micros` as the row ends.
- `features/proc_caps.rs` (`fleetd/procedures.md`, "Budgets"): owns
  `fleet::procedures::caps::SCHEMA` (after `procedures::RUNS`) and the op
  `proc_cap` (`daffy proc cap`), by `operator` only (invariant 8).
- `features/proc_triggers/` (`fleetd/procedures.md`, "Trigger URL",
  "Triggers", "Notify"): tables `procedure_tokens`, `proc_follow`
  (`fleet::procedures::triggers::SCHEMA`). `url.rs`: `POST /proc/<name>`
  on the public port (rate in memory, `DefaultBodyLimit`, `hook::gate`,
  then `proc_runner::start_run_quiet`). `follow.rs`: one task that runs
  core `follow::follow` every 500 ms (fleet triggers and notify in one
  transaction with the cursor) and wakes the dispatch and the inbound
  queue. An operator push is a `proc_push` row (`notify::ProcPush`)
  written in that transaction; `features/supervision/push.rs` sends it
  with the alert rows (`alerts::next` walks both kinds; quiet key
  `proc:<name>` + status in `alert_pushes`), so it is retried and
  survives a restart (daffy-c785a4). `slack(fleet, tx, (agent, bot),
  event)` is called by `features/slack/events.rs` in the `slack_seen`
  transaction. Ops `proc_token_add`, `proc_token_ls`, `proc_token_rm`.
  The core's `queue_in(tx, …)` is the queue's one check inside a caller's
  transaction; fleet and Slack triggers use it so a row and its runs
  commit together. agentd reads family `procedure` with
  `notify::item` in its inbound task.

#### Adding a fleetd feature

Each feature is one module and touches no other feature's files.

1. Pure logic (checks, formats, decisions) goes in the core: a module under
   `crates/core/src/fleet/` or its own core module, with tests. Its tables
   are a `pub const SCHEMA: Schema` next to that logic (`feature` = the
   feature name, never renamed; migrations only add, at the end). Its
   `fleet_events` kinds are `FleetKind` types in the same place.
2. Write `crates/fleetd/src/features/<name>.rs` (or `<name>/mod.rs`) with
   `pub const FEATURE: Feature = Feature { schema, recover, mount }`.
   `recover` is `no_recover` unless start step 3 must repair a crash.
   `mount(&Fleet) -> Parts` builds its state once and returns
   `Parts::new().agent(router).dashboard(router).public(router).op("name", handler).task(fut)`,
   each optional. Agent routes are relative to `/v1`; dashboard routes are
   at the root, behind auth. Op names are unique
   across features (`start` refuses a duplicate).
3. Register it in `crates/fleetd/src/features/mod.rs`: its `mod` line and
   one entry in `FEATURES`. Parallel branches conflict only on these lines;
   keep both.
4. A setting (a NixOS option of the fleet role, `fleetd/supervision.md`)
   is a flag in `lib.rs` `Cli` and a field of `Settings` (in `Options`,
   read with `Fleet::settings()`).
5. Test through the real ports and socket with `start` (see
   `crates/fleetd/src/tests/`): `the_shipped_features_start` mounts every
   feature, so a route overlap fails there.

### daffy

- `client.rs` is agentd's socket (`--data`; default `/var/lib/daffy` when
  that directory exists, an agent VM, else `~/.daffy`); `fleet.rs` (`FleetClient`) is
  fleetd's socket (`--fleet`, default `/var/lib/fleetd`; no answer is
  `fleetd_down`, exit 9), for every command that runs on the fleet VM.
  `def.rs` is `daffy def`, `replica.rs` `daffy restore` and `daffy replica
  rebuild`, `slack.rs` `daffy slack` (`add` asks `slack_add`, prints the
  link on stderr, then waits on `slack_wait` with a 31 min answer
  timeout), `supervise.rs` `daffy fleet` (one op per command), `tools.rs`
  `daffy tools` (one `tools_*` op per command; `backend add` and `refresh`
  wait 10 min for fleetd), `files.rs`
  `daffy files` (no socket: `core::files` on this VM's disk). Contract:
  `docs/cli.md`.

### daffy-tui

A terminal workspace, not a scrolling copy of the web page. fleetd's
`ui` components are the data source for two projections (`spec/tui/tui.md`):
a document for `--print`, and independent interactive buffers. The TUI
owns selection, panes and navigation, not fleet policy or route lists.

- `layout/workspace.rs` indexes routes, local buffers, live status and
  summary metrics. `layout/records.rs` projects tables and logs into
  one-row records and full field inspectors. The list and inspector share
  action identities; inputs and folds are keyed to the original elements
  so even a form spanning buffers submits through the same code.
  `layout/packing.rs` measures alternative terminal widths for cards,
  charts, facts and split panes. Only the winning projection contributes
  focus targets. Printed documents retain the original component flow.
  `layout/plots.rs` shares figures between the Charts buffer and passive
  previews in unused list and inspector rows. Backlog and event counts
  use the loaded data only and require no additional requests.
  `layout/columns.rs` allocates the list width by field content and type;
  the inspector compares original values to a buffer-local snapshot,
  independent of wrapping and key hints. `app/signals.rs` maps server
  marks or search hits across all records for keyboard navigation.

- `html.rs` parses a page; `layout/` turns its components into lines of
  styled text and a list of focus targets (`mod.rs` the flow and the plain
  blocks, `inline.rs` text and controls, `table.rs` tables and the
  heatmap, `grid.rs` what stands side by side, the plots and the log);
  `chart.rs` paints an `svg`'s marks as block and braille characters;
  `style.rs` is the tone classes as colors.
- `vocab.rs` is the tags and classes the layout knows. Its test reads
  `daffy.css`: a new class fails there until the layout has it.
- `page.rs` is what a browser does with a page (resolve a link, submit a
  form, name the stream, apply a patch). `app.rs` owns buffer positions,
  history and modes with no IO: `Event` in, `Effect`s out, `frame()` for
  the screen. `app/motion.rs` anchors the cursor across updates; `picker.rs`
  and `hints.rs` address destinations and actions; `draw.rs` composes
  fixed chrome, navigator, active buffer and inspector.
- `app/feedback.rs` binds `F` to the agent's existing inbox form. A
  recipient lookup belongs to the prompt, not history: cancellation drops
  it without disturbing the active stream. Only confirmation submits.
- `app/source.rs` projects versioned editors, numbered file text and the
  full Context state into named Neovim buffers. Source navigation can
  follow a single dashboard link. A read-only buffer has no form key;
  editing a versioned buffer retains its original `base` in the view so
  reloading cannot silently rebase the draft. Only the existing form
  submission path can publish changes.
- `net.rs` is the HTTP client (headers, the token command, `Origin` on a
  `POST`, the event stream) and the typed errors with their codes.
  `term.rs` is the loop over any reader and writer, and `Tty`, the real
  terminal (raw mode, size, `$EDITOR`).
- `screen.rs` repaints changed terminal rows only. `render()` and
  `preview()` let fleetd's `tests::dash_stress` check the printed layout
  and interactive frame for every audit page (dev-dependency only).

## Boundaries

- Dependencies point inward. Front ends depend on the core. The core never
  depends on a front end.
- Each capability has one implementation, in the core. A front end that
  reimplements logic is a bug.
- Every failure a caller can act on is a typed error with a stable code.
  Front ends map codes to exit codes or statuses. They never parse messages.

## Adding things

- **A capability:** add it to the core with tests. Then expose it from each
  front end that needs it.
- **A command:** see "Adding a command" in `docs/cli.md`.
- **A front end** (GUI, service): add it as a new consumer of the core. Do
  not move logic out of the core to make that easier.
