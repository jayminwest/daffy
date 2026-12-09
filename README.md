# daffy

A minimal runtime for running fleets of durable agents, each in its own VM.

## Why

Daffy runs durable agents: agents that work in the background like
coworkers, keep a consistent identity, and remember what happened weeks ago.
Each agent lives in its own VM.

## Quickstart

```bash
cargo install --locked --git https://github.com/jayminwest/daffy daffy
daffy --help
```

## Development

`cargo xtask check-all` runs every quality gate, the same way the pre-push hook and CI do.
Agents and contributors start at [AGENTS.md](AGENTS.md). The design rules are in [docs/PHILOSOPHY.md](docs/PHILOSOPHY.md).
The layers and their boundaries are in [ARCHITECTURE.md](ARCHITECTURE.md), and the build contract is in [spec/README.md](spec/README.md).

## Status

Early (`0.0.0`). See [CHANGELOG.md](CHANGELOG.md).

## License

[MIT](LICENSE)
