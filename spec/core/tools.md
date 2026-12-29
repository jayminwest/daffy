# core/tools

## Purpose

Defines each tool, the tools array, and the permit check. Offer is the
tools array: every tool that this binary has (`core/context.md`). Permit is
the check at call time, from `tools.enabled`. Reach is the VM
(`agentd/vm.md`).

## Data

### Tool definition

```rust
struct ToolDef {
    name: String,             // unique; [a-z_]+
    description: String,      // shown to the model
    input_schema: JsonSchema, // validated before the effect
    policy: EffectPolicy,     // fixed per tool (O9); the definition cannot change it
    background: bool,         // the model may ask to run it in the background (M3)
}

trait Tool {
    fn def(&self) -> ToolDef;
    fn run(&self, input: Json, ctx: &StepCtx) -> Result<Output, ToolError>;
    fn verify(&self, input: Json, ctx: &StepCtx) -> VerifyResult; // Verify policy only
}

enum VerifyResult { Happened(Output), NotHappened, CannotTell }

struct StepCtx<'a> {
    step_id: Seq,
    attempt: u32,
    workdir: &'a Path,        // tools.workdir
    clock: &'a dyn Clock,     // tests use a fake clock
    files: &'a dyn Files,     // agentd/files.md: view and guard
}
```

A tool has no other access to agentd. `Clock` and `Files` are traits in
the core crate. agentd gives the real implementations, so the core crate
does not depend on agentd.

### Built-in tools

| tool | input | output | policy | background | milestone |
|---|---|---|---|---|---|
| `read` | `path`, `offset?`, `limit?` (lines) | header line, then the lines; for an image, the header line, the image line and the image | Rerun | no | M0 |
| `write` | `path`, `content` | `wrote <n> bytes to <path>` | Rerun | no | M0 |
| `edit` | `path`, `old`, `new` | `edited <path>` | Verify | no | M0 |
| `bash` | `command`, `timeout?`, `background?` | the output, then `exit <code>` | Surface | yes | M0 (background M3) |
| `set_timer` | `at` or `in`, `reason`, `repeat?` | `timer <id> fires <time>` | Rerun | no | M0 |
| `cancel_timer` | `timer`, `reason` | `cancelled timer <id>` | Rerun | no | M0 |
| `list_timers` | none | the `<timers>` block of `core/inbox.md` | Rerun | no | M0 |
| `search` | see `core/state.md` | hits | Rerun | no | M2 |
| `send` | `to`, `text` (`core/channels.md`) | `sent to <address> as <sent_id>` | Verify | no | M0 |
| `codemode` | see `core/codemode.md` | script output | Rerun | no | M5 |
| `search_tools` | see `core/codemode.md` | catalog hits | Rerun | no | M5 |
| `spawn_subsession` | `task`, `context`, `tools?`, `model?`, `worktree?` | `started subsession <step_id>` | Verify | no | M7 |
| `spawn_subagent` | `name`, `definition`, `state`, `prompt`, `worktree?` | `started subagent <name>` | Verify | no | M7 |
| `end_child` | `child`, `reason` | `ended <child>` | Rerun | no | M7 |
| `list_children` | none | one line per child | Rerun | no | M7 |

Rules for the built-in tools:

- **Paths.** A relative path resolves against `tools.workdir`. Any absolute
  path is allowed. A leading `~` is the home of the user that runs the
  effect: the tool user's home on a VM (`agentd/vm.md`), which is the home
  `daffy files` resolves `~` to (`fleetd/dashboard.md`, "Files"), not
  agentd's own `HOME`. Reach is the VM, not this tool.
- **`read`.** The output starts with the `FileView` header line
  (`agentd/files.md`). Each line follows as `cat -n` does: the line number,
  right-aligned in 6 columns, a tab, then the line. `offset` is the first
  line number (default 1). `limit` is the number of lines (default: to the
  cap). A file that is not a regular file, or that is binary, gives
  `Error`: `<path> is not a text file (<kind>)`.
- **`read` of an image.** A regular file whose first bytes are those of
  PNG (`89 50 4E 47 0D 0A 1A 0A`), JPEG (`FF D8 FF`), GIF (`GIF87a`,
  `GIF89a`) or WebP (`RIFF`, 4 bytes, `WEBP`) is an image, whatever its
  name. The output has `Output.image` (`media_type`: `image/png`,
  `image/jpeg`, `image/gif` or `image/webp`, and the file's bytes) and
  the text: the `FileView` header line, then `image <media_type>, <n>
  bytes[, <w>x<h>]`. The dimensions come from the header bytes where the
  format puts them (PNG, GIF, WebP, a JPEG `SOF` marker), else they are
  left out. `offset` and `limit` do nothing. Caps (the size is checked
  from the stat, before the file is read whole):
  - Over `IMAGE_MAX_BYTES` (3932160 bytes: 5 MiB as base64, the API's
    limit per image) → `Error`: `<path> is an image of <n> bytes. The
    limit is 3932160 bytes (5 MiB as base64). Make a smaller copy, then
    read that.`
  - A side over 8000 pixels → `Error`: `<path> is an image of <w>x<h>
    pixels. The limit is 8000 on each side. Make a smaller copy, then
    read that.`

  The API rejects a larger image with HTTP 400, which pauses the agent
  (`core/provider.md`, "Errors"), so the cap is in the tool. Only `read`
  gives images: `edit` of an image gives the binary `Error`. A `post_step`
  hook's `replace` makes the result text: the image is dropped.
- **`write`.** `files::guard` runs first. Writes a temp file in the same
  directory, then renames it. Creates parent directories. A symlink is
  written through: its target changes and the link stays. A link whose
  target the tool user cannot reach is an error.
- **`edit`.** `files::guard` runs first. `old` must occur exactly once in
  the file, else `Error`: `<n> matches for old in <path>. Give more context
  so that old occurs once.` `verify`: new text present and `old` absent →
  `Happened`. `old` present → `NotHappened`. Neither → `CannotTell`.
- **`bash`.** Runs `bash -c <command>` in `tools.workdir`, in its own
  process group. Not a login shell: no profile file runs, so the agentd
  unit sets the environment. No state carries between calls. stdout and
  stderr go to one pipe, so the output has them in the order the command
  wrote them. The last line is `exit <code>`. On timeout, agentd kills the
  group, and the last line is `timed out after <t>`. The outcome is `Error`
  if the exit code is not 0. If the output is cut (`core/log.md`, "Blobs"),
  the last line follows the cut marker.
- **`set_timer`.** `at` is RFC 3339, or `YYYY-MM-DD HH:MM` in the
  definition's `timezone`. `in` is a duration (`90m`, `2h`, `1d`). `repeat`
  is a duration. A `repeat` in whole days fires at the same local time in
  `timezone`, so a DST change does not move it. Other values repeat by
  elapsed time. A time in the past gives `Error` with `now`.
- **`cancel_timer`.** A timer that already fired (one-shot) or is already
  cancelled gives `Ok`: `timer <id> is already <fired|cancelled>`. An
  unknown id gives `Error` with the pending timers.
- **Children** (M7). `spawn_subsession`, `spawn_subagent`, `end_child`
  and `list_children`: inputs, outputs and the verify check are in
  `core/children.md`, "Tools". A spawn is a start step, as a background
  job is: the step completes at once, and the result comes later as an
  inbox item (A7). The description of each spawn tool says what it
  starts; the identity text of an agent that can spawn has the two kinds
  and the test of `core/children.md`, "Choosing a kind" (A18).
- **Effect policies.** Decided in O9. Neither the model nor the definition
  can change a policy.

### Tools array

The tools array is every tool in `registry()`, sorted by `name`. It does
not depend on `tools.enabled`. A change to `tools.enabled` thus never
changes the array or the cache (O17).

Each tool serializes as the provider's tool JSON, with object keys in a
fixed order and no whitespace. `compaction_completed` stores the array
bytes (`core/compaction.md`). Context sends the stored bytes until the
next compaction. A new binary with a new or changed tool therefore changes
the array only at the next compaction (R8).

## Functions

- `registry() -> Vec<ToolDef>`: every tool this binary has.
- `array() -> Bytes`: the canonical tools array of `registry()`.
- `permit(name, fork: bool, kind: Kind) -> Result<(), String>`: called by
  `core/step.md` step 3. `kind` is `Agent`, `Subagent` or `Subsession`:
  what this log is (`core/children.md`). The error is the `Revoked` text:
  - Inside a compaction fork, any tool except `read`, `write`, `edit` and
    `search` → `tool <name> is not available during compaction. Use: read,
    write, edit, search.`
  - In a child (`kind` is not `Agent`), a tool that the child cannot use
    → the text of `core/children.md`, "Permit" (`permit_child`). A child
    keeps its parent's tools array, byte for byte (A3), so this rule, not
    the array, sets the depth. `codemode` passes in a subsession: the
    gateway refuses its writes per call (`fleetd/gateway.md`, check 8).
  - Not in `tools.enabled`, and an earlier definition enabled it → `tool
    <name> was disabled at <time>. Enabled: <names>.` `<time>` is the `ts`
    of the `definition_loaded` that removed it.
  - Not in `tools.enabled`, never enabled → `tool <name> is not enabled.
    Enabled: <names>.`
  - Not in the array → `tool <name> does not exist. Tools: <names>.`
- `validate(name, input) -> Result<(), String>`: JSON Schema check, after
  `permit`, before the effect. A failure completes the step as `Error`, and
  the effect does not run. The error names the field and the expected type.

## Invariants

1. Every tool has an effect policy, fixed in the binary.
2. `permit` uses `tools.enabled` of the definition at call time.
3. A call that fails `permit` or `validate` runs no effect.
4. `array()` gives the same bytes every time in one binary.
5. Tool names are unique in `registry`.
6. A change to `tools.enabled` never changes the tools array.
7. A child's tools array is its parent's. `permit` refuses each tool that
   `core/children.md`, "Permit", refuses for the child's kind.

## Failures

| Failure | Behavior |
|---|---|
| Model calls a tool that is not permitted | `Revoked` with the `permit` text. No effect. |
| Input fails the schema | `Error` with the validation message. No effect. |
| `tools.enabled` names an unknown tool | Definition error (`agentd/startup.md`). The error lists the tools of this binary. |
| `bash` leaves a child process after it exits | agentd kills the process group when the step completes. Only a background job outlives its step. |

## Tests

- Given `bash` removed from `tools.enabled` at 14:00, when the model calls
  it at 14:05, then the result is `tool bash was disabled at 14:00`, the
  text lists the enabled tools, and no effect runs.
- Given a fork that calls `bash`, then the result is `Revoked` with the
  fork text.
- Given a subsession that calls `spawn_subsession`, `set_timer` or `send`,
  or a subagent that calls `spawn_subagent`, then the result is `Revoked`
  with the "Permit" text of `core/children.md`, and no effect runs.
- Given a subagent that calls `spawn_subsession`, then `permit` passes.
- Given an agent and its subsession, then both send the same tools array
  bytes.
- Given input that fails the schema, then the outcome is `Error`, and no
  effect runs.
- Given `edit` with `old` that occurs twice, then the outcome is `Error`
  with `2 matches`, and the file does not change.
- Given a kill during `write`, then the file holds either the old content
  or the new content, never a mix.
- Given `bash` with `timeout = 1s` and `sleep 10`, then the process group is
  dead after 1 s, and the output ends with `timed out after 1s`.
- Given `bash` that writes to stdout and stderr in turn, then the output
  has the lines in that order.
- Given a `read` of a 3-line file, then each line has its number in 6
  columns and a tab.
- Given a `read` of a FIFO, then the outcome is `Error`, and agentd does
  not block.
- Given a `read` of a PNG file named `shot.txt`, then the output has an
  image of media type `image/png` with the file's bytes, and its text is
  the header line and `image image/png, <n> bytes, <w>x<h>`.
- Given a `read` of a file that starts with `GIF89a`, `FF D8 FF` or
  `RIFF....WEBP`, then the media type is `image/gif`, `image/jpeg` or
  `image/webp`. Given a text file named `a.png`, then the output is text.
- Given a `read` of a PNG of 3932161 bytes, then the outcome is `Error`
  with `The limit is 3932160 bytes`, and the output has no image.
- Given an `edit` of a PNG, then the outcome is the binary `Error`.
- Given a change to `tools.enabled`, then the tools array of the next
  request does not change.
- Given a `set_timer` with `repeat = "1d"` at 02:00 in a zone with DST,
  then the timer fires at 02:00 local time on both sides of the change.
- Given `cancel_timer` on a fired timer, then the outcome is `Ok` with
  `already fired`.

## Config

| field | default | meaning |
|---|---|---|
| `tools.enabled` | `["read","write","edit","bash","send","set_timer","cancel_timer","list_timers","search","codemode","search_tools"]` | the tools that the model may call. `search` is in the default from M2; `codemode` and `search_tools` from M5 (G8). The four child tools (M7) are not in the default: an agent spawns only when its definition enables them. |
| `tools.workdir` | `~` | working directory and base for relative paths |
| `tools.bash.timeout` | `120s` | default `bash` timeout |
| `tools.bash.max_timeout` | `600s` | maximum `timeout` the model can ask for |

## Not in scope

- External tools, `codemode` and `search_tools`: `core/codemode.md`. The
  gateway, the catalog and grants: `fleetd/gateway.md` (M5).
- Reach: egress and the VM: `agentd/vm.md`.
- Background jobs: `core/step.md`, "Backgrounded tools".
- Children, the spawn tools and their permit table: `core/children.md`.
- Where the tools array sits in the request: `core/context.md`.
