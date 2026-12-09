# SPEC: Durable Agent Fleets (Daffy)

## Purpose

Daffy is a minimal runtime for running fleets of durable agents. Each agent
lives in its own VM.

## The First Agent (MVP)

The first agent running on Daffy will be responsible for the Daffy project
itself. In its simplest form, it will be a planning surface or project manager
of sorts. Organizing information, tracking project progress, verifying
milestones, things like that. Wake events at this point will probably come from
mostly from me messaging it via Slack. 

Slack Integration is a part of the MVP. We can investigate the exe.dev setup or
build our own, I'd like one slack bot per VM/agent so I can tag @agent-1,
@agent-2...And just to be clear, it'd be the agent calling a tool to call slack
not just dumping all of its output there. A very simple dashboard should come
right after slack integration.

A month in I'd like this agent and I to be aligned on the project roadmap and
for it to be making changes and fixes proactivley. Potentially it could be
monitoring other agents in the fleet. 

The agent should be able to wake itself up with a reminder tool, aka setting its
own triggers. 

## What Makes An Agent "Durable"

Durable agents are proactive. They operate less as conversational chatbots and
more as coworkers, doing work that takes time in the background without
requiring babysitters. They have a consistent identiy and remember things from
weeks ago without having to do complicated recall. They are always operating in
the most intelligent space of their context window (not bloated with 900k
tokens). Coworker is the best analogy. 

## Primitives

### Storage

- Logs
    - Everything the agent does. Every read, write, tool call, user message,
      inbox message, everything
    - Stored in SQLite as single events table on the agent's VM (for MVP, might
      have logs stored elsewhere later)
    - The log is the single source of truth for execution information
    - "Logging every read" refers to logging which file was read along with any
      other data we can get on the file like the commit that was checked out if
      it existed in git. Maybe that's a bit ahead of ourselves but the goal
      isn't to log every file's contents (written in response to an agent's
      question, this is obvious to any human)

- State
    - Continually updating agent understanding of the world. 
    - Shape of this isn't decided. Some options:
        - A state.md file
        - Entries into the agent's SQLite DB
        - Hybrid:
            - I personally like hybrid best, here's what I have in mind:
                - state.md file that the agnent has during it's normal work
                - upon compaction it's cleaned up in the forked session AND
                  during compaction, additional tools are exposed to the agent
                  for trasfering items from state.md to the db
            - The reason we need a hybrid state file is that i'd like to keep
              record of agent state. I guess we could have this live in logs
              somehow, but that doesn't feel like an elegant soltuion to this
              problem. 

    - What state achieves:
        - Keeps agent identity and understanding consistent and constant across
          compaction events or restarts
    
    - Keeping state up to date:
        - During compaction process, after fork and before writing handoff, the
          agent updates, prunes, and documents state

    - Risks with state
        - Agents misunderstanding event importance
        - State file bloat
            - Mitigation: gaps/guidance for agent at compaction time to transfer
              data from statefile to DB. We can have caps on state file sizes
              in agent definition/configuration.

    - State vs Handoff:
        - Logs and artifacts show long term
        - State shows medium term
            - "This is coming up in two days" 
            - "User mentioned this 3 days ago"
            - Look at the state files we have running with the operator's assistant to get an idea
        - Handoff shows short term
            - "I was in the middle of this"
            - "Contunig working on this thing"

- Artifacts
    - Files on the agent's machine

### Exectution

- Workflow Orchestration
    - What get's orchestrated?
        - The agent loop
        - Session compaction and forking
        - Inbox, tool calling, harness-level things
    
- Workflow Steps
    - Logging:
        - Log the intent, do the thing, log the result
    - Tools: see boundaries section
        - Tools can be called in parallel and backgrounded by the agent (like
          claude code)
    - Hooks:
        - Everything can be hooked. Perhaps even more so than is possible with
          Pi harness if we can. External executables form makes sense
        - If a hook blocks a tool call, that is logged

- Long running agent sessions are idle processes that don't exit normally
    - When they do exit:
        - For remote updating (shouldn't have to ssh into the VM to update
          daffy)
            - Updates use the crash-recovery path
                - I think we should migrate the DB on startup, but open to log
                  rows carrying schema version if it exposes us to less risk for
                  data loss
        - Others...

- Daffy will have hot reloading of:
    - Tools
        - And by effect, permissions
    - Hot-reloaded tools are logged per step

### Triggers

- Self-Triggers

- External Triggers
    - Can we lean on exe.dev here at all? 

- Incoming Triggers Routing

### Context
- Compaction as the normal state
    - Durable agents are built with the intention of running for indefinite
      periods of times. Traditional context windows limit how much state can be
      kept in the agent's context window at any given time. To avoid
      overwhelming an agent with too much context, harnesses rely on compaction.
      Daffy treats compaction as the normal state. 
        - Context is treated as a function:
            - f(log, state, artifacts, steps) -> request 
                - This is just an example, we can think about this more when we
                  get to building/use
    - More information on this in 2026-10-23-notes.md

- Compaction Functions
    - Look at earendil's post on pi agent to get a sense of what they do for
      compaction. User/agent messages are appended to context.
    - Compaction is one of the most important aspects of Daffy

- Temporal Context
    - Whenever possible, we should attach temporal data to things the agent sees
    - Every inbox item shows an absolute time and a relevant time. Per turn line
      gets `now` plus last activity: X ago. 
    - Anything that can go stale gets a time:
        - Store aboslute times, render relative times at read time
    - Others:
        - Recall results from logs/DB searches carry original timestamps
        - State entries have time entered or last confirmed
            - No need for absolute time rendering when reading from a file,
              that's going to get complext
            - We can just have the agent that runs at compaction time make sure
              that entries have time stamps, at the very least date added so
              things can't just sit stale
        - Crashes and restarts and updates
            - How long the agent was down, when an interrupted step started
        - File reads, and the file's last modified time (plus git commit)
        - Timers
            - When it fires, why it was set
        - Handoffs
        - Tool results
        - Fleet information
            - When an agent was last seen, when a message was
              delievered/recieved, etc.

- Provenance
    - Agent must be aware of source of information

- Caching
    - State file is treated as a normal file so it doesn't invalidate cache

- Forking:
    - Forking before compaction allows for compaction to hit a warm cache at
      compaction time and for the agent to see everything verbatim

- Post Compaction:
    - [identity] [tools] [state] [handoff] [last N turns verbatim (restricted by
      token count)] [per-turn line]
    - Recent turns are kept verbatim, as is done with Pi's compaction
    - This is another area where we should expect changes to be made as we get
      more use and insight into how strategies perform

- Compaction Triggers
    - Certain token threshold. For the durable agents I have right now
      (2026-10-25), I'm using a threshold of 300k tokens as max. Meaning,
      typically sessions will compact around 267k to save space for the
      compaction process. This should be configurable in agent configuration,
      but 300k has been working well so far in my experience
    - Idle times/"session ends" compact as well
        - If the agent is aware it's going to be idle for some duration after
          it's last turn then compaction should happen before it goes idle
            - This way we don't lose out on the cache staying warm

- State retrieval from DB
    - For MVP, this should be a tool that the model calls, not a "breadcrumb"
      type system
        - Breadcrumb systems work (see earlier memory projects) but they've very difficult
          to get right
            - Often times will just send irrelevant slop
    - The goal is that an agent doesn't have to do this that often. If something
      is relevant, it should be in state. 
        - Tricky part is making agents reach for querying the DB for previous
          state without a user being like "search your memory for this" but I
          think that's something we can solve later

### Boundary
- What can a model see?

- What can a model do?
    - Code mode with scoped access
        - Where does codemode run?
            - Look at Pi for input here
            - VM makes the most sense
                - Gateway stays as a dumb authed proxy
                - Script's compute and failures belong to the agent
    - Tools
        - MCP connection happens in dashboard, not on the VM
        - Agent accesses tools (MCP or other) through a scoped key and codemode
          type tool calling
          - Reference for codemode: https://pi.dev/docs/latest/codemode
        - Tools can be revoked/added at any step in the execution
        - The harness will support some tools by default, just as Pi does with
          base, read, write, edit 
            - These should also be scope-able and removable/addable at any step
        - Tool calls can be made in parallel and can be backgrounded 
        - Codemode `search` should return only tools that an agent has access to
          by defualt
            - We could potentially have a `search_tools` tool that allows for
              full catalog searching, scoped per agent. So some agents might be
              able to see "oh, there's already a discord connector let me just
              ask the user for that to be enabled"
                - I think this should be on by default, we might need to make
                  the name more descriptive than "search_tools" since agents
                  might get confused by that. Maybe `search_tool_catalog` or
                  smtg
    - Codemode Scripts
        - Each gateway call carries a key built from the step ID plus the call's
          position in the script (step42:3)
        - The gateway records results by key
        - On rerun, agent can either rerun full script or just failing steps
          (how to inform agent about this? default is to just run failing steps)
    - Tools can change mid run
        - If a tool is removed while earlier calls to it are still in context, a
          model may try to use it again
          - Permit gets checked at call time against the current tool set
          - Rejection is logged and returned as "tool X was revoked at [time]",
            not a generic error nor tools just disappearing w/o informing model
            (pi-durable does this and agent's will think they're mistaken when
            they can't access tools they could access earlier)

- What can a model reach?
    - Scoped in agent configuration
        - See what we can do with exe.dev here
        - By default, it can reach the whole VM w/ the open internet
    - Ideally we can hot reload this between steps

### Inbox
- Not sure if this is deserving of it's own primtive, but how information is
  presented to the agent shuold be centralized into a single inbox. This will
  make it easy for data typing and contracts as well, I think this was discussed
  in another file in the dir

- One inbox for everything:
    - System messages, backgrounded tool response, intra agent comms, timers,
      all come in through the inbox. The reason for this:
        - Consistency for the agent
        - Provenance is clear
        - Temporal context is guaranteed
        - Easier to manage in general
        - `if inbox not empty` can be a wake condition

- Agent decides its own triggers. If operator wants an agent to wake up every
  night at a certain time, that should be done by communicating with the agent,
  not by hand-editing a configuration

- Busy Policy / Queue:
    - Messages that arrive mid-turn are injected at the next step boundary

- Coalescing: when an agetn wakes or reaches a step boundary, all pending inbox
  items are delivered w/o a debounce window or added latency

- Wake Policy
    - A non-empty inbox wakes an agent in the MVP

### Fleet
- Entire fleet runs on one API key (or can run on one api key)
    - exe.dev already does this for their config, we can do the same
    - VMs hold no credentials!!!
    - Model calls are routed through fleetd
    - Fleetd is single point of failure in this situation
        - Model calls, tools, and more all go through it it
        - fleetd needs durable state of its own
            - Logging will likely look different than agentd given they serve
              different purposes
        - Should be built to be incredibly crash resistent
        - Eventually (way past MVP) I'd like to have an agent who is monitoring
          fleetd itself, which may mean that agent will need tokens, tools, etc
          that don't run through fleetd, but this is a complete exception. I
          can't think of another scenario where an agent wouldn't be managed by fleetd 

- Fleet management
    - Resource monitoring (pooling?)

- Intra-agent messaging
    - Very simple system, don't need to overcomplicate this
    - Agent A sends through fleetd into B's inbox
        - Reply comes back as an inbox item with the same thread_id
        - Non-empty inboxes wake agents (at least in MVP)

- Log Streaming
    - Dashboard needs live logs, fleetd need agent VM data
    - Each agentd streams its log to fleetd as an append-only replica
        - Need some health check here or some validation from agentd's side,
          like if a log isn't sent to fleetd for whatever reason, that should be
          a major issue. It's not just "hope fleetd can read agentd and if it
          can't no one knows"

- Poison steps
    - After N crashes on a specific step, that step should be marked as
      poisonous
        - Surface it to the model as failed and alter user

- Agent Identity and Definitions
    - Rows in fleetd, edited in the dashboard
    - Toml files stored as documents in the DB
        - Every edit saves a new version
    - Teh dashboard edits the document
    - agentd logs which definition version it's running
    - Validate on save against a schema so no bad imports are allowed
    - agentd keeps a local copy derived and fleetd's version always wins

- Agent Addresses
    - Won't become a problem until larger scale
    - Name-to-VM mapping is enough for MVP

- Shared memory
    - Post-MVP most likely. This requires real attention and effort

## Human Interactions and Dashboard

- Human users of Daffy shouldn't need to be ssh'ing into agent machines to see
  what they're doing. A simple, centralized dashboard should show the user as
  much information as is possible on system state
    - VM state, agent state, logs, file exploring for VMs
    - This will also be built with Rust, some UI framework in rust for
      simplicity. Can be ultra minimal styling but should have live
      updating/dashbaording features

- In addition to the dashboard, agents should be able to communicate through
  more traditional human-centric mediums like Slack, Discord, etc. This will be
  the primary UX for a human. Exe.dev supports adding such connections to VMs so
  we (hopefully) won't have to do any serious builds for this

- Webpage served by fleetd living in its own exe.dev box
    - Daffy should never require my laptop to be on

- What can the dashboard do:
    - Edit agent definitions
        - Tool access portals
    - Send messages to agent inboxes
        - "sent from dashboard" vs "sent from slack" must be explicit for the
          agent so it knows where to send its response
            - For MVP, we don't need a "reply" tool. Agent shoud just use "send
              slack message" or "send dashboard message" to reply. Message
              threads and stuff are for later
    - Pause, resume, or kill an agent
    - Fleet-wide kill switch
    - Clear a poisoned step
    - Terminal into any VM (Post-MVP if this is too difficult, we can use SSH
      until then)
        - I should be able to have a terminal session in any given VM from the
          dashboard. This solves issues related to running commands, doing file
          exploration, etc. 
        - This will bypass the log...agentd can has files so it trackes at each
          step boundary

- Agent Monitoring
    - Overview for fleet, overview for agent, overview for logs

- File exploring
    - Browsing files on an agent's machine
        - Fleetd has access to all VMs
            - We should be able to do this with exe.dev
    - Read only for MVP

- Auth
    - See what exe.dev provides
        - Container should be private by default, but also require an API key
          (saved in cookies so we don't have to reauth constantly)
    

## Project Principles

- pi-durable and Pi agent as reference implementations
    - Take only what Daffy needs
    - Diverge on purpose

- Unix philosophy

- Intentionally minimal

- Hooks at ever level
    - Every model call, tool call, or step in the agent process should be
      hook-ready for maximum control

- Rely on exe.dev
    - Exe.dev exposes an API that we can leverage to procure VMs on demand or
      however else we need to use it. 

- Daffy should never require my laptop to be on. It runs in the cloud

## Future Goals

- Inbox event triaging so not every inbox event wakes agents
    - JEV type-1 decision models triaging what is being sent to the agent so
      that agent isn't deciding if every log event that comes in is worth action
        - This will become important when we have a larger volume of events
          hitting the inbox, will not be a concern for MVP
        - Could also potentially be a layer that happens above the inbox, like a
          triaging system and the decision models just determine what goes into
          the inbox, rather than sending everything into the inbox and deciding
          from there

- Delegation to subagents with forked context windows to do coding tasks
    - top level Daffy agents need to stay focused on interactions with the
      fleet/human. They shouldn't waste their context window with writing
      volumes of code
    - Subagents like this will need to be thought out so we can scope them
      appropriatley

## Non-Goals

- A TUI as primary mode for human interaction
