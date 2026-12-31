//! `start()` (`agentd/startup.md`): from process start to the first
//! `loop::next()`. Every start runs the same steps in the same order; a
//! failed step returns its [`Exit`]. Steps 1-7 write nothing.

mod recover;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daffy_core::background::Watch;
use daffy_core::channels::{Channel, InboxHandle, Router};
use daffy_core::children::Kind;
use daffy_core::fleet::dashboard_channel;
use daffy_core::hooks::{HookPoint, Sink, Subject};
use daffy_core::inbox::{Inbox, text};
use daffy_core::log::payloads::{AgentdStarted, AlertRaised, DefinitionLoaded};
use daffy_core::log::{
    DiskCheck, EventKind, Lock, LogError, Measure, NewEvent, Outputs, Restored, Store,
};
use daffy_core::step::{Recovered, Sleep, StepsTable};
use daffy_core::timefmt::Zone;
use daffy_core::tools::Enabled;
use daffy_core::{Clock, Seq, Timestamp, definition as core_def};

use self::recover::{Recovery, down};
use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::agent::{
    Agent, Current, Defined, Effects, Model, Shared, Sub, defined, jobs, lock, sync,
};
use crate::channels::cli::{CliChannel, Config as CliConfig, Control};
use crate::channels::dashboard::{self, DashboardChannel};
use crate::channels::inbound::Inbound;
use crate::channels::link::LinkChannel;
use crate::channels::web::{self, WebChatChannel};
use crate::children::{self, Subsessions};
use crate::codemode::{self, Gateway, Reach};
use crate::definition::{self, Env, Loaded, Source};
use crate::exit::{self, Exit};
use crate::files::{self, Tracker};
use crate::machine_auth::MachineSigner;
use crate::machine_auth::cli::MachineArgs;
use crate::replication::{self, Link};
use crate::subsession::Prepared;

/// What a start needs from the process.
pub struct Options {
    pub data: PathBuf,
    /// Version and commit, for `agentd_started` and `status`.
    pub binary: String,
    /// The only uid the control socket answers (`--operator`).
    pub operator_uid: u32,
    pub clock: Arc<dyn Clock>,
    /// Step 0's key (M0-M2), or a test provider.
    pub model: Model,
    /// Waits: model backoff, idle, `loop.stop_grace`.
    pub sleep: Arc<dyn Sleep>,
    /// agentd's stderr, one line per call.
    pub stderr: Sink,
    pub env: Env,
    /// fleetd's base URL (`--fleetd`, on a VM): the replication task runs
    /// from step 8, the definition sync and command tasks from step 14.
    /// `None`: none of them (M0-M2, a laptop).
    pub fleetd: Option<String>,
    /// Ends the process when `loop.stop_grace` passes with a step running.
    pub exit: Box<dyn Fn() + Send + Sync>,
    /// How `check_disk` measures `<data>`: `DiskSpace::of`, or a fixed
    /// value in tests.
    pub disk: Measure,
    /// `agentd subsession`: the log that `subsession::create` made, and
    /// the definition it runs on in place of a file. `None`: an agent.
    pub subsession: Option<Prepared>,
    /// How often the background job and subsession watcher threads poll:
    /// [`POLL`](crate::agent::POLL). `None`: no threads; a test polls each watcher itself.
    pub watch_every: Option<Duration>,
    /// `--machine-key` and `--machine-name`: passed to subsessions and
    /// procedure calls this process starts.
    pub machine: MachineArgs,
    /// Signs fleetd `:8081` requests when `--machine-key` is set.
    pub signer: Option<MachineSigner>,
}

/// The log, in the data directory.
pub const DB: &str = "agent.db";
pub(crate) const LOCK: &str = "agentd.lock";
const STEP_10: &str = "step 10 (files)";

/// Registers the projections agentd adds to the built-in ones.
pub(crate) fn add_projections(store: &mut Store, tracker: &Tracker) {
    store.add_projection(Box::new(StepsTable));
    store.add_projection(tracker.projection());
}

/// A log failure of `check` as its exit.
fn log<'a>(check: &'static str, data: &'a Path) -> impl Fn(LogError) -> Exit + 'a {
    move |e| Exit::log(check, &e, data)
}

fn fail(check: &str, e: impl std::fmt::Display) -> Exit {
    Exit::new(
        exit::ERROR,
        check,
        e.to_string(),
        "read the error, fix its cause, start agentd again",
    )
}

/// Steps 1-7 and 6: the lock, the checked DB with its projections, and the
/// definition to use, with the validation errors of a file that is not valid.
struct Opened {
    lock: Lock,
    store: Store,
    tracker: Tracker,
    loaded: Loaded,
    /// The last logged definition (version, text).
    last: Option<(String, String)>,
    invalid: Option<Vec<String>>,
    /// The `ts` of the last event before this start (step 12).
    before: Option<Timestamp>,
    /// The restore this DB came from, on its first start.
    restored: Option<Restored>,
}

/// The agent DB at `data` as agentd opens it (steps 1-7): under its lock,
/// checked, with every projection agentd registers, and the definition in
/// effect. For a reader that must see the DB as agentd does while agentd is
/// down: the kill harness's checker.
pub struct Checked {
    pub lock: Lock,
    pub store: Store,
    pub def: core_def::Definition,
}

/// Opens `data` as [`Checked`].
///
/// # Errors
///
/// The [`Exit`] of the failed step; `locked` while an agentd runs.
pub fn open_checked(data: &Path, clock: &Arc<dyn Clock>, env: &Env) -> Result<Checked, Exit> {
    let o = open(data, clock, env, None)?;
    Ok(Checked { lock: o.lock, store: o.store, def: o.loaded.def })
}

/// `given`: a subsession's definition, used in place of the file.
fn open(
    data: &Path,
    clock: &Arc<dyn Clock>,
    env: &Env,
    given: Option<&Loaded>,
) -> Result<Opened, Exit> {
    if !data.is_dir() {
        return Err(log("step 2 (open)", data)(LogError::NotFound { path: data.join(DB) }));
    }
    let lock = Lock::acquire(&data.join(LOCK)).map_err(log("step 1 (lock)", data))?;
    let db = data.join(DB);
    let mut store = Store::open(&db, clock.clone()).map_err(log("step 2 (open)", data))?;
    store.check_integrity().map_err(log("step 3 (integrity)", data))?;
    store.check_versions().map_err(log("step 4 (versions)", data))?;
    store.migrate().map_err(log("step 5 (migrate)", data))?;
    let before = store.last().map_err(log("step 5 (migrate)", data))?.map(|e| e.ts);
    let restored = store.restored().map_err(log("step 5 (migrate)", data))?;
    // Step 7 comes before step 6: the files projection needs `state.path`.
    let step7 = "step 7 (definition)";
    let agent = store.agent().map_err(log(step7, data))?;
    let last = defined::last_loaded(&store).map_err(log(step7, data))?;
    let source = given.map_or_else(
        || definition::read(data, Some(&agent.name), env),
        |l| Source::Valid(Box::new(l.clone())),
    );
    let (loaded, invalid) = match source {
        Source::Valid(l) => (*l, None),
        Source::Invalid { errors, .. } => {
            let Some(l) = last.as_ref().and_then(|(_, t)| definition::resolve(t, env).ok()) else {
                return Err(Exit::new(
                    exit::INVALID,
                    step7,
                    format!(
                        "the definition is not valid and none is logged:\n{}",
                        errors.join("\n")
                    ),
                    "fix the definition",
                ));
            };
            (l, Some(errors))
        }
    };
    let config = files::Config::new(&loaded.def, &loaded.def.state.path, env.tool_user)
        .map_err(|e| fail(step7, e))?;
    let tracker = Tracker::open(config, &db, clock.clone()).map_err(log(STEP_10, data))?;
    add_projections(&mut store, &tracker);
    store.open_projections().map_err(log("step 6 (projections)", data))?;
    Ok(Opened { lock, store, tracker, loaded, last, invalid, before, restored })
}

/// Steps 1-17 (step 0, the key, is the caller's: before any thread).
/// Call it on a multi-thread runtime: step 9 hands its worker over.
///
/// # Errors
///
/// The [`Exit`] of the failed step.
#[expect(clippy::too_many_lines, reason = "16-step startup sequence in spec order")]
pub fn start(o: Options, runtime: &Handle) -> Result<Agent, Exit> {
    let given = o.subsession.as_ref().map(|p| &p.loaded);
    let Opened { lock: lock_file, store, tracker, loaded, last, invalid, before, restored } =
        open(&o.data, &o.clock, &o.env, given)?;
    let (data, def) = (o.data.clone(), &loaded.def);
    let zone = Zone::named(&def.timezone).map_err(|e| fail("step 7 (definition)", e))?;
    let hooks = defined::hooks(def, &o.env.home, &o.clock, &o.stderr, &o.env.codemode);
    let store = Arc::new(Mutex::new(store));
    let (acked, reach) = reach(&o, &store, runtime);
    let outputs = Outputs::new(&data);
    let effects = effects(&o, &data);
    let current = Current { def: def.clone(), hooks, zone, prefix: None };
    let shared = Arc::new(Shared::new(
        store.clone(),
        current,
        Inbox::new(outputs.clone()),
        o.sleep.clone(),
        o.clock.clone(),
        o.stderr.clone(),
        o.exit,
    ));
    let control: Arc<dyn Control> = shared.clone();
    let config = CliConfig::of(&data, o.binary.clone(), o.operator_uid);
    let cli = Arc::new(CliChannel::new(config, def, control, o.clock.clone(), runtime.clone()));
    let Channels { router, inbound, web } = channels(
        &store,
        (&data, def),
        &cli,
        &o.clock,
        o.fleetd.as_deref(),
        o.signer.as_ref(),
        runtime,
    )?;
    let parts = defined::Parts {
        store: &store,
        router: &router,
        clock: &o.clock,
        home: &o.env.home,
        stderr: &o.stderr,
        model: &o.model,
        effects: &effects,
        codemode: &reach,
        signer: o.signer.as_ref(),
        fleetd: o.fleetd.as_deref(),
    };
    let mut now = Defined::new(loaded, &parts, Enabled::default())
        .map_err(|e| fail("step 7 (definition)", e))?;
    // 8. Control socket: from here items arrive and wait (R14).
    let handle: Arc<dyn InboxHandle> = shared.clone();
    cli.start(handle.clone()).map_err(|e| fail("step 8 (control socket)", e))?;
    let io = (&o.clock, &o.stderr);
    let link = o.fleetd.as_deref().map(|url| Link::new(url).with_signer(o.signer.clone()));
    let sub = o.subsession.map(|p| Sub { ending: p.end, replicated: acked.subscribe() });
    replication::start(link, &data, &shared, io, &now.loaded.def.replication, (runtime, acked));
    // 9. Recover: every in-flight step completes by its stored policy, with
    // the last logged definition. The inbox stays closed (R14).
    now.enabled = defined::enabled(&lock(&store)).map_err(log("step 9 (recover)", &data))?;
    let logged = last
        .as_ref()
        .filter(|(v, _)| *v != now.loaded.version)
        .and_then(|(_, text)| definition::resolve(text, &o.env).ok())
        .and_then(|l| Defined::new(l, &parts, now.enabled.clone()).ok());
    let recovery = Recovery {
        store: &store,
        defined: logged.as_ref().unwrap_or(&now),
        tracker: &tracker,
        outputs: &outputs,
        clock: &o.clock,
        sleep: &o.sleep,
        stderr: &o.stderr,
        before,
    };
    let recovered = recovery.run(runtime).map_err(|e| fail("step 9 (recover)", e))?;
    drop(logged);
    // 10-11. Files, then background jobs.
    check_files(&store, &tracker, sub.is_some()).map_err(log(STEP_10, &data))?;
    background_jobs(&o.env, &data, &shared, &o.clock, o.watch_every);
    let subs = effects.subsessions.as_ref();
    children::watch::start(subs, &shared, &o.clock, (runtime, o.watch_every));
    // 12-13. Down time, then `agentd_started` in one transaction.
    let at = o.clock.now();
    let started =
        Started { binary: &o.binary, now: &now, at, before, last, invalid, recovered, restored };
    now.enabled = started.run(&store, &o.stderr).map_err(log("step 13 (started)", &data))?;
    // 14. The inbox, then the definition sync and command tasks: none for
    // a subsession, which runs on its job's definition.
    let inbox = open_inbox(&store, &outputs, &now, o.clock.now())?;
    let synced = o.fleetd.iter().filter(|_| sub.is_none());
    synced.for_each(|url| {
        sync::spawn_all(&shared, &data, url, &now.loaded.text, o.signer.clone());
    });
    // 15. Channels: every other channel, then fleetd's inbound queue for an
    // agent (not a child) whatever it enables: `procedure` notices come in
    // there too (daffy-fe3145).
    router.start_all(&handle, &["cli"]).map_err(|e| fail("step 15 (channels)", e))?;
    let name = lock(&store).agent().map(|a| a.name).unwrap_or_default();
    if sub.is_none() && Kind::of(&name) == Kind::Agent {
        inbound.start(handle.clone());
    }
    // 16. Hook.
    drop(now.hooks.run_notify(HookPoint::OnStart, &Subject::None));
    let disk = DiskCheck::new(&data, now.loaded.def.limits.disk_alert, o.disk);
    shared.set_current(now.current());
    // The loop's sleeper: a model step's retry wait ends on a pause or a
    // stop (`core/step.md`, "Calls to fleetd"). Recovery keeps `o.sleep`: it
    // completes every in-flight step whatever the pause.
    let sleep = shared.sleep();
    Ok(Agent {
        data,
        shared,
        clock: o.clock,
        env: o.env,
        now,
        model: o.model,
        inbox,
        outputs,
        tracker: Arc::new(tracker),
        router,
        cli,
        web,
        sleep,
        disk,
        effects,
        codemode: reach,
        idled_after: None,
        rejected: None,
        quiet: crate::agent::quiet::Quiet::default(),
        subsession: sub,
        signer: o.signer,
        fleetd: o.fleetd,
        _lock: lock_file,
    })
}

/// What `codemode` and `search_tools` reach: fleetd's gateway, whose calls
/// wait for the replication task to push their `gateway_call_started`. The
/// sender is the replication task's: the last seq fleetd accepted.
fn reach(o: &Options, store: &Arc<Mutex<Store>>, runtime: &Handle) -> (watch::Sender<Seq>, Reach) {
    let (acked, replicated) = watch::channel(Seq(0));
    let gateway = o.fleetd.as_deref().map(|url| {
        let (store, sleep, stderr) = (store.clone(), o.sleep.clone(), o.stderr.clone());
        let parts = codemode::Parts {
            replicated,
            store,
            clock: o.clock.clone(),
            sleep,
            stderr,
            signer: o.signer.clone(),
        };
        Gateway::new(url, runtime.clone(), parts)
    });
    (acked, Reach { gateway, launch: o.env.codemode.clone() })
}

struct Channels {
    router: Arc<Router>,
    inbound: Arc<Inbound>,
    web: Arc<WebChatChannel>,
}

/// Step 8: every adapter of this binary in the router (the parent link's
/// both ends too), and a check that each enabled family has one.
fn channels(
    store: &Arc<Mutex<Store>>,
    (data, def): (&Path, &core_def::Definition),
    cli: &Arc<CliChannel>,
    clock: &Arc<dyn Clock>,
    fleetd: Option<&str>,
    signer: Option<&MachineSigner>,
    runtime: &Handle,
) -> Result<Channels, Exit> {
    let through_fleetd = [
        (daffy_core::fleet::chat::FAMILY, web::NO_FLEETD),
        (dashboard_channel::FAMILY, dashboard::NO_FLEETD),
    ];
    for (family, why) in through_fleetd {
        if fleetd.is_none() && def.channels.enabled.iter().any(|f| f == family) {
            return Err(Exit::new(
                exit::USAGE,
                "step 8 (channels)",
                why,
                format!(
                    "start agentd with --fleetd <url> (daffy.fleetdUrl on a VM), or remove {family} from channels.enabled"
                ),
            ));
        }
    }
    let alerts = store.clone();
    let alert = Arc::new(move |a: &AlertRaised| {
        drop(lock(&alerts).raise(a, &mut crate::stderr::Stderr));
    });
    let url = fleetd.map(str::to_owned);
    let inbound = Arc::new(
        Inbound::new(url, alert, clock.clone(), runtime.clone(), def).with_signer(signer.cloned()),
    );
    let web = Arc::new(WebChatChannel::new(&def.name, data, inbound.clone(), def, runtime.clone()));
    let mut router = Router::new(store.clone(), def).map_err(|e| fail("step 8 (channels)", e))?;
    router.add(cli.clone() as Arc<dyn Channel>).map_err(|e| fail("step 8 (channels)", e))?;
    router.add(web.clone() as Arc<dyn Channel>).map_err(|e| fail("step 8 (channels)", e))?;
    let dashboard = Arc::new(DashboardChannel::new(inbound.clone()));
    router.add(dashboard as Arc<dyn Channel>).map_err(|e| fail("step 8 (channels)", e))?;
    for end in [LinkChannel::parent(data, &def.name), LinkChannel::subagent(data, &def.name)] {
        router.add(Arc::new(end) as Arc<dyn Channel>).map_err(|e| fail("step 8 (channels)", e))?;
    }
    router.check_enabled(def).map_err(|e| fail("step 8 (channels)", e))?;
    Ok(Channels { router: Arc::new(router), inbound, web })
}

/// Step 14: open the inbox, then fire due timers.
fn open_inbox(
    store: &Mutex<Store>,
    outputs: &Outputs,
    now: &Defined,
    at: Timestamp,
) -> Result<Inbox, Exit> {
    let mut inbox = Inbox::new(outputs.clone());
    inbox.open();
    let fired = inbox.fire_due(&mut lock(store), &now.loaded.def, &now.hooks, at);
    fired.map_err(|e| fail("step 14 (inbox)", e))?;
    Ok(inbox)
}

/// Who runs tool effects, and the units they start. A subsession starts
/// none (its permit refuses the spawn tools), so it watches none.
fn effects(o: &Options, data: &Path) -> Effects {
    let user = o.env.tool_user;
    let subs = o.env.units.clone().filter(|_| o.subsession.is_none());
    let subsessions = subs.map(|u| {
        Subsessions::new(u, data, &o.env, o.fleetd.clone())
            .with_machine(o.machine.clone(), o.signer.clone())
    });
    Effects { tool_user: user, jobs: o.env.jobs(data), subsessions }
}

/// Step 11: the result of each background job that ended while agentd was
/// down, then the watcher thread for the others (every `every`; none
/// without). Nothing without units.
fn background_jobs(
    env: &Env,
    data: &Path,
    shared: &Arc<Shared>,
    clock: &Arc<dyn Clock>,
    every: Option<Duration>,
) {
    let Some(jobs) = env.jobs(data) else { return };
    let mut watch = Watch::new(jobs);
    jobs::poll(shared, &mut watch, clock.as_ref());
    if let Some(every) = every {
        jobs::spawn(shared, watch, clock.clone(), every);
    }
}

/// Step 10: the tracked files, after `state::restore` (an agent's
/// `state.md` equals its last version). A subsession has no `state.md` to
/// restore.
fn check_files(store: &Mutex<Store>, tracker: &Tracker, subsession: bool) -> Result<(), LogError> {
    lock(store).transaction(|tx| {
        if subsession { tracker.check(tx) } else { tracker.check_startup(tx) }.map(drop)
    })
}

/// Step 13's transaction.
struct Started<'a> {
    binary: &'a str,
    now: &'a Defined,
    at: Timestamp,
    before: Option<Timestamp>,
    last: Option<(String, String)>,
    invalid: Option<Vec<String>>,
    recovered: Recovered,
    restored: Option<Restored>,
}

impl Started<'_> {
    /// [`Started::commit`] on the writer, its alert to `stderr`; the
    /// enabled tools after it.
    fn run(self, store: &Mutex<Store>, stderr: &Sink) -> Result<Enabled, LogError> {
        let mut guard = lock(store);
        let alert = self.commit(&mut guard)?;
        let enabled = defined::enabled(&guard)?;
        drop(guard);
        if let Some(alert) = alert {
            stderr(&alert.line());
        }
        Ok(enabled)
    }

    /// `definition_loaded` if the version changed, `definition_invalid`,
    /// and `agentd_started`, each with its `system` item (none for the
    /// first start or the first load). Returns the alert it raised.
    fn commit(self, store: &mut Store) -> Result<Option<AlertRaised>, LogError> {
        let loaded = &self.now.loaded;
        let first = !has_started(store)?;
        let now = self.at;
        let down_ms = u64::try_from(down(self.before, now).as_millis()).unwrap_or(u64::MAX);
        let alert =
            self.invalid.map(|errors| AlertRaised::definition_invalid(&loaded.version, &errors));
        let started = AgentdStarted {
            binary: self.binary.to_owned(),
            definition: loaded.version.clone(),
            down_ms,
            in_flight: self.recovered.in_flight,
            poisoned: self.recovered.poisoned,
        };
        let zone = &self.now.zone;
        store.transaction(|tx| {
            if self.last.as_ref().is_none_or(|(v, _)| *v != loaded.version) {
                let event =
                    DefinitionLoaded { version: loaded.version.clone(), text: loaded.text.clone() };
                let seq = tx.append(NewEvent::new(EventKind::DefinitionLoaded(event)))?;
                let old = self.last.as_ref().and_then(|(_, t)| core_def::parse(t).ok());
                if let Some(body) =
                    old.and_then(|old| text::definition_loaded(&loaded.version, &old, &loaded.def))
                {
                    tx.receive_system(seq, body)?;
                }
            }
            if let Some(alert) = &alert {
                tx.raise(alert)?;
            }
            let seq = tx.append(NewEvent::new(EventKind::AgentdStarted(started)))?;
            if !first {
                let down = Duration::from_millis(down_ms);
                let mut body = text::agentd_started(now, down, self.recovered.in_flight, zone);
                if let Some(r) = &self.restored {
                    body = format!(
                        "{body} {}",
                        text::restored(r.epoch, r.replicated_seq, r.agent_seq)
                    );
                }
                tx.receive_system(seq, body)?;
            }
            Ok(())
        })?;
        Ok(alert)
    }
}

fn has_started(store: &Store) -> Result<bool, LogError> {
    let n: i64 = store.db().query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'agentd_started')",
        [],
        |r| r.get(0),
    )?;
    Ok(n != 0)
}
