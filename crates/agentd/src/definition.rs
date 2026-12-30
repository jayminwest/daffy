//! The definition source (`agentd/startup.md`, "Definition source" and
//! "Validation"): `<data>/definition.toml`, the checks that need this binary
//! or the disk, and the paths agentd resolves (`~`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use daffy_core::background::{Jobs, Units};
use daffy_core::definition::{self, Definition};
use daffy_core::hooks::{Trust, check_paths};
use daffy_core::tools::ToolUser;

use crate::codemode::Launch;

/// The file name in the data directory.
pub const FILE: &str = "definition.toml";

/// The tools of this binary: the core's built-ins, `send`, the timer tools,
/// `search`, `codemode`, `search_tools` and the child tools. A test checks it against the
/// registry agentd builds.
pub const TOOLS: [&str; 15] = [
    "bash",
    "cancel_timer",
    "codemode",
    "edit",
    "end_child",
    "list_children",
    "list_timers",
    "read",
    "search",
    "search_tools",
    "send",
    "set_timer",
    "spawn_subagent",
    "spawn_subsession",
    "write",
];

/// The channel adapters of this binary that a definition enables: a
/// subagent's `parent` too (`core/children.md`, "Parent link").
pub const CHANNELS: [&str; 5] = ["cli", "dashboard", "parent", "slack", "web"];

/// A valid definition, with `~` resolved in its paths.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The file text, as logged in `definition_loaded`.
    pub text: String,
    /// `definition::version(text)`.
    pub version: String,
    pub def: Definition,
}

/// What a read of the definition source gave.
#[derive(Debug, Clone)]
pub enum Source {
    Valid(Box<Loaded>),
    /// Not valid, or missing: the version of the text (or `missing`) and
    /// every problem, one line each.
    Invalid {
        version: String,
        errors: Vec<String>,
    },
}

impl Source {
    /// The version of the text in the file.
    #[must_use]
    pub fn version(&self) -> &str {
        match self {
            Self::Valid(l) => &l.version,
            Self::Invalid { version, .. } => version,
        }
    }
}

/// Where agentd resolves `~`, checks hook owners and runs tools.
#[derive(Debug, Clone)]
pub struct Env {
    /// The home of the tool user: the `~` of a definition's paths
    /// (`core/tools.md`, "Paths"). On a VM that is `agent`'s home, not
    /// agentd's `HOME` (`/var/lib/daffy`), which the tool user cannot read
    /// (`agentd/vm.md`).
    pub home: PathBuf,
    /// uids that may own a hook file. M0-M2: root and the operator, who is
    /// the agent's uid (`README.md`, "Security").
    pub hook_owners: Vec<u32>,
    /// `--tool-user` (`agentd/vm.md`): who runs tool effects.
    pub tool_user: ToolUser,
    /// The manager of background jobs: systemd on Linux; `None` refuses
    /// background runs (macOS, M0-M2), and agentd then watches no job.
    pub units: Option<Arc<dyn Units>>,
    /// How `codemode` starts its child.
    pub codemode: Launch,
}

impl Env {
    /// The tool user's home, the M0-M2 hook owners, `tool_user`, and
    /// systemd on Linux.
    #[must_use]
    pub fn of_process(tool_user: ToolUser) -> Self {
        let home = tool_user.home();
        let units: Option<Arc<dyn Units>> =
            if cfg!(target_os = "linux") { Some(Arc::new(crate::systemd::Systemd)) } else { None };
        let hook_owners = vec![0, nix::unistd::getuid().as_raw()];
        Self { home, hook_owners, tool_user, units, codemode: Launch::of(tool_user) }
    }

    /// The background jobs of the agent at `data`, if this host has units.
    #[must_use]
    pub fn jobs(&self, data: &Path) -> Option<Jobs> {
        let output = match self.tool_user {
            ToolUser::Agentd => None,
            ToolUser::Uid { .. } => Some(Path::new(crate::JOB_OUTPUT)),
        };
        self.units.clone().map(|u| Jobs::new(u, data, output, self.tool_user))
    }

    /// `path` with a leading `~` replaced by the tool user's home
    /// (`core/tools.md`, "Paths").
    #[must_use]
    pub fn expand(&self, path: &Path) -> PathBuf {
        daffy_core::files::expand(path, &self.home)
    }
}

/// Reads and validates `<data>/definition.toml` against the `agent` row's
/// `name` (`None` in `agentd init`, before the row exists).
#[must_use]
pub fn read(data: &Path, agent: Option<&str>, env: &Env) -> Source {
    let path = data.join(FILE);
    match fs::read_to_string(&path) {
        Ok(text) => validate(&text, agent, env),
        Err(e) => Source::Invalid {
            version: "missing".into(),
            errors: vec![format!("cannot read {}: {e}", path.display())],
        },
    }
}

/// `text` parsed, with `~` resolved and a relative `state.path` under
/// `tools.workdir`; no check that needs the binary or the disk. For the last
/// logged definition, which passed every check when it was loaded.
///
/// # Errors
///
/// Every field problem, one line each.
pub fn resolve(text: &str, env: &Env) -> Result<Loaded, Vec<String>> {
    let mut def = definition::parse(text)
        .map_err(|errors| errors.iter().map(ToString::to_string).collect::<Vec<_>>())?;
    def.tools.workdir = env.expand(&def.tools.workdir);
    let state = env.expand(&def.state.path);
    def.state.path = if state.is_relative() { def.tools.workdir.join(state) } else { state };
    Ok(Loaded { text: text.to_owned(), version: definition::version(text), def })
}

/// The checks of "Validation": every field (`definition::parse`), `name`
/// against the `agent` row, tools and channels of this binary, hook paths,
/// a `context.js` that compiles (`plugin::check`),
/// and a `tools.workdir` and a `state.path` directory that the tool user can
/// write (`agentd/vm.md`, "Config").
#[must_use]
pub fn validate(text: &str, agent: Option<&str>, env: &Env) -> Source {
    let loaded = match resolve(text, env) {
        Ok(l) => l,
        Err(errors) => return Source::Invalid { version: definition::version(text), errors },
    };
    let def = &loaded.def;
    let mut errors = Vec::new();
    if let Some(name) = agent
        && def.name != name
    {
        errors.push(format!(
            "name = {:?}: must equal the name in agent.db. Valid: {name:?}.",
            def.name
        ));
    }
    unknown(&mut errors, "tools.enabled", &def.tools.enabled, &TOOLS);
    unknown(&mut errors, "channels.enabled", &def.channels.enabled, &CHANNELS);
    let trust = Trust { owners: env.hook_owners.clone(), workdir: def.tools.workdir.clone() };
    errors.extend(check_paths(&def.hooks, &trust).iter().map(ToString::to_string));
    errors.extend(crate::plugin::check_definition(def));
    if let Err(e) = env.tool_user.check_writable(&def.tools.workdir) {
        errors.push(format!(
            "tools.workdir = {:?}: {e}. Give a directory that the tool user owns.",
            def.tools.workdir.display().to_string()
        ));
    }
    // `state::init` makes the file and `state::restore` renames a temporary
    // file next to it, both as the tool user. A state file in the workdir has
    // its error above.
    if let Some(dir) = def.state.path.parent()
        && dir != def.tools.workdir
        && let Err(e) = env.tool_user.check_writable(dir)
    {
        errors.push(format!(
            "state.path = {:?}: its directory {:?}: {e}. Give a path in a directory that the \
             tool user owns, such as tools.workdir.",
            def.state.path.display().to_string(),
            dir.display().to_string()
        ));
    }
    if errors.is_empty() {
        Source::Valid(Box::new(loaded))
    } else {
        Source::Invalid { version: loaded.version, errors }
    }
}

fn unknown(errors: &mut Vec<String>, field: &str, given: &[String], known: &[&str]) {
    for name in given.iter().filter(|n| !known.contains(&n.as_str())) {
        errors.push(format!(
            "{field}: {name:?} does not exist in this agentd. Valid: {}.",
            known.join(", ")
        ));
    }
}

/// `definition::render`-style text: one problem per line.
#[must_use]
pub fn render(errors: &[String]) -> String {
    errors.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        Env {
            home: PathBuf::from("/home/me"),
            hook_owners: vec![0],
            tool_user: ToolUser::Agentd,
            units: None,
            codemode: Launch::Thread,
        }
    }

    const BASE: &str = "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

    fn errors(text: &str, agent: Option<&str>) -> Vec<String> {
        match validate(text, agent, &env()) {
            Source::Valid(_) => Vec::new(),
            Source::Invalid { errors, .. } => errors,
        }
    }

    #[test]
    fn a_name_that_differs_from_the_agent_row_is_not_valid() {
        let text = BASE.replace("\"a\"", "\"b\"");
        let errs = errors(&text, Some("a"));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("\"b\"") && errs[0].contains("Valid: \"a\""), "{errs:?}");
        assert_eq!(errors(&text, None), Vec::<String>::new());
    }

    #[test]
    fn an_unknown_field_names_the_field_and_the_valid_names() {
        let errs = errors(&format!("{BASE}[tools]\nenabeld = [\"read\"]\n"), None);
        assert!(errs.iter().any(|e| e.contains("tools.enabeld") && e.contains("tools.enabled")));
    }

    #[test]
    fn tools_and_channels_must_exist_in_this_binary() {
        let text = format!(
            "{BASE}tools.enabled = [\"read\", \"fly\"]\nchannels.enabled = [\"agent\"]\n\
             operator.slack = \"U0123\"\n"
        );
        let errs = errors(&text, Some("a"));
        assert!(errs.iter().any(|e| e.contains("\"fly\"") && e.contains("bash, cancel_timer")));
        let bad_ch = |e: &String| {
            e.contains("\"agent\"") && e.contains("Valid: cli, dashboard, parent, slack, web")
        };
        assert!(errs.iter().any(bad_ch));
    }

    #[test]
    fn paths_resolve_home_and_state_follows_the_workdir() {
        let Source::Valid(l) = validate(&format!("{BASE}state.path = \"s.md\"\n"), None, &env())
        else {
            panic!("not valid")
        };
        assert_eq!(l.def.tools.workdir, PathBuf::from("/home/me"));
        assert_eq!(l.def.state.path, PathBuf::from("/home/me/s.md"));
        let Source::Valid(l) = validate(BASE, None, &env()) else { panic!("not valid") };
        assert_eq!(l.def.state.path, PathBuf::from("/home/me/state.md"));
        assert_eq!(l.version, definition::version(BASE));
    }

    #[test]
    fn a_tilde_is_the_tool_users_home_not_agentds() {
        // On a VM agentd's HOME is `/var/lib/daffy`, which the tool user
        // cannot read: a definition's `~` is the tool user's home, the one
        // `daffy files` resolves `~` to (`core/tools.md`, "Paths").
        let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
        let tool_user = ToolUser::Uid {
            uid: uid.as_raw(),
            gid: gid.as_raw(),
            exec: Path::new("/nonexistent/daffy-tool-exec"),
            io: Path::new("/nonexistent/agentd"),
        };
        let env = Env::of_process(tool_user);
        assert_eq!(env.home, tool_user.home());
        assert_eq!(env.expand(Path::new("~/s.md")), tool_user.home().join("s.md"));
        // No tool user: the home of agentd itself, the user that runs the
        // effects then.
        let own = Env::of_process(ToolUser::Agentd);
        assert_eq!(own.home, ToolUser::Agentd.home());
    }

    #[test]
    fn a_workdir_that_the_tool_user_cannot_write_is_not_valid() {
        let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
        // A tool user whose helper does not exist: no workdir passes.
        let tool_user = ToolUser::Uid {
            uid: uid.as_raw(),
            gid: gid.as_raw(),
            exec: Path::new("/nonexistent/daffy-tool-exec"),
            io: Path::new("/nonexistent/agentd"),
        };
        let env = Env { tool_user, ..env() };
        let Source::Invalid { errors, .. } = validate(BASE, None, &env) else { panic!("valid") };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].starts_with("tools.workdir = \"/home/me/\": the tool user (uid "),
            "{errors:?}"
        );
        assert!(errors[0].ends_with("Give a directory that the tool user owns."), "{errors:?}");
    }

    #[test]
    fn a_state_path_directory_that_the_tool_user_cannot_write_is_not_valid() {
        let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
        // A tool user whose helper does not exist: no directory passes.
        let tool_user = ToolUser::Uid {
            uid: uid.as_raw(),
            gid: gid.as_raw(),
            exec: Path::new("/nonexistent/daffy-tool-exec"),
            io: Path::new("/nonexistent/agentd"),
        };
        let env = Env { tool_user, ..env() };
        // The default `~/state.md` with a workdir elsewhere: agentd's HOME,
        // which the tool user cannot write on a VM.
        let text = format!("{BASE}tools.workdir = \"/work\"\n");
        let Source::Invalid { errors, .. } = validate(&text, None, &env) else { panic!("valid") };
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors[1].starts_with(
                "state.path = \"/home/me/state.md\": its directory \"/home/me\": the tool user (uid "
            ),
            "{errors:?}"
        );
        assert!(errors[1].ends_with("such as tools.workdir."), "{errors:?}");
        // A state file in the workdir gets the workdir's error only.
        let text = format!("{text}state.path = \"s.md\"\n");
        let Source::Invalid { errors, .. } = validate(&text, None, &env) else { panic!("valid") };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].starts_with("tools.workdir = "), "{errors:?}");
    }

    #[test]
    fn a_context_js_that_does_not_compile_is_not_valid() {
        let text = format!("{BASE}state.path = \"s.md\"\n[context]\njs = \"return {{\"\n");
        let Source::Invalid { errors, .. } = validate(&text, None, &env()) else { panic!("valid") };
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].starts_with("context.js: the JS does not compile: SyntaxError"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_missing_file_is_not_valid_and_names_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let Source::Invalid { version, errors } = read(dir.path(), None, &env()) else {
            panic!("valid")
        };
        assert_eq!(version, "missing");
        assert!(errors[0].contains("definition.toml"), "{errors:?}");
    }
}
