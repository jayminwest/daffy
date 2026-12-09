# Research environment: notes for a later milestone (2026-11-04)

Status: a note, not a plan. Nothing here is in `milestones.md` yet. The
numbers are list prices read on 2026-11-02 and estimates. Replace them with
numbers measured in the pilot.

## Decided 2026-11-05 (supersedes the sections below where they differ)

- The environment is `lab/` in the operator's research repo
  (`<owner>/research`), not its own repo and not in daffy. The gateway
  backend is `lab.*`, not `research.*`. Daffy stays a pure runtime.
- The researcher's definition and identity live in the research repo too;
  they are deployed with `daffy def add` like any user's agent. Daffy's
  side shrinks to the remaining "What daffy needs" items that are daffy
  bugs or features found by running it.
- The focus is mechanistic interpretability. Queue: "Progress Measures for
  Grokking via Mechanistic Interpretability" (the pilot), then Goodfire's
  "Neural Networks Are Already Clean", then Weight-Space Programming.
- Budget: about $1,500/month for 6 months (about $9,000), covering tokens,
  compute and daffy hosting. The lab's monthly and lifetime caps match it.
- The verifier is a subagent, not a subsession. A subsession has gateway
  reads only (A19), so it cannot call `lab.run` or `lab.subject`, and it
  cannot `set_timer` to wait on a job; a forked one also sees the
  parent's expected numbers. A subagent is durable, keeps its writes,
  polls with timers and starts `fresh` from its own definition. Its
  spawn prompt carries the protocol and `done.md`, never the expected
  numbers. Daffy seeds this leans on: daffy-8771 (budgets and alerts per
  child path), daffy-d988 (`spawn_subagent` requires a prompt),
  daffy-acac (operator commands to a subagent). Where the sections below
  say "verifier subsession", read "verifier subagent"; the researcher
  needs `spawn_subagent`.

## Goal

Daffy agents that replicate published ML research on their own, and later
do new research. The first target is "Sparks of Weight-Space Programming"
(Takehi, Teoh, Zhang, Khattab, MIT CSAIL, 2026-11-02):
<https://rikiyat.github.io/blog/weight-space-programming/>.

In that paper GPT-6 Astra reads, fixes and writes neural network weights
with no gradient descent. It has eight experiments: MLP policies, DDPMs,
char-level transformers, a Kinetix policy, MinAtar and 9x9 Go networks
written from scratch, Gemma 3 270M sycophancy, and Qwen3.5-0.8B math.

The authors' logs repo is close to complete:
<https://github.com/RikiyaT/lm_understand-logs>. It has every prompt and
reply, the sandbox code, the evals and most networks. It does not have the
PPO checkpoints or the Exp 7 fine-tunes (17 GB; a rebuild script is
included). Astra ran as `codex exec`, with every Codex tool off, at effort
`high` (exp 1, 2, 4), `xhigh` (3, 5, 6, 7) or `max` (8).
`model_context_window=872000`. Their config: `harness/codex_config.toml`
in that repo.

## Decision: a research environment behind the gateway

Agent VMs stay small and hold no credential. A separate service, in its own
repo, does the research compute. Agents reach it as one gateway backend,
`research.*`, through codemode. It is an MCP server over Streamable HTTP
(`fleetd/gateway.md`).

This removes most gaps that daffy would otherwise need closed:

| Gap | Without the environment | With it |
|---|---|---|
| Python/ML on the VM | image change (daffy-f1b6) | lives in the environment |
| GPU | none on exe.dev | Modal |
| Astra as a raw subject | provider is Anthropic-shape, no reasoning effort, tools array always sent (O2, O17) | `subject` runs `codex exec`, as the authors did |
| Blinding | children share the VM, tool user has open egress | answer keys and hidden opponents never reach the VM; a subject gets `score()` only |
| Huge prompts and weights | `compact_at` 267k by default; Exp 4's prompt is 355k | they stay in the environment |

### Interface (asynchronous)

```
run(name, code|cmd, image, resources, timeout, max_usd) -> job
status(job)             # state, cost, tail of output
read(job, path, range)  # small text, capped
subject(name, model, effort, prompt, tools, budget) -> job
```

- `name` is the idempotency key, scoped by the caller as
  `<agent>/<name>` (from the gateway's `x-daffy-agent`) and stored with a
  hash of the spec. A repeated name with the same spec returns the
  existing job, so a gateway `unknown` cannot start a second job. The
  same name with a different spec fails with `name_conflict`.
- Every call returns at once. `gateway.call_timeout` is 120s, and a slow
  call answers `unknown`.
- Results stay under `gateway.max_result` (256 KB). Large files stay in
  the environment, and agents read summaries and slices.
- The agent checks jobs with `set_timer`. A push that wakes the agent comes
  later, and only if polling costs too much.
- Each run keeps an immutable record of its code, image digest, seed and
  output hash, and returns the hash. The agent's log holds only what it
  saw, so the run records are the other half of the audit trail.
- Hard `max_usd` per job, plus daily and lifetime caps. Subject model
  calls do not go through fleetd, so fleetd's budgets and kill switch do
  not cover them. The environment needs its own kill switch.
- Budget: reserve a job's worst case before it starts (compute: timeout
  times the rate of the resources asked for; subject: input tokens plus
  max output tokens at list price), refuse if it does not fit, and settle
  the actual cost when the job ends. Compute jobs are killed at
  `max_usd`; a model request cannot be stopped halfway, so the
  reservation is the bound.
- Errors have a stable code and a hint: `budget_exceeded`,
  `name_conflict`, `killed`, `not_found`.

### Where it runs

Decided 2026-11-05: Modal runs every job, CPU and GPU. No home runner.

- Control plane: a small exe.dev VM. One systemd service (run with
  `uv`) holds the MCP server and the reconciler; SQLite on local disk
  holds jobs, records and the budget ledger. Its only secret is the Modal
  token. The gateway reaches it through the exe.dev http-proxy
  integration `research`. A NixOS module, like daffy's VMs, can come
  later.
- Later: Cloudflare R2 ($15/TB/mo, no egress fee) for large artifacts,
  and Litestream backups of SQLite to R2. The run records are the audit
  trail, so back them up before any result goes public.
- Not chosen: the control plane on Modal itself (a web endpoint plus an
  always-on container). SQLite on a Modal Volume is a poor fit (commit
  semantics, one writer), and the kill switch would sit inside the
  provider it has to stop.
- Runner: Modal (per-second, scales to zero, $30/mo free, preemptible by
  default). Generated code runs in Modal Sandboxes with networking
  blocked. Keep the runner behind the job interface, so a second runner
  is one module.
- Not now: the operator's workstation (M2 Ultra) as a CPU runner. It
  saves about $100–300 on this paper, less than the cost of securing it
  (a Linux VM with no mounts, untrusted code at home), and its GPU is
  unreachable from Linux. Revisit through dstack or SkyPilot SSH fleets
  if spend shows it pays. Runpod or a dedicated Hetzner server once GPU
  load is steady.
- Blinding: Astra ran with every Codex tool off, so a `subject` job only
  calls the model (egress to the OpenAI API only) and executes nothing.
  A separate `run` job executes the code from its reply with no network,
  with answer keys mounted read-only, and returns only the score.
- Final scoring runs in one pinned Linux image.
- `subject`: `codex exec` in a Modal Sandbox whose only allowed egress
  is the OpenAI API, with the key as a Modal secret and a clean
  `CODEX_HOME`. Every job then goes through one runner, and the control
  plane holds only the Modal token.
- Answer keys and hidden opponents live in Modal volumes or secrets,
  never in a repo, and are mounted read-only into scoring jobs only.

### Codebase

Python: Modal's main SDK is Python, and so are the job images. Same
principles as daffy: the core decides, the front ends translate.

```
research-env/
  src/research_env/
    core/             domain logic, no IO
      jobs.py         job spec, states (queued, running, done, failed,
                      killed), idempotency
      budget.py       reserve, settle, caps, kill switch state
      records.py      immutable run records and their hashes
    store.py          SQLite: jobs, records, budget ledger
    runner.py         the runner interface: start, poll, cancel, fetch
    modal_runner.py   the Modal implementation (Sandboxes)
    reconciler.py     background loop: poll running jobs, settle cost,
                      write records, enforce timeouts and caps
    mcp.py            front end: run, status, read, subject
    cli.py            operator front end: jobs, record <id>, kill, caps
  images/             pinned job images
    subject-codex/    codex exec, every tool off
    wsp-exp5/         the paper's MinAtar harness and scorer
  tests/              core tests and a fake runner (no Modal in the gates)
```

A call: `run` arrives through the gateway; the core checks idempotency,
reserves budget, writes the job and starts a Sandbox, then returns the
job id in seconds. The reconciler polls the Sandbox, settles the cost,
hashes the outputs and writes the record. `status` and `read` serve from
SQLite and stored artifacts, never from Modal directly. Adding a paper
adds an image, not core code.

### List prices seen (2026-11-02)

| Provider | Price |
|---|---|
| Modal | L4 $0.80/h, A100 80GB $2.50/h, H100 $3.95/h, CPU $0.047/core-h, memory $0.008/GiB-h |
| Runpod | 4090 $0.34–0.89/h, A100 $1.19–1.79/h, H100 $2.69–3.99/h |
| Hetzner | RTX PRO 6000 96 GB from EUR 1,499/mo, plus a setup fee |
| OpenRouter `openai/gpt-6-astra` | $10 / $1 / $50 per 1M input / cached / output tokens; `:batch` half price |
| OpenRouter `anthropic/claude-opus-5.5` | $4 / $0.20 / $20 |

The pricing pages do not confirm network isolation; test it before relying
on it.

## Cost estimates

Astra cost of the published runs, from the logs' token counts at the
OpenRouter rates above: about $200. By experiment: 7 $95, 8 $58, 6 $26,
3 $10, and 1, 2, 4, 5 $3–4 each. This leaves out the authors' trial runs
of earlier prompt versions.

| | One pass, published networks | Full replication (3–5 trials, retraining) |
|---|---|---|
| Astra subject | ~$200 | $500–800 |
| Researcher and verifier (Opus 5.5) | $100–300 | $300–800 |
| Compute | $150–400 (mostly Exp 8) | $300–1,000 |
| Total | $450–900 | $1.1–2.7k |

- Exp 8 is the GPU-heavy one: a generation pass is up to about 16.8M
  tokens, about 9k tokens/s to finish in their 30 minutes, and it used
  vLLM. The other experiments are mostly CPU; a home CPU runner would
  save about $100–300 on this paper (not taken, see "Where it runs").
- Program scale: pilot $500–1,500 in the first month. One replication a
  week is $4–12k/mo. A fleet of 4–8 agents is $15–40k/mo. A new project
  is $2–20k. Tokens dominate unless we train large models.
- Expect 30–50% of spend on failed runs. Review capacity, not money,
  limits how far this scales.

## Codex plans

There is no plan today. Use an API key first. A Pro plan ($100, $200 or
$500/mo; no 5-hour limit; weekly limits "may apply", with no numbers given)
may pay off for Exps 6–8. Before buying one, check that:

- the plan includes `gpt-6-astra` in the CLI at `max` effort;
- it allows a context near 872k;
- the terms allow automated `codex exec` at this volume. OpenAI's pricing
  page recommends API keys for automation.

Plus ($20) is too small: about 5–45 Astra messages per 5 hours.
Source: <https://learn.chatgpt.com/docs/pricing>. The terms pages returned
403 and are unread.

## What daffy needs

1. Done 2026-11-05: the bugs an unattended agent would hit are closed:
   daffy-9079 (a reply with no `send` was lost), daffy-ee24 (the nightly
   timer's turn did not report), daffy-0642 (a lost subsession was
   silent) and daffy-a882 (a lost subsession lost its tail).
2. Add `agents/researcher.toml` and `spec/agents/researcher.md`, after
   the PM's pattern. Opus 5.5, `limits.daily_cost` about $40, codemode,
   timers, `spawn_subsession`. The identity says to write the protocol
   before running, run k trials and report distributions, never claim a
   replication before an independent verifier reproduces it, and check
   jobs with timers.
3. Add M8 to `milestones.md` and move R5 up in `ROADMAP.md`. Done when,
   checked live and never a gate:
   - the researcher replicates Exp 5 with no operator help after the
     start;
   - a fresh verifier subsession re-scores through the environment and
     matches within standard error;
   - every reported number traces to a run record;
   - spend stays under the caps.
4. Operator setup, no code: a new VM and `daffy-provision`,
   `daffy def add`, an exe.dev `http-proxy` integration `research`,
   `daffy tools backend add research https://research.int.exe.xyz/mcp/`,
   `daffy tools grant researcher 'research.*'`, and a `github`
   integration for a results repo.

The current defaults need no change: `gateway.call_timeout` 120s,
`gateway.max_result` 256 KB, `tools.codemode.timeout` 300s,
`tools.codemode.max_calls` 100.

## Order

1. Done: the bug fixes.
2. The environment on Modal (CPU jobs, Sandboxes) with `subject`: 2–3 days.
3. The researcher definition, the M8 spec and the setup: 1 day.
4. The Exp 5 pilot (MinAtar, one reply per game, about $4 in Astra calls,
   CPU scoring; target Breakout 517.4, Seaquest 53.1, Asterix 53.2): 1–2
   days unattended. PPO baselines come from the published table, because
   their checkpoints are not released.
5. Exps 1–4, then 3 and 6 with blinding and the verifier, then Modal GPU
   jobs and Exps 7 and 8.

Start the first month with a $1,000 hard cap on Modal and R2, and no
reserved capacity.

## Open questions

- Does Astra work through daffy's provider at all? This only matters if a
  daffy agent, rather than the environment, ever calls Astra.
- How often do single results reproduce? Exps 5, 6 and 8 report one run
  per setting, and the authors left out runs of earlier prompt versions.
  Report distributions, not pass or fail.
- Replicating a paper with no logs repo needs real verification: a
  pre-registered protocol, a verifier that never sees the expected
  numbers, and k trials. Treat it as a later goal.
- Who reviews the results once several agents run at once?
