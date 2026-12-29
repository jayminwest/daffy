# fleetd/slack

## Purpose

fleetd makes each agent's Slack bot and receives Slack's events for all
of them (P11). Adding an agent to Slack is one command and one click. Each
event goes to the inbox of the agent that it addresses, and to no other.
fleetd never posts to Slack: each agent posts through its own integration
(`agentd/channels/slack.md`).

Slack is on its way out: daffy's own web chat replaces it
(`fleetd/chat.md`, `pl-112b69`), in two releases (O13). Release 1
(`Release::Expand`) ships `/chat/*`, decouples the inbound queue from this
feature ("Inbound queue"), and still runs everything here, so a live agent
with `channels.enabled = ["slack"]` keeps working. Release 2
(`Release::Contract`) deletes this file's code, routes, CLI, Nix options,
tests and tables, and unmounts `/slack/*` from port 8001, which keeps
`POST /proc/<name>`.

## Data

### Secrets on the fleet VM

| secret | from | used for |
|---|---|---|
| Slack app configuration refresh token | the operator, once (`daffy slack config-token`) | `tooling.tokens.rotate`, then `apps.manifest.create` |
| Per app: `client_id`, `client_secret` | `apps.manifest.create` | `oauth.v2.access` at install |
| Per app: `signing_secret` | `apps.manifest.create` | checks every event request |

They are in `fleet.db`, mode `0600` (`fleetd/supervision.md`). The bot
token (`xoxb-`) is in fleetd's memory only between the install and its
registration in exe.dev. No secret is in a replica, a log or an alert.

### Tables

```sql
CREATE TABLE slack_config (            -- one row
  refresh_token  TEXT NOT NULL,        -- single use; replaced at each rotation
  team_id        TEXT                  -- set at the first install
);

CREATE TABLE slack_apps (
  agent           TEXT PRIMARY KEY REFERENCES agents(name),
  app_id          TEXT NOT NULL,
  client_id       TEXT NOT NULL,
  client_secret   TEXT NOT NULL,
  signing_secret  TEXT NOT NULL,
  bot_user_id     TEXT,                -- NULL until installed
  installed_by    TEXT,                -- Slack user id of the operator who clicked
  state           TEXT NOT NULL        -- `created`, `installed`, `registered`
);

CREATE TABLE slack_seen (              -- Slack retry dedupe
  agent     TEXT NOT NULL,
  event_id  TEXT NOT NULL,
  ts        INTEGER NOT NULL,
  PRIMARY KEY (agent, event_id)
);

CREATE TABLE slack_threads (           -- threads each agent posted in
  agent      TEXT NOT NULL,
  channel    TEXT NOT NULL,
  thread_ts  TEXT NOT NULL,
  PRIMARY KEY (agent, channel, thread_ts)
);

CREATE TABLE slack_links (             -- install links not yet followed
  state    TEXT PRIMARY KEY,           -- the random OAuth `state`
  agent    TEXT NOT NULL,
  name     TEXT NOT NULL,              -- the bot's display name
  expires  INTEGER NOT NULL
);

CREATE TABLE slack_installs (          -- each agent's last install outcome
  agent    TEXT PRIMARY KEY,
  outcome  TEXT                        -- NULL while it runs; JSON {message} or {error}
);
```

- The `inbound` table is not Slack's any more: it is the queue of
  `fleetd/chat.md`, "Inbound queue", which owns its schema. A `slack` item
  rides it with `kind = "slack"` (Release 1). A row is deleted when the agent
  acks it, so a message text is in `fleet.db` only until the agent has it in
  its log, and `daffy purge` on the agent needs no step in fleetd.
- `slack_seen` rows older than 2 days are deleted (Slack retries for
  about 1 h).
- A `slack_links` row is deleted when its link is followed, or at the
  next `daffy slack add` after it expires. A new link clears its agent's
  `slack_installs.outcome`; the end of the install sets it. A restart of
  fleetd thus loses no link and no outcome.

### Endpoints

fleetd listens on a second port, 8001, for Slack and the procedures'
trigger URL. The fleet VM's
exe.dev proxy port is 8001, and it is public (`share port <fleet> 8001`,
`share set-public <fleet>`). exe.dev makes one port per VM public. Port
8000 stays private: agents reach it through the peer integration, and the
proxy serves `https://<fleet>.exe.xyz:8000/` only to users with access to
the VM (`fleetd/supervision.md`).

| path | from | does |
|---|---|---|
| `POST /slack/events/<agent>` | Slack | the agent's event subscription (`request_url`) |
| `GET /slack/oauth` | the operator's browser | the install redirect (`redirect_urls`) |
| `POST /proc/<name>` | a caller with a procedure's token | a procedure's trigger URL (`fleetd/procedures.md`, "Trigger URL") |

Port 8001 answers 404 to every other path.

Release 2 of `pl-112b69` (`Release::Contract`) unmounts the two `/slack/*`
paths and keeps `POST /proc/<name>`: `public_port_routes(Contract)` is
`[ProcTrigger]`. `procedures/ci-failure.js` depends on that path, and exe.dev
makes one port of a VM public (`fleetd/chat.md`, "Port 8001 and the two
releases").

### Adding an agent

On the fleet VM, after `daffy def add` (`fleetd/definitions.md`):

```
daffy slack add <agent> [--name <display name>]
```

1. Rotate the configuration token: `tooling.tokens.rotate` with the
   stored refresh token. Store the new refresh token in the same
   transaction. The access token lives 12 h and is not stored.
2. `apps.manifest.create` with the manifest below. Store the app row,
   `state = created`.
3. Print the install URL: Slack's `oauth/v2/authorize` with the app's
   `client_id`, its bot scopes and a `state` that fleetd checks (random,
   single use, 30 min), stored in `slack_links`.
4. The operator opens it and clicks **Allow**. Slack redirects to
   `/slack/oauth?code&state`. fleetd calls `oauth.v2.access` and gets the
   bot token, `bot_user_id`, `team.id` and `authed_user.id`. It stores
   `bot_user_id` and `installed_by`, `state = installed`.
5. Register the token through `daffy-exe-api`:
   `integrations add slack --name slack-<agent> --bot-token=<token>
   --attach vm:<agent>`, one call. `/exec` has no stdin, so the token is
   in the request body, over HTTPS to exe.dev. exe.dev does not check the
   token at add. `state = registered`. fleetd drops the token.
6. The browser page and `daffy slack add` (which waits up to 30 min) say:
   `slack-<agent> registered. Invite @<name> to a conversation with /invite.`

Manifest:

```json
{
  "display_information": {"name": "<name>"},
  "features": {
    "bot_user": {"display_name": "<name>", "always_online": true},
    "app_home": {"messages_tab_enabled": true, "messages_tab_read_only_enabled": false}
  },
  "oauth_config": {
    "redirect_urls": ["https://<fleet>.exe.xyz/slack/oauth"],
    "scopes": {"bot": [
      "chat:write", "users:read",
      "channels:read", "channels:history", "groups:read", "groups:history",
      "im:read", "im:history", "im:write", "mpim:read", "mpim:history",
      "files:write"
    ]}
  },
  "settings": {
    "event_subscriptions": {
      "request_url": "https://<fleet>.exe.xyz/slack/events/<agent>",
      "bot_events": ["message.channels", "message.groups", "message.im", "message.mpim"]
    },
    "socket_mode_enabled": false
  }
}
```

`<name>` defaults to the agent name. `app_home` turns on the bot's
Messages tab. Without it, Slack shows "Sending messages to this app has
been turned off", and the operator cannot DM the agent.

`files:write` lets `send` attach files, such as screenshots
(`agentd/channels/slack.md`, "Files"). An app made before it has no
such scope: a second `daffy slack add <agent>` updates its manifest, and
the operator reinstalls it (see below).

A second `daffy slack add <agent>` continues from the stored `state`. It
makes no second app. On a `registered` app, it rotates the configuration
token, calls `apps.manifest.update` with the current manifest, and prints
`slack-<agent> manifest updated.` An app made before a manifest change
thus gets the change with no click. The name is the one Slack has
(`apps.manifest.export`) unless `--name` is given: `fleet.db` does not
keep it. If the scopes changed (`permissions_updated`), the message adds:
`Its scopes changed: reinstall it at api.slack.com/apps (Install App). The
bot token stays.`

### Event requests

For `POST /slack/events/<agent>`:

1. A `url_verification` for an agent whose `daffy slack add` is in step 2
   → 200 with the `challenge`. Slack checks `request_url` during
   `apps.manifest.create`, before fleetd has the signing secret. The
   challenge holds no data.
2. Find the app row of `<agent>`. None → 404.
3. Check `X-Slack-Signature` (`v0`, HMAC-SHA256 of
   `v0:<X-Slack-Request-Timestamp>:<raw body>` with the signing secret).
   A timestamp more than 5 min from now, or a wrong signature → 401.
4. `url_verification` → 200 with the `challenge`.
5. `event_callback` → if `(agent, event_id)` is in `slack_seen`, 200.
   Else, in one transaction: insert `slack_seen`, apply "Addressed", and
   if addressed insert the `inbound` row. Then 200.

fleetd answers within Slack's 3 s. It does not wait for the agent: the
`inbound` row is durable, so the 200 is the receipt (R15) for Slack, and
the agent's ack is the receipt for the row.

### Addressed

Each app gets the events of the conversations its bot is in. fleetd
decides, for the agent that owns the app, whether a `message` event is
for it. In this order:

| rule | `addressed` |
|---|---|
| The sender is this agent's bot. Record `(channel, thread_ts or ts)` in `slack_threads`. Not delivered. | none |
| `subtype` is set and is not `thread_broadcast`, `bot_message`, or `file_share` (edits, deletes, joins, …). Not delivered. | none |
| `channel_type` is `im`. | `dm` |
| The text has `<@bot_user_id>`. | `mention` |
| The text has `<!here>`, `<!channel>` or `<!everyone>`. | `broadcast` |
| `thread_ts` is set, and `parent_user_id` is this agent's bot or `(channel, thread_ts)` is in `slack_threads`. | `thread` |
| `thread_ts` is not set, or `subtype` is `thread_broadcast`: a top-level message in a conversation or group DM. | `ambient` |
| Else not delivered. | none |

A message that mentions three agents is delivered to each of them, once,
through each one's app. fleetd does not check `allow_from`: the agent's
inbox does, and logs the drop (`core/inbox.md`).

Every conversation that a bot is in is a room: inviting the bot opts it
in, and the operator makes as many rooms as they want. An `ambient`
message did not address the agent. The agent reads it at its next wake,
and it does not wake the agent (`core/inbox.md`, "Ambient items"). A
reply in a thread that the agent is not in is not delivered: rooms are
for top-level updates, and a thread belongs to its members.

### Inbound queue

The queue is not this feature's any more: `fleetd/chat.md`, "Inbound queue"
owns its table, its endpoints and its rules, because web chat and procedure
notices use it too (Release 1 of `pl-112b69`). This section keeps only what
is Slack's:

- A Slack item rides the queue with `kind = "slack"` and
  `item = {event, addressed}`: `event` is Slack's `event` object, as Slack
  sent it, plus `addressed` ("Addressed" above).
- `agents` maps each registered bot user id to its agent name. The adapter
  uses it for `sender` names and for `allow_from = ["agents"]`. It is only
  in a 200: the adapter gets its own bot user id from `auth.test`
  (`agentd/channels/slack.md`, "Inbound"), not from this map.
- A row stays until the ack. A request after a crash gets the row again.

### Commands (CLI on the fleet VM)

| command | does |
|---|---|
| `daffy slack config-token` | reads the configuration refresh token from stdin (hidden at a terminal); checks it with one rotation |
| `daffy slack add <agent> [--name <n>]` | "Adding an agent" |
| `daffy slack status` | per agent: app id, bot user id, `state`, last event time, queue depth |

Output follows `cli.md`.

## Functions

- `addressed(event, bot_user_id, threads) -> Option<Addressed>`: pure; the
  table above.
- `verify_signature(secret, ts, body, sig, now) -> bool`: pure.
- `manifest(agent, name, fleet_host) -> Json`: pure.
- `add(agent, name)`, `install(code, state)`, `register(agent, token)`.
- `enqueue(agent, event)`, `pending(agent) -> Vec<Item>`, `ack(agent, ids)`.

## Invariants

1. An event reaches only the inbox of the agent whose app received it.
2. An event with a bad or old signature never reaches a queue.
3. Each `(agent, event_id)` is queued at most once.
4. An `inbound` row is deleted only by its agent's ack.
5. No bot token is on disk on the fleet VM, and no Slack secret is in a
   replica, a log, an alert or a response to an agent.
6. fleetd never posts to Slack.

## Failures

| Failure | Behavior |
|---|---|
| fleetd down | Slack retries each event 3 times over about 1 h. After that the event is lost. After many failures Slack may turn off the app's events and email the workspace admin; `daffy slack status` shows the last event time. |
| The exe.dev edge cannot reach fleetd | The agent's poll or ack gets a 502, 503 or 504 from the edge, which the queue never answers itself: agentd's error and its `channel_down` name the integration proxy, not fleetd, and keep the edge's reason (`agentd/channels/slack.md`, "Inbound"). |
| Agent down | Rows wait in `inbound`. The agent gets them when it polls. |
| Configuration token rotation fails (refresh token used or revoked) | `daffy slack add` fails: `the Slack configuration token is no longer valid. Make a new one at api.slack.com/apps (Your App Configuration Tokens) and run daffy slack config-token.` |
| `daffy-exe-api` cannot add the integration | `state` stays `installed`. The command prints exe.dev's error and: `run daffy slack add <agent> again after the daffy-exe-api token allows integrations add.` The bot token is gone; the next run re-installs (one more click). |
| fleetd restarts during an install | The link still works (`slack_links`), and a `slack_wait` after the restart gets the stored outcome (`slack_installs`). The waiting `daffy slack add` loses its socket and fails with `fleetd_down`; after the click, run it again: a registered agent only updates its manifest. |
| The operator never clicks | `daffy slack add` exits with 10 (`timeout`) after 30 min. The app exists; the next run prints the link again. |
| Bad signature | 401, counted. 10 in 10 min raises `slack_bad_signature` once per `supervision.alert_quiet`. |
| Two agents in one conversation and a message with `<!here>` | Both get it (P12: no loop guard). |

### Alerts

| code | raised by | text |
|---|---|---|
| `slack_bad_signature` | fleetd | `<n> Slack requests for <agent> had a bad signature in 10 min. Someone may be calling the public endpoint. Check daffy slack status.` |

## Tests

Against a fake Slack (manifest, OAuth, signed events) and a fake
`daffy-exe-api`:

- Given `daffy slack add a`, when the operator's browser follows the
  link, then `slack-a` is added and attached to `vm:a`, and no `xoxb-` is
  in `fleet.db`.
- Given the same event twice (a Slack retry), then one `inbound` row.
- Given an event with a wrong signature, or a timestamp 6 min old, then
  401 and no row.
- Given a message with `<@A>` in a conversation with bots `A` and `B`,
  then only `a` gets a row (M3 test 4).
- Given `<!here>` in a conversation with `A` and `B`, then both get a row.
- Given a reply in a thread that `a` started, then `a` gets a row with
  `addressed = thread`, and `b` does not.
- Given agent `a`'s own message, then `a` gets no row, and the thread is
  in `slack_threads`.
- Given a top-level message with no mention in a conversation with bots
  `A` and `B`, then `a` and `b` each get a row with `addressed = ambient`.
- Given a reply with no mention in a thread that neither `a` nor `b` is
  in, then no row.
- Given `daffy slack add a` on a registered app, then fleetd calls
  `apps.manifest.update` with `messages_tab_enabled = true`, and prints no
  install link.
- Given a row and agentd that crashes before the ack, then the next poll
  has the row, and after the ack it is gone.
- Given VM `b` polling with a forged `X-Exedev-Source-Vm: a`, then it gets
  `b`'s rows (**live**).
- Given the fleet VM's public port, then `/v1/…` is not reachable from it
  (**live**).
- **Live**, M3 test 4: a real workspace, two agents, a mention, a reply.
- **Live**: the operator DMs agent-1, and agent-1 replies in the DM, at
  the top level.

## Config

No definition fields: an agent must not change how fleetd routes Slack.
The fleet VM's host name comes from the VM. `operator.slack` and
`channels.slack.*` are the adapter's (`agentd/channels/slack.md`, "Config"),
and they parse in Release 1 only (`fleetd/chat.md`, "Port 8001 and the two
releases").

## Not in scope

- Posting, threads, the visibility check: `agentd/channels/slack.md`.
- Removing an agent's app: post-MVP (by hand at api.slack.com/apps).
- Slack Enterprise Grid, more than one workspace, slash commands,
  interactivity.
- Agent-to-agent messages outside Slack: daffy's own web chat,
  `fleetd/chat.md`. It supersedes `fleetd/messaging.md`.
