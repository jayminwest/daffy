# Runbook: push an agent definition

`agents/pm.toml` is the source of `daffy-pm`'s definition, and
`daffy def push` saves a file as it is: there is no substitution.
`agents/pm.toml` uses `channels.enabled = ["cli", "web"]`,
`operator.address = "chat:dm/daffy-pm"` and
`channels.web.allow_from = ["operator", "agents"]`, and holds no secret or
per-account id that needs a placeholder: push it directly with
`daffy def push daffy-pm agents/pm.toml`. The live test `pm-up`
(`cargo xtask vm-live`) compares fleetd's version with `agents/pm.toml`
line by line.

Release 2 (`pl-112b69`) removed Slack, so no definition may still name
`channels.enabled = ["slack"]`, `operator.slack` or `trigger.slack`: a
definition that does fails at load (`spec/agentd/channels/web.md`,
"Slack removal (Release 2)"). Migrate any other agent to the `web`
channel as `agents/pm.toml` is.
