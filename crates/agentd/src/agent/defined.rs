//! [`Defined`]: everything that comes from the definition in effect, built
//! again at each `LoadDefinition` (`core/hooks.md` invariant 7: a change
//! takes effect at the next step).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use daffy_core::Clock;
use daffy_core::Timestamp;
use daffy_core::background::Jobs;
use daffy_core::channels::{self, Router};
use daffy_core::compaction;
use daffy_core::context::{ContextFn, Render};
use daffy_core::definition;
use daffy_core::hooks::{Hooks, Sink};
use daffy_core::inbox::{self, Book, TimerBook};
use daffy_core::log::payloads::Prefix;
use daffy_core::log::{EventKind, Result as LogResult, Store};
use daffy_core::provider::{ApiKey, KEY_VAR, OpenRouter, Provider, takes_key};
use daffy_core::state::{self, Recall, StoreRecall};
use daffy_core::timefmt::Zone;
use daffy_core::tools::{Enabled, Registry, ToolUser};

use super::{Current, lock};
use crate::children::{self, Subsessions};
use crate::codemode::{self, Launch, Reach};
use crate::definition::Loaded;
use crate::machine_auth::MachineSigner;
use crate::plugin::Sandbox;

/// Where model calls go.
#[derive(Clone)]
pub enum Model {
    /// `OpenRouter` with the key read at start (step 0), `None` if it was not set.
    OpenRouter(Option<ApiKey>),
    /// A given provider: `Faux` or `Replay` in tests.
    Fixed(Arc<dyn Provider>),
}

impl Model {
    /// The provider for `def.provider`. `OpenRouter`'s own URL takes the
    /// key of step 0; any other URL is fleetd's proxy, which gets no key
    /// (`core/provider.md`, "Key") and hears `agent`, the log's agent
    /// (`x-daffy-agent`). Through fleetd, `signer` signs every request when
    /// `--machine-key` is set (`fleetd/self-hosted.md`, "Agent/Pass auth on
    /// `:8081`").
    ///
    /// # Errors
    ///
    /// No key for `OpenRouter`, or a provider config that `OpenRouter` refuses.
    pub fn provider(
        &self,
        def: &definition::Definition,
        agent: &str,
        signer: Option<&MachineSigner>,
    ) -> Result<Arc<dyn Provider>, String> {
        let key = match self {
            Self::Fixed(p) => return Ok(p.clone()),
            Self::OpenRouter(_) if !takes_key(&def.provider.base_url) => None,
            Self::OpenRouter(None) => {
                return Err(format!(
                    "{KEY_VAR} was not set when agentd started. Export it, then start agentd again"
                ));
            }
            Self::OpenRouter(key) => key.clone(),
        };
        let mut client =
            OpenRouter::new(def.provider.clone(), key).map_err(|e| format!("provider: {e}"))?;
        if let Some(signer) = signer.filter(|_| !takes_key(&def.provider.base_url)) {
            client = client.with_signer(Arc::new(signer.clone()));
        }
        Ok(Arc::new(client.for_agent(agent)) as Arc<dyn Provider>)
    }
}

/// The definition in effect and what is built from it.
pub struct Defined {
    pub loaded: Loaded,
    pub hooks: Hooks,
    pub registry: Registry,
    /// `tools.enabled` with the time each tool was disabled.
    pub enabled: Enabled,
    pub zone: Zone,
    pub provider: Arc<dyn Provider>,
    /// The prefix of this definition and binary (`core/context.md`, "Prefix
    /// source"), for the next `compaction_completed`.
    pub prefix: Prefix,
    /// Its context function (`context.js`), which renders the prefix's
    /// system blocks at that compaction.
    pub context: Option<ContextFn>,
}

/// Who runs tool effects (`--tool-user`), and the units they start:
/// `bash`'s background jobs (`Env::jobs`) and the subsessions. `None`: a
/// host with no units.
#[derive(Clone)]
pub struct Effects {
    pub tool_user: ToolUser,
    pub jobs: Option<Jobs>,
    pub subsessions: Option<Subsessions>,
}

impl Effects {
    /// Effects as `tool_user` that start no unit: `agentd init`'s tools
    /// array.
    #[must_use]
    pub fn none(tool_user: ToolUser) -> Self {
        Self { tool_user, jobs: None, subsessions: None }
    }
}

/// What [`Defined::new`] builds on.
pub struct Parts<'a> {
    pub store: &'a Arc<Mutex<Store>>,
    pub router: &'a Arc<Router>,
    pub clock: &'a Arc<dyn Clock>,
    pub home: &'a PathBuf,
    pub stderr: &'a Sink,
    pub model: &'a Model,
    pub effects: &'a Effects,
    /// What `codemode` and `search_tools` reach.
    pub codemode: &'a Reach,
    /// Signs fleetd model proxy calls when `--machine-key` is set.
    pub signer: Option<&'a MachineSigner>,
    /// `--fleetd`: model calls go through fleetd's proxy (`<fleetd>/v1`).
    pub fleetd: Option<&'a str>,
}

/// Sends model calls through fleetd's proxy: `provider.base_url` becomes
/// `<fleetd>/v1`, as `agentd proc-call` does (`fleetd/self-hosted.md`).
fn route_through_fleetd(def: &mut definition::Definition, fleetd: Option<&str>) {
    if let Some(url) = fleetd {
        def.provider.base_url = format!("{}/v1", url.trim_end_matches('/'));
    }
}

impl Defined {
    /// Builds the hooks, the tools and the provider of `loaded`. `enabled`
    /// comes from the `definition_loaded` history in the log. With
    /// `--fleetd`, model calls go to `<fleetd>/v1`, whatever
    /// `provider.base_url` the definition has (`fleetd/self-hosted.md`).
    ///
    /// # Errors
    ///
    /// An unknown time zone, a provider that cannot be built, a log whose
    /// `agent` row cannot be read.
    pub fn new(mut loaded: Loaded, p: &Parts<'_>, enabled: Enabled) -> Result<Self, String> {
        route_through_fleetd(&mut loaded.def, p.fleetd);
        let def = &loaded.def;
        let zone = Zone::named(&def.timezone).map_err(|e| e.to_string())?;
        let hooks = hooks(def, p.home, p.clock, p.stderr, &p.codemode.launch);
        let registry = registry(&loaded, p.store, p.router, &zone, p.clock, p.effects, p.codemode)?;
        let agent = lock(p.store).agent().map_err(|e| e.to_string())?.name;
        let provider = p.model.provider(def, &agent, p.signer)?;
        let prefix = compaction::prefix(def, &loaded.version, &registry);
        let context = context_fn(def, &p.codemode.launch);
        Ok(Self { loaded, hooks, registry, enabled, zone, provider, prefix, context })
    }

    /// The prefix and its context function, as a compaction takes them.
    #[must_use]
    pub fn render(&self) -> Render {
        Render { prefix: self.prefix.clone(), function: self.context.clone() }
    }

    /// The fields that tasks outside the loop read.
    #[must_use]
    pub(crate) fn current(&self) -> Current {
        Current {
            def: self.loaded.def.clone(),
            hooks: self.hooks.clone(),
            zone: self.zone.clone(),
            prefix: Some(self.render()),
        }
    }
}

/// The context function of `def`, run in the plug-in child that `launch`
/// starts.
#[must_use]
pub fn context_fn(def: &definition::Definition, launch: &Launch) -> Option<ContextFn> {
    ContextFn::of(def, Arc::new(Sandbox::new(launch.clone())))
}

/// The hooks of `def`, run with `home` as `HOME`; its JS hooks run in
/// the child that `launch` starts (`crate::plugin`).
#[must_use]
pub fn hooks(
    def: &definition::Definition,
    home: &Path,
    clock: &Arc<dyn Clock>,
    stderr: &Sink,
    launch: &codemode::Launch,
) -> Hooks {
    let workdir = def.tools.workdir.clone();
    let sandbox = Arc::new(crate::plugin::Sandbox::new(launch.clone()));
    Hooks::new(&def.hooks, &def.name, workdir, home.to_owned(), clock.clone(), stderr.clone())
        .with_plugins(sandbox, def.plugins.memory_max.bytes())
}

/// The tools of this binary for `loaded`: the built-ins (their effects
/// run as `effects.tool_user`; `bash` starts background jobs through
/// `effects.jobs`), the timer tools over the writer, `send` over `router`,
/// `search` over the store, `codemode` and `search_tools` over `reach`,
/// and the child tools over `effects.subsessions` (a subagent's log is
/// made with `clock`).
///
/// # Errors
///
/// Two tools with one name: a bug in this binary.
pub fn registry(
    loaded: &Loaded,
    store: &Arc<Mutex<Store>>,
    router: &Arc<Router>,
    zone: &Zone,
    clock: &Arc<dyn Clock>,
    effects: &Effects,
    reach: &Reach,
) -> Result<Registry, String> {
    let def = &loaded.def;
    let mut registry = Registry::builtin(&def.tools, effects.tool_user, effects.jobs.clone());
    let book: Arc<dyn TimerBook> = Arc::new(Book::new(store.clone(), zone.clone()));
    inbox::add_tools(&mut registry, &book).map_err(|e| e.to_string())?;
    channels::add_tool(&mut registry, router).map_err(|e| e.to_string())?;
    let recall: Arc<dyn Recall> = Arc::new(StoreRecall(store.clone()));
    state::add_tool(&mut registry, recall, zone.clone(), def.limits.search_results)
        .map_err(|e| e.to_string())?;
    codemode::add_tools(&mut registry, def, store, reach).map_err(|e| e.to_string())?;
    let kit = children::tools::Kit {
        subs: effects.subsessions.clone(),
        store: store.clone(),
        def: def.clone(),
        text: loaded.text.clone(),
        zone: zone.clone(),
        clock: clock.clone(),
        context: context_fn(def, &reach.launch),
    };
    children::tools::add_tools(&mut registry, &kit).map_err(|e| e.to_string())?;
    Ok(registry)
}

/// `Enabled::from_history` over every `definition_loaded` in the log.
///
/// # Errors
///
/// Log failures.
pub fn enabled(store: &Store) -> LogResult<Enabled> {
    let mut loads: Vec<(Timestamp, Vec<String>)> = Vec::new();
    for seq in loaded_seqs(store)? {
        for e in store.read(seq..=seq)? {
            if let EventKind::DefinitionLoaded(d) = e.kind
                && let Ok(def) = definition::parse(&d.text)
            {
                loads.push((e.ts, def.tools.enabled));
            }
        }
    }
    Ok(Enabled::from_history(&loads))
}

/// The seqs of every `definition_loaded`, oldest first.
fn loaded_seqs(store: &Store) -> LogResult<Vec<daffy_core::Seq>> {
    let mut stmt = store
        .db()
        .prepare_cached("SELECT seq FROM events WHERE kind = 'definition_loaded' ORDER BY seq")?;
    let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(daffy_core::Seq(u64::try_from(r?).unwrap_or(0)));
    }
    Ok(out)
}

/// The text of the last `definition_loaded`: the last valid definition.
///
/// # Errors
///
/// Log failures.
pub fn last_loaded(store: &Store) -> LogResult<Option<(String, String)>> {
    let Some(seq) = loaded_seqs(store)?.pop() else { return Ok(None) };
    Ok(store.read(seq..=seq)?.into_iter().find_map(|e| match e.kind {
        EventKind::DefinitionLoaded(d) => Some((d.version, d.text)),
        _ => None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(base_url: &str) -> definition::Definition {
        let text = format!(
            "name = \"pm\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\nprovider.base_url = \"{base_url}\"\n"
        );
        definition::parse(&text).unwrap()
    }

    #[test]
    fn only_openrouter_needs_the_key_and_fleetd_gets_none() {
        let none = Model::OpenRouter(None);
        let err = none.provider(&def("https://openrouter.ai/api/v1"), "pm", None).err().unwrap();
        assert!(err.contains(KEY_VAR), "{err}");
        assert!(none.provider(&def("https://fleetd.int.exe.xyz/v1"), "pm", None).is_ok());
        let key = Model::OpenRouter(Some(ApiKey::new("sk".into())));
        assert!(key.provider(&def("https://openrouter.ai/api/v1"), "pm", None).is_ok());
    }

    /// A definition that leaves `provider.base_url` out: `OpenRouter`'s URL.
    fn default_url() -> definition::Definition {
        let text = "name = \"pm\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
        definition::parse(text).unwrap()
    }

    #[test]
    fn fleetd_routes_model_calls_through_its_proxy_with_no_key() {
        let none = Model::OpenRouter(None);
        for url in ["http://127.0.0.1:8081", "http://127.0.0.1:8081/"] {
            let mut routed = default_url();
            assert_eq!(routed.provider.base_url, "https://openrouter.ai/api/v1");
            route_through_fleetd(&mut routed, Some(url));
            assert_eq!(routed.provider.base_url, "http://127.0.0.1:8081/v1");
            assert!(none.provider(&routed, "pm", None).is_ok());
        }
        let mut kept = default_url();
        route_through_fleetd(&mut kept, None);
        assert_eq!(kept.provider.base_url, "https://openrouter.ai/api/v1");
        let err = none.provider(&kept, "pm", None).err().unwrap();
        assert!(err.contains(KEY_VAR), "{err}");
    }
}
