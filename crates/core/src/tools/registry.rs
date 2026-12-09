//! The registry: every tool this binary has, sorted by name, and the
//! canonical tools array built from it.

use serde::Serialize;
use serde_json::Value;

use super::{
    Bash, Edit, EffectPolicy, Enabled, Output, Read, StepCtx, Tool, ToolDef, ToolUser, Write,
    permit, schema,
};
use crate::background::Jobs;
use crate::children::Kind;
use crate::{Error, Result, Timestamp, definition};

/// Why a [`Registry::call`] gave no output. Each maps to a step outcome
/// (`core/step.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The tool is not permitted; the effect did not run.
    Revoked(String),
    /// The input failed the schema (the effect did not run), or the effect
    /// ran and failed.
    Error(String),
}

struct Entry {
    def: ToolDef,
    tool: Box<dyn Tool>,
}

/// Every tool this binary has, sorted by name. Names are unique.
pub struct Registry {
    entries: Vec<Entry>,
}

/// One tool in the provider's tool JSON. Field order is the key order.
#[derive(Serialize)]
struct ApiTool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
}

impl Registry {
    /// A registry with no tools.
    #[must_use]
    pub fn empty() -> Self {
        Self { entries: Vec::new() }
    }

    /// The built-in tools of this seed: `read`, `write`, `edit` and `bash`,
    /// whose effects run as `user`; `bash` starts background jobs through
    /// `jobs` (`None`: it refuses them). Later modules add theirs (`send`,
    /// the timer tools) with [`Registry::add`].
    #[must_use]
    pub fn builtin(config: &definition::Tools, user: ToolUser, jobs: Option<Jobs>) -> Self {
        let mut r = Self::empty();
        let tools: [Box<dyn Tool>; 4] = [
            Box::new(Read::new(user)),
            Box::new(Write::new(user)),
            Box::new(Edit::new(user)),
            Box::new(Bash::new(config, user, jobs)),
        ];
        for tool in tools {
            let def = tool.def();
            r.insert(Entry { def, tool });
        }
        r
    }

    /// Adds `tool`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the name is not `[a-z_]+`; [`Error::Conflict`]
    /// when a tool already has the name.
    pub fn add(&mut self, tool: Box<dyn Tool>) -> Result<()> {
        let def = tool.def();
        if def.name.is_empty() || !def.name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return Err(Error::Invalid {
                message: format!("tool name {:?} is not [a-z_]+", def.name),
                hint: Some("use lowercase letters and _ only".into()),
            });
        }
        if self.get(&def.name).is_some() {
            return Err(Error::Conflict {
                message: format!("tool {} is already in the registry", def.name),
                hint: Some(format!("give the tool a name not in: {}", self.names().join(", "))),
            });
        }
        self.insert(Entry { def, tool });
        Ok(())
    }

    fn insert(&mut self, entry: Entry) {
        let at = self.entries.partition_point(|e| e.def.name < entry.def.name);
        self.entries.insert(at, entry);
    }

    /// Every tool's definition, sorted by name.
    #[must_use]
    pub fn defs(&self) -> Vec<ToolDef> {
        self.entries.iter().map(|e| e.def.clone()).collect()
    }

    /// Every tool's name, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.def.name.as_str()).collect()
    }

    /// The tool called `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.entry(name).map(|e| e.tool.as_ref())
    }

    /// The policy of a call of `name` with `input` ([`Tool::policy`]). An
    /// unknown tool is `Rerun`: its permit fails, so no effect can run.
    #[must_use]
    pub fn policy(&self, name: &str, input: &Value) -> EffectPolicy {
        self.get(name).map_or(EffectPolicy::Rerun, |t| t.policy(input))
    }

    /// The definition of the tool called `name`.
    #[must_use]
    pub fn def(&self, name: &str) -> Option<&ToolDef> {
        self.entry(name).map(|e| &e.def)
    }

    fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries
            .binary_search_by(|e| e.def.name.as_str().cmp(name))
            .ok()
            .map(|i| &self.entries[i])
    }

    /// The canonical tools array: each tool as the provider's tool JSON
    /// (`name`, `description`, `input_schema`), sorted by name, no
    /// whitespace. It does not depend on `tools.enabled` (O17).
    #[must_use]
    pub fn array(&self) -> Vec<u8> {
        let tools: Vec<ApiTool<'_>> = self
            .entries
            .iter()
            .map(|e| ApiTool {
                name: &e.def.name,
                description: &e.def.description,
                input_schema: &e.def.input_schema,
            })
            .collect();
        serde_json::to_vec(&tools).unwrap_or_default()
    }

    /// The permit check (`core/tools.md`), called by step 3 of a step run.
    /// `kind` is what this log is (`core/children.md`): a child keeps the
    /// tools array, and `permit` refuses what its kind cannot use.
    /// `enabled` is `tools.enabled` of the definition at call time.
    /// `render_time` gives a time as the model sees it.
    ///
    /// # Errors
    ///
    /// The `Revoked` text, which names the tools the model can use.
    pub fn permit(
        &self,
        name: &str,
        fork: bool,
        kind: Kind,
        enabled: &Enabled,
        render_time: &dyn Fn(Timestamp) -> String,
    ) -> std::result::Result<(), String> {
        permit::permit(&self.names(), name, fork, kind, enabled, render_time)
    }

    /// The JSON Schema check, after `permit`, before the effect.
    ///
    /// # Errors
    ///
    /// The text of the `Error` outcome: the field and the expected type.
    pub fn validate(&self, name: &str, input: &Value) -> std::result::Result<(), String> {
        match self.def(name) {
            Some(def) => schema::check(&def.input_schema, input),
            None => Err(format!("tool {name} does not exist. Tools: {}.", self.names().join(", "))),
        }
    }

    /// Permit, then validate, then the effect: steps 3 and 4 of a step run
    /// (`core/step.md`). A call that fails `permit` or `validate` runs no
    /// effect.
    ///
    /// # Errors
    ///
    /// [`Refusal::Revoked`] with the permit text; [`Refusal::Error`] with the
    /// validation text or the tool's own error.
    #[expect(
        clippy::too_many_arguments,
        reason = "permit's inputs (fork, kind, enabled, render_time), then the call's"
    )]
    pub fn call(
        &self,
        name: &str,
        input: &Value,
        fork: bool,
        kind: Kind,
        enabled: &Enabled,
        render_time: &dyn Fn(Timestamp) -> String,
        ctx: &StepCtx<'_>,
    ) -> std::result::Result<Output, Refusal> {
        self.permit(name, fork, kind, enabled, render_time).map_err(Refusal::Revoked)?;
        self.validate(name, input).map_err(Refusal::Error)?;
        match self.get(name) {
            Some(tool) => tool.run(input, ctx).map_err(|e| Refusal::Error(e.0)),
            None => Err(Refusal::Revoked(format!("tool {name} does not exist"))),
        }
    }

    /// Checks a definition's `tools.enabled` against this binary.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] naming the unknown tools and listing the tools of
    /// this binary (`agentd/startup.md`).
    pub fn check_enabled<S: AsRef<str>>(&self, enabled: &[S]) -> Result<()> {
        let unknown: Vec<&str> =
            enabled.iter().map(AsRef::as_ref).filter(|n| self.get(n).is_none()).collect();
        if unknown.is_empty() {
            return Ok(());
        }
        Err(Error::Invalid {
            message: format!("tools.enabled names unknown tools: {}", unknown.join(", ")),
            hint: Some(format!("use tools of this binary: {}", self.names().join(", "))),
        })
    }
}
