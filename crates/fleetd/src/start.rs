//! The start sequence (`fleetd/supervision.md`, "Start") and the running
//! fleetd it returns.
//!
//! 1. Lock. Held → exit 4. Remove the edge secret's match records
//!    (`edge::forget`; fail → 1).
//! 2. Open `fleet.db`, `check_integrity`, migrate every feature. Fail → 7.
//! 3. Each feature's `recover`.
//! 4. Append `fleetd_started`.
//! 5. Mount the features; open the control socket and the HTTP ports.
//! 6. Start the features' tasks.
//!
//! [`Fleetd::stop`] drains the HTTP ports first (`serve`), then ends the
//! rest.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use daffy_core::Clock;
use daffy_core::fleet::{self, Actor, FleetDb, FleetdStarted};
use daffy_core::log::Lock;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::exit::{self, Exit};
use crate::feature::{self, Feature};
use crate::{BINARY, Fleet, Settings, edge, http, machines, serve, socket};

/// What `start` needs.
pub struct Options {
    /// The data directory (`/var/lib/fleetd`). It must exist.
    pub data: PathBuf,
    /// The private port: agents and, from M4, the dashboard.
    pub listen: SocketAddr,
    /// The public port: the procedures' trigger URLs only.
    pub public_listen: SocketAddr,
    /// Optional Ed25519 agent API listener (`:8081` on self-hosted fleets).
    pub agent_listen: Option<SocketAddr>,
    /// The only uid the control socket answers (`exedev`).
    pub operator_uid: u32,
    pub clock: Arc<dyn Clock>,
    /// `features::FEATURES`; tests pass their own.
    pub features: &'static [Feature],
    pub settings: Settings,
}

/// A started fleetd. Dropping it stops nothing; call [`Fleetd::stop`].
pub struct Fleetd {
    fleet: Fleet,
    agent_addr: SocketAddr,
    public_addr: SocketAddr,
    agent_api_addr: Option<SocketAddr>,
    socket: PathBuf,
    /// The HTTP ports' accept loops.
    http: JoinSet<()>,
    /// The socket and the features' tasks.
    tasks: JoinSet<()>,
    _lock: Lock,
}

impl Fleetd {
    /// The private port's address (the bound port when `listen` had port 0).
    #[must_use]
    pub fn agent_addr(&self) -> SocketAddr {
        self.agent_addr
    }

    /// The public port's address.
    #[must_use]
    pub fn public_addr(&self) -> SocketAddr {
        self.public_addr
    }

    /// The Ed25519 agent API listener's address, when `--agent-listen` was set.
    #[must_use]
    pub fn agent_api_addr(&self) -> Option<SocketAddr> {
        self.agent_api_addr
    }

    /// The control socket.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    #[must_use]
    pub fn fleet(&self) -> &Fleet {
        &self.fleet
    }

    /// Stops serving. Both ports take no new connection and close their
    /// idle ones; a long-poll answers 204 and a dashboard stream ends at
    /// once ([`Fleet::stopping`]); each other HTTP request in flight may
    /// finish within [`Settings::drain`], and a connection still open then
    /// is cut (a model stream). Then the socket closes and every task
    /// ends. Nothing of this fleetd runs once it returns. An agent sees
    /// fleetd unreachable and retries (O10); a long-poll reconnects.
    pub async fn stop(mut self) {
        self.fleet.stop();
        while self.http.join_next().await.is_some() {}
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Runs steps 1-6. Call it on a tokio runtime.
///
/// # Errors
///
/// The failed step's [`Exit`].
pub async fn start(o: Options) -> Result<Fleetd, Exit> {
    daffy_core::fleet::auth::proxy::validate_proxy_startup(
        o.settings.proxy.operator_auth,
        o.listen,
        &o.settings.proxy.proxy_secrets,
    )
    .map_err(|msg| Exit::new(exit::USAGE, "step 1 (proxy auth)", msg, ""))?;
    let shown = o.data.display();
    if !o.data.is_dir() {
        return Err(Exit::new(
            exit::NOT_FOUND,
            "step 1 (lock)",
            format!("no data directory {shown}"),
            format!("make {shown} (the fleet role of daffy.nix does), or give another --data"),
        ));
    }
    let lock = Lock::acquire(&o.data.join(fleet::LOCK))
        .map_err(|e| Exit::fleet("step 1 (lock)", &e.into()))?;
    edge::forget(&o.data).map_err(|e| {
        Exit::new(
            exit::ERROR,
            "step 1 (edge secret)",
            format!("cannot remove the edge secret match records in {shown}: {e}"),
            "make the data directory writable by fleetd, then start it again",
        )
    })?;
    let mut db = open(&o)?;
    for feature in o.features {
        (feature.recover)(&mut db)
            .map_err(|e| Exit::fleet(&format!("step 3 (recover {})", feature.name()), &e))?;
    }
    let now = o.clock.now();
    let down = db.last_event().map_err(|e| Exit::fleet("step 4 (started)", &e))?;
    let down_ms = down
        .map_or(0, |e| u64::try_from(now.saturating_since(e.ts).as_millis()).unwrap_or(u64::MAX));
    let started = FleetdStarted { binary: BINARY.to_owned(), down_ms };
    db.append(&Actor::Fleetd, None, &started).map_err(|e| Exit::fleet("step 4 (started)", &e))?;

    let fleet = Fleet::new(db, o.clock.clone(), o.data.clone(), Arc::new(o.settings)).map_err(|e| {
        Exit::new(
            exit::USAGE,
            "step 5 (vm driver)",
            e,
            "check the --vm-driver flags and the AWS credentials in fleetd's environment",
        )
    })?;
    let mounted = feature::mount(o.features, &fleet)
        .map_err(|e| Exit::new(exit::ERROR, "step 5 (mount)", e, "report this as a bug"))?;
    let socket = o.data.join(fleet::SOCKET);
    let unix = socket::bind(&socket)
        .and_then(|l| tokio::net::UnixListener::from_std(l).map_err(|e| e.to_string()))
        .map_err(|e| {
            Exit::new(exit::ERROR, "step 5 (socket)", e, "stop the process that holds it")
        })?;
    let agent = listen(o.listen).await?;
    let public = listen(o.public_listen).await?;
    let (agent_addr, public_addr) = (local(&agent)?, local(&public)?);
    let agent_api = match o.agent_listen {
        Some(addr) => Some(listen(addr).await?),
        None => None,
    };
    let agent_api_addr = agent_api.as_ref().map(local).transpose()?;

    let mut tasks = JoinSet::new();
    let server = socket::Server::new(mounted.ops, o.operator_uid);
    tasks.spawn(socket::serve(unix, Arc::new(server)));
    let mut http = JoinSet::new();
    if let Some(listener) = agent_api {
        let state = machines::MachineAuthState {
            fleet: fleet.clone(),
            skew_seconds: fleet.settings().proxy.machine_skew_seconds,
            max_body_bytes: fleet.settings().proxy.machine_max_body_bytes,
        };
        let router = http::agent_listener(mounted.agent.clone(), state);
        http.spawn(serve::serve(listener, router, fleet.clone()));
    }
    let private = http::private(mounted.agent, mounted.dashboard, &fleet);
    http.spawn(serve::serve(agent, private, fleet.clone()));
    http.spawn(serve::serve(public, http::public(mounted.public), fleet.clone()));
    for task in mounted.tasks {
        tasks.spawn(task);
    }
    Ok(Fleetd { fleet, agent_addr, public_addr, agent_api_addr, socket, http, tasks, _lock: lock })
}

/// Step 2.
fn open(o: &Options) -> Result<FleetDb, Exit> {
    let corrupt = |e: &fleet::FleetError| {
        let hint = e.hint().unwrap_or(
            "restore fleet.db from the exe.dev disk, or rebuild it (fleetd/supervision.md, \"Failures\")",
        );
        Exit::new(exit::DB_CORRUPT, "step 2 (db)", e.to_string(), hint)
    };
    let mut db =
        FleetDb::open(&o.data.join(fleet::DB), o.clock.clone()).map_err(|e| corrupt(&e))?;
    db.check_integrity().map_err(|e| corrupt(&e))?;
    let schemas: Vec<_> = o.features.iter().map(|f| f.schema).collect();
    db.migrate(&schemas).map_err(|e| corrupt(&e))?;
    Ok(db)
}

async fn listen(addr: SocketAddr) -> Result<TcpListener, Exit> {
    TcpListener::bind(addr).await.map_err(|e| {
        Exit::new(
            exit::ERROR,
            "step 5 (ports)",
            format!("cannot listen on {addr}: {e}"),
            "stop the process on that port, or give another --listen / --public-listen",
        )
    })
}

fn local(l: &TcpListener) -> Result<SocketAddr, Exit> {
    l.local_addr().map_err(|e| Exit::new(exit::ERROR, "step 5 (ports)", e.to_string(), "retry"))
}
