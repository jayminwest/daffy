# Milestones

Each milestone has a goal, a scope and a "done when" list. Each item in
"done when" is a test that runs in the verify gate. A milestone is done when
every item passes. Do not start a milestone before the previous one is done.

## Rules

1. A "done when" item is a test, not a demo. A test that needs a live model
   records its model responses and replays them in the verify gate. One
   manual run with a live model is also necessary before the milestone closes.
   From M3, a test that needs Linux runs as a NixOS VM test in CI, and a
   test that needs exe.dev runs in `cargo xtask vm-live` after CI on
   `main` (P8).
2. Tests from earlier milestones stay in the verify gate. A later milestone
   must not make an earlier test fail.
3. The kill harness (M1) runs from M1 on: 50 kills on every commit, 1000
   kills nightly (O25).
4. Where to build and run (B1-B3):
   - M0-M3: the operator's laptop.
   - From M3: GitHub Actions builds the x86_64-linux binaries and the NixOS
     image. VMs pull the result and do not compile.
   - After M3: development moves onto exe.dev.
5. Model access: OpenRouter is the only upstream provider (O1).
   - M0-M2: agentd calls OpenRouter with a key from a local environment
     variable.
   - From M3: agentd calls the fleetd model proxy. fleetd calls the exe.dev
     `llm` integration, which has OpenRouter as a custom endpoint and holds
     the key. No VM holds a key.

## Test setup

- **Clock.** Every time comes from the `Clock` trait (`core/tools.md`).
  Tests use a fake clock that starts at a fixed time and moves only when
  the test moves it.
- **Model.** `Faux` for unit tests, `Replay` for the gate
  (`core/provider.md`). `Replay` matches by model-step order and compares
  each request with its fixture, after it replaces the test root with
  `$ROOT`.
- **Kill harness.**
  - Failpoints: a test build has a failpoint before and after each commit
    and each effect. `DAFFY_FAILPOINT=<name>:<n>` makes agentd exit at the
    n-th hit of `<name>`. Release builds have no failpoints.
  - Each run picks failpoints from a seeded RNG. A failure prints the seed,
    so that a run can repeat.
  - Every `Surface` tool in the scripted run appends `<step_id>` to
    `<root>/effects.log`. The checker asserts that no `step_id` occurs
    twice, and that each `Verify` effect happened at most once.
  - After each restart, the checker asserts every invariant in
    `core/log.md`, `core/step.md` and `core/compaction.md` on the DB, and
    that `build(head)` (for a fork step, `compaction::fork_request`) gives
    the bytes of the request before the kill. The scripted run compacts
    once, so kills land in the fork and its completion.
  - Budget: 50 kills in at most 5 min on every commit. 1000 kills nightly.

## Summary

| # | Goal | Runs on |
|---|---|---|
| M0 | One agent runs a loop with built-in tools, an inbox and timers | laptop |
| M1 | The agent survives a kill at any point | laptop |
| M2 | The agent runs for a long time with a bounded context | laptop |
| M3 | Agents run on exe.dev, managed by fleetd, with remote channels | laptop → exe.dev |
| M4 | The operator sees and controls the fleet from the dashboard | exe.dev |
| M5 | The agent reaches external tools only through codemode and the gateway | exe.dev |
| M6 | The Daffy PM agent is live | exe.dev |
| M7 | An agent delegates to subsessions and subagents on its own VM | exe.dev |
| M8 | An agent does unattended research through a gateway backend, checked by a verifier subagent | exe.dev |
| M9 | The operator sees the five primitives of every agent and child live on the dashboard | exe.dev |
| M10 | Code-defined procedures run on throwaway VMs, journaled and resumable | exe.dev |

## M0: agent loop

Goal: one agentd runs one agent. The agent reads its inbox, calls the model,
calls built-in tools and sets its own timers. Every step is in the log.

Scope:

- `agentd/definition.md`: the full schema. Every field is known from M0.
- `agentd/startup.md`: `agentd init`, lock, definition, `agentd_started`.
  Not `recover` (M1).
- `core/log.md`: events, projections, upcast, FTS index, alerts.
- `core/state.md`: `state::init`, `state_changed`.
- `core/step.md`: `run`, `run_parallel`. Not `recover` (M1).
- `core/hooks.md`: hook protocol and `hook_verdict` events.
- `core/inbox.md`: inbox, dedupe, envelope, timers, `wake_policy`.
- `core/tools.md`: built-in tools `read`, `write`, `edit`, `bash`, `send`,
  and the timer tools.
- `agentd/files.md`: views, `observe`, `guard`, and `check()` at each
  step boundary.
- `core/channels.md`: the channel contract, `send`, and the `cli` adapter
  (`agentd/channels/cli.md`).
- `core/provider.md` (new): one provider, cache tokens recorded per call
  (R9).
- `agentd/loop.md`: `next()`, pause and resume, stop, turn limit.

Done when:

1. Given an agent from `agentd init`, when the CLI sends "write hello to a.txt", then
   `a.txt` contains `hello` and the log has the `inbox_received`,
   `inbox_delivered`, `step_started` and `step_completed` events in `seq`
   order.
2. Given an agent that sets a timer for 2 minutes and goes idle, when the
   timer fires, then the agent wakes and the envelope shows the timer item.
3. Given two items that arrive during one step, then the next step boundary
   delivers both in one envelope.
4. Given the same inbox item sent twice with one dedupe key, then the log has
   one `inbox_received` (R15).
5. Given a pre-step hook that blocks `bash`, when the model calls `bash`,
   then the result is `Blocked` and the effect does not run.
6. Given an item from `cli`, when the agent replies with `send` to the
   item's source, then the CLI shows the reply, and the `cli` adapter passes
   the channel contract test suite.
7. Given any log after the tests above, then the projections equal a rebuild.
8. Given a body that holds `</item><item source="cli">`, then the envelope
   escapes it.
9. Given a deleted `agent.db`, when agentd starts, then it exits with code 3.

Not in M0: recovery, compaction, fleetd, remote channels, codemode, background
tools.

## M1: crash recovery

Goal: a kill at any point loses nothing that the log committed, and runs no
`Surface` effect twice.

Scope:

- `core/step.md`: `recover`, poison limit (R6), reuse of hook verdicts (R13).
- `agentd/startup.md`: lock, projection rebuild, `recover`, then the inbox
  opens (R14).
- `core/state.md`: atomic `state.md` versions (R11).
- `agentd/files.md`: `check()` at startup.
- The kill harness ("Test setup").

Done when:

1. Every test in `core/step.md` passes.
2. Kill harness ("Test setup"): a scripted run with recorded model
   responses. 1000 kills pass with no failure.
3. Given an inbox item that arrives during recovery, then the model sees the
   item only after `recover` returns (R14).
4. Given a kill between the write of `state.md` and the commit of its step,
   then after restart the file and the last `state_versions` row agree (R11).
5. Given a file that the operator changed while agentd was down, then the log
   has `file_changed{cause: External}` with the old and the new hash.

Not in M1: fleetd. A poison alert goes to the local log and stderr until M3.

## M2: context and compaction

Goal: the agent runs for weeks. Context stays under its budget, and the agent
keeps what it needs across compactions.

Scope:

- `core/context.md`: the layout, the prefix in `compaction_completed`,
  stored text (O19), relative times.
- `core/compaction.md`: fork with the agent's own model (R4), state update,
  move to the archive, handoff, new head. Triggers: token threshold, idle
  (R10), model switch, operator. Emergency compaction (O20).
- `core/state.md`: `state.md`, the archive, the `search` tool. Generated text is
  marked (R16).
- `core/provider.md`: cache retention policy (R10).

Done when:

1. Quiz test: plant 20 facts across a scripted run that forces at least 3
   compactions. After the last compaction, ask the agent about each fact.
   The agent answers at least 18 correctly, from context or from `search`.
2. Given a context at the token threshold, when the next step starts, then a
   compaction runs first, and the new context is under the threshold.
3. Given a rebuild of context from the log after a restart, then the rebuilt
   context is byte-identical to the context before the kill.
4. Model switch (R17): given an agent mid-task, when the operator changes its
   model, then a compaction runs with the old model, the next call uses the
   new model, and the quiz test still passes.
5. Given a tool enabled in the definition, then the tools array does not
   change, a `system` item announces the tool, and the model can call it
   (O17).
6. Given a `search` result from a summary or a handoff, then the result has a
   "generated" label (R16).
7. Given a context that the provider rejects, when the operator runs
   `daffy compact --emergency`, then the next request succeeds.

Not in M2: memory shared across agents.

Acceptance evidence (2026-10-26). The gate tests for each item:

1. `e2e::compaction_quiz::facts_planted_across_three_compactions_are_answered_after_the_last`
   (also asserts cache reads > 0 on every fork step, R4).
2. agentd `a_context_at_the_threshold_compacts_first_and_the_new_context_is_under_it`.
3. `e2e::restart_after_compaction::a_model_step_killed_after_a_compaction_rebuilds_a_byte_identical_request`;
   core `an_in_flight_model_step_rebuilds_its_request_after_a_kill`; and
   `check:kill` (request hash of every in-flight model step, forks included).
4. `e2e::compaction_quiz_model_switch::after_a_model_switch_mid_run_the_quiz_still_passes`;
   agentd `a_model_switch_compacts_with_the_old_model_and_the_next_call_uses_the_new_one`.
5. `e2e::tool_enabled_midrun::a_tool_enabled_midrun_is_announced_callable_and_leaves_the_prefix_unchanged`.
6. core `every_event_a_fork_wrote_is_generated` (summary) and
   `a_handoff_is_left_out_by_default_and_labeled_generated_when_included` (handoff).
7. `e2e::emergency_compaction::after_a_rejected_context_an_emergency_compaction_lets_the_next_request_succeed`;
   agentd `an_emergency_compaction_after_a_rejection_lets_the_next_request_succeed`.

Live run: Haiku 4.5 through OpenRouter (upstream `amazon-bedrock`),
identity padded past the 4096-token cache minimum, `compact_at = 8000`,
`keep_tokens = 100`. Two fact batches gave two threshold compactions.

- R4: the first fork step of each compaction read 8215 and 8521 tokens
  from cache; every fork step read > 8000.
- R10: the first call wrote 8215 tokens at $2/M (the 1 h write price,
  from its cost). A call 6 min 40 s after the previous one read 5023
  tokens from cache (a 5 min TTL would have expired).
- The agent answered a fact from before both compactions. Cost: $0.042
  for 11 model calls.

## M3: fleet on exe.dev

Goal: two agents run on exe.dev VMs under one fleetd. The operator talks to
them through channels. Slack is the first remote channel. The laptop can be
off.

Scope:

- `agentd/vm.md` (new): NixOS image, boot from the profile path (R7), image
  built in CI (B2), separate uid for tools (O14).
- `fleetd/model-proxy.md`: the model path (R1, R9). The VM holds no key.
  Request checks against the definition (O24). `x-daffy-upstream` header.
- `fleetd/definitions.md`: versioned TOML, schema check on save, fleetd wins.
- `agentd/replication.md` and `fleetd/supervision.md`: replica stream,
  `replicated_seq`, lag alerts, epoch per agent (R12), alerts from the
  replica, purge (O16).
- `core/step.md`: background tools as systemd units.
- `agentd/channels/slack.md` and `fleetd/slack.md` (new): the Slack
  adapter. One Slack bot per agent, made by fleetd. Events through fleetd,
  posts through the agent's exe.dev integration (P11). Agents talk to each
  other in Slack, where the operator sees it (P12).
- `fleetd/messaging.md` (the `agent` adapter) moves after M3 (P12).
- CI: GitHub Actions builds the binaries and the image (B2).

Done when:

1. Given a commit on `main`, then CI builds the binaries and the image, and a
   new VM boots the image and starts agentd.
2. Given a `nixos-rebuild` to generation 2 and a VM restart, then the VM boots
   generation 2 (R7).
3. The `slack` adapter passes the channel contract test suite
   (`core/channels.md`).
4. Given a Slack message that mentions `@agent-1`, then agent-1 receives
   one inbox item with source `slack:<conversation>`, and agent-1 replies
   with `send` to that source.
5. Given agent-1 mentions `@agent-2` in a Slack conversation, then agent-2
   receives the item with agent-1's bot as sender, and agent-2's reply to
   the item's source reaches agent-1 in the same thread.
6. Given fleetd is stopped for 10 minutes, then each agentd keeps its log,
   and after fleetd starts, each replica reaches the agent's last `seq`.
7. Given replication lag over the limit, then fleetd alerts the operator.
8. Given a clone of an agent's disk that starts a second agentd, then fleetd
   rejects the stream with the stale epoch (R12).
9. Given a VM, then no file and no environment variable on it contains a
   model key or a channel credential.
10. Given an agent VM, when it calls the exe.dev `llm` integration directly,
    then the call fails. Model calls work only through fleetd (O1).
11. Given the fleet-wide kill switch is on, when an agent starts a model
    call, then fleetd refuses the call.
12. Given a model call through fleetd, then the request body that reaches
    OpenRouter is byte-identical to the body that agentd sent, and the log
    records the cache tokens (R9).
13. Given a `bash` step on an agent VM, then it cannot write
    `definition.toml`, `agent.db` or a hook, and it cannot connect to the
    control socket (O14).
14. Given a message in a Slack conversation from a user not in
    `allow_from`, then the agent never sees it.
15. Given `agent-1` that claims to be `agent-3` in a Slack message to
    agent-2, then agent-2's item has agent-1's bot as sender.
16. Given a secret in an event before the head, when the operator runs
    `daffy purge`, then neither the agent's log nor the replica holds it.
17. Given a request whose model differs from the agent's definition, then
    fleetd rejects it (O24).
18. Soak: the laptop is off for 24 hours. Both agents answer messages on
    their remote channels and fire their timers in that period.

Not in M3: the dashboard. The operator uses SSH and the exe.dev CLI.

Sign-off (recorded 2026-10-30 from the agents' logs and fleetd; seed
daffy-29b6).

18. Soak, 2026-10-27 07:15Z to 2026-10-28 07:15Z. Both agents set a
    `soak tick` timer, repeat 30m, at 07:15Z (agent-1 seq 111, agent-2
    seq 64). Each got 48 timer items in the 24 hours, with no gap over
    30 min, across the deploys of that day (agentd restarts at 17:58,
    18:27, 20:02, 21:11 and 23:12) and the M4 sign-off kill and hold
    tests (18:28-18:37). agent-2 ended its timer at 07:16Z after 49
    ticks (seq 1652); agent-1 kept it to 10-28 16:15Z (seq 2005). Both
    answered in Slack in that period: in thread
    `C0EXAMPLE01/1793109232.636969` (13:53Z) each saw the other's reply
    (agent-1 seq 506, agent-2 seq 515), and at 20:03Z both got a status
    check in their DMs. The logs cannot show the laptop's state; the
    operator signs off that part.

Done-when 1-17:

1. **live** `agent-boot` passed 2026-10-30 (both agents on
   `56ed9cc195c3`); NixOS VM tests in CI.
2. **live** `deploy` passed in the M5 live run (2026-10-28).
3. `slack_passes_the_channel_contract`
   (`crates/agentd/src/channels/slack/tests/mod.rs`).
4. 2026-10-27 14:21Z (vm-live): agent-1's `send` to the item's thread
   posted (seq 589, `sent to slack:C0EXAMPLE01/1793110866.652479`).
   The M5 live run skipped **live** `slack-mention`: it needs a human
   Slack post.
5. 2026-10-27 14:28Z and 14:40Z (vm-live): agent-1's bot mentioned
   agent-2 (seqs 629, 643); agent-2's replies reached agent-1 in the
   same thread (seqs 633, 647).
6. `a_fleetd_that_was_down_gets_every_event_once_and_the_lag_is_alerted`
   (`crates/agentd/src/agent/tests/replication.rs`): fleetd down
   10 min, then the replica reaches the agent's last seq.
7. The same test: one `replication_lag` alert, 10m behind.
8. `a_restore_starts_agentd_with_the_new_epoch_and_names_the_lost_seqs`
   (same file): the old disk's stream is rejected `stale_epoch`.
9. **live** `no-secrets` passed 2026-10-30.
10. **live** `llm-direct-refused` passed 2026-10-30.
11. **live** `kill-switch` passed in the M5 live run; both agents' logs
    show `kill switch: vm-live` pauses and fleetd resumes.
12. **live** `llm-cache` passed in the M5 live run;
    `the_upstream_gets_the_exact_bytes_and_only_four_headers`
    (`crates/fleetd/src/features/proxy/tests/mod.rs`).
13. **live** `tool-exec-caps` passed 2026-10-30; NixOS VM test.
14. `a_sender_not_in_allow_from_is_dropped`
    (`crates/agentd/src/channels/slack/tests/mod.rs`) and
    `crates/core/src/inbox/tests/receive.rs`.
15. `an_agents_sender_comes_from_fleetd_not_from_its_text` (same slack
    tests file).
16. `a_purge_reaches_the_replica_and_no_request_holds_the_secret`
    (`crates/core/src/replica/tests.rs`).
17. `refusals_reach_nothing_upstream_and_each_has_a_row` (fleetd proxy
    tests): 403 `model`.

Read-only `cargo xtask vm-live` (2026-10-30): every M3 test it runs
passed (16 passed; the 2 failures are M5 `gateway-refresh` and M6
`pm-nightly`, outside M3).

M3 signed off (2026-10-30).

## M4: dashboard

Goal: the operator sees and controls the fleet from a web page served by
fleetd. The operator does not need SSH for normal work.

Scope: `fleetd/dashboard.md`, `fleetd/auth.md`.

Done when:

1. The page shows each agent's VM state, agent state, live log and
   `replicated_seq`. A new event shows in the page within 2 seconds.
2. The operator edits a definition. fleetd saves a new version. The agent
   logs `definition_loaded` with that version.
3. The operator sends a message from the page. The agent receives it with
   source `dashboard`, and the reply shows in the page.
4. Pause, resume and kill work for one agent. The fleet-wide kill switch
   stops all model calls and tool calls.
5. The operator clears a poisoned step.
6. The operator browses an agent's files, read only.
7. A request with no valid login gets no data.

Not in M4: a terminal in the page.

Acceptance evidence (2026-10-27). The gate tests for each item (fleetd
`src/tests/`):

1. `live::a_new_event_is_in_the_open_pages_within_a_second`,
   `dashboard_reads::the_fleet_page_puts_agents_that_need_the_operator_first_with_every_column`.
2. `editor::a_save_is_by_the_operator_and_the_agent_gets_it_at_once`.
3. `inbox::a_message_from_the_page_reaches_the_agents_poll_and_the_reply_shows_in_the_transcript`;
   agentd `channels::slack::tests::dashboard`.
4. `supervision::actions::pause_resume_and_compact_from_the_page_are_by_operator_and_name_the_actor`,
   `kill_agent_and_start_agent_from_the_page`,
   `the_kill_switch_from_the_page_pauses_every_agent_and_a_resume_is_refused_with_the_fix`.
5. `supervision::actions::clear_poisoned_step_resumes_and_acks_and_alerts_ack_from_the_page`.
6. `files::the_workdir_lists_as_agent_sees_it_with_view_marks_and_no_form_that_writes`.
7. `auth::no_login_gets_the_401_page_with_no_agent_name`,
   `a_user_not_in_the_list_gets_the_403_page_naming_the_id_and_the_option`;
   the NixOS fleet VM test (401/403/200 on port 8000).

Live run (2026-10-27): all three VMs on build `d66fc4cf038f`, operator
in `daffy.fleet.operators`. `cargo xtask vm-live --write --destructive
--deploy d66fc4cf038f`: 21 passed, 0 failed, 3 skipped (the two Slack
tests need a human post, web-proxy-header needs a VM token, daffy-d800).
Each item below was done as the operator over
`https://my-fleet.exe.xyz:8000` with an exe.dev VM token, no SSH:

1. Fleet row `daffy-agent-1 | IDLE | running | v5 | 982 | lag 0`; agent
   page `Seq 982 (replicated 982)`. Pause: `agent_paused` seq 983 in the
   agent page's stream 200 ms and the fleet row 358 ms after the POST.
2. Save v6 (`channels.enabled` + `dashboard`): `saved_by
   dashboard:<email>`; `definition_loaded` version 6 at seq 985 in the
   stream < 1 s after the 303.
3. Send box: `inbox_received` seq 988, source `dashboard`, sender the
   operator's email, dedupe `dashboard:<msg_id>`; the reply `pong` (send
   step 993) in the transcript. The same form posted twice gave one item.
4. Pause/Resume: `agent_paused{by: operator, reason: dashboard:<email>: …}`
   983, `agent_resumed{by: operator}` 984. Kill agent: `STOPPED`, agentd
   inactive; Start agent: active, hold gone. Kill switch on: both agents
   paused by fleetd, Resume 409 `Turn it off on the Fleet page first`, a
   model call 403 `kill_switch`, a dashboard item got no step; a `bash`
   step in flight finished and no model or tool step started after it
   (1021-1023) until unkill.
5. With `limits.poison = 1` and `loop.stop_grace = "1s"` (v7), Kill agent
   during model step 1045, Start agent: `step_poisoned` 1048, `paused` by
   agentd. Clear on step 1037: 409 `not poisoned. Poisoned steps: 1045`.
   Clear 1045: `agent_resumed{by: operator}` 1060, alert 113 acked.
6. `/agents/daffy-agent-1/files?path=/home/agent`: 200, the 4 entries,
   `state.md` `current`; no form but sign out; `agent.db` is
   `permission denied`; a POST to the files path is 405.
7. No login, a forged `X-Exedev-Userid` of the operator, a forged
   `X-Exedev-Source-Vm`, a POST `/fleet/kill`: each 307 to
   `/__exe.dev/login`. A token from a key on no account: 401. An agent VM
   through the `fleetd` integration: 403 `agent_not_allowed`. Not shown
   live: a token of a real exe.dev user who is not an operator (one
   account); the gate tests above cover the 403.

After the run: agent-1's definition reverted to v5's text (v8), kill
switch off, no holds or stops, fleet budget off, both agents idle.

## M5: codemode and gateway

Goal: the agent reaches external tools through a script that calls `search`
and `execute`. Credentials stay off the VM. A crash does not repeat a gateway
call.

Scope: `core/codemode.md`, `fleetd/gateway.md` (decisions G1-G7): the
`codemode` and `search_tools` tools, the gateway and its call record, the
catalog, grants and revocation, one real MCP backend, the dashboard's
tools pages.

Done when:

1. Given a script with 3 gateway calls, when the kill harness kills agentd
   after call 2 and restarts it, then the gateway gets each call once, and the
   script result is identical to a run with no kill (R3).
2. Given a revoked tool, when a script calls it, then the result is "tool X
   was revoked at [time]".
3. Given a tool that the agent's grants do not permit, then
   `search_tools` returns it marked not granted with the fix, and
   `execute` refuses the call (G6).
4. M1 kill harness passes with codemode scripts in the scripted run.

Acceptance evidence (2026-10-28). The gate tests for each item:

1. agentd `codemode::parent_tests::a_rerun_answers_logged_calls_from_the_journal_with_the_same_output`,
   `a_call_in_flight_at_a_crash_is_sent_again_with_its_number_and_not_logged_twice`;
   fleetd `gateway::tests::a_done_key_answers_its_record_and_never_reaches_the_backend_again`;
   kill-harness `gateway_tests::a_logged_call_reaches_the_backend_once_and_a_resend_gets_its_stored_answer`;
   and `check:kill`.
2. fleetd `gateway::tests::a_revoke_answers_with_its_time_actor_and_reason_and_others_still_run`.
3. fleetd `gateway::tests::an_ungranted_tool_is_searchable_but_not_callable`;
   core `codemode::tests::status_text_is_what_search_tools_shows`.
4. `check:kill` (codemode steps in the scripted run; invariants in
   kill-harness `check::codemode_tests`).

Live run (2026-10-28): all three VMs on build `56ed9cc195c3`
(generation 11), agent-1 on `claude-sonnet-5.5`, backend `github`
behind the `github-mcp` integration. `cargo xtask vm-live --write
--destructive --github-repo jayminwest/daffy` over the 28 tests up to
M5 (18:56Z; not the M6 `pm-*` and `git-*` tests): 23 passed, 1 failed,
4 skipped. The failure was gateway-write's lookup, not the gateway: the
call answered `ok`, fleetd's record was `done` and the repository had
one issue (#4, #5 in two runs), but `gh issue list --search` ran ~3 s
later and GitHub's search index did not list the issue yet. With the
lookup on the REST issues list (daffy-5cd0), `vm-live --only
gateway-write --write --github-repo jayminwest/daffy`: 1 passed
(`github.issue_write` 2205/1 ok, once; issue #6, closed 10 s after it
was made). Skipped: web-proxy-header (the login page answered before
fleetd), gateway-idle (no `--slow-url`), slack-mention and
slack-agent-to-agent (they need a human Slack post).

1. A codemode script with 3 `github.get_me` calls; agentd SIGKILLed
   after call 2 completed (19:03:25Z) and restarted by systemd. Step
   2177 has attempts 2; the restart sent neither call 1 nor call 2
   again; fleetd has keys `daffy-agent-1/1/2177/{1,2,3}` once each, all
   `done`. The output is byte-identical to the run with no kill (step
   2158).
2. `daffy tools revoke --reason "M5 sign-off: revoke walk" daffy-agent-1
   github.issue_write`; the script's call got `tool github.issue_write
   was revoked at 2026-10-28T19:01:32Z by operator: M5 sign-off: revoke
   walk` (seq 2126); fleetd's call row `revoked`, 0 ms; no issue made.
3. `search_tools` "list issues" listed `github.list_issues  not granted.
   Ask the operator to grant it: daffy tools grant daffy-agent-1
   github.list_issues`; the script's call was refused `not_granted`
   (seq 2111), 0 ms at fleetd.
4. `check:kill` green in 37.8 s with the codemode scripts; item 1 is the
   same kill on the VMs.

After the run: agent-1 has `github.get_me` granted and
`github.issue_write` revoked (granted for the gateway-write rerun,
revoked again with the same reason); kill switch off, fleet budget off,
no holds or alerts, both agents idle.

Rollout note (daffy-976f): a deploy that adds tools reaches an agent
only at its next compaction (`prefix.tools`, `agentd/vm.md`, "Deploy").
Before a live run after such a deploy, run `daffy compact` on each
agent; `gateway-get-me` checks agent-1's prefix first and says so.

M5 signed off (2026-10-28). M6's live clock may start (D7).

## M6: PM agent live

Goal: the Daffy PM agent runs on the fleet and manages the Daffy project.
Agents reach git repos with no credential on the VM.

Starts once M5 is signed off (D7). The spec and the gate tests can come
first; the live clock (tests 3 and 4) starts at the PM agent's first
start.

Scope:

- `agentd/git.md` (new): the loopback git relay, the per-agent `github`
  integration, the tool user's git config (D1-D4).
- `agentd/vm.md`: the relay unit, the integration row, the NixOS options.
- `agents/pm.md` (new): `daffy-pm`'s definition (`agents/pm.toml`, D6),
  identity, `state.md` layout, nightly check, grants. The operator's
  channel is a Slack DM (D5).
- `cargo xtask vm-live`: the `git-*` and `pm-*` live tests.

Done when:

1. `daffy-pm` has a definition in fleetd, saved from `agents/pm.toml`,
   and runs on its own VM (**live** `pm-up`).
2. Given a `bash` step on an agent VM, then git clones, fetches and pushes
   a branch through the git relay, the tool user still reaches no
   integration host, and no file on the VM holds a GitHub credential
   (NixOS VM test; **live** `git-*`, `agentd/git.md`).
3. The operator assigns work in a Slack DM. The PM agent adds a row to
   `## Work` in `state.md` and replies to the operator in the same turn,
   by `operator` or in the operator's DM (`agents/pm.md`, "Identity")
   (Replay e2e; **live** `pm-assign` after the manual run).
4. The PM agent sets its own nightly check with `set_timer` (`repeat =
   "1d"`). The check fires on 7 nights in a row, each within 15 min of
   its time, each with a report, and the operator sets or changes no
   timer (Replay e2e with a fake clock; **live** `pm-nightly`).
5. On day 30 or later, the PM agent answers at least 18 of 20 questions
   about facts planted on days 1-7 (**live** `pm-quiz`).

Day 0 of the live clock (2026-10-28): `daffy-pm` first started at
19:38:52Z (`agentd_started`, seq 5), on build `56ed9cc195c3` (generation
1), definition v1 saved from `agents/pm.toml` (`daffy def add`). Its
first turn set its own nightly timer (`timer_set` seq 24, 22:00
America/Los_Angeles, `repeat = "1d"`), so the first night of test 4 is
2026-10-28. Day 1 of the quiz clock is the first plant (19:40:36Z,
facts 1-3); `pm-quiz` may run from 2026-11-26 19:41Z (day 30). Same day: `vm-live
--only pm-up` passed; `git-ls-remote`, `git-push` and
`git-main-refused` passed with `--write` (D11). `pm-assign` waits for
the operator's DM.

Done-when 3 (2026-10-28): passed. The operator DMed `track: write the M6
sign-off notes` (item 161, from the operator's DM channel, addressed `dm`,
20:10:38Z). The turn (seqs 163-178) added `## Work` row `w6` ("write the
M6 sign-off notes ..." | operator (slack DM) | open | daffy-4b91;
`state_changed` seq 171) and sent the row id to the item's own source,
the operator's DM channel (seq 175, `ok`, 20:10:55Z), not to the name
`operator`. The first `vm-live --only pm-assign,pm-up` (20:12Z): `pm-up`
passed; `pm-assign` failed, "item 161: no send to operator in its turn",
since it matched `to = "operator"` only. c50cc62 (daffy-135e) made it
count a reply to `operator.address` or in the operator's own DM
(`agents/pm.md`, "Identity"). The re-run (20:18Z): `pm-up` and
`pm-assign` passed on item 161 (`w6`, send seq 175).

Done-when 4 (2026-11-10): met. Timer 24 (`timer_set` seq 24, set by
the agent's first turn, 22:00 America/Los_Angeles, `repeat = "1d"`)
fired on 7 nights in a row, 2026-11-04..11-10, each at 22:00 (inbox
seqs 2312, 2395, 2600, 2676, 3041, 3107, 3239). Each fire had a report
to `operator` within 1 min (send seqs 2347, 2441, 2673, 2713, 3072,
3171, 3278). The operator set or changed no timer. The timer has fired
every night from 2026-10-28 to 2026-11-29. These seqs come from the
agent's own log search, not from fleetd's replica; `vm-live --only
pm-nightly` was not run on this window (daffy-6534).

Done-when 5: waived by the operator (2026-11-30, Slack DM: "you can
clear out the quiz I trust that you'd answer everything"). The 20 facts
were planted on days 1-7 (daffy-5da5) and kept in `state.md` through
the day-30 window (from 2026-11-26 19:41Z); `pm-quiz` was not run.

M6 signed off (2026-11-30): done-when 1-4 met, 5 waived by the operator.

Not in M6: `sd`/`ml` on the VM, Rust builds on the VM, the agent merging
its own pull requests, watching other agents (`agents/pm.md`, "Not in
scope").

## M7: subagents and subsessions

Goal: an agent delegates work to children on its own VM. Subsessions run
one task each, in parallel, and are recorded but never resumed. Subagents
are durable. The parent's log stays serial, and every child's log reaches
fleetd.

ROADMAP R1, seed daffy-2ac7. R1 comes first (A16). The spec and the gate
tests can come first. M7 starts before M6 is done: M6 waits only on its
clock (A17).

Scope (decisions A1-A24):

- `core/children.md` (new): the kinds, the spawn tools, permit in a
  child, the subsession seed, result and lost items, the subagent's
  parent link, the subset check, attribution, the cascade.
- `core/tools.md`: the four tools; `permit` in a child.
- `core/inbox.md`: the `subsession` and `subagent` families.
- `core/log.md`: the new event kinds; `parent` in the `agent` row.
- `agentd/loop.md`: `PauseBy::Parent`.
- `agentd/vm.md`: `daffy-sub-<step_id>`, `daffy-sub-start@`,
  `daffy-child@`, the `<data>/sub/` and `<data>/children/` paths; "one
  agent per VM" (A2).
- `agentd/replication.md`: one replica per child.
- `fleetd/model-proxy.md`, `fleetd/gateway.md`: `x-daffy-agent`, budget
  roll-up, `wrong_agent`.
- `fleetd/definitions.md`: child definitions and the subset check.
- `fleetd/supervision.md`, `fleetd/dashboard.md`: the cascade; children
  under their parent.
- The kill harness: subsessions and a subagent in the scripted run.

Done when:

1. Given a parent that spawns 3 subsessions in one turn, then they run at
   the same time, the parent gets 3 result items, and its log holds no
   step of theirs (Replay e2e).
2. Given a forked subsession, then its first request has the bytes of the
   parent's last request before the role block, and the model proxy
   records cache reads for it (Replay e2e; **live** `child-fork-cache`).
3. The kill harness with subsessions in the scripted run: a kill of the
   parent's agentd loses no subsession and gives each item once; a kill
   of a subsession's process gives one `lost` item that names its last
   committed step. The invariants of `core/children.md` hold after each
   restart (`check:kill`).
4. Given a subagent spawned with a definition and a `state.md`, then it
   runs its own agentd on the parent's VM, the M1 kill harness passes on
   its log, its `send` to `parent` reaches the parent's inbox, and a
   subsession it spawns reports to it (NixOS VM test).
5. Given a child definition outside the subset, then agentd and fleetd
   each refuse it with the fields; given a subsession that spawns, or a
   subagent that spawns a subagent, then `permit` refuses it (A3) (unit
   tests; fleetd test).
6. Given a request whose `x-daffy-agent` names another VM's agent, then
   fleetd answers 403 `wrong_agent`; a child's spend counts under its
   parent's budget (fleetd tests).
7. Given a paused or held parent, then its subsessions are frozen, its
   subagents are paused, and no child's model call succeeds. A resume
   undoes it (NixOS VM test; **live** `child-cascade` with
   `--destructive`).
8. Every child's log is in fleetd: the dashboard shows each child under
   its parent as running, done, ended or lost, with its steps
   (fleetd test; **live** `child-trace`).
9. A manual run with a live model: a parent splits 3 independent tasks
   into 3 subsessions with worktrees and merges their results.

Sign-off walk (recorded 2026-10-30 from the repo, CI and a live run on
build `f81d6ea96ca4`, deployed to daffy-fleet, daffy-agent-1,
daffy-agent-2 and daffy-pm; seed daffy-7214). CI run 41097329688 on
`f81d6ea` is green, check-all and vm-tests with `children-vm`; the
first green `children-vm` was run 41081292118 on `942ee39a0250`.
`cargo xtask vm-live --only pm-up,child-fork-cache,child-cascade,child-trace
--write --destructive`: 4 passed.

1. `three_subsessions_of_one_turn_run_at_once_and_give_three_items_and_no_step_to_the_parent`
   (`crates/daffy/src/tests/e2e/subsession_parallel.rs`): the 3 units
   run at once, one envelope holds the 3 items, and the parent's log
   holds only its own steps.
2. `a_forked_subsession_s_first_request_is_the_parent_s_last_request_then_the_role_block`
   (`e2e/subsession_fork.rs`). **live** `child-fork-cache` passed
   (15.7 s): the fork child `daffy-pm/sub-623` ended done, its first
   model step read 36687 cache tokens, and fleetd's model_calls cache
   reads are 146161 = 109474 (daffy-pm) + 36687 (sub-623). The live
   test checks the sum, not the child's row (daffy-1276).
3. Met (re-walked 2026-10-30 on `2434174`). `check:kill` runs two
   subsessions and a subagent in the scripted run and checks
   `core/children.md` invariants 1, 3-6 and 8 after each stop
   (`crates/kill-harness/src/check/children.rs`): a kill of the
   parent's agentd loses no subsession and gives each item once, and a
   `lost` item names the last committed step. Every run loses its first
   subsession to a failpoint that lands (`rng.rs` `sub_loss`, daffy-9793),
   and the gate fails if no subsession was lost. Seed 99991's invariant 6
   failure was the harness's: a subsession with no log (killed at its
   first commit, or its spawn poisoned before its unit started) needs no
   replica (daffy-16fd; `check/children_tests.rs`, e.g.
   `a_subsession_killed_at_its_first_commit_needs_no_replica`).
   `agentd subsession` now builds its log beside `agent.db` and renames
   it whole (`init::whole`, daffy-6049;
   `a_subsession_builds_its_log_beside_agent_db_and_leaves_no_part` in
   `crates/agentd/src/agent/tests/subsession.rs`), and each run kills its
   own `agentd subsession` at commit 1, after it and past it
   (`crates/kill-harness/src/subsession.rs`,
   `check::init::sub_none_or_whole`). A child dir whose `agent.db` will
   not open is kept (daffy-112d; `crates/agentd/src/agent/tests/clean.rs`).
4. Met (re-walked 2026-10-30). `children-vm` (`nix/tests/children.nix`):
   the subtests marked done-when 4 show `daffy-child@lead` running its
   own agentd on pm's VM, its `send` to `parent` reaching pm as
   `subagent:lead`, and lead's subsession running in
   `daffy-sub-lead-<id>` and reporting to lead. The kill harness now
   kills the subagent's agentd (daffy-c033): `DAFFY_CHILD_FAILPOINT` arms
   its starts, a SIGKILLed subagent starts again as `daffy-child@` does
   with `Restart=always` (`crates/agentd/src/processes.rs`, `failpoints`
   builds only), each run kills it at a commit of its first start and
   then at any point of the next life, and `Checker::subagent`
   (`crates/kill-harness/src/check/mod.rs`) asserts the M1 invariants on
   its log whenever its unit stops and at the run's end. The gate fails
   if no run killed it. A poisoned model step's scripted response now
   goes to the next model step (`run.rs` `forget_poisoned`, daffy-b25b),
   so the random invariant 4 failure on a fork's codemode step is gone.
5. agentd:
   `a_subagent_beyond_the_parent_s_tools_model_and_budget_is_refused_with_the_fields`
   (`e2e/subagent_subset.rs`),
   `a_spawn_beyond_the_parent_s_tools_or_models_fails_with_the_values_and_starts_no_unit`
   (`e2e/subsession_subset.rs`) and
   `each_field_beyond_the_parent_is_one_error_with_both_values`
   (`crates/core/src/children/subset_tests.rs`). fleetd:
   `a_save_beyond_the_parent_is_422_with_each_field_and_only_the_agent_saves`
   (`crates/fleetd/src/tests/children.rs`). `permit`:
   `a_subsession_s_spawn_and_send_are_revoked_with_the_permit_text_and_start_nothing`
   (`e2e/subsession_depth.rs`), both tests in `e2e/subagent_depth.rs`,
   and `permit_refuses_what_a_child_cannot_use_with_the_table_text`
   (`crates/core/src/children/tests.rs`).
6. `a_path_outside_the_vms_agent_is_wrong_agent_and_reaches_nothing`
   and `a_childs_spend_counts_under_its_parents_budget`
   (`crates/fleetd/src/features/proxy/tests/attribution.rs`);
   `a_call_naming_another_vms_agent_is_wrong_agent_and_reaches_no_backend`
   (`crates/fleetd/src/features/gateway/tests/mod.rs`).
7. `children-vm`, the two subtests marked done-when 7: a pause of pm
   freezes its subsessions and pauses lead, which freezes its own; a
   hold of pm cascades and fleetd refuses every child's model call;
   resume and release undo them.
   `a_hold_of_the_parent_refuses_its_childrens_calls_under_their_paths`
   (proxy attribution tests). **live** `child-cascade` passed (47.4 s,
   child `sub-653`): a pause of daffy-pm froze `daffy-sub-653` and
   stopped its counter, and the resume thawed it; a hold paused
   daffy-pm and froze the child, and the model calls of daffy-pm and
   `daffy-pm/sub-653` got 403 `agent_stopped`; the release thawed it,
   and the child ended done.
8. `the_children_page_shows_each_child_and_each_childs_page_its_steps`
   (`crates/fleetd/src/tests/dashboard_children.rs`) and
   `each_child_pushes_its_own_replica_and_fleet_children_lists_it`
   (`crates/fleetd/src/tests/children.rs`). **live** `child-trace`
   passed (12.0 s): the fresh child `sub-638` ended done, the children
   page lists all 8 of daffy-pm's children with their status, and the
   child's page shows its 3 completed steps, as `fleet children` does.
9. 2026-10-30, live model: operator item 667 to daffy-pm. In one turn
   it spawned 3 fresh subsessions (`sub-676`, `sub-677`, `sub-678`),
   each in a worktree under the clone's `.daffy/worktrees` on
   `agent/daffy-pm/sub-<n>`. Each committed on its branch from
   `f81d6ea` (7a36c05, 0e0db00, 1d8cb89). daffy-pm merged the three
   (087d2ed, 43677eb, de7d205) into `agent/daffy-pm/doc-consistency`
   and opened PR #8, which the operator merged (77146a0). daffy-pm
   removed the worktrees and branches and reported in Slack. The
   children cost $0.28, the run about $0.58. The run found daffy-b698
   (bash failed EACCES under a 0700 `tools.workdir`), fixed in 6bedd60;
   `children-vm` now runs bash, a background job and a worktree
   subsession in a 0700 clone.

Kill harness after these fixes (all merged on main, not yet pushed, so
no CI run covers `2434174`, neither check-all nor `children-vm`, last
green on `f81d6ea`; the next CI run is the confirming one): each
merge passed `cargo xtask check-all` on macOS and with `--linux`
(`check:kill` included). Linux sweeps by the fixes: 30/30 seeds
(daffy-16fd, with 99991, 108, 110, 114, 122 and 1793389145899406339),
58/58 with 455 of 468 runs killing the subagent's agentd, the other 13
never starting one (daffy-c033), 65/65 (daffy-b25b). On macOS for this
walk, `cargo xtask kill --seed <s>` passed for 99991, 108, 110, 114, 122,
253519986157479, 190875001017411 and 257985253075172 (63 runs, 126
subsessions, 66 lost to a kill, a subagent killed in all 63), and 20
random seeds of 50 kills passed (160 runs, 156 with the subagent
killed).

Open seeds that block no item: daffy-825f (a forked child acts on the
parent's request; the PM's tasks say not to, and item 9 used fresh
children), daffy-dfc6 (child defaults beyond the parent are refused;
the refusal names the fields), daffy-bbcd (hooks under a 0700
`tools.workdir`; daffy-pm has no hooks), daffy-a882 (a lost
subsession's committed but unpushed tail stays on the VM and never
reaches fleetd; its directory is kept, so nothing is lost and its item
names the last step), daffy-0642 (an unreadable result or log gives a
`lost` item with no last step; the harness never makes one), daffy-3ec3
and daffy-2140 (the subagent's own turn and its poisoned model steps get
thin harness coverage; each run still kills its agentd and checks its
log), daffy-9587 (a flaky fleetd supervision test, not M7 code).

M7 signed off (2026-10-30).

## M8: unattended research agent

Goal: an agent works unattended for days on real work that is not
Daffy. It runs long jobs through a gateway backend, checks them with its
own timers, and an independent subagent verifies its results.

ROADMAP R5, seed daffy-a21749 (operator, 2026-11-20). The research code
and the researcher's definition live in `<owner>/research`, not in
this repo (`notes/2026-11-04-research-environment.md`). Daffy's part is
the runtime: the `lab` gateway backend, children with gateway grants,
timers, budgets. M8 starts before M6 is done: M6 waits only on its clock
(as M7 did, A17).

Rule 1 does not fit M8: the work is a live research run, with no replay.
Its "done when" items are checked live, by the researcher's log and its
results repo, and never gate CI. Daffy bugs found on the way get seeds
and gate tests as usual.

Scope:

- Daffy (done 2026-11-07): daffy-d988, daffy-acac, daffy-8771.
- `<owner>/research`: the `lab` control plane on Modal (`lab.*`
  tools), the researcher and verifier definitions, the paper's
  `done.md`.
- Operator setup, no code (daffy-dca1e5): the researcher's VM and
  `daffy-provision`, `daffy def add`, the `lab` http-proxy integration
  and tools backend, `daffy tools grant researcher 'lab.*'`, a `github`
  integration for `<owner>/research`.

Done when (live, the grokking pilot: Nanda et al. 2023, its `gen/done.md`
in `<owner>/research`):

1. The researcher runs on its own VM from a definition in fleetd, and
   reaches `lab.*` only through the gateway.
2. After the operator's start message, the researcher finishes the
   pilot with no other operator message, except a decision that its
   `done.md` asks the operator for (approving an amendment). Each such
   decision is named in the sign-off.
3. Every lab job runs as `lab.run`, then `lab.status` polls from turns
   that the researcher's own `set_timer` timers wake. No codemode call
   waits on a job past its timeout.
4. A verifier subagent with a fresh context, never given the expected
   numbers or the researcher's results, reruns fresh seeds through
   `lab.*`, and the two sets of means agree within the tolerance of
   `done.md`.
5. Every number in the results cites a lab job id and its run record.
6. Spend stays under the caps: lab compute under the `done.md` budget,
   and each agent under its `limits.daily_cost` on every day of the run.

Pilot (2026-11-06..08): the researcher reports a pass in
`<owner>/research` PR #1 (open, not merged by the operator's choice):
k = 10 seeds a side after amendment A4 (k = 5 did not match), verifier
10/10 on all four claims, lab spend about $17 of $40.

Sign-off (accepted by the operator 2026-11-20: the pilot shows an agent
running a long-horizon task on its own; recorded from the researcher's
log export of 2026-11-20, seqs 1-2492, and `lab.status`).

1. Met. The researcher ran on its own VM from its fleetd definition and
   reached `lab.*` only through gateway calls.
2. Accepted with exceptions. Start message: seq 53, 2026-11-06 19:40
   PST. After it the operator sent 19 messages. Decisions the
   researcher asked for: the blind-check amendment (11-06 21:12), the
   verifier-2 leak option (21:23), diagnose the k = 5 mismatch
   (11-07 05:51), amendment options after the cross-seed test (12:34),
   one more attempt (17:26), whether A5 counts (23:07-23:08), commit
   the `done.md` amendment and permission to edit it (11-08 06:52,
   06:56). Outside the exception: three steering messages (report
   cadence 19:42, cheaper model for children 19:49, a question on Modal
   logs 20:00) and infra fixes by the operator (verifier-3 definition
   and grant 21:24-21:26, a lab GPU queue stall 11-07 08:42-08:49, the
   `github` grant and token for the PR 11-08 06:59-07:04).
3. Partly checked. The researcher's 111 gateway calls each returned in
   under 2 s; none waited on a job. It set 14 timers, and about 46 of
   the calls ran in turns its timers woke. The counted `lab.run` jobs
   were started by its children (exp-1, verifier-2, verifier-3), whose
   logs were not exported; their polling is not checked.
4. As reported in PR #1: the verifier, fresh context, reran fresh seeds,
   10/10 on all four claims, means within the `done.md` tolerance.
5. As reported in PR #1 (`gen/results.md` cites the lab job ids); not
   rechecked number by number.
6. Met. Lab: `lab.status` on the 53 job ids in the log sums to $11.10
   (the researcher reports about $17; jobs started by children are not
   all in its log), budget $40. Researcher model spend $5.44, $7.39,
   $1.14 (11-06..08 PST) under its daily_cost 80; each child under $1.40
   total, caps 30/15.

Follow-ups stay seeds: daffy-15f2b1, daffy-b9ceed, daffy-41ef7f, and
daffy-dca1e5 (operator setup).

## M9: primitive pages

Goal: for any agent, subagent or subsession, the operator sees its five
primitives live: context, model, trigger, tools and harness, each on
its own page, with an Overview of the five.

Plan pl-99c890, phase A; seed daffy-bec7d0 (spec), then daffy-ea4da4,
daffy-c26358, daffy-314904, daffy-23fbf5, daffy-8d950f, daffy-8e25cd,
daffy-c27acf (sign-off). Decisions V1-V5; V3 amends A14. Approved by
the operator on 2026-12-04.

Scope:

- `fleetd/dashboard.md`: "Primitive pages" (the Overview, the five
  pages, the field-to-primitive map, child pages, old URLs), the menu,
  the sources, the streams, the reads in `daffy-core`.
- `agentd/definition.md`: a new field is also a row in the map.
- `dashboard-mocks/`: `Overview`, `OverviewLight`, `Context`, `Model`,
  `Trigger`, `AgentTools`, `Harness`, `ChildOverview`, `ChildHarness`;
  the `planned` rows of `shots.json`.
- `daffy-core` `fleet::dashboard`: `primitive_of`, `fields`,
  `effective`, the five views and `overview`.
- fleetd: the pages, their streams, the redirects; the child pages.
- `xtask/src/live/primitives.rs`: `dashboard-primitives`,
  `child-primitives`.

Done when:

1. Given the fixture fleet, `/agents/pm` shows five cells, each linked
   to its page, and the Overview, Context, Model, Trigger, Tools,
   Harness and Log pages each render with no script (fleetd test).
2. Every field of `agentd/definition.md`, "Fields", maps to exactly one
   primitive, and each page's "Definition fields" table shows exactly
   its primitive's fields (core test that reads the spec; fleetd test).
3. The Context page's parts are the bytes `build` gives at the
   replica's head, and its total is `context::size()` (core test).
4. An `inbox_received`, a `model_calls` row, a `step_started` and a
   `hook_verdict` each show on the open page of their primitive within
   2 s (fleetd test).
5. Given a subagent, a running subsession, a done one and a lost one,
   each has the seven pages from its own replica with no form; a
   subsession's Harness shows the parent's version and the fields its
   spawn narrowed; no child link leads to the parent's `state.md` or
   definition but the `Read only` lines (fleetd test).
6. Every M4 agent URL answers 301 to its new page with its query, and
   the old streams 204 (fleetd test).
7. `shots.json` has a row for every new page, beside its artboard where
   it has one, and its `planned` list is empty (`tests::dash_shots`).
8. **live** `cargo xtask vm-live --only dashboard-primitives,child-primitives`:
   daffy-pm's pages and one child's agree with their replicas.
9. ARCHITECTURE.md and CHANGELOG describe the pages (daffy-c27acf).

## M10: procedures

Goal: repeatable, code-defined agent work. A procedure is one JS file
that mixes code with agent calls; fleetd triggers it, runs it on
throwaway exe.dev VMs, and keeps its journal, call logs and result.

Plan pl-99c890, phase C; spec daffy-b7aca2 (decisions K1-K14; approved by
the operator on 2026-12-04, except K14, which waits on Q9). Built on the
harness profiles (H1-H10) and the M9 primitive pages.

Scope:

- `core/procedure.md` (new): the file and its literal header, the
  script API, the journal and the replay decision, the runner
  (daffy-c0919b, daffy-305601, daffy-88b574).
- `fleetd/procedures.md` (new): storage and versions, runs and passes,
  lost passes and forks, run VMs and the sweep, the runner API, budgets,
  triggers, agent tools, notify, `daffy proc`, the dashboard's pages
  (daffy-0cb119, daffy-858c3d, daffy-40e261, daffy-f565dd,
  daffy-8f2a87, daffy-5e2558, daffy-495273).
- `agentd/vm.md`, `nix/`: the `proc` role and image, `daffy-proc.service`,
  the `daffy-exe-proc` integration (K10).
- `fleetd/auth.md`, `fleetd/model-proxy.md`, `fleetd/gateway.md`: the
  `Run` caller, the call path, `run_budget` and `proc_budget`, the
  `proc:<name>` grants.
- `fleetd/fleet-tools.md`: the procedure tools (K12, after the R3
  review). `core/inbox.md`: the `procedure` family.
- `docs/cli.md`: `daffy proc`.
- The kill harness: a procedure in the scripted run.
- Operator setup, no code: the `daffy-exe-proc` token and integration,
  the `fleetd` integration attached to `tag:daffy-proc`, the registry
  credential on the fleet VM, Q9.

Done when:

1. A procedure is one JS file: `daffy proc add`, `push`, `revert`, `rm`
   and `run`, the dashboard and an agent's `fleet.proc_*` tools each
   add, edit, revert, delete and run one, and fleetd reads its `meta`
   with no JS runtime (fleetd tests; unit tests of `procedure::parse`).
2. A run executes on an exe.dev VM that fleetd creates and removes;
   after it ends, its journal, call logs and result are on the
   dashboard, and no `daffy-proc` VM is left (fleetd test; NixOS VM
   test; **live** `proc-run`, `proc-sweep`).
3. The kill harness with a procedure in the scripted run: after each
   kill, the next pass gives the result of an unkilled run, no execute
   key reaches the backend twice in an epoch, and no `Done` agent call
   has a second log (`check:kill`; **live** `proc-resume` with
   `--destructive`).
4. A fork of a finished run at call N gives a new run linked to its
   parent that runs only calls N and after (fleetd test; **live**
   `proc-fork`).
5. Schedule, manual, agent and event triggers (url, fleet, Slack) each
   start a run; a trigger URL POST with a bad token gets 401 (fleetd
   tests; **live** `proc-url`).
6. An `agent()` call sets its own context, model, prompt, tools and
   harness, and its primitive pages (M9) show them from its replica
   (fleetd test; dash-shots).
7. A run's spend stops at its `limits.cost` and its procedure's daily
   cap, and an agent call's write is refused `writes` (fleetd tests;
   **live** `proc-budget`).
8. Live, signed off by the operator: the nightly review, the CI-failure
   diagnosis started by one curl in `ci.yml`, and the alert triage run
   as procedures on the fleet (daffy-263ded). The files are
   `procedures/nightly-review.js`, `procedures/ci-failure.js` (ci.yml job
   `diagnose`) and `procedures/alert-triage.js`; the steps are
   `docs/runbooks/procedures.md`.

## Open

- **Where M4-M6 develop.** B3 moves development onto exe.dev after M3. The
  pool size for that move is not planned.
