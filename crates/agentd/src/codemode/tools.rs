//! The `codemode` and `search_tools` tools (`core/codemode.md`, "Tools"):
//! both in every binary's tools array, both `Rerun`. Their descriptions are
//! static: the external catalog never enters the tools array (R8).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use daffy_core::codemode::gateway::Search;
use daffy_core::definition::Definition;
use daffy_core::log::Store;
use daffy_core::tools::{EffectPolicy, Ended, Output, Registry, StepCtx, Tool, ToolDef, ToolError};
use serde::Deserialize;
use serde_json::{Value, json};

use super::child::Launch;
use super::gateway::{Gateway, Reply};
use super::script::{Script, Settings};

/// What the two tools reach: fleetd's gateway (`None`: agentd has no
/// `--fleetd`) and the way to start the child.
#[derive(Clone)]
pub struct Reach {
    pub gateway: Option<Gateway>,
    pub launch: Launch,
}

/// The text of a tool that needs fleetd when agentd has none.
const NO_FLEETD: &str = "needs fleetd's gateway, and agentd runs with no --fleetd \
                         (daffy.fleetdUrl on a VM). Run it on the agent's VM.";

/// Adds `codemode` and `search_tools` with the settings of `def`.
///
/// # Errors
///
/// As [`Registry::add`]: a tool of the same name is already there.
pub fn add_tools(
    registry: &mut Registry,
    def: &Definition,
    store: &Arc<Mutex<Store>>,
    reach: &Reach,
) -> daffy_core::Result<()> {
    let c = &def.tools.codemode;
    let settings = Settings {
        timeout: c.timeout,
        memory_max: c.memory_max.bytes(),
        max_calls: c.max_calls,
        parallel: c.parallel,
        alert_after: def.limits.fleetd_wait,
    };
    registry.add(Box::new(Codemode { store: store.clone(), reach: reach.clone(), settings }))?;
    let alert_after = def.limits.fleetd_wait;
    registry.add(Box::new(SearchTools { gateway: reach.gateway.clone(), alert_after }))
}

/// `codemode`: one script, its external calls through the gateway.
struct Codemode {
    store: Arc<Mutex<Store>>,
    reach: Reach,
    settings: Settings,
}

#[derive(Deserialize)]
struct Script_ {
    script: String,
}

impl Tool for Codemode {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "codemode".into(),
            description: "Run a JavaScript script that calls external tools. The script is the \
                          body of an async function. `await execute(tool, args)` calls one \
                          external tool (`<backend>.<name>`; find them with search_tools) and \
                          gives its result; a failure throws a ToolError with `code` and \
                          `message`. console.log and console.error print lines. You see the \
                          printed lines, then the return value: print or return only what you \
                          need. There is no fetch, no file, no timer and no module."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "script": {"type": "string", "description": "The body of an async function, for example: const me = await execute('github.get_me', {}); return me.login;"}
                },
                "required": ["script"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        self.effect(input, ctx).map_err(|e| ToolError(e.text().to_owned()))
    }

    fn effect(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, Ended> {
        let input = Script_::deserialize(input).map_err(|e| ToolError(format!("input: {e}")))?;
        let script = Script {
            store: &self.store,
            gateway: self.reach.gateway.as_ref(),
            launch: &self.reach.launch,
            settings: &self.settings,
        };
        script.run(&input.script, ctx)
    }
}

/// `search_tools`: fleetd's catalog with this agent's status of each hit.
struct SearchTools {
    gateway: Option<Gateway>,
    alert_after: Duration,
}

#[derive(Deserialize)]
struct Query {
    query: String,
    limit: Option<u32>,
}

impl Tool for SearchTools {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "search_tools".into(),
            description: "Search the external tools that codemode scripts can call. Each hit \
                          gives the tool's name, whether it is granted to you (if not, how to \
                          ask for it), its description and its input schema."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Words to look for in the tool names, descriptions and inputs, for example: github issue."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": Search::MAX_LIMIT, "description": "The most hits to give (default 8)."}
                },
                "required": ["query"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, input: &Value, _ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let q = Query::deserialize(input).map_err(|e| ToolError(format!("input: {e}")))?;
        let Some(gateway) = &self.gateway else {
            return Err(ToolError(format!("search_tools {NO_FLEETD}")));
        };
        match gateway.search(&Search { q: q.query, limit: q.limit }, self.alert_after) {
            Reply::Ok(found) => Ok(Output::text(found.text)),
            Reply::Refused(reason) => {
                Err(ToolError(format!("fleetd refused the search: {reason}")))
            }
            Reply::Rejected(text) => Err(ToolError(format!("the search failed: {text}"))),
        }
    }
}
