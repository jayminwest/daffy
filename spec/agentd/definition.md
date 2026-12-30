# agentd/definition

## Purpose

The schema of `<data>/definition.toml`: every field, its type and the file
that owns it. Each owner file lists the default and the meaning in its
"Config" section. This file is the index and the format rules.

## Data

### Format

TOML. Dotted names in the spec are TOML tables: `tools.bash.timeout` is
`[tools.bash]` with `timeout = ...`.

| type | form | examples |
|---|---|---|
| duration | string: an integer and a unit `ms`, `s`, `m`, `h`, `d`. Units can follow each other. | `"10s"`, `"1h30m"`, `"1d"` |
| size | integer bytes, or string: an integer and `KB`, `MB`, `GB`. 1 KB = 1024 bytes. | `51200`, `"50KB"` |
| percent | string: an integer and `%` | `"10%"` |
| address | `core/channels.md`, "Address" | `"slack:#daffy"` |
| zone | IANA name | `"America/Los_Angeles"` |
| usd | string: dollars with at most 2 decimals | `"5"`, `"12.50"` |

A value with no unit where the type needs one is an error. The error
shows the value and an example with a unit.

### Fields

| field | type | required | owner |
|---|---|---|---|
| `name` | string `[a-z0-9-]+`; a subagent's: `<parent>/<name>` (M7) | yes | `core/context.md` |
| `role` | string | no | `core/context.md` |
| `identity` | string | yes | `core/context.md` |
| `model` | string | yes | `core/context.md` |
| `thinking` | table, sent as is | no | `core/context.md` |
| `reasoning` | `"low"`, `"medium"`, `"high"` or `"max"` | no | `core/context.md` |
| `max_tokens` | integer | no | `core/context.md` |
| `cache_ttl` | `"5m"` or `"1h"` | no | `core/context.md` |
| `timezone` | zone | no | `core/context.md` |
| `context.js` | string: JS source | no | `core/context.md` |
| `context.timeout` | duration | no | `core/context.md` |
| `version` | integer, written by fleetd (M3) | no | `fleetd/definitions.md` |
| `provider.base_url` | URL | no | `core/provider.md` |
| `provider.upstream` | string | yes | `core/provider.md` |
| `provider.session_id` | string | no | `core/provider.md` |
| `provider.connect_timeout` | duration | no | `core/provider.md` |
| `provider.idle_timeout` | duration | no | `core/provider.md` |
| `provider.total_timeout` | duration | no | `core/provider.md` |
| `provider.bytes_per_token` | integer | no | `core/provider.md` |
| `tools.enabled` | list of tool names | no | `core/tools.md` |
| `tools.workdir` | path | no | `core/tools.md` |
| `tools.bash.timeout` | duration | no | `core/tools.md` |
| `tools.bash.max_timeout` | duration | no | `core/tools.md` |
| `tools.background.max_runtime` | duration | no | `core/step.md` (M3) |
| `tools.background.memory_max` | size | no | `core/step.md` (M3) |
| `tools.background.cpu_quota` | percent | no | `core/step.md` (M3) |
| `tools.codemode.timeout` | duration | no | `core/codemode.md` (M5) |
| `tools.codemode.memory_max` | size | no | `core/codemode.md` (M5) |
| `tools.codemode.max_calls` | integer | no | `core/codemode.md` (M5) |
| `tools.codemode.parallel` | integer | no | `core/codemode.md` (M5) |
| `channels.enabled` | list of families | no | `core/channels.md` |
| `channels.send_to` | list of addresses | no | `core/channels.md` |
| `channels.down_alert` | duration | no | `core/channels.md` |
| `channels.ambient_wake` | `off` or duration | no | `core/inbox.md` |
| `channels.<family>.allow_from` | list of sender ids | per adapter | `core/inbox.md`, adapter spec |
| `channels.<family>.*` | per adapter | per adapter | adapter spec |
| `channels.cli.max_text` | size | no | `agentd/channels/cli.md` |
| `channels.cli.follow_buffer` | integer | no | `agentd/channels/cli.md` |
| `channels.web.max_text` | size | no | `agentd/channels/web.md` |
| `channels.web.allow_from` | list of sender ids | no | `agentd/channels/web.md` |
| `operator.address` | address | no | `core/channels.md` |
| `operator.slack` | Slack user id | if `slack` is enabled | `agentd/channels/slack.md` |
| `hooks.<point>` | list of hook tables, each with `cmd` or `js` | no | `core/hooks.md` |
| `hooks.timeout` | duration | no | `core/hooks.md` |
| `hooks.idle_max_continues` | integer | no | `core/hooks.md` |
| `hooks.path` | string | no | `core/hooks.md` |
| `plugins.memory_max` | size | no | `core/harness.md` |
| `state.path` | path | no | `core/state.md` |
| `files.require_view` | `always`, `stale`, `off`, or bool | no | `agentd/files.md` |
| `files.git` | bool | no | `agentd/files.md` |
| `files.max_hash_bytes` | size | no | `agentd/files.md` |
| `loop.max_parallel` | integer | no | `agentd/loop.md` |
| `loop.stop_grace` | duration | no | `agentd/loop.md` |
| `compaction.max_tokens` | integer | no | `core/compaction.md` |
| `compaction.compact_at` | integer | no | `core/compaction.md` |
| `compaction.keep_tokens` | integer | no | `core/compaction.md` |
| `compaction.idle_min_tokens` | integer | no | `core/compaction.md` |
| `compaction.max_steps` | integer | no | `core/compaction.md` |
| `compaction.max_failures` | integer | no | `core/compaction.md` |
| `compaction.models` | table of integers | no | `core/compaction.md` |
| `compaction.prompt` | string | no | `core/compaction.md` |
| `limits.tool_output_lines` | integer | no | `core/log.md` |
| `limits.tool_output_bytes` | size | no | `core/log.md` |
| `limits.blob_threshold` | size | no | `core/log.md` |
| `limits.disk_alert` | percent | no | `core/log.md` |
| `limits.envelope_items` | integer | no | `core/inbox.md` |
| `limits.envelope_bytes` | size | no | `core/inbox.md` |
| `limits.handoff_bytes` | size | no | `core/compaction.md` |
| `limits.state_bytes` | size | no | `core/state.md` |
| `limits.search_results` | integer | no | `core/state.md` |
| `limits.poison` | integer | no | `core/step.md` |
| `limits.fleetd_wait` | duration | no | `core/step.md` |
| `limits.upstream_wait` | duration | no | `core/step.md` |
| `limits.model_retries` | integer | no | `core/step.md` |
| `limits.turn_steps` | integer | no | `agentd/loop.md` |
| `limits.daily_cost` | usd | no | `fleetd/model-proxy.md` (M3) |
| `limits.budget_resume` | `"operator"` or `"auto"` | no | `fleetd/model-proxy.md` (M3) |
| `definition.sync_wait` | duration | no | `fleetd/definitions.md` (M3) |
| `definition.retry` | duration | no | `fleetd/definitions.md` (M3) |
| `definition.check_every` | duration | no | `fleetd/definitions.md` (M3) |
| `replication.heartbeat` | duration | no | `agentd/replication.md` (M3) |
| `replication.batch_bytes` | size | no | `agentd/replication.md` (M3) |
| `replication.lag_alert` | duration | no | `agentd/replication.md` (M3) |
| `children.max_subsessions` | integer | no | `core/children.md` (M7) |
| `children.max_subagents` | integer | no | `core/children.md` (M7) |
| `children.result_max` | integer | no | `core/children.md` (M7) |
| `children.models` | list of strings | no | `core/children.md` (M7) |
| `children.upstreams` | table of strings | no | `core/children.md` (M7) |
| `children.worktree` | bool | no | `core/children.md` (M7) |

A new field is a row here, a row in its owner's "Config" section, and a
row in the primitive map of `fleetd/dashboard.md` ("Definition fields",
M9), in the same change.

### Example (M0)

```toml
name = "pm"
role = "project manager for Daffy"
identity = """
You are pm. ...
"""
model = "anthropic/claude-opus-5.5"
timezone = "America/Los_Angeles"

[provider]
upstream = "anthropic"

[operator]
address = "cli"
```

`model` is an OpenRouter model id: `anthropic/claude-opus-5.5`, not the
Anthropic API's `claude-opus-5-5`. agentd sends it unchanged, through
fleetd from M3 (`core/provider.md`), and `provider.upstream` picks the
provider that serves it.

### A child's definition (M7)

- **Subagent.** A full definition, with the fields above, that its parent
  writes with `spawn_subagent` (`core/children.md`, "Subagent"). Its
  `name` is `<parent>/<name>`: `<name>` is `[a-z0-9-]+`, does not
  start with `sub-`, the mark of a subsession's path (A24), and is not
  `stream` or `events`, segments of the dashboard's child routes
  (`fleetd/dashboard.md`). It must pass
  `subset` against the parent's definition, in agentd before the start
  and in fleetd before the save (A9, `core/children.md`, "Subset"). Its
  `children.max_subsessions` and `children.max_subagents` cannot raise
  the parent's: the caps are per VM (A21). A limit or cap it leaves out
  takes its default capped at the parent's value (`core/children.md`,
  "Subset"). The parent's `compaction.models` windows of the models it
  may use are written into its text, so its thresholds scale under its own
  model's window (`core/compaction.md`, "Model windows").
- **Subsession.** No definition file. It runs on its parent's
  definition at the start step, with the spawn's `tools`, `model` and
  `reasoning`, `provider.upstream` set to the parent's upstream for that
  model (`core/children.md`, "Tools" and "Model"), and the
  `compaction.models` windows of the models it runs on, so it compacts
  under its own model's window (`core/compaction.md`, "Model windows").
- **`children.models`.** Unset means the agent's own `model` only (A23).
  `subset` and the spawn tools read it.
- **`children.upstreams`.** `<model> = <upstream>` for a child model that
  `provider.upstream` does not serve (A25). Each key is one of
  `children.models`; the agent's own model may appear only with its
  `provider.upstream`. Unset means every child model runs on
  `provider.upstream`.

## Functions

- `parse(text) -> Result<Definition, Vec<FieldError>>`: TOML, then the
  types and units of this file, then the checks in `agentd/startup.md`,
  "Validation".
- `version(text) -> String`: the glossary form (`README.md`).
- `diff(old, new) -> Vec<String>`: the changed field names, for the
  `definition_loaded` `system` item (`core/inbox.md`).

```rust
struct FieldError {
    field: String,            // dotted name, for example "tools.bash.timeout"
    value: Option<String>,    // the value as written
    problem: String,          // what is wrong
    valid: Option<String>,    // the valid values or an example
}
```

An error prints one line per `FieldError`: `<field> = <value>: <problem>.
Valid: <valid>.` For an unknown field, `valid` holds up to 3 known field
names close to it.

## Invariants

1. Every field in a spec file's "Config" section is a row in "Fields".
2. Every field in "Fields" is known to every binary from M0 on.
3. `parse` of one text gives the same `Definition` in every binary that
   knows its fields.
4. An unknown field is an error, never a warning.

## Failures

| Failure | Behavior |
|---|---|
| Unknown field | `FieldError` with close names. The definition is not valid. |
| Duration or size with no unit | `FieldError` with an example. |
| Field of a later milestone | Valid. agentd ignores it until its milestone. |
| `name` changed in the file | Not valid: it must equal the `agent` table (`agentd/startup.md`). |
| A subagent's definition outside its parent's subset | Not valid: each field, the child's value and the parent's (`core/children.md`, "Subset"). No unit starts and fleetd saves nothing. |

## Tests

- Given `tools.bash.timeout = 120`, then the error says that a unit is
  needed and shows `"120s"`.
- Given `limits.envelope_bytes = "50KB"`, then the value is 51200.
- Given `tools.enabeld`, then the error names `tools.enabled`.
- Given each spec file's "Config" table, then each field is in "Fields"
  with the same name. (A test that reads the spec files.)
- Given the M0 example, then `parse` succeeds, and every other field has
  its default.
- Given a subagent definition named `pm/sub-1`, then the error names
  `name` and says that `sub-` marks a subsession.

## Config

This file is the index of every field. It has none of its own.

## Not in scope

- Where the file comes from: `agentd/startup.md`, "Definition source".
- Storage of versions in fleetd: `fleetd/definitions.md` (M3).
