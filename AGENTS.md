# daffy

A minimal runtime for running fleets of durable agents, each in its own VM.

`CLAUDE.md` is a symlink to this file: one document serves every agent harness.

## Principles

Read `docs/PHILOSOPHY.md` before you change any design. In short:

- Deep modules with simple interfaces. Hide each design decision in one place.
- The domain logic lives in the core library. Front ends only translate input and output.
- Define errors out of existence. The errors that remain have a stable code and a hint.
- Text output by default, `--json` for machines. Say nothing extra on success. Fail loudly.
- Ratchets only tighten. Tests verify behavior, not calls to mocks.

## Layout

- `crates/core/`: the core library (`daffy-core`). It has no terminal or process IO and no front-end dependencies.
- `crates/agentd/`: the agent daemon (`agentd` binary): one agent's loop, its tools, channels, replication and children.
- `crates/daffy/`: the CLI (`daffy` binary). This is a thin layer over the core. The output contract is in `docs/cli.md`.
- `crates/fleetd/`: the fleet daemon (`fleetd` binary): `fleet.db`, the agent API, Slack, the control socket. Each capability is one module in `crates/fleetd/src/features/` (ARCHITECTURE.md, "Adding a fleetd feature").
- `crates/tui/`: the terminal workspace (`daffy-tui` binary). `crates/tui/src/layout/workspace.rs` projects fleetd's `ui` components into native buffers; only `--print` lays out the whole document. Keep routes data-driven. `crates/tui/src/vocab.rs` holds the tags and classes it knows (`spec/tui/tui.md`).
- `crates/kill-harness/`: the kill harness: kills a `failpoints` build of agentd during a scripted run and checks the log (`cargo xtask kill`; gate `check:kill`).
- `flake.nix`, `nix/`: the VM: NixOS roles `agent` and `fleet`, images, `daffy-deploy` / `daffy-provision`, NixOS VM tests (`nix flake check`, Linux only; CI runs them in `.github/workflows/ci.yml`, job `vm-tests`).
- `agents/`: the definitions of the project's own agents (`agents/pm.toml`, `spec/agents/pm.md`).
- `procedures/`: the project's own procedures, one JS file each (`nightly-review.js`, `ci-failure.js`, `alert-triage.js`; `spec/core/procedure.md`). Saved in fleetd with `daffy proc add|push` (`docs/runbooks/procedures.md`); `crates/core/tests/procedures.rs` parses and compiles each.
- `xtask/`: the quality gates (`cargo xtask check-all`). The budgets are in `budgets/`.
- `ARCHITECTURE.md`: the layers, the boundaries and how to add things. Update it in the same commit as any change to a contract.

## Commands

```bash
cargo xtask check-all      # every gate: the verify command (pre-push and CI run it too)
cargo xtask check-all --bail
cargo xtask check-all --linux  # the same gates on CI's Linux (Docker off Linux); pre-push runs it
cargo xtask check:size     # one gate; `cargo xtask --list` lists them
cargo test --workspace
cargo xtask vm-live --list   # live exe.dev tests; never a gate (needs live VMs)
cargo xtask vm-live [--fleet <vm>] [--pm <vm>] [--only <name,...>] [--json] [--write] [--destructive] [--slow-url <url>] [--github-repo <owner/repo>]
cargo xtask dash-shots       # dashboard pages beside their mocks as PNGs; never a gate (needs Chrome)
cargo xtask dash-audit [--url <base>] [--pages <file>] [--open] [--json]  # dashboard layout audit; never a gate (needs Chrome)
cargo xtask dash-ui --tighten  # lower budgets/dash-ui-budgets.json to what check:dash-ui finds now
```

`dash-audit` (`xtask/src/audit/`) measures each page of the stress fixture fleet (`crates/fleetd/src/tests/dash_stress.rs`, pages in `spec/fleetd/dashboard-mocks/audit-pages.txt`) in both themes at 390, 700, 850, 1024, 1150, 1280 and 1440 px in one headless Chrome over its debugging protocol, and prints one line per breach of invariants 1 to 7, on charts and the page frame 11 to 15, and on the visual craft (marks drawn, framed cards and plot wells, chart tables in their figure, whole x labels and one-line phone tabs, key-value values beside their labels, the rhythm's gaps, a heatmap's columns equal, the plots of a chart row's line level) 17 to 24 of `spec/fleetd/dashboard-design.md`, then one line per fault of `vm-live`'s read-only check on each child page (`live::child_faults`); exit 1 on any. The fixture's chart history (39 days in a range of 44, one day 100 times the median, 30 agents, ten inbox source families) is `crates/fleetd/src/tests/dash_stress_charts.rs`. `CHROME` may be a wrapper (Docker), for `dash-audit` and `dash-shots` alike: both drive Chrome over its debugging protocol (shots come back over the socket, so no output path need be mapped); it gets `--remote-debugging-port=<n>`, must serve that port on 127.0.0.1, and must see the worktree's `target/` and `spec/` at their own paths (`file://` pages). `--open` measures each page again with every `<details>` open and reports what that pass adds, marked `opened` and counted apart (the default run's counts stay comparable). `--url` audits a running fleet (GET only, a VM token signed as `vm-live` signs it); agents never run it without the operator's word.

`vm-live` (`xtask/src/live/`) runs the tests the specs mark **live** over `ssh <vm>.exe.xyz` (VMs `daffy-fleet`, `daffy-agent-1`, `daffy-agent-2`, `daffy-pm` unless named). Read-only by default; `--write` adds tests that post (Slack, notify, model calls), `--destructive` adds kill switch, restore, the children's cascade on daffy-pm and `--deploy <sha12>`. `--slow-url` (an http-proxy integration URL whose upstream holds a request `{secs}` seconds) runs `gateway-idle`; `--github-repo` names the repo `gateway-write` opens and closes an issue in, and the repo of daffy-pm's `github` integration that the `git-*` tests reach; each skips without it. Agents never run it without the operator's word.

`CHECK_ALL_VERBOSE=1` streams the full gate output. On failure the runner prints each failing gate's error lines and how to re-run that gate.

Install the hooks once: `git config core.hooksPath scripts/hooks`. pre-push runs `check-all --linux`, so a gate that fails only on Linux (cfg(linux) code, socket buffers, timing) stops the push, not CI; it skips the gates when every pushed commit (one on no ref of the remote) touches only `.seeds/` files. Commits are not gated: commit freely, but run verify before you merge into `main` without a push. The gates check the checkout as it is, so the hook refuses a gated push when a pushed ref is not `HEAD` or the checkout has changes not in `HEAD` (`.seeds/` aside): push the commit you have checked out, clean. Off Linux it needs Docker; without it the push fails with a hint. The first run builds the image (minutes); later runs reuse it and the cached `target/` volume. CI's runner, toolchain and tool versions are pinned in `xtask/src/pins.rs` and `rust-toolchain.toml`; `check:ci-parity` fails on drift.

## Conventions

- Run verify before every commit. Warnings fail.
- Lints are in the root `Cargo.toml`. Make exceptions with `#[expect(lint, reason = "...")]`, never a bare `allow`.
- Use typed errors with `thiserror` in the core and `anyhow` only at the binary edge.
- Keep production files within 450 SLOC (non-blank, non-comment lines outside inline `#[cfg(test)] mod` blocks; hard cap 750), test files and a file's inline test modules within 600 lines, and functions within 80 lines / cognitive complexity 15 (`clippy.toml`). Budgets live in `budgets/` and only tighten; agents never add entries to `budgets/file-size-budgets.json` without operator review—extract a cohesive domain module instead of a shallow `helpers`/`utils` split.
- Dashboard markup and classes come from the `ui` module (`crates/fleetd/src/features/dashboard/ui/`; `spec/fleetd/dashboard-design.md`). Gate `check:dash-ui` (`xtask/src/dashui/`, invariants 8 to 10 and 16) fails on a page literal with `<table`, `<td`, `<th`, `<pre`, `<dl` or `class="`, or an `Html::trusted(` call, past its file's count; on a class with no row in the spec's "Class vocabulary"; on a `ui` class with no `daffy.css` rule; on a `daffy.css` class no code writes; on a rule keyed by a page id, spacing off the tokens, or `white-space`/`overflow-wrap` outside a component's rule; and on any `style` attribute. What is not met yet is `budgets/dash-ui-budgets.json`: it only falls. Move a page onto the builders, then `cargo xtask dash-ui --tighten`; never add or raise an entry.
- Every TODO/FIXME/HACK/XXX cites a tracker id (`daffy-xxxx`), an issue (`#N`) or a URL on the same line.
- Never commit merge-conflict markers. `check:debt` fails on a tracked text file with a `<<<<<<<` line, then `=======`, then `>>>>>>>`, each at the start of its line (a lone `=======` is a Markdown heading and passes); to quote a whole block in a doc, indent it.
- Commits use conventional messages: `type(scope): summary (daffy-xxxx)`.
- CHANGELOG entries go under `## [Unreleased]`, written for users.
- Release: follow `.agents/skills/release/SKILL.md`.

<!-- seeds:start -->
## Issue Tracking (Seeds)
<!-- seeds-onboard:v0.5.15 -->
<!-- seeds-onboard-schema:7 -->

This project uses [Seeds](https://github.com/jayminwest/seeds) v0.5.15 for git-native issue tracking.

**At the start of every session**, run:
```
sd prime
```

This injects session context: rules, command reference, and workflows. Pass `--format json|compact|markdown|plain|ids` on any command for agent-friendly output.

**Quick reference:**
- `sd ready` — Find unblocked work
- `sd search <query>` — Full-text search across titles + descriptions
- `sd create --title "..." --type task --priority 2` — Create issue
- `sd update <id> --status in_progress` — Claim work
- `sd close <id>` — Complete work
- `sd dep add <id> <depends-on>` — Add dependency between issues
- `sd sync` — Sync with git (run before pushing)

### Planning
Use `sd plan` when work is large or ambiguous enough that an LLM benefits from structured decomposition. Submit spawns one child seed per step; `step.blocks` uses forward semantics (step i with `blocks: [j]` means step i blocks step j, and step j gets step i's id in its `blockedBy`).

- `sd plan templates` — List built-ins (`feature`, `bug`, `refactor`) plus custom templates
- `sd plan prompt <seed-id>` — Emit a structured prompt the LLM fills in
- `sd plan submit <seed-id> --plan <file>` — Validate + spawn child seeds
- `sd plan show <pl-id>` — View sections, children, sub-plans
- `sd plan edit <id> [--name | --section <name> <text> | --step <i> --title/--priority/--type]` — In-place field edits; bumps revision
- `sd plan outcome <pl-id> --result success|partial|failure` — Record outcome (storage-only)
- `sd plan review <pl-id> --by <name>` — Record reviewer (informational)

### Before You Finish
1. Close completed issues: `sd close <id>`
2. File issues for remaining work: `sd create --title "..."`
3. Sync and push: `sd sync && git push`
<!-- seeds:end -->
