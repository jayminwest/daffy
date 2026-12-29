# Runbook: the project's procedures on the fleet (M10 sign-off)

For seed `daffy-263ded` (`spec/milestones.md` M10, done-when 8). Three
procedures in `procedures/` run on the project's fleet:

| procedure | started by | reads | reports to |
|---|---|---|---|
| `nightly-review` | schedule, 03:00 America/Los_Angeles | merged PRs, `.seeds/issues.jsonl` (GitHub), while one call can carry it | `agent:daffy-pm` |
| `ci-failure` | the trigger URL: one curl in `ci.yml` job `diagnose` when `check-all` or `vm-tests` fails on `main` | the failed jobs' logs (GitHub) | `agent:daffy-pm` |
| `alert-triage` | a fleet alert (`agent_down`, `replication_lag`, `budget`, `disk_low`, ...; never `proc_failed`) | `fleet.status`, `fleet.alerts`, `fleet.events` | `agent:daffy-pm` |

Each reads only, and a failed run pushes to the operator. Each file's
header lists its grants. `cargo test -p daffy-core --test procedures`
checks that all three parse and compile.

The tracker is the one read a run VM cannot make once it is large.
`github.get_file_contents` answers the whole file at once, and two caps
then bite (daffy-47999b): a call whose result is over
`daffy.fleet.proc.maxResult` (`64KB`) is journaled as the error
`bad_value`, and an answer over `gateway.max_result` (`256KB`) reaches the
script cut, with a `[cut: showed …]` marker, so the step would read a
prefix of the file. `.seeds/issues.jsonl` is past 700KB and only grows, so
`nightly-review` reads the size in the `.seeds` listing first and makes no
doomed read: its result says `seeds: not read: the tracker is <n> bytes,
over the 20KB one call can carry`, and its report names the seed ids the
merged PRs name, leaving the matching against open seeds to `daffy-pm`,
which reads the tracker in its own clone every night. That is the normal
state, not a failure: the run succeeds and the report still goes out.
Raising `maxResult` only moves the day the read fails again. A tracker one
call can carry is read as before, and the result says `seeds: read`; if
the backend does not list a directory, a cut answer or a journaled
`bad_value` is still reported as `not read`, never as a prefix or an empty
tracker.

## Before

The procedure setup (`daffy-99fdc1`) is done: `daffy.fleet.proc.enable`,
the `daffy-exe-proc` integration, the registry credential, the
`daffy-proc` image of the fleet's build in GHCR. Then, from a checkout:

```
cargo xtask vm-live --only proc-sweep
cargo xtask vm-live --write --only proc-run
```

`proc-run` makes one run VM, makes one model call as agent-1's
definition and deletes its procedure after.

## Save the three

The files go to the fleet VM over ssh; `daffy` runs there as `exedev`.

```
for p in nightly-review ci-failure alert-triage; do
  ssh my-fleet.exe.xyz "cat > /tmp/$p.js" < procedures/$p.js
  ssh my-fleet.exe.xyz daffy proc add $p /tmp/$p.js
done
```

A later change: `daffy proc push <name> /tmp/<name>.js -m '<why>'`.

Grants (each file's header):

```
daffy tools grant proc:nightly-review github.search_pull_requests
daffy tools grant proc:nightly-review github.pull_request_read
daffy tools grant proc:nightly-review github.get_file_contents
daffy tools grant proc:ci-failure github.get_job_logs
daffy tools grant proc:ci-failure github.get_file_contents
daffy tools grant proc:alert-triage fleet.status
daffy tools grant proc:alert-triage fleet.alerts
daffy tools grant proc:alert-triage fleet.events
```

`ci-failure` reads its logs with `github.get_job_logs` when the
`github` backend has it (`daffy tools list`); without it the agent
call looks for them itself, and the result says `logs: not read`.

Caps (optional; the files' `limits.cost` bounds each run):

```
daffy proc cap nightly-review --daily 5
daffy proc cap ci-failure --daily 10
daffy proc cap alert-triage --daily 5
```

## Run each once by hand

```
daffy proc run nightly-review --args '{"since":"<yyyy-mm-dd>"}' --wait
daffy proc run ci-failure --args '{"repo":"<owner>/daffy","run_id":<id of a failed run>,"sha":"<sha>"}' --wait
daffy proc run alert-triage --args '{"event":{"seq":0,"kind":"alert","agent":"daffy-pm","payload":{"code":"agent_down","text":"a test"}}}' --wait
```

Each prints its result; `daffy-pm` gets a `procedure` item. A failure:
`daffy proc status <run>`, `daffy proc logs <run>`, the run's page on
the dashboard.

## The CI curl

```
ssh my-fleet.exe.xyz daffy proc token add ci-failure     # printed once
gh secret set DAFFY_PROC_TOKEN                              # paste it
gh secret set DAFFY_PROC_URL --body https://my-fleet.exe.xyz:8001/proc/ci-failure
```

Both are secrets: the URL names the fleet's host, and the logs of a public
repository are public. The job's curl prints no error text, so a failed
call shows only as its warning.

With either unset, job `diagnose` prints that it did nothing. Check the
URL from outside exe.dev (Q9):

```
cargo xtask vm-live --write --only proc-url
```

The next failed run on `main` shows as a `url` run in
`daffy proc runs ci-failure`. A revoked token: `daffy proc token rm
ci-failure <prefix>`, then a new one and `gh secret set` again.

## The other live tests

```
cargo xtask vm-live --write --only proc-fork,proc-budget
cargo xtask vm-live --destructive --only proc-resume
```

`proc-resume` stops `daffy-proc.service` on the run VM over ssh in a
step that spins about a minute, and waits for the next pass on a new VM
(`lostAfter` 60 s, then a boot).

## Sign off

After a night of `nightly-review`, one `ci-failure` run from CI and one
`alert-triage` run from a real alert (`daffy proc runs <name>`), mark
M10 signed off in `spec/milestones.md` with the run numbers.
