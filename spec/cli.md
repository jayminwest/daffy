# CLI contract

Every Daffy binary (`daffy`, `agentd`, `fleetd`) follows this contract, so
that people, scripts and agents can rely on it. A change to it is a breaking
change. Source: the scaffold-project CLI contract.

## Global flags

| flag | effect |
|---|---|
| `-h, --help` | help for the tool or a command |
| `-v, --version` | bare semver (`0.1.0`). With `--json`: `{name, version, platform, commit}` |
| `--json` | exactly one JSON document on stdout, errors included. Streaming commands: see "Streams". |
| `-q, --quiet` | no progress and no confirmations. Never hides errors or the main output. |
| `--verbose` | extra diagnostics on stderr |

No arguments prints help. An unknown command or flag is a usage error with
a "did you mean" suggestion.

## Output

- stdout holds the result and nothing else.
- stderr holds progress, diagnostics and errors for people.
- An error for people: `✗ <message>`, then an indented hint that says what
  to do (`README.md`, "Errors").
- Color only when stdout is a TTY. `NO_COLOR` turns it off. `FORCE_COLOR`
  turns it on. `--json` never has color.
- A broken pipe (`| head`) exits 0.

## JSON envelope

```json
{ "success": true,  "command": "status", "paused": null, "activity": "idle" }
{ "success": false, "command": "pause", "error": "already paused by operator since 14:02: testing", "code": "conflict", "hint": "run 'daffy resume' first" }
```

Data fields are at the top level, next to `success` and `command`. `code`
is stable. `error` is for people. A caller branches on `code`, never on
`error`.

## Streams

A command that streams (`daffy log --follow`, `daffy chat`) writes one JSON
object per line with `--json`, and no envelope. A failure ends the stream
with one envelope line with `success: false`.

## Exit codes

| code | name | meaning |
|---|---|---|
| 0 | ok | success |
| 1 | error | unexpected or internal failure |
| 2 | usage | bad arguments, unknown command or flag |
| 3 | not_found | a named thing does not exist |
| 4 | conflict | the thing exists or is in the wrong state |
| 5 | invalid | the input was understood but rejected |

A binary adds a code from 6 up only when a caller must tell that failure
apart from the others. Codes are never renumbered. Added codes:

| code | name | binary | spec |
|---|---|---|---|
| 6 | log_too_new | agentd | `agentd/startup.md` |
| 7 | db_corrupt | agentd | `agentd/startup.md` |
| 8 | agentd_down | daffy | `agentd/channels/cli.md` |
| 9 | fleetd_down | daffy, daffy-tui | `fleetd/definitions.md`, `tui/tui.md` |

## Tests

Each binary runs its CLI in-process in tests: argv in, exit code and the two
streams out.

- Given no arguments, then help prints, and the exit code is 0.
- Given an unknown command close to a real one, then the hint names the
  real one, and the exit code is 2.
- Given `--json` and a failure, then stdout has one envelope with `success:
  false` and `code`, and stderr is empty.
- Given `| head -1` on a long output, then the exit code is 0.
- Given `NO_COLOR=1` on a TTY, then the output has no escape codes.
