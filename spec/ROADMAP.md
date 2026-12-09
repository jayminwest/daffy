# Roadmap

Purpose: where Daffy is and what comes after M6. `milestones.md` is the
build contract and its "done when" lists are the tests. This file is
the plan. An item here is not a milestone until it has a section in
`milestones.md`. The operator decides the order.

## Status (2026-10-28)

| # | Goal | Status | Seed |
|---|---|---|---|
| M0 | Agent loop | done | daffy-b185 (closed) |
| M1 | Crash recovery | done | daffy-5282 (closed) |
| M2 | Context and compaction | done | daffy-4d6b (closed) |
| M3 | Fleet on exe.dev | signed off 2026-10-30 (`milestones.md`; soak 2026-10-27..28) | daffy-a9d8 (closed) |
| M4 | Dashboard | done | daffy-f28a (closed) |
| M5 | Codemode and gateway | signed off 2026-10-28 (`milestones.md`); seed still open | daffy-05db |
| M6 | PM agent live | built; done-when 1-3 passed live 2026-10-28; 4 (`pm-nightly`, 7 nights, first 2026-10-28) and 5 (`pm-quiz`, from 2026-11-26) wait on the clock | daffy-4b91, daffy-5da5 |
| M7 | Subagents and subsessions (R1) | signed off 2026-10-30 (`milestones.md`; CI on `2434174` to confirm) | daffy-2ac7 |
| M8 | Unattended research agent (R5) | done 2026-11-20: grokking pilot accepted by the operator, with named exceptions (`milestones.md` M8 sign-off) | daffy-a21749 |

## Next

None of these has a milestone yet. Each needs a scope and a "done
when" in `milestones.md` before work starts.

### R1. Subagents and subsessions

An agent starts children on its own VM: subagents (durable, each its own
agentd) and subsessions (one task each, recorded like an agent, never
resumed). Children run in parallel, and a spawn does not block. Depth is
at most three: agent, subagent, subsession. Design: `decisions.md`
A1-A24, from `human/subagents.md`. Spec: `core/children.md`; milestone
M7, signed off 2026-10-30. Seed daffy-2ac7.

### R2. Web search tool

A web search tool for agents, reached like every other external tool
through codemode and the gateway (M5), granted per agent.

Draft spec (PROPOSED, 2026-11-30): `fleetd/websearch.md`. One hosted
MCP backend `websearch` (vendor: Exa, operator 2026-11-30) behind an
exe.dev `http-proxy` integration; no fleetd code for the base, only
operator setup. W2-W4 are agreed as proposed; the W1 spend cap is open.
Seeds daffy-8c7042 (setup), daffy-3ca292 (live tests), daffy-e9640e
(untrusted marker, W3 agreed).

Done when (proposed):

1. W1-W4 are closed in `decisions.md`, and `fleetd/websearch.md` loses
   its PROPOSED marker.
2. `daffy tools backends` lists `websearch` refreshed, with no error, and
   no websearch key is in `fleet.db`, a backend URL or any VM.
3. `vm-live` `websearch-refresh`, `websearch-search` and
   `websearch-not-granted` pass; `websearch-subsession` reports `ok` or
   the W4 outcome; `websearch-extract` passes if W2 grants extract.
4. Each granted agent's identity carries the untrusted-content rules,
   and only named tools are granted (no `websearch.*`, code context or
   deep research).
5. For one month of real use, the vendor's call count matches the `ok`
   websearch rows in `gateway_calls`, and spend stays under the W1 cap.

### R3. Optimizations and security reviews

Performance and cost work, and security reviews of the gateway, the git
relay, fleetd auth and the VM image. Open seeds already in this area
include closure size (daffy-7b2a) and fleetd drain (daffy-a287).

### R4. PM agent runs the project

The operator runs the project through `daffy-pm`, not through
development sessions on a laptop or personal server. `daffy-pm` needs
access to the whole fleet (status, logs, definitions, control) and wider
GitHub access: admin-type grants. The first step is a read-only codemode
tool for live fleet state. Today `daffy-pm` sees only the repo and
GitHub. To be worked out: which grants, how they are scoped and
revoked, and what stays operator-only. `daffy-pm` is to merge PRs, as
the only agent that can (operator, 2026-10-28; decided 2026-11-04: `decisions.md` M1-M3). This
changes D4 in part and "Not in scope" in `agents/pm.md` (watching other
agents, merging its own PRs).

### R5. Dogfood agent

An agent that works on something unrelated to Daffy, run through Daffy,
to test that Daffy works as intended for real work.

Now M8 (`milestones.md`): the mech-interp researcher in
`<owner>/research` (operator, 2026-11-20).

### R6. Fleet git and GitHub identity

Today one change shows three identities: the commit author is
`<agent>@agents.daffy.invalid` (no GitHub account), the push is
`exe-dev-github-integration[bot]` (D11), and the PR is the operator's
account (the gateway's `github` tools). R6 gives the fleet one identity
that scales with the number of agents and still names each agent.
Proposal and alternatives: `open.md` Q1. Draft for option (b), a GitHub
App whose key fleetd holds: `fleetd/github-app.md` (PROPOSED,
2026-11-30).

Proposed "done when" (for `milestones.md`, the operator's to add):

1. On `daffy-pm`, `vm-live --write --github-repo jayminwest/daffy` runs
   `github-app-mint`, `git-ls-remote`, `git-push`, `git-main-refused`,
   `github-api-main-refused`, `gateway-get-me` and `gateway-write`, and
   all pass: the push and the issue show `daffy-fleet[bot]`, and the D4
   ruleset refuses the bot on `main` by git and by the API.
2. A commit pushed by an agent has author `<agent>`, email
   `6003610+daffy-fleet[bot]@users.noreply.github.com`, and a
   `Daffy-Agent: <agent>` trailer.
3. After `daffy git revoke <agent> <repo>`, the agent's next fetch gets
   403 with the grant hint.
4. No GitHub key or token is in `fleet.db`, a journal line, an alert or
   an agent VM (the grep test), and no `github-<agent>` or `github-mcp`
   integration and no PAT is left.

### R7. Eval suite

Today's tests prove that daffy is correct: replays check request bytes
and the kill harness checks crashes. Nothing measures how well an agent
does its work. R7 adds behavioral evals: `cargo xtask eval`, never a
gate, the way `vm-live` is not. It generalizes the M2 quiz and the
live `pm-quiz`.

- A scenario is a definition, seeded files, fake integrations behind
  the real gateway, and a scripted inbox on a virtual clock. The clock
  lets 30 days and many compactions run in minutes.
- Graders are mostly queries over `agent.db`, with an LLM rubric only
  for prose.
- Report pass^k (every trial passes), cost, cache reads, and the
  resumption tax: the extra steps a task takes when a compaction lands
  in the middle of it.
- Categories: memory across compactions (facts that are updated, and
  questions with no answer), follow-ups on timers, interruptions, a
  live model under kills, grant and budget limits, PM work.
- Fork from production: restore a replica at seq N and replay the next
  item with a new model or identity. Real failures become eval cases.
- Results go to a JSON-lines file keyed by model and prompt hash. A
  drop below baseline needs a note.

## Proposed order

R1 first: it is the hardest to add later (operator, 2026-10-29). R5 is
next, as M8 (operator, 2026-11-20): its pilot already ran with the
researcher pushing through the exe.dev integration, so it does not wait
on R6. Then R6, which R4 needs, and R2. Then R4, together with the R3
security review it needs. R3 runs alongside the rest.
