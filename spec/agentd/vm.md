# agentd/vm

## Purpose

The machine that an agent runs on: the NixOS system, its users, its units,
its network rules, and how a new build reaches it. One agent per VM. The
same system, with another role, runs fleetd.

## Data

### Roles

One NixOS flake (`flake.nix` at the repo root; module, scripts and tests in
`nix/`) has three systems. A VM runs exactly one.

| role | system | runs | exe.dev tag |
|---|---|---|---|
| agent | `nixosConfigurations.agent` | `agentd` | `daffy-agent` |
| fleet | `nixosConfigurations.fleet` | `fleetd` | `daffy-fleet` |
| proc | `nixosConfigurations.proc` | `agentd proc`, one pass of one procedure run | `daffy-proc` |

A `proc` VM is fleetd's, never the operator's: fleetd makes it from
`daffy-proc:<sha12>` of its own build when a pass starts and removes it
when the pass ends (`fleetd/procedures.md`, "Run VMs"). It has the agent
role's users, `daffy-tool-exec` and nftables rule, no `agentd.service`,
no definition, no git relay and no token.

The VM name is the agent name (`[a-z0-9-]+`, `agentd/definition.md`). The
fleet VM name is a NixOS option (see "Config"). Name-to-VM mapping is the
only address (human-spec, "Agent Addresses").

One agent per VM (A2). The agent's children (M7, `core/children.md`) run
on its VM, each in its own unit ("Units"), and never get a VM of their
own. They share the VM, the tool user and the files (A11): this is
trust, not a sandbox.

### Image and boot (R7)

- CI builds one OCI image per role with `dockerTools.buildImageWithNixDb`
  (the method of `spec/spike/nixos`). The image has the system closure, a
  Nix DB, and the profile `/nix/var/nix/profiles/system` → generation 1.
- `Cmd` is `/nix/var/nix/profiles/system/init`, never a store path. A
  restart thus boots the current generation.
- Label `exe.dev/login-user=exedev`.
- The image is only for a new VM. A running VM gets a new build as a new
  generation (see "Deploy"). A new image never replaces the disk of a
  running agent.
- Required NixOS settings, from the spike: `boot.isContainer = true`,
  `networking.useDHCP = false`, `networking.resolvconf.enable = false`,
  `/etc/resolv.conf` = `nameserver 169.254.169.254`,
  `systemd.services."serial-getty@hvc0".enable = false`.
- Registry: `ghcr.io/<owner>/daffy-<role>:<sha12>`. The repo is private,
  so `new` takes `--registry-auth` with a `read:packages` token. The token
  is used by the exe.dev host for the pull and never reaches the VM.

### Users (O14)

| user | uid | groups | owns | may |
|---|---|---|---|---|
| `root` | 0 | | the system, `/nix` | deploy |
| `exedev` | 1000 | `wheel`, `daffy-op` | | ssh login (exe.dev), `sudo`, the control socket |
| `daffy` | 900 | `daffy` | `<data>`, the definition, the socket, the lock | run agentd (process group `daffy-op`) and the git relay, reach integrations |
| `agent` | 901 | `agent` | `tools.workdir`, `state.md` | run tools |
| `fleetd` | 902 | `fleetd` | `/var/lib/fleetd` (fleet role only) | run fleetd |

- `agent` is not in `wheel`, `daffy` or `daffy-op`. It has no sudo and no
  login shell over ssh (exe.dev logs in as `exedev` only).
- `exedev` is the operator's uid for the socket peer check
  (`agentd/channels/cli.md`).
- Hooks are in the Nix store (`core/hooks.md`). `agent` cannot write them.
- A child (M7) runs as these users too: its agentd as `daffy`, its tools
  as `agent`. No child gets a user of its own (A11).

### Paths

| path | owner, mode | holds |
|---|---|---|
| `/var/lib/daffy` | `daffy:daffy-op`, `0710` | `<data>` (`agentd/startup.md`). `exedev` can reach the socket. `agent` cannot list or open anything. |
| `/var/lib/daffy/agentd.sock` | `daffy:daffy-op`, `0660` | the control socket |
| `/var/lib/daffy/agent.db`, `-wal`, `-shm` | `daffy:daffy-op`, `0600` | the log |
| `/var/lib/daffy/definition.toml` | `daffy:daffy-op`, `0640` | the definition. `exedev` can read it; `agent` cannot reach `<data>`. |
| `/var/lib/daffy/bg/<step_id>/` | `daffy:daffy-op`, `0700` | the job file of a background job. agentd makes the directory and writes `job` (`0600`: the command, the workdir, the limits and the environment, JSON), which only root's `daffy-bg-start@` reads, and never through a symlink. agentd removes it once the job's `tool:<step_id>` item is in the log. |
| `/var/lib/daffy/sub/<step_id>/` | `daffy:daffy-op`, `0700` | a subsession's data directory (M7): its `agent.db` and its result. `daffy-sub-start@` reads only the job file, as `daffy-bg-start@` does. agentd removes the directory once fleetd has every event of its log (`core/children.md`, "Log after the end"). |
| `/var/lib/daffy/children/<name>/` | `daffy:daffy-op`, `0710` | a subagent's `<data>` (M7), laid out as `/var/lib/daffy`: its `agent.db`, `definition.toml`, `agentd.sock` and lock, and its subsessions in `sub/<step_id>/`. agentd removes it after `end_child` once fleetd has every event (A24). |
| `/var/lib/daffy-bg/` | `root:daffy-op`, `0750` | the output of background jobs. systemd opens each path here as root, so no directory on the way is one that `daffy` can change: a symlink that `daffy` plants cannot turn the open into a root write elsewhere. `daffy-bg-start@` refuses a `/var/lib/daffy-bg` that is not root's alone. |
| `/var/lib/daffy-bg/<step_id>/` | `root:root`, `0755` | `output` (the unit's stdout) and `exit_code` (its stderr), `root`, `0644`. `daffy-bg-start@` makes the directory; systemd opens the files before it drops to `agent`, so the wrapper needs no access to `<data>`. agentd reads them through the group. `agent` cannot reach them. Once the job's item is in the log, agentd starts `daffy-bg-clean@<step_id>`, which removes the directory as root. |
| `/run/wrappers/bin/daffy-tool-exec` | `root:daffy`, `0510`, file capabilities `cap_setuid,cap_setgid+ep` | the NixOS wrapper of `daffy-tool-exec` (see "How a tool runs as `agent`") |
| `/etc/daffy/tool-user` | `root:root`, `0444` | `<uid> <gid>` of `daffy.toolUser`: the one user that `daffy-tool-exec` drops to |
| `/home/agent` | `agent:agent`, `0750` | `state.md`, and `tools.workdir`: `/home/agent` itself, or a git clone in it for an agent whose children get worktrees (`/home/agent/<repo>`, as `agent` makes it: `0700` under the unit's `UMask`; `agents/pm.toml`: `/home/agent/daffy`) |
| `<tools.workdir>/.daffy/worktrees/<id>/` | `agent:agent` | a child's git worktree (M7, A12): `git worktree add`, run as `agent`, in `tools.workdir`, which must then be a git work tree (`core/children.md`, "Tools"). `.daffy/.gitignore` (`*`) keeps them out of the parent repo's `git status`. |

agentd runs with group `daffy-op` (the unit's `Group=`), so every file it
makes has that group; the modes above give the group only the socket and
the definition. Its supplementary group `daffy` lets it run
`daffy-tool-exec`, and `agent` (the tool user's group) lets its hooks
enter `tools.workdir`, their working directory, when it is open to that
group (`/home/agent` is). agentd itself never enters `tools.workdir`: a
tool's process enters it as `agent` ("How a tool runs as `agent`"), so
it may be a directory that only `agent` can enter. `agentd --data /var/lib/daffy --tool-user agent --operator
exedev`. `daffy` (the CLI) defaults to `/var/lib/daffy` when that
directory exists (an agent VM), else `~/.daffy`; `--data` overrides both.

### How a tool runs as `agent`

agentd runs as `daffy` with no capability. It has no `CAP_SETUID` or
`CAP_SETGID`: a process that holds `CAP_SETUID` can call `setuid(0)`, and
a compromised agentd must not become root. The unit's bounding set holds
`CAP_SETUID`, `CAP_SETGID` and `CAP_SETPCAP` only so that the file
capabilities of the wrapper below take effect; agentd's own sets never
hold them. What agentd does to the tool user's files and processes, it
does as `agent` (see "What agentd does as `agent`").

`daffy-tool-exec <program> [<arg>...]` is the one program that drops to
`agent`. Its NixOS wrapper `/run/wrappers/bin/daffy-tool-exec` (`root:daffy`,
`0510`) gives it `CAP_SETUID` and `CAP_SETGID` and clears the loader's
environment variables. It reads the uid and gid from `/etc/daffy/tool-user`
(root's, else it refuses), never from its caller. It sets the groups to the
gid, then the gid and the uid (real, effective, saved), clears the ambient
set and then the effective, permitted and inheritable sets, sets
`no_new_privs`, checks that each change took, and `exec`s `program` (same
pid). With `no_new_privs`, no setuid program and no file capability that
the tool runs gives it a privilege: `agent` stays `agent` with no
capability. Before the drop it
reads one file. It exits with 125 when it cannot drop: the program then
does not run. So its caller can become `agent` and no other uid. The
kernel keeps uid `daffy` from tracing it while it holds the capabilities
(`ptrace` needs a superset of the tracee's permitted set).

The environment of a tool: the wrapper holds file capabilities, so the
kernel runs it in secure-exec mode (`AT_SECURE`), and glibc's loader
removes each variable on its unsafe list (`TMPDIR`, `TZDIR`, `LOCPATH`,
`RES_OPTIONS`, `LD_*`, ...) before `daffy-tool-exec` starts. So agentd
also passes the whole environment the tool gets (agentd's, with the
tool's own changes) in one variable, `DAFFY_TOOL_ENV`, whose name is on
no such list (`tools::tool_env`: each `NAME=VALUE` and a NUL, as hex).
After the drop, with no capability left, `daffy-tool-exec` runs `program`
with exactly that environment, and without `DAFFY_TOOL_ENV`. It never
reads the variable while it holds a capability. Any variable may go
through: it reaches only a process of `agent`, which its caller can run
with any environment anyway. A caller that gives no `DAFFY_TOOL_ENV`
gets the wrapper's environment, as glibc left it.

A tool's `HOME` is agentd's, `daffy`'s `/var/lib/daffy`, which `agent`
cannot enter. So `agentd.service` also sets
`XDG_CONFIG_HOME=/home/agent/.config`: a tool's programs look for their
config in `agent`'s home (git's `ignore` and `attributes` files, which
it would warn it cannot access under `/var/lib/daffy/.config`). agentd
reads no XDG path itself.

The working directory of a tool (`tools.workdir`, or a child's worktree)
goes the same way, in `DAFFY_TOOL_CWD` (an absolute path), and
`daffy-tool-exec` itself starts in `/`. After the drop it enters that
directory as `agent`, so the kernel checks the change as `agent`, then
`exec`s `program` there, without `DAFFY_TOOL_CWD`. A directory it cannot
enter (gone, or closed to `agent`) exits 126 with
`daffy-tool-exec: cannot run <program>: cannot enter <dir>: <reason>`:
the program does not run. agentd sets the directory of every such
process in one place (`ToolUser::spawn`): `bash`, `codemode`, git (the
file tracker's and a child's `git worktree add`), and the subsessions'
and subagents' own tools. agentd never needs to enter it, so a
`tools.workdir` that only `agent` can enter (a clone, `0700`) works.

Not chosen: the SafeSetID LSM (a `900:901` policy) needs the LSM in the
kernel's active list, and the exe.dev kernel is fixed (`spec/RESEARCH.md`)
and does not say. A user namespace that maps only `daffy` and `agent`
also maps away the operator's uid, which the socket peer check needs. A
root unit per tool call (as `daffy-bg-start@`) costs a systemd job on
every `read`.

- A process (`bash`): agentd runs `daffy-tool-exec bash ...` in place of
  `bash ...` (`ToolUser::command`).
- A file tool (`read`, `write`, `edit`): the effect is one request, run
  in a process as `agent`: `daffy-tool-exec <agentd> tool-io`, the request
  as JSON on stdin, the answer (the result or the error text the tool
  gives in place) as JSON on stdout (`ToolUser` and `serve_io`). The
  kernel checks every open with `agent`'s permissions. No path check in
  agentd stands in for this. Each file effect thus costs three `exec`s
  (the wrapper, the helper, agentd), a few ms, small next to a model call.
  The tracker's view and guard (`agentd/files.md`) read as `agent` too.
- A `codemode` script (M5): one process as `agent` for the whole script,
  `daffy-tool-exec <agentd> codemode`, with JSON lines on stdin and stdout
  (`core/codemode.md`, "Process"). The child has no socket, no DB and no
  network of its own: agentd logs and sends each gateway call. The
  runtime's memory limit is `tools.codemode.memory_max`; agentd kills the
  process at `tools.codemode.timeout`.
- A background job: a transient unit `daffy-bg-<step_id>` with
  `--uid=agent --gid=agent` and `NoNewPrivileges=yes` (`core/step.md`,
  "Backgrounded tools"). polkit
  sees a unit's name and verb, not its `User=`, so `daffy` may not make a
  transient unit at all. agentd writes `<data>/bg/<step_id>/job` and runs
  `systemctl start daffy-bg-start@<step_id>.service`. That fixed oneshot
  unit runs `agentd bg-start --data <data> --tool-user agent <step_id>` as
  root. The helper reads only the command, the workdir, the limits and the
  environment from the job file (an unknown field fails it; a symlink
  fails it); the user and the unit name come from its own arguments, set
  by the module. The environment is the one a `bash` step gets (agentd's,
  in the format of `DAFFY_TOOL_ENV`), and the unit gets it with
  `--setenv`: it reaches only the job, which runs as `agent`. It makes
  `/var/lib/daffy-bg/<step_id>/`, and `output` and `exit_code` go there. The polkit
  rule lets `daffy` start only `daffy-bg-start@<n>.service`,
  `daffy-bg-thaw@<n>.service` and `daffy-bg-clean@<n>.service`, and stop
  and kill only
  `daffy-bg-<n>.service`. systemd checks a freeze as a `stop` of the unit
  and a thaw as a `start`, and a `start` of `daffy-bg-<n>.service` would
  let `daffy` make that unit as a transient unit. So agentd freezes a job
  itself, and thaws it with `systemctl start daffy-bg-thaw@<n>.service`,
  a fixed oneshot unit that runs `systemctl thaw daffy-bg-<n>.service` as
  root. systemd refuses a transient unit named `daffy-bg-start@<n>.service`
  or `daffy-bg-thaw@<n>.service`, because each template is a unit file. So
  no request from `daffy` makes a unit that runs as root or as a user
  other than `agent`.
- A subsession (M7): a transient unit `daffy-sub-<step_id>`, or
  `daffy-sub-<name>-<step_id>` for a subagent `<name>`'s
  (`core/children.md`, "Subsession"). It starts as a background job does:
  agentd writes the job file in the subsession's data directory and runs
  `systemctl start daffy-sub-start@<instance>.service`, a fixed root
  oneshot like `daffy-bg-start@`. It makes the unit with `User=daffy`,
  `Group=daffy-op`, the supplementary groups and the bounding set of
  `agentd.service`, and `Restart=no`; the user and the unit name come
  from its own arguments, never from the job file. The unit runs `agentd subsession
  --data <dir> --tool-user agent`, so its tools run as `agent` as the
  parent's do. agentd freezes a subsession unit itself and thaws it with
  `daffy-sub-thaw@<instance>.service`, as for a job. The polkit rule lets
  `daffy` start only `daffy-sub-start@<n>`, `daffy-sub-thaw@<n>` and
  `daffy-child@<name>` services, and stop and kill only `daffy-sub-<n>`
  and `daffy-child@<name>` services.
- A subagent (M7): the unit `daffy-child@<name>.service` ("Units"), a
  full agentd as `daffy` with `--tool-user agent`.
- Hooks run as `daffy` (`core/hooks.md`). They are policy, not tools.
- The tracker reads and hashes `state.md` as `agent` (see below). The
  agent changes it with its tools, as `agent`. `state::init()` (`agentd init`) and `state::restore()` (startup, "Files")
  read, make and write it through the same `tool-io` requests, as
  `agent`, so the file is always `agent`'s. `agentd init --tool-user` thus
  needs group `daffy` and the unit's bounding set, as the unit has.

On macOS and in M0-M2 nothing changes: tools run as the operator. Each
mechanism above is behind `tools::ToolUser` in the core (`command` for
a process, a `tool-io` request for file IO), which does nothing when
agentd has no `--tool-user` argument, but for one: on Linux, a `bash`
process without a tool user still sets `no_new_privs` before its `exec`,
as a background job's unit does. A tool user that cannot be entered fails the
effect; it never runs as `daffy` instead.

### What agentd does as `agent`

agentd holds no capability to read the tool user's files or to signal
its processes. Each such act is a `tool-io` request, so the kernel checks
it as `agent`:

- The file tracker (`agentd/files.md`): at each check, one `stats`
  request gives the stat of every tracked file; each file whose stat
  changed then costs one `seen` request (the path with its symlinks
  resolved, the hash and the stat) or, for `state.md`, one `bytes`
  request. The view after a `read` or `write` and the guard before a
  `write` or `edit` are one `seen` each. A symlink that the agent plants
  (`state.md` → `/var/lib/daffy/definition.toml`) thus reaches only what
  `agent` can read: the tracker sees a file it cannot read, as gone. A
  request that cannot run finds no change; the next check looks again.
- The git part of a view (`files.git`): agentd runs `daffy-tool-exec git
  -C <dir> ...` (`ToolUser::command`), so git reads the work tree as
  `agent`, and its ownership check (`safe.directory`) passes for a repo
  that `agent` owns. As `daffy`, git refuses such a repo ("dubious
  ownership"). A git that cannot run gives no git part, as off a work tree.
- The kill of a `bash` step's process group, on its timeout and after
  bash exits: agentd first sends it signal 0, which says whether the
  group has a process even when agentd may not signal it. If it has one,
  a `kill` request sends it `SIGKILL` as `agent`, who can signal only
  `agent`'s processes. Most steps leave no process, and cost no request.
- The working directory: `daffy-tool-exec` enters `tools.workdir` as
  `agent`, after its drop (`DAFFY_TOOL_CWD`, above), never agentd. A
  background job's unit enters it as `agent` too (systemd changes
  directory after it drops to `User=`). Only hooks, which run as
  `daffy`, enter it as `daffy`, through the group `agent`: a
  `tools.workdir` closed to that group fails each hook. The group lets
  `daffy` read only what the agent leaves readable to it; no tracker read
  goes through it.

Not chosen: `CAP_DAC_READ_SEARCH` (agentd and every hook could read every
file on the VM, and a symlink in `state.md` brought any of them, such as
`/etc/shadow`, into the log) and `CAP_KILL` (agentd could signal every
process). A helper that holds them gives each caller the same reach.

### Units

`agentd.service` (agent role):

| setting | value | why |
|---|---|---|
| `User` / `Group` | `daffy` / `daffy-op` | the socket's group (as `fleetd.service`) |
| `ExecStart` | `agentd --data /var/lib/daffy --tool-user agent --operator exedev --fleetd https://fleetd.int.exe.xyz` | `daffy.operatorUser`, `daffy.fleetdUrl` |
| `SupplementaryGroups` | `daffy agent` | runs `daffy-tool-exec`; hooks enter `tools.workdir` (`daffy.toolUser`'s group) |
| `CapabilityBoundingSet` | `CAP_SETUID CAP_SETGID CAP_SETPCAP` | only for the wrapper's file capabilities; no `AmbientCapabilities`: agentd has none |
| `Restart` | `always` | every start is a recovery (`agentd/startup.md`) |
| `RestartSec` | `2s` | |
| `RestartPreventExitStatus` | `3 5 6 7` | these need the operator. A restart does not fix them. |
| `StartLimitIntervalSec` / `StartLimitBurst` | `300` / `10` | a crash loop outside a step stops, and fleetd sees the unit `failed` (`fleetd/supervision.md`) |
| `KillMode` | `mixed` | SIGTERM to agentd only. Background jobs, subsessions and subagents are their own units and live on (O8, A20). |
| `TimeoutStopSec` | `loop.stop_grace` + `10s` | |
| `UMask` | `0077` | |

`agentd.service` has `ConditionPathExists=<data>/definition.toml`: a VM
that `daffy-provision` has not run on starts no agentd. A definition
without `agent.db` still starts and exits 3 (O21).

`daffy-child@.service` (agent role, M7): one instance per subagent, the
settings of `agentd.service` with `ExecStart=agentd --data
/var/lib/daffy/children/%i --parent %l --tool-user agent --operator
exedev --fleetd <daffy.fleetdUrl>` (`%l`, the host name, is the agent's
name, as for `daffy-provision`) and
`ConditionPathExists=/var/lib/daffy/children/%i/definition.toml`. agentd
starts it after `subagent_started` and stops it at `end_child`
(`core/children.md`, "Subagent"). At startup agentd starts each
subagent's unit whose `subagent_started` has no `subagent_ended`, so a
start after a kill brings its subagents back.

`daffy-sub-start@.service` and `daffy-sub-thaw@.service` (agent role,
M7): as `daffy-bg-start@` and `daffy-bg-thaw@`, for the units
`daffy-sub-%i`. The instance is `<step_id>` or `<name>-<step_id>`: the
step_id is the part after the last `-`, and the data directory is
`/var/lib/daffy/sub/<step_id>` or `/var/lib/daffy/children/<name>/sub/<step_id>`.
The module makes `/var/lib/daffy/sub/` (`daffy:daffy-op`, `0700`) and
`/var/lib/daffy/children/` (`daffy:daffy-op`, `0710`); agentd makes the
directories in them. polkit lets `daffy` start only these helpers and
`daffy-child@<name>`, and stop or kill (a freeze is a stop) only
`daffy-sub-<instance>` and `daffy-child@<name>`.

`daffy-bg-start@.service` (agent role): `Type=oneshot`, as root,
`ExecStart=agentd bg-start --data /var/lib/daffy --tool-user agent %i`
(see "How a tool runs as `agent`"). `daffy-bg-thaw@.service`: the same,
with `ExecStart=systemctl thaw daffy-bg-%i.service`.
`daffy-bg-clean@.service`: the same, with `ExecStart=-systemctl
reset-failed daffy-bg-%i.service` (a job unit is not collected when it
fails, so that agentd reads its `Result=`, `core/step.md`; one that is not
loaded is no error), then `ExecStart=rm -rf
--one-file-system -- /var/lib/daffy-bg/%i`. agentd starts it only once the
job's item is in the log, or once the job's start failed (or its start
step completed without `Ok`) and no unit runs.

The `PATH` of `agentd.service` (and of `daffy-bg-start@.service`, whose
`systemd-run` finds `bash` with it), which the `bash` tool and background
jobs get: bash, coreutils, findutils, grep,
sed, awk, diffutils, tar, gzip, which, procps, util-linux, git, curl,
systemd and `getent` (so a tool can resolve a name: invariant 4).

`daffy-git-relay.service` (agent role, M6): `User=daffy`, the loopback
git relay that lets the tool user's git reach the `github` integration.
Its own spec: `agentd/git.md`.

`fleetd.service` (fleet role): `User=fleetd`, `Restart=always`. Its own
spec: `fleetd/supervision.md`.

`daffy-proc.service` (proc role): the user, group, supplementary groups,
bounding set, `PATH` and `UMask` of `agentd.service`, with
`ExecStart=agentd proc --fleetd <daffy.fleetdUrl> --tool-user agent` and
`Restart=no`: a lost pass is fleetd's to retry on a new VM (`on_lost`).

### Network

- exe.dev resolves every `*.int.exe.xyz` integration host to
  `169.254.169.254`, which is also the DNS server.
- An integration answers only `https://`: to plain `http://` exe.dev
  answers `301`. Every integration URL of daffy is `https://`.
- An nftables `output` rule: to `169.254.169.254`, port 53 is open to every
  uid. Every other port is open only to uid `0` and `daffy`. Others get
  `reject` with `admin-prohibited`. The table is `inet`: the same holds
  for the IPv4-mapped `::ffff:169.254.169.254`, and IPv6 link-local
  (`fe80::/10`) is closed to a socket of any uid but `0` and `daffy`
  (the kernel's own packets, neighbor discovery, pass).
- The tool user thus cannot call an integration: not Slack, not fleetd, not
  GitHub. A message, a model call or a fleetd call from a tool cannot
  bypass agentd, its hooks or its log.
- exe.dev routes an integration request by its `Host` header, not by SNI
  (checked 2026-10-28), so no rule here can open one integration host and
  not the others. The tool user's git reaches GitHub through the loopback
  git relay, which runs as `daffy` and sets `Host` itself (M6, D2,
  `agentd/git.md`).
- Other egress: open (`exe.dev` egress policy `all`, human-spec default).
  A narrower reach is a later change to this rule set.

### Integrations

| integration | type | attach to | used by |
|---|---|---|---|
| `llm` | `llm`, custom endpoint OpenRouter | `tag:daffy-fleet` only | fleetd model proxy (O1) |
| `fleetd` | `http-proxy --peer`, target the fleet VM, port 8000 | `tag:daffy-agent`, `tag:daffy-proc` | agentd → fleetd. fleetd knows the caller from `X-Exedev-Source-Vm`, and a child of its agent from `x-daffy-agent` (M7, A10: attribution, not authentication). |
| `slack-<agent>` | `slack` bot, bot token only; fleetd adds it (`fleetd/slack.md`) | `vm:<agent>` | the `slack` channel's outbound calls (`agentd/channels/slack.md`) |
| `daffy-builds` | `github --readonly`, repo `daffy` | `tag:daffy-agent`, `tag:daffy-fleet` | `daffy-deploy`, as root |
| `github-<agent>` | `github --repository <owner>/<repo>`, read-write or `--readonly`, no `--act-as-user` (M6) | `vm:<agent>` | the tool user's git, through the git relay (`agentd/git.md`) |
| `daffy-exe-api` | `http-proxy`, target `https://exe.dev` (fleetd posts to `/exec`), bearer: an exe.dev API token with `cmds = ["ls", "ssh", "integrations add"]` | `tag:daffy-fleet` | fleetd: VM state, unit probes, deploys, Slack integrations (`fleetd/supervision.md`) |
| `daffy-exe-proc` | `http-proxy`, target `https://exe.dev` (fleetd posts to `/exec`), bearer: a second exe.dev API token with `--tag=daffy-proc` and `cmds = ["new", "ls", "ssh", "rm"]` (K10) | `tag:daffy-fleet` | fleetd: run VMs, `new`, `rm` and the sweep's `ls` (`fleetd/procedures.md`, "Run VMs") |
| `notify` | `notify` | `tag:daffy-fleet` | fleetd alerts to the operator's devices |
| `<backend>` | `http-proxy`, target the MCP server's host, `--bearer -` (the credential); for example `github-mcp`, target `https://api.githubcopilot.com` (M5) | `tag:daffy-fleet` | the gateway's backends (`fleetd/gateway.md`) |

- The `llm` integration is `auto:all` by default. Setup detaches it from
  `auto:all`.
- No integration is `auto:all`. Each is attached by tag or by VM.
- exe.dev reserves integration names that start with `exe-`, so the API
  integration is `daffy-exe-api`. An `http-proxy` target is a host with no
  path: the proxy appends the request path.
- The `fleetd` peer integration means that a VM holds no credential for
  fleetd. fleetd's agent identity is the source VM name. This is the
  "scoped key" of the glossary from M3: the key lives at the exe.dev edge,
  and the VM name is the scope.

### Deploy (B2)

Builds live in GitHub releases (Q5). CI, on each push to `main`, once
the VM tests and `check-all` pass:

1. Builds `agentd`, `daffy` and `fleetd` for `x86_64-linux` with Nix.
2. Builds the agent and fleet system closures and the three images
   (agent, fleet, proc). Pushes the images to the registry. The proc
   image is a run VM's (`fleetd/procedures.md`, "Run VMs"): nothing
   deploys to one, so it has no closure in the release.
3. Per role: signs the closure with the key in the CI secret
   `NIX_SIGNING_KEY`, `nix copy --to file://<dir>` it, packs `<dir>` as
   `daffy-<role>-<sha12>.cache.tar.zst`, and writes the system store path
   to `daffy-<role>-<sha12>.path`.
4. Publishes the four files as the prerelease `build-<sha12>`. These are
   not `v*` releases (`.github/workflows/release.yml`) and have no notes.
5. Deletes `build-*` prereleases past `deploy.keep_builds`, oldest first.

CI: `.github/workflows/ci.yml`. Its NixOS VM tests (job `vm-tests`) run
on each pull request and push to `main`, alongside the gates (job
`check-all`); on `main`, once both pass, the steps above follow in job
`vm-tests`, from the store the VM tests built. A run on `main` is never
cancelled once started, so a `build-<sha12>` is never partial; a newer push
waits for it, and an even newer push replaces the waiting one, so a commit
whose waiting run was replaced has no `build-<sha12>`; a push that changes only `.seeds/` starts
no run and publishes nothing. When `check-all` or `vm-tests` fails on
`main`, job `diagnose` posts the run's facts with one curl to the
`ci-failure` procedure's trigger URL (`procedures/ci-failure.js`,
`fleetd/procedures.md`, "Trigger URL"): the repository secrets
`DAFFY_PROC_URL` (it names the fleet's host) and `DAFFY_PROC_TOKEN`. With either unset it
does nothing, and a failed curl is a warning, never a failed job.

On a VM, as root: `daffy-deploy <sha12> [--from <dir>] [--reboot]`. `--from` takes
the two files from `<dir>` instead of the release (the operator copied
them there); the steps from 2 on are the same.

1. Downloads the two files of this VM's role from `build-<sha12>`, through
   the `daffy-builds` integration: `GET
   https://github.int.exe.xyz/api/v3/repos/<owner>/<repo>/releases/tags/build-<sha12>`
   for the asset ids, then each asset by id
   (`.../releases/assets/<id>`, `Accept: application/octet-stream`).
   Not `gh release download`: gh fetches an asset from `api.github.com`
   itself, which answers 404 for a private repo.
2. Unpacks the archive and runs `nix copy --from file://<dir> <path>`. Nix
   checks the signature against `daffy.buildKey`. A closure without a
   valid signature fails here. No evaluation, no compile.
3. `nix-env -p /nix/var/nix/profiles/system --set <path>`.
4. `<path>/bin/switch-to-configuration switch`. A changed `agentd.service`
   restarts: the crash path (`agentd/startup.md`). A changed
   `daffy-child@.service` restarts each subagent the same way. A
   subsession's unit is transient, so a switch does not touch it, and it
   runs on (A20).
5. Deletes the download, then prints the old and new generation and the
   binary version: `agentd --version`, `agentd <semver> (<sha12>)` (on
   the fleet VM `fleetd --version`, `fleetd <semver> (<sha12>)`). The
   flake passes the commit to the build (`DAFFY_COMMIT`), so it is the
   `<sha12>` of `build-<sha12>`.

A deploy that reboots the VM (`--reboot`: after step 5,
`systemctl reboot`) first waits for its running subsessions (the active
`daffy-sub-*` units but the helpers), up to `deploy.subsession_wait`
(default `10m`, the NixOS option `daffy.deploy.subsessionWait`). It
prints the units it waits for; at the timeout it names the ones it
loses on stderr and reboots, and each
subsession that still ran is lost: its parent gets a `lost` item after
the start (A5, A20, daffy-a287).

A deploy that adds a tool (a new default in `tools.enabled`, as
`codemode` and `search_tools` in M5) changes no running context: the
tools array is part of the prefix, fixed until the next compaction
(`core/context.md`, "Prefix source"). After such a deploy, the operator
runs `daffy compact` on each agent that should get the tools (or waits
for its next compaction) before the live tests that use them. Until
then **live** `gateway-get-me` fails, naming the missing tools.

A rollback is `daffy-deploy` of an older `<sha12>` that is still kept, or
`nixos-rebuild switch --rollback`, which needs no download. O13 keeps the
log readable by N-1.

M3: the operator runs `daffy-deploy` over ssh. From M4, fleetd starts it
(`fleetd/supervision.md`).

### New VM

The operator runs, from the laptop or the fleet VM:

```
ssh exe.dev new --name <agent> --image ghcr.io/<owner>/daffy-agent:<sha12> \
  --registry-auth <user>:<token> --tag daffy-agent
ssh <agent>.exe.xyz sudo daffy-provision
```

For Slack, then, on the fleet VM: `daffy slack add <agent>`
(`fleetd/slack.md`). It attaches `slack-<agent>` to the VM.

For a git repo (M6): `ssh exe.dev integrations add github --name
github-<agent> --repository <owner>/<repo> --attach vm:<agent>`
(`agentd/git.md`).

`daffy-provision` gets the definition from fleetd, writes it, runs
`agentd init --data /var/lib/daffy --tool-user agent` as `daffy` (group
`daffy-op`, supplementary group `daffy`, as the unit) with the
capabilities of `agentd.service` (`systemd-run --wait`: init makes
`state.md` as `agent` through `daffy-tool-exec`), then starts
`agentd.service`. It exits with 4 if `agent.db` exists (O21), before it
writes anything. An agent VM's definition sets `tools.workdir` to
`/home/agent` or a clone in it ("Config") and `state.path =
"/home/agent/state.md"`. From M6 it also
writes the tool user's git author (`agentd/git.md`, "Git config").

### NixOS options

Set by the operator in the flake, in `nix/modules/daffy.nix`. Not
definition fields.

| option | default | meaning |
|---|---|---|
| `daffy.role` | none, required | `agent`, `fleet` or `proc` |
| `daffy.fleetVm` | none, required | name of the fleet VM. exe.dev VM names are global, so take a name of your own (the flake sets `daffy-fleet`; `fleet` is taken) |
| `daffy.operatorUser` | `exedev` | the operator's uid for both sockets (`agentd --operator`, `fleetd --operator`) |
| `daffy.toolUser` | `agent` | the uid that runs tools (`agentd --tool-user`) |
| `daffy.buildKey` | none, required | public key that signs build closures |
| `daffy.buildsRepo` | none, required | `<owner>/<repo>` that holds the `build-*` releases |
| `daffy.restartSec` | `2s` | `RestartSec` |
| `daffy.startLimit` | `10` per `300s` | `StartLimitBurst` / `StartLimitIntervalSec` |
| `daffy.fleetdUrl` | `https://fleetd.int.exe.xyz` | fleetd's agent API through the `fleetd` integration, no `/v1` (`agentd --fleetd`, `daffy-provision`, `daffy-restore`) |
| `daffy.git.*` | see `agentd/git.md`, "NixOS options" | the git relay (M6) |
| `daffy.deploy.subsessionWait` | `10m` | `deploy.subsession_wait`: how long a deploy that reboots the VM waits for running subsessions (M7, A20) |
| `daffy.agent.extraPackages` | `[]` | packages in the agent closure, on the PATH of agentd, its children and its tools (daffy-db597a) |

`daffy.agent.extraPackages` is how a tool reaches an agent VM: a VM
never builds or substitutes (invariant 6; `nix.settings.substituters =
[]`), so a program an agent runs is in the signed closure that
`daffy-deploy` installs, or it is not there. There is one agent closure,
so the list holds for every agent VM. The flake sets `[ chrome.chrome
daffy.xtask ]` (`nix/chrome.nix`, `packages.xtask`): headless Chrome
and a prebuilt `xtask`, run from the clone (or with `DAFFY_REPO=<clone>`),
so an agent can run `xtask dash-audit --url <fleet>`. `xtask dash-shots`
and `dash-audit` without `--url` still need cargo (they render the
fixture with a fleetd test), so not on a VM. The browser is Google's
headless-only `chrome-headless-shell` (nixpkgs' Playwright packages),
about 328 MB on the agent closure where full Chromium adds 1376 MB; the
flake check `chrome-headless-shell` proves its screenshot and CDP.

## Functions

- `ToolUser::command(program)` and the file IO requests (`serve_io`, run
  by `agentd tool-io`): in the core's tools, for each tool effect. See
  "How a tool runs as `agent`".
- `daffy-tool-exec <program> [<arg>...]`: see "How a tool runs as `agent`".
- `daffy-deploy <sha12>`: see "Deploy".
- `daffy-provision`: see "New VM".
- `agentd git-relay`: see `agentd/git.md`.

## Invariants

1. No file and no environment variable on an agent VM holds a model key, a
   channel credential, a fleetd credential or a registry credential.
2. Every tool effect runs with uid `agent`: processes, file IO and
   background jobs.
3. uid `agent` cannot write `<data>`, the definition, a hook or the Nix
   store, and cannot connect to the control socket.
4. uid `agent` cannot connect to any integration host. DNS works. Its
   git reaches the `github` integration only through the git relay
   (`agentd/git.md`).
5. A restart boots the generation that `/nix/var/nix/profiles/system`
   points to.
6. A VM never compiles Rust and never evaluates nixpkgs.
7. agentd restarts on every exit except 0, 3, 5, 6 and 7.
8. A deploy restarts agentd only through SIGTERM and the normal start. It
   never stops a background job, and stops a subsession only by a reboot
   after `deploy.subsession_wait`.
9. agentd holds no capability. Only `daffy-tool-exec` holds one that
   changes a uid, and it drops only to `agent`. uid `daffy` cannot become
   root.
10. Every path that systemd opens as root for a background job runs only
    through directories that only root can write.
11. Every tool process (a `bash` step, a file effect, a background job)
    runs with `no_new_privs`.
12. agentd reads a file for the tracker, and signals a tool process, only
    as `agent` (a `tool-io` request).
13. Every child runs on its parent's VM: its agentd as `daffy`, its tools
    as `agent`. No request from `daffy` makes a child unit that runs as
    root or as another user (M7).

## Failures

| Failure | Behavior |
|---|---|
| agentd exits with 3, 5, 6 or 7 | The unit stays `failed`. The stderr lines are in the journal. fleetd reports it (`fleetd/supervision.md`). |
| agentd crashes 10 times in 5 min | The unit stays `failed`. Same report. |
| `daffy-deploy` cannot download, or `build-<sha12>` does not exist | Exit 1 before the profile changes. The error names the release and the kept builds. The running generation keeps running. |
| New generation does not boot agentd | The unit fails as above. The operator runs `daffy-deploy` of the old `<sha12>`. |
| `daffy-tool-exec` cannot drop (no wrapper, no file capabilities, a bad `/etc/daffy/tool-user`) | It exits 125 and the effect does not run: a `bash` step ends `exit 125` with the reason; a file effect fails with `cannot run as tool user uid 901: ...`. At start, the `tools.workdir` check fails the same way: exit 5 at `init`, `definition_invalid` after. |
| A tool's working directory that `agent` cannot enter (gone, or closed to it) | `daffy-tool-exec` exits 126 after the drop and the program does not run: a `bash` step ends `exit 126` after `daffy-tool-exec: cannot run bash: cannot enter <dir>: <reason>`. |
| Integration host unreachable | agentd treats fleetd as unreachable (O10). The Slack channel is down (`core/channels.md`). |
| VM restart | systemd starts agentd. Background jobs that ran are gone: recovery gives `interrupted: outcome unknown` (`core/step.md`). |
| Disk full | agentd exits with 1 and restarts with backoff. fleetd alerts (`fleetd/supervision.md`). |

## Tests

NixOS VM tests (`nixosTest`, `nix/tests/`) run in CI on each pull
request and push to `main`. Tests marked **live** run against exe.dev
after CI on `main`, through `cargo xtask vm-live`, and are the milestone
proof.

- Given a commit on `main`, then CI pushes the three images and both closures,
  and a new VM from the agent image starts agentd (**live**, M3 test 1).
- Given a VM on generation 1, when `daffy-deploy` switches to generation 2
  and the VM restarts, then `agentd --version` reports generation 2's
  build (**live**, M3 test 2).
- Given an agent VM, then no file under `/` (except `/proc`, `/sys` and
  `/nix/store`) and no process environment contains the test model key,
  the test Slack tokens or the test registry token (**live**, M3 test 9).
- Given an agent VM, when uid `agent` or uid `daffy` calls
  `https://llm.int.exe.xyz/v1/models`, then the call fails (**live**, M3
  test 10).
- Given an agent VM, then `getcap` shows `cap_setuid,cap_setgid=ep` on
  `/run/wrappers/bin/daffy-tool-exec`, and a program it runs for uid
  `daffy` runs as uid `agent` with no capability: the exe.dev kernel
  keeps file capabilities (**live**).
- Given a `bash` step, then it cannot write `definition.toml`, `agent.db`
  or a hook, and connecting to `agentd.sock` fails (M3 test 13).
- Given a `write` step to `/var/lib/daffy/definition.toml`, then the result
  is an error that names the path and "permission denied", and the file
  does not change. (The guard, as `agent`, cannot read the file, so it
  does not refuse first with "you have not read".)
- Given a `write` step through a symlink in `/home/agent` that points to
  `agent.db`, then the write fails.
- Given a `bash` step, when it runs `curl http://<any>.int.exe.xyz/`, then
  the connection is refused. `getent hosts example.com` succeeds.
- Given uid `daffy`, when it runs `systemd-run --unit=daffy-bg-<n>` with
  `--uid=0`, with `--uid=1000` or with no `--uid`, or a transient
  `daffy-bg-start@<n>.service`, `daffy-bg-thaw@<n>.service` or
  `daffy-bg-clean@<n>.service`, then
  systemd refuses it. Given a job file
  with a `uid` field, then `daffy-bg-start@<n>.service` fails and no job
  runs.
- Given agentd, then its inheritable, permitted, effective and ambient
  sets in `/proc/<pid>/status` are empty, its bounding set is
  `CAP_SETUID`, `CAP_SETGID` and `CAP_SETPCAP`, and its groups are
  `daffy-op`, `daffy` and `agent`.
  Given a process with agentd's uid, groups and capabilities, then
  `setuid(0)`, `setresuid(0, 0, 0)`, `setgid(0)` and `setuid(1000)` fail,
  and `daffy-tool-exec` runs its program as uid `agent` with no
  capability and `NoNewPrivs: 1`, where `setuid(0)` fails too. A `bash`
  step and a background job also show `NoNewPrivs: 1`.
- Given a `bash` step that leaves `sleep 600 &`, then the `sleep` is gone
  within 10 s of the step's end.
- Given a `bash` step that makes `state.md` a symlink to
  `definition.toml`, then no `state_changed` holds the definition's text.
- Given `tools.workdir` a git clone that `agent` made (`0700`, which
  `daffy` cannot enter), then a `bash` step, a background job and a
  subsession with a worktree each run in their directory as `agent`
  (`nix/tests/children.nix`).
- Given agentd's `TMPDIR`, then a `bash` step and a background job have
  the same `TMPDIR`, and a `bash` step has no `DAFFY_TOOL_ENV`. uid `agent` cannot run
  `daffy-tool-exec`.
- Given a `bash` step that runs `git status` in a repo of `agent`'s,
  then git writes nothing to stderr (no `unable to access` of a file
  under `/var/lib/daffy`).
- Given uid `daffy`, when it plants `output` and `exit_code` in
  `<data>/bg/<n>/` as symlinks to `/etc` and starts
  `daffy-bg-start@<n>.service`, then no file in `/etc` is written, and the
  output is in `/var/lib/daffy-bg/<n>/`. uid `daffy` cannot make an entry
  in `/var/lib/daffy-bg`. Given a job file that is a symlink, then
  `daffy-bg-start@<n>.service` fails.
- Given uid `exedev`, when it runs `daffy status`, then it answers.
- Given agentd killed with SIGKILL, then systemd starts it within 5 s, and
  the log has a new `agentd_started`.
- Given agentd exits with 7, then the unit is `failed` and not restarted.
- Given a background job, when `daffy-deploy` restarts agentd, then the job
  still runs, and its result arrives as a `tool:<step_id>` item. Then
  `/var/lib/daffy-bg/<step_id>/` and `/var/lib/daffy/bg/<step_id>/` are
  removed.
- Given an archive whose closure is not signed by `daffy.buildKey`, when
  `daffy-deploy` runs, then it exits with 1, and the profile does not
  change.
- Given `daffy-provision` on a VM with an `agent.db`, then it exits with 4,
  and the DB does not change.
- Given uid `daffy`, then it can start `daffy-sub-start@<n>.service` and
  `daffy-child@<name>.service`, and systemd refuses a transient
  `daffy-sub-<n>` that it makes itself, with any `--uid` (M7).
- Given a running subsession, when `daffy-deploy` restarts agentd, then
  the subsession runs on, and its item arrives once after the restart
  (A20).
- Given a subagent with a `state.md` and a definition, then
  `daffy-child@<name>` runs its agentd as `daffy`, its tools run as
  `agent`, its `send` to `parent` reaches the parent's inbox, and a
  subsession it spawns reports to it (M7 done-when 4).
- Given a paused or held parent, then its subsession units are frozen,
  its subagents are paused, and no child's model call succeeds; a resume
  undoes it (M7 done-when 7; **live** `child-cascade`, `--destructive`).

## Config

No definition fields: an agent must not be able to change its own VM.
The VM is set by NixOS options ("Data", "NixOS options"). CI's one
setting is `deploy.keep_builds` (default `30`), in the workflow.
`deploy.subsession_wait` is the NixOS option
`daffy.deploy.subsessionWait` (M7).

`tools.workdir` and `state.path` keep their definition fields and their
defaults. An agent on a VM sets `tools.workdir = "/home/agent"`, or a
git clone in it (`/home/agent/<repo>`) when its children get worktrees
(A12: `git worktree add` needs a git work tree; `agents/pm.toml` sets
`/home/agent/daffy`), and `state.path = "/home/agent/state.md"`: the
default `~/state.md` is in `daffy`'s HOME, which `agent` cannot write. A
clone that `agent` makes is `0700`; agentd needs no access to it. agentd refuses to start with
`--tool-user` if `agent` cannot write `tools.workdir` or the directory of
`state.path` (exit 5 at `init`, `definition_invalid` after).

## Not in scope

- Domain allowlists for egress. The rule set above is the one place to add
  them.
- Pools and VM sizes: Q3 is closed, defaults first.
- A terminal in the dashboard (M4: not in scope).
- fleetd's own unit and supervision: `fleetd/supervision.md`.
