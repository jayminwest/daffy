# daffy

A minimal runtime for running fleets of durable agents, each in its own VM.

## Why

Daffy runs durable agents: agents that work in the background like
coworkers, keep a consistent identity, and remember what happened weeks ago.
Each agent lives in its own NixOS VM.

- `agentd` runs one agent: append-only SQLite event log, crash recovery, compaction (`state.md` and archive), built-in tools, channels (CLI, web chat, dashboard), and subagents/subsessions.
- `fleetd` runs the fleet: model proxy, codemode MCP tool gateway, log replication, versioned definitions, web dashboard, kill switch, and journaled procedures on throwaway VMs.
- `daffy` is the CLI over their control sockets; `flake.nix` builds the `agent`, `fleet`, and `proc` VM images.

## Quickstart

```bash
cargo install --locked --git https://github.com/jayminwest/daffy daffy agentd fleetd
daffy --help
```

Fleet deployments use the NixOS VM images built by `flake.nix`.

## Development

`cargo xtask check-all` runs every quality gate (`--linux` matches the pre-push hook and CI).
Agents and contributors start at [AGENTS.md](AGENTS.md). The design rules are in [docs/PHILOSOPHY.md](docs/PHILOSOPHY.md),
the layers and boundaries in [ARCHITECTURE.md](ARCHITECTURE.md), the CLI contract in [docs/cli.md](docs/cli.md),
and the build contract in [spec/README.md](spec/README.md).

## Status

Early (`0.1.0`), running live fleets on NixOS VMs. See [CHANGELOG.md](CHANGELOG.md).

## License

[MIT](LICENSE)
