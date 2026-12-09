# Runbook: push an agent definition

`agents/pm.toml` is the source of `daffy-pm`'s definition, and
`daffy def push` saves a file as it is: there is no substitution. The
file in the repo holds placeholder Slack ids (`U0EXAMPLE01` for the
operator in `operator.address`, `operator.slack` and
`channels.slack.allow_from`; `U0EXAMPLE02` for a second allowed sender in
`channels.slack.allow_from`). Before a push, the operator copies the file
outside the repo, puts the real ids on those three lines, and pushes the
copy: `daffy def push daffy-pm <copy>`. Never push the repo file itself:
the agent would stop accepting the operator's Slack messages. The live
test `pm-up` (`cargo xtask vm-live`) compares fleetd's version
with `agents/pm.toml` line by line, so it reports those three lines as
different on a fleet with real ids.
