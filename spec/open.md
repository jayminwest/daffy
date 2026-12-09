# Open questions

Each item is not decided. Do not implement past it. When an item is
decided, move it to `decisions.md` and remove it here.

| # | Question | Blocks | How it closes |
|---|---|---|---|
| Q9 | How does a caller outside exe.dev (a GitHub Actions runner, a home server) reach a procedure's trigger URL? Proposed (K14): `POST /proc/<name>` on the public port 8001 with a per-procedure bearer token. Other paths: an exe.dev share or token for port 8000, or a relay. | daffy-8f2a87 (the url trigger), daffy-263ded (CI-failure diagnosis) | The operator picks a path; a **live** `proc-url` run from outside exe.dev (a CI job) passes on it. |
