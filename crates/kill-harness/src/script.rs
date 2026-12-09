//! The scripted run: the agent's definition, the recorded model responses
//! (`provider::Script` replays them in model-step order across restarts),
//! and the inbox items the harness sends. It uses every effect policy:
//! `Rerun` (`read`, `write`, the timer tools), `Verify` (`edit`, `send`) and
//! `Surface` (`bash`), a timer that wakes the idle agent, items from `cli`,
//! and a compaction: the timer turn reports a context over
//! `compaction.compact_at`, so a `Threshold` compaction starts mid-turn. Its
//! fork edits `state.md`, then ends with archive items and a handoff. Two
//! `codemode` steps ([`SCRIPTS`]) make gateway calls in sequence, in
//! parallel and with a `ToolError`, against the fake fleetd's gateway.
//!
//! The agent spawns a subagent ([`CHILD`], which runs [`subagent`]; its
//! prompt wakes it) and sends it a task, spawns two subsessions in one
//! turn (one `fork`, one `fresh`; each runs [`subsession`]), lists its
//! children and ends the subagent. Each child replays its own copy of its
//! script (`agentd::processes`). The items of the children wake the agent
//! at any point, so the script holds no turn for them: a wake past its end
//! gets `provider::Script`'s `done`.

use serde_json::{Value as Json, json};

/// `definition.toml`. `loop.max_parallel = 2` runs effects at the same time,
/// so a kill can land while another effect is half done. A JS `pre_step`
/// hook on every step and a JS `post_step` hook on `bash` put a plug-in
/// run before each verdict, so kills land around both (`core/harness.md`). `compact_at` is
/// below the usage of the [`BIG`] response and above every other context.
pub const DEFINITION: &str = r#"name = "kill"
identity = "You are the agent of the kill harness."
model = "anthropic/claude-haiku-4.5"
provider.upstream = "amazon-bedrock"
tools.enabled = ["read", "write", "edit", "bash", "send", "set_timer", "list_timers", "cancel_timer", "codemode", "spawn_subsession", "spawn_subagent", "end_child", "list_children"]
limits.daily_cost = "5"
children.worktree = false
loop.max_parallel = 2
compaction.compact_at = 8000
compaction.keep_tokens = 500

[[hooks.pre_step]]
name = "js-gate"
js = '''
console.log(input.point + " " + (input.step.name || input.step.kind));
if (Date.now() !== Date.parse(input.now)) { throw new Error("the clock moved"); }
return { verdict: "allow", reason: "random " + (Math.random() < 1) };
'''

[[hooks.post_step]]
name = "js-observe"
match = { tools = ["bash"] }
js = 'return input.output === null ? { verdict: "block" } : { verdict: "allow" };'
"#;

/// The response whose usage crosses `compaction.compact_at`.
pub const BIG: usize = 4;
/// The input tokens it reports.
const BIG_INPUT: u64 = 10_000;
/// The fork's final message: two archive items and the handoff.
pub const FORK_FINAL: &str = "<archive about=\"2026-10-20\">the timer ticked once</archive>\
<archive>notes.txt holds the edits</archive>\
<handoff>say that the timer fired, then wait for the operator</handoff>";

/// The file the `edit` steps change, in the agent's working directory.
pub const NOTES: &str = "notes.txt";
/// What the `write` step puts in [`NOTES`].
pub const NOTES_START: &str = "alpha\n";
/// The `(old, new)` of each `edit` of [`NOTES`], in script order.
pub const EDITS: [(&str, &str); 2] = [("alpha", "beta"), ("beta", "gamma")];

/// One `codemode` step: its `tool_use` id, its script, and its output in a
/// run with no kill. The fake backend's answers depend on the args alone
/// (`crate::gateway`), so every run with a fleetd gives this output.
pub struct Codemode {
    pub id: &'static str,
    pub script: &'static str,
    pub output: &'static str,
}

/// The scripts: 3 and 4 gateway calls. The args of `kill.echo` hold
/// `Math.random()` and `Date.now()`: a replay that saw other values would
/// take another path and end `Error`.
pub const SCRIPTS: [Codemode; 2] = [
    Codemode {
        id: "c1",
        script: "const one = await execute('kill.add', {a: 1, b: 2});\n\
                 const [two, three] = await Promise.all([\n\
                 execute('kill.add', {a: one, b: 10}),\n\
                 execute('kill.echo', {text: 'three', random: Math.random(), now: Date.now()}),\n\
                 ]);\n\
                 console.log('one ' + one);\n\
                 console.log('two ' + two);\n\
                 return [one, two, three];",
        output: "one 3\ntwo 13\nreturn: [3,13,\"three\"]",
    },
    Codemode {
        id: "c2",
        script: "const out = [];\n\
                 for (const n of [1, 2, 3]) out.push(await execute('kill.add', {a: n, b: n}));\n\
                 try { await execute('kill.fail', {why: 'on purpose'}); }\n\
                 catch (e) { console.log(e.code + ': ' + e.message); }\n\
                 return out;",
        output: "tool_error: on purpose\nreturn: [2,4,6]",
    },
];

/// One inbox item: sent once the script has handed out `after` responses.
pub struct Item {
    pub after: usize,
    pub text: &'static str,
}

/// The items, in order. Each text is unique, so the checker finds it in the log.
pub const ITEMS: [Item; 2] = [
    Item { after: 0, text: "kill harness: start the task" },
    Item { after: 8, text: "kill harness: finish the task" },
];

/// The subagent's name; its path is `kill/child`.
pub const CHILD: &str = "child";

/// The subagent's definition, as `spawn_subagent` gets it: within the
/// agent's (`core/children.md`, "Subset").
const CHILD_DEFINITION: &str = r#"identity = "You are the subagent of the kill harness."
model = "anthropic/claude-haiku-4.5"
provider.upstream = "amazon-bedrock"
tools.enabled = ["bash", "send"]
limits.daily_cost = "1"
"#;

/// The `tool_use` ids of the children's scripts: none may be in the
/// agent's log (invariant 5 of `core/children.md`).
pub const CHILD_TOOL_IDS: [&str; 4] = ["sub1", "sub2", "kid1", "kid2"];

/// The `tool_use` id of the `spawn_subagent` call. Kills can poison it:
/// then no subagent starts.
pub const SPAWN_CHILD: &str = "k1";

/// The `tool_use` id of the `end_child` call. Kills can poison the model
/// step that calls it, a compaction can revoke it (as it revokes any tool
/// the compaction may not use), and it fails when no subagent started; the
/// subagent then runs on.
pub const END_CHILD: &str = "t16";

/// The text of a subsession's last message: its result.
pub const SUB_RESULT: &str = "the subsession ran echo and read the notes";

fn tool(id: &str, name: &str, input: &Json) -> Json {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn response(n: usize, content: &[Json]) -> Json {
    let stop =
        if content.iter().any(|b| b["type"] == "tool_use") { "tool_use" } else { "end_turn" };
    let input = if n == BIG { BIG_INPUT } else { 100 };
    json!({
        "id": format!("msg_{n}"),
        "content": content,
        "stop_reason": stop,
        "usage": {"input_tokens": input, "output_tokens": 10, "cache_read_tokens": 0, "cache_write_tokens": 0},
    })
}

fn codemode(c: &Codemode) -> Json {
    tool(c.id, "codemode", &json!({"script": c.script}))
}

fn said(text: &str) -> Json {
    json!({"type": "text", "text": text})
}

/// The responses, as the JSON array `DAFFY_SCRIPT` names.
#[must_use]
pub fn responses() -> Json {
    let [(a, b), (b2, c)] = EDITS;
    let [c1, c2] = &SCRIPTS;
    let turns: Vec<Vec<Json>> = vec![
        // Item 1.
        vec![
            tool("t1", "read", &json!({"path": "state.md"})),
            tool("t2", "write", &json!({"path": NOTES, "content": NOTES_START})),
            tool("t3", "bash", &json!({"command": "echo one"})),
            tool("t4", "list_timers", &json!({})),
        ],
        vec![
            tool(
                SPAWN_CHILD,
                "spawn_subagent",
                &json!({
                    "name": CHILD,
                    "definition": CHILD_DEFINITION,
                    "state": "# child\n",
                    "prompt": "wait for your parent",
                }),
            ),
            tool("t5", "edit", &json!({"path": NOTES, "old": a, "new": b})),
            tool("t6", "send", &json!({"to": "operator", "text": "started"})),
            codemode(c1),
        ],
        vec![
            tool("t7", "set_timer", &json!({"in": "1s", "reason": "tick"})),
            tool("t8", "bash", &json!({"command": "echo two"})),
            spawn("s1", "fork"),
            spawn("s2", "fresh"),
            tool("t14", "send", &json!({"to": "subagent:child", "text": "say you are ready"})),
        ],
        vec![said("waiting for the timer")],
        // The timer: response [`BIG`]. The boundary after its tools compacts.
        vec![
            tool("t9", "edit", &json!({"path": NOTES, "old": b2, "new": c})),
            tool(
                "t10",
                "write",
                &json!({"path": "state.md", "content": "# State\n\nThe timer fired.\n"}),
            ),
        ],
        // The fork.
        vec![
            tool("f1", "edit", &json!({"path": "state.md", "old": "fired.", "new": "fired once."})),
            tool("f2", "read", &json!({"path": NOTES})),
        ],
        vec![said(FORK_FINAL)],
        // The agent again, from the handoff.
        vec![said("the timer fired")],
        // Item 2.
        vec![
            tool("t11", "send", &json!({"to": "operator", "text": "finished"})),
            tool("t12", "bash", &json!({"command": "echo three"})),
            codemode(c2),
            tool("t13", "read", &json!({"path": NOTES})),
            tool("t15", "list_children", &json!({})),
            tool(END_CHILD, "end_child", &json!({"child": CHILD, "reason": "the task is done"})),
        ],
        vec![said("done")],
    ];
    Json::Array(turns.iter().enumerate().map(|(n, c)| response(n, c)).collect())
}

fn spawn(id: &str, context: &str) -> Json {
    let task = "run echo sub, read notes.txt, then end your turn";
    tool(id, "spawn_subsession", &json!({"task": task, "context": context}))
}

/// The responses of every subsession: two tools at once, then its result.
#[must_use]
pub fn subsession() -> Json {
    let turns = [
        vec![
            tool("sub1", "bash", &json!({"command": "echo sub"})),
            tool("sub2", "read", &json!({"path": NOTES})),
        ],
        vec![said(SUB_RESULT)],
    ];
    Json::Array(turns.iter().enumerate().map(|(n, c)| response(n, c)).collect())
}

/// The responses of the subagent: a `send` to its parent, then it waits.
#[must_use]
pub fn subagent() -> Json {
    let turns = [
        vec![
            tool("kid1", "bash", &json!({"command": "echo child"})),
            tool("kid2", "send", &json!({"to": "parent", "text": "child: ready"})),
        ],
        vec![said("child: waiting for my parent")],
    ];
    Json::Array(turns.iter().enumerate().map(|(n, c)| response(n, c)).collect())
}

/// How many responses the script has.
#[must_use]
pub fn len() -> usize {
    responses().as_array().map_or(0, Vec::len)
}

/// [`NOTES`] after the `write` and the `edit`s whose steps ended `Ok`:
/// `applied[i]` is whether edit `i` did. `None` when the write did not.
#[must_use]
pub fn notes(written: bool, applied: &[bool]) -> Option<String> {
    if !written {
        return None;
    }
    let mut text = NOTES_START.to_owned();
    for ((old, new), ok) in EDITS.iter().zip(applied) {
        if *ok {
            text = text.replacen(old, new, 1);
        }
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_parses_as_responses_and_ends_its_last_turn() {
        let r: Vec<daffy_core::provider::Response> = serde_json::from_value(responses()).unwrap();
        assert_eq!(r.len(), len());
        assert_eq!(r.last().unwrap().stop_reason, daffy_core::provider::StopReason::EndTurn);
        assert!(ITEMS.iter().all(|i| i.after < len()));
        let parent = daffy_core::definition::parse(DEFINITION).unwrap();
        for script in [subsession(), subagent()] {
            let r: Vec<daffy_core::provider::Response> = serde_json::from_value(script).unwrap();
            assert_eq!(r.last().unwrap().stop_reason, daffy_core::provider::StopReason::EndTurn);
        }
        daffy_core::children::subagent::definition(CHILD_DEFINITION, &parent, CHILD, None).unwrap();
    }

    #[test]
    fn notes_follow_the_edits_that_happened() {
        assert_eq!(notes(true, &[true, true]).as_deref(), Some("gamma\n"));
        assert_eq!(notes(true, &[true, false]).as_deref(), Some("beta\n"));
        assert_eq!(notes(true, &[false, false]).as_deref(), Some("alpha\n"));
        assert_eq!(notes(false, &[true, true]), None);
    }
}
