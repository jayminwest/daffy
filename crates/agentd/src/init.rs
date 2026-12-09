//! `agentd init` (`agentd/startup.md`, "Command line"): the only way to make
//! an agent. A DB that exists is never touched; a failed init leaves no DB.
//! The DB is built beside its path and renamed into place once whole, so a
//! kill at any point leaves no `agent.db` or a whole one, never a DB that a
//! rerun (a subagent's spawn) or startup would take for a made agent.
//! A subsession's log is made the same way ([`whole`]).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use daffy_core::channels::Router;
use daffy_core::compaction::{self, Direct};
use daffy_core::context::Render;
use daffy_core::log::payloads::{DefinitionLoaded, InboxItem, WakeDecided, WakeVerdict};
use daffy_core::log::{EventKind, Lock, LogError, NewEvent, Store, Tx};
use daffy_core::timefmt::Zone;
use daffy_core::tools::ToolUser;
use daffy_core::{Clock, state};

use crate::agent::{defined, lock};
use crate::codemode::{Launch, Reach};
use crate::definition::{self, Env, Loaded, Source};
use crate::exit::{self, Exit};
use crate::files::{self, Tracker};
use crate::startup::{DB, LOCK, add_projections};

/// Makes the agent of `<data>/definition.toml` in `data`. Returns the text
/// to print.
///
/// # Errors
///
/// Exit 4 if `agent.db` exists or the lock is held, 5 if the definition is
/// not valid, 1 for any other failure (and no DB is left).
pub fn init(data: &Path, clock: &Arc<dyn Clock>, env: &Env) -> Result<String, Exit> {
    let db = data.join(DB);
    if db.exists() {
        return Err(Exit::new(
            exit::CONFLICT,
            "init (agent.db)",
            format!("{} exists", db.display()),
            format!(
                "start the existing agent with `agentd --data {}`, or use another data directory",
                data.display()
            ),
        ));
    }
    let loaded = match definition::read(data, None, env) {
        Source::Valid(l) => *l,
        Source::Invalid { errors, .. } => {
            return Err(Exit::new(
                exit::INVALID,
                "init (definition)",
                format!(
                    "{} is not valid:\n{}",
                    data.join(definition::FILE).display(),
                    definition::render(&errors)
                ),
                "fix each field above, then run `agentd init` again",
            ));
        }
    };
    let _lock = Lock::acquire(&data.join(LOCK)).map_err(|e| Exit::log("init (lock)", &e, data))?;
    let made = build(&db, &loaded, clock, env.tool_user, None)?;
    Ok(format!(
        "made agent {} in {}\nstart it: agentd --data {}\n",
        made,
        data.display(),
        data.display()
    ))
}

/// A subagent's log (`core/children.md`, "Subagent"): `init`'s steps 3
/// and 4 in `data` under its lock, with `parent` in the `agent` row. A log
/// that is there (a rerun of the spawn) is whole, and kept; a failed one,
/// or the part a kill left, is removed. `first` is its first item, which
/// wakes it at its first start: the spawn's prompt.
///
/// # Errors
///
/// The failure's text.
pub(crate) fn child(
    data: &Path,
    loaded: &Loaded,
    clock: &Arc<dyn Clock>,
    tool_user: ToolUser,
    parent: &str,
    first: &InboxItem,
) -> Result<(), String> {
    let db = data.join(DB);
    let _lock = Lock::acquire(&data.join(LOCK)).map_err(|e| e.to_string())?;
    if db.exists() {
        return Ok(());
    }
    build(&db, loaded, clock, tool_user, Some((parent, first))).map_err(|e| e.error)?;
    Ok(())
}

/// Where [`whole`] makes the DB at `db` before it renames it into place.
fn part(db: &Path) -> PathBuf {
    let mut name = db.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    db.with_file_name(name)
}

/// Makes a DB at `db` in whole: `make` builds it at [`part`] (first
/// removing what a kill left there), then the part as one file (out of WAL
/// mode, so no `-wal` holds a commit) is renamed to `db`, and its directory
/// is synced. A kill at any point leaves no DB at `db` or a whole one; a
/// failure removes the part. `fail`: the exit of a failed rename. `make`
/// must close every connection to the part before it returns.
///
/// # Errors
///
/// The error of `make`, or `fail`'s.
pub(crate) fn whole<T>(
    db: &Path,
    fail: impl FnOnce(String) -> Exit,
    make: impl FnOnce(&Path) -> Result<T, Exit>,
) -> Result<T, Exit> {
    let part = part(db);
    remove(&part);
    let out = make(&part).inspect_err(|_| remove(&part))?;
    settle(&part, db)
        .inspect_err(|_| remove(&part))
        .map_err(|e| fail(format!("cannot move {} into place: {e}", part.display())))?;
    Ok(out)
}

/// [`make`] in [`whole`].
fn build(
    db: &Path,
    loaded: &Loaded,
    clock: &Arc<dyn Clock>,
    tool_user: ToolUser,
    parent: Option<(&str, &InboxItem)>,
) -> Result<String, Exit> {
    let fail = |e| Exit::new(exit::ERROR, "init", e, "fix the cause, then run `agentd init` again");
    whole(db, fail, |part| make(part, loaded, clock, tool_user, parent))
}

/// Checkpoints the closed DB at `part` into its one file, renames it to
/// `db` and syncs the directory. The next open sets WAL mode again
/// (`schema::configure`).
fn settle(part: &Path, db: &Path) -> Result<(), String> {
    let conn = rusqlite::Connection::open(part).map_err(|e| e.to_string())?;
    let mode: String = conn
        .pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(format!("journal_mode is {mode}, not delete: another connection is open"));
    }
    conn.close().map_err(|(_, e)| e.to_string())?;
    fs::rename(part, db).map_err(|e| e.to_string())?;
    let dir = db.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| e.to_string())
}

/// Removes the DB at `db` and its WAL files.
fn remove(db: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", db.display()));
    }
}

/// Steps 3 and 4: the DB with the `agent` row (epoch 1; `parent`, for a
/// subagent), then `definition_loaded`, `state::init()` (as the tool user,
/// who owns `state.md`), the `Init` compaction and, for a subagent, its
/// first item.
fn make(
    db: &Path,
    loaded: &Loaded,
    clock: &Arc<dyn Clock>,
    tool_user: ToolUser,
    parent: Option<(&str, &InboxItem)>,
) -> Result<String, Exit> {
    let def = &loaded.def;
    let fail = |e: &dyn std::fmt::Display| {
        Exit::new(exit::ERROR, "init", e.to_string(), "fix the cause, then run `agentd init` again")
    };
    let log = |e: LogError| fail(&e);
    let mut store = match parent {
        Some((p, _)) => Store::create_child(db, &def.name, p, clock.clone()),
        None => Store::create(db, &def.name, clock.clone()),
    }
    .map_err(log)?;
    let config = files::Config::new(def, &def.state.path, tool_user).map_err(|e| fail(&e))?;
    let tracker = Tracker::open(config, db, clock.clone()).map_err(log)?;
    add_projections(&mut store, &tracker);
    let event = DefinitionLoaded { version: loaded.version.clone(), text: loaded.text.clone() };
    store.append(NewEvent::new(EventKind::DefinitionLoaded(event))).map_err(log)?;
    store.transaction(|tx| state::init(tx, &def.state.path, tool_user)).map_err(log)?;
    let store = Arc::new(Mutex::new(store));
    let zone = Zone::named(&def.timezone).map_err(|e| fail(&e))?;
    let router = Arc::new(Router::new(store.clone(), def).map_err(|e| fail(&e))?);
    // The tools array only: no tool runs here.
    let reach = Reach { gateway: None, launch: Launch::Thread };
    let effects = defined::Effects::none(ToolUser::Agentd);
    let registry = defined::registry(loaded, &store, &router, &zone, clock, &effects, &reach)
        .map_err(|e| fail(&e))?;
    let prefix = compaction::prefix(def, &loaded.version, &registry, None);
    // The context function runs as the tool user, as it does in the loop.
    let function = defined::context_fn(def, &Launch::of(tool_user));
    let render = Render { prefix, function };
    compaction::run_direct(&mut lock(&store), Direct::Init, render, &mut crate::stderr::Stderr)
        .map_err(log)?;
    if let Some((_, item)) = parent {
        lock(&store).transaction(|tx| first(tx, item)).map_err(log)?;
    }
    Ok(def.name.clone())
}

/// A subagent's first item, the prompt of its spawn, as `Inbox::receive`
/// commits an item that wakes the agent: the item, then `wake_decided`.
fn first(tx: &mut Tx<'_>, item: &InboxItem) -> Result<(), LogError> {
    let source = item.source.clone();
    let seq = tx.append(NewEvent::new(EventKind::InboxReceived(item.clone())).source(source))?;
    let reason = "wake_policy".to_owned();
    let decided = WakeDecided { item: seq, verdict: WakeVerdict::Wake, reason };
    tx.append(NewEvent::new(EventKind::WakeDecided(decided))).map(drop)
}
