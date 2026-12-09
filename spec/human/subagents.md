# 2026-10-28

## Subagents In Daffy

Before digging into any implementation ideas here, let's first figure out what
the purpose of subagents within Daffy is going to be. 

When I think of the term "subagents" I think of this:
    - Agents that are spawned as tool calls from a head session
    - Typically subagents start with fresh context windows
        - We're seeing some "forked" subagents from the main session in codex
    - Subagents are often smaller models, but they don't necessarily have to be
        - "sub" refers more to the structure of spawning, less to model size
    - Usually single-focused tasks
        - Delegated by main agent in order to:
            - Gain a different perspective
            - Pass off context-heavy work from the main session
            - Parallelize work
    - Nested subagents become swarms or fleets
        - See claude code's "workflows" feature

What I think subagents in Daffy should look like:
    - Two Kinds (like agents of today):
        - Single Session    
            - How you typically think of a subagent
            - Main agent can decide if these agents have forked or fresh context
                - Either way, their role needs to be clearly defined as
                  different than the main agent in their context window so there
                  isn't any confusion. 
        - Durable (new)
            - This is a concept that I haven't seen any other project approach
                - A main durable agent can itself create durable subagents
                    - We should avoid making this nested
            - These Durable Subagents can communicate with the operator somehow,
              but I don't want to have to make infinite slack bots or remember
              what each slack bot does. I'd like to reserve this for the high
              level durable agents
            - Subagents that are durable aren't intended to last as long as top
              level agents. Likesay I'm working on a new milestone (i.e. M8) in Daffy, I 
              want to define my intent, communicate that to daffy-pm, and daffy-pm 
              shares that with daffy-m8-lead or smtg like that. Then daffy-m8-lead is
              responsible for facilitating the implementation, escalating when
              needed. That's what I have in mind. Experimental for sure. 
    - How Subagents Handle Context
        - Forking a main session
            - Just takes the context of the top level agent
                - Works best when we have task-specific agents, not as great for
                  durable agents but idk maybe it is
        - Fresh sessions
            - Totally fresh context window beyond a short system prompt
        - Compaction/Limits
            - Honestly can probably just inheret from the top level agent with
              compaction/limits. The techniques can stay the same. 
        - State files
            - Does a subagent see a main agent's state file? I'm leaning no. I'm
              thinking instead maybe the main agent spends the time to setup the
              subagent-state.md file, setup the configuration for it, and then
              spawns it. So it's not as easy as just "send a prompt to some
              detached agent and let it rip until it decides to be done". Maybe
              adding a bit of intentionality here could be helpful. But that's
              like super theoretical. 
    - How it looks eng wise within Daffy
        - Ideally, this isn't a major lift
        - I guess the very primitive of a daffy subagent is "an agent running on
          the same machine as another agent". Like the main agent owns that
          machine, if another agent gets spawned on that machine, it is a
          subagent of that main agent. 
            - Subagents DO NOT get their own VMs
        - This is a first-class tool, like edit, read, write, bash. Subagents
          are incredibly important.
            - Let me define why they're so important here since I think this
              will help us with the design. They're important because they allow
              for higher levels of abstraction without a loss of intent from a
              user. When orchestrated well, subagents can produce magnitudes
              more work than a single agent. This is done in part because of
              separation of concerns with context mangement. When I have an
              agent that I want to work through 20 issues, if I just let it run
              in a loop on those 20 issues, it might be able to get it done but
              since it has to context-switch 20 different times, focusing on 20
              different objectives, its results are going to suffer. LLMs work
              best when they are hyperfocused on serving a specific role. This
              role can be something like a team lead or PM, but if we have a PM
              that's also debugging code while managing 5 other agents all
              working on their own tasks, things are going to get sloppy. This
              is why it's important to get subagents right. And to commuicate to
              main agents that delegation and parallelization are fundamental to
              success as a durable agent. Durable agent's are supposed to just
              run in loops on code for months, they're supposed to become that
              skilled manager that has a high level understanding of a system
              but doesn't need to do work at lower levels. 

