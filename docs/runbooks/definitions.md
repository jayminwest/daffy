# Runbook: push an agent definition

`agents/pm.toml` is the source of `daffy-pm`'s definition, and
`daffy def push` saves a file as it is: there is no substitution. After
the Release 1 web-chat cutover (`pl-112b69`), `agents/pm.toml` uses
`channels.enabled = ["cli", "web"]`, `operator.address = "chat:dm/daffy-pm"`,
and `channels.web.allow_from = ["operator", "agents"]`, with no
placeholder Slack ids. Once fleetd and `daffy-pm` run Release 1
(`Expand`) or newer, push it directly: `daffy def push daffy-pm
agents/pm.toml`.

During the Release 1 transition, any agent that still enables `slack`
keeps placeholder Slack ids (`U0EXAMPLE01`, `U0EXAMPLE02`) in git: copy
its definition outside the repo, put the real ids in the copy, and push
the copy until it migrates to web chat. The live test `pm-up`
(`cargo xtask vm-live`) compares fleetd's version with `agents/pm.toml`
line by line.
