//! The `procedure_vms` feature: one ephemeral exe.dev VM per pass of a run
//! (`fleetd/procedures.md`, "Run VMs"; K4, K10), through the integration
//! `daffy-exe-proc`. It owns `run_passes` (`daffy_core::procedure::passes`)
//! and the sweep task; the procedures feature's dispatch and watch use
//! [`ProcVms`] for each pass:
//!
//! - [`ProcVms::create`]: the pass's row (within `maxVms`), then `new`.
//!   A failed `new` ends the pass `vm_failed`; a pass that ended while
//!   `new` ran (a cancel) has its VM removed when `new` returns.
//! - [`ProcVms::seen`]: the runner's first request; until then the VM boots,
//!   and [`ProcVms::overdue`] lists the passes past `bootTimeout`.
//! - [`ProcVms::finish`]: ends the pass and removes its VM. A failed `rm` is
//!   the sweep's.
//! - [`ProcVms::sweep`]: at start and every `sweepEvery`, `ls --json`, then
//!   `rm` each VM with tag `daffy-proc` and a name of the form whose pass is
//!   not live. One with no row raises `proc_vm_orphan`.
//!
//! The third call in a row that cannot reach `daffy-exe-proc` raises
//! `exe_proc_down`, once per outage: a sweep's `ls` is tried three times,
//! 5 s apart, so the first sweep of a start, which can come before the fleet
//! VM's network or its integration is up, usually answers. The first answer
//! after an outage acks the alert, and so does the first answer of a start,
//! one a restart left open. With `daffy.fleet.proc.enable` off, no VM is
//! made and no sweep runs. The integrations a pass needs (`fleetd`) are
//! attached to `tag:daffy-proc` once by the operator; no VM gets a token.

mod aws;
mod settings;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::Actor;
use daffy_core::fleet::machines;
use daffy_core::fleet::procedures;
use daffy_core::fleet::supervision::{acks, alerts};
use daffy_core::procedure::journal::RunId;
use daffy_core::procedure::passes::{self, End, Full, Pass};
use daffy_core::procedure::vms::{self, NewVm};
pub(crate) use settings::ProcArgs;
pub use settings::ProcSettings;

use crate::exe_api::{ExeApi, ExecError};
use crate::fleet::error_body;
use crate::vm_driver::{Driver, DriverError, DriverKind};
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: passes::SCHEMA, recover: no_recover, mount };

/// The code of an outage of `daffy-exe-proc` (`fleetd/procedures.md`, "Failures").
pub const EXE_PROC_DOWN: &str = "exe_proc_down";
/// The code of a removed VM that no pass named.
pub const ORPHAN: &str = "proc_vm_orphan";

/// How many calls to `daffy-exe-proc` in a row fail before fleetd raises
/// `exe_proc_down`: one at start can come before the network is up.
const DOWN_AFTER: u32 = 3;
/// How many times a sweep's `ls` is tried before it gives up.
const LS_ATTEMPTS: u32 = 3;
/// How long a sweep waits between the tries of its `ls`.
const LS_RETRY: Duration = Duration::from_secs(5);
/// The note of fleetd's ack of an `exe_proc_down` alert that ended.
const BACK: &str = "daffy-exe-proc answered again";

fn mount(fleet: &Fleet) -> Parts {
    if !fleet.settings().proc.enable {
        return Parts::new();
    }
    let vms = ProcVms::new(fleet);
    Parts::new().task(async move { vms.sweeps().await })
}

/// The calls to `daffy-exe-proc` since it last answered: one per fleetd.
#[derive(Default)]
struct Down(Mutex<Outage>);

/// An outage of `daffy-exe-proc`, under [`Down`]'s lock.
#[derive(Default)]
struct Outage {
    /// The calls in a row that did not reach it.
    fails: u32,
    /// Whether this outage's `exe_proc_down` alert is raised.
    raised: bool,
    /// Whether an answer has looked for the alert a restart may have left
    /// open.
    checked: bool,
}

/// The sweeps' unlisted passes, until the watch takes them.
#[derive(Default)]
struct Unlisted(Mutex<Vec<(RunId, u32)>>);

/// What a sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Swept {
    /// The VMs it removed.
    pub removed: Vec<String>,
    /// Passes whose runner had asked and whose VM `ls` no longer lists:
    /// lost (`fleetd/procedures.md`, "Lost passes"), for the watch.
    pub unlisted: Vec<(RunId, u32)>,
}

/// The run VMs of one fleetd. Cheap to make; clone-free state is shared.
pub struct ProcVms {
    fleet: Fleet,
    exe: ExeApi,
    driver: Arc<Driver>,
    down: Arc<Down>,
}

impl ProcVms {
    #[must_use]
    pub fn new(fleet: &Fleet) -> Self {
        let exe = ExeApi::named(&fleet.settings().proc.exe_proc_url, "daffy-exe-proc");
        Self {
            fleet: fleet.clone(),
            exe,
            driver: fleet.driver().clone(),
            down: fleet.shared(Down::default),
        }
    }

    fn settings(&self) -> &ProcSettings {
        &self.fleet.settings().proc
    }

    /// Starts `run`'s next pass in `epoch` and makes its VM.
    ///
    /// # Errors
    ///
    /// `disabled` when procedures are off; `no_slot` at `maxVms` live
    /// passes (the run stays `queued`); `vm_failed` when `new` failed,
    /// naming the image (the pass has ended `vm_failed`); DB failures.
    pub async fn create(&self, run: RunId, epoch: u32) -> Result<Pass, ErrorBody> {
        let s = self.settings();
        if !s.enable {
            let hint = Some("set daffy.fleet.proc.enable and deploy".into());
            return Err(ErrorBody::new("disabled", "procedures are off on this fleet", hint));
        }
        let auth = match self.driver.as_ref() {
            Driver::ExeDev(_) => registry_auth(s)?,
            Driver::Aws(_) => None,
        };
        let size = self.size(run).await?;
        let (fleet, fleet_vm, max) = (self.fleet.clone(), s.fleet_vm.clone(), s.max_vms);
        let pass = blocking(move || {
            let started = fleet
                .write(|db| db.transaction(|tx| passes::start(tx, run, epoch, &fleet_vm, max)));
            match started.map_err(|e| error_body(&e))? {
                Ok(pass) => Ok(pass),
                Err(Full::Cap { max }) => Err(ErrorBody::new(
                    "no_slot",
                    format!("{max} run VMs are live (daffy.fleet.proc.maxVms)"),
                    Some("the run waits queued for a slot".into()),
                )),
            }
        })
        .await?;
        // A version saved under sizes the fleet no longer has fails as a
        // failed `new` would: the next pass, up to `max_passes`.
        let made = match self.driver.as_ref() {
            Driver::ExeDev(_) => match sized(s, &size).and_then(|size| {
                vms::new_command(&NewVm {
                    name: &pass.vm,
                    image: &s.image,
                    build: &s.build,
                    registry_auth: auth.as_deref(),
                    size,
                })
            }) {
                Ok(cmd) => self.call(&cmd).await.map(drop),
                Err(e) => Err(e),
            },
            Driver::Aws(_) => match sized(s, &size) {
                Ok(_) => aws::launch(self, &pass, &size).await,
                Err(e) => Err(e),
            },
        };
        if made.is_ok() && !self.is_live(run, pass.pass).await? {
            // Cancelled (or otherwise ended) while `new` ran: the end's
            // `rm` came before the VM was there. Remove it now, not at the
            // sweep.
            let _ = self.remove(&pass.vm, run, pass.pass).await;
        }
        if let Err(e) = made {
            // `new` may have made the VM before it failed (a cut answer):
            // finish removes it, or the sweep does.
            let _ = self.finish(run, pass.pass, End::VmFailed).await;
            let (message, hint) = match self.driver.kind() {
                DriverKind::ExeDev => (
                    format!("exe.dev made no VM {} from {}:{}: {e}", pass.vm, s.image, s.build),
                    "check that CI published the proc image of this build, and daffy-exe-proc",
                ),
                DriverKind::Aws => (
                    format!("AWS made no pass VM {} from {}:{}: {e}", pass.vm, s.image, s.build),
                    "check the AWS driver settings, the pass AMI, subnet and security \
                     group, and the launcher role",
                ),
            };
            return Err(ErrorBody::new("vm_failed", message, Some(hint.into())));
        }
        Ok(pass)
    }

    /// The `vm.size` of `run`'s version.
    async fn size(&self, run: RunId) -> Result<String, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            procedures::vm_size(db.db(), run.0)
                .map_err(|e| ErrorBody::new(e.code(), e.to_string(), e.hint()))
        })
        .await
    }

    /// The runner's first request of a live pass, with its runtime string.
    /// False when the pass is not live or was seen already.
    ///
    /// # Errors
    ///
    /// DB failures.
    pub async fn seen(&self, run: RunId, pass: u32, runtime: String) -> Result<bool, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || {
            fleet
                .write(|db| db.transaction(|tx| passes::seen(tx, run, pass, &runtime)))
                .map_err(|e| error_body(&e))
        })
        .await
    }

    /// The live passes whose runner has not asked within `bootTimeout`:
    /// the watch ends each `vm_failed` with [`ProcVms::finish`].
    ///
    /// # Errors
    ///
    /// DB failures.
    pub async fn overdue(&self) -> Result<Vec<Pass>, ErrorBody> {
        let (fleet, boot) = (self.fleet.clone(), self.settings().boot_timeout);
        blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            passes::overdue(db.db(), fleet.clock().now(), boot).map_err(|e| error_body(&e))
        })
        .await
    }

    /// How many more passes may start now (`maxVms` less the live ones).
    ///
    /// # Errors
    ///
    /// DB failures.
    pub async fn free(&self) -> Result<u32, ErrorBody> {
        let (fleet, max) = (self.fleet.clone(), self.settings().max_vms);
        blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            let live = passes::live(db.db()).map_err(|e| error_body(&e))?;
            Ok(max.saturating_sub(u32::try_from(live.len()).unwrap_or(u32::MAX)))
        })
        .await
    }

    /// Ends a live pass `how` and removes its VM. True when `rm` removed
    /// it; false when the pass was not live or `rm` failed (the sweep
    /// retries).
    ///
    /// # Errors
    ///
    /// DB failures.
    pub async fn finish(&self, run: RunId, pass: u32, how: End) -> Result<bool, ErrorBody> {
        let fleet = self.fleet.clone();
        let revoke = matches!(self.driver.as_ref(), Driver::Aws(_));
        let now = fleet.clock().now().as_millis().div_euclid(1000);
        let vm = blocking(move || {
            fleet
                .write(|db| {
                    let vm = db.transaction(|tx| passes::end(tx, run, pass, how))?;
                    if revoke && let Some(vm) = &vm {
                        machines::revoke_machine(db, vm.as_str(), now)?;
                    }
                    Ok(vm)
                })
                .map_err(|e| error_body(&e))
        })
        .await?;
        match vm {
            Some(vm) => self.remove(&vm, run, pass).await.map(|orphan| orphan.is_some()),
            None => Ok(false),
        }
    }

    /// One sweep: `ls --json`, then `rm` of each VM with tag `daffy-proc`
    /// and a name of the form whose pass is not live. Its
    /// [`Swept::unlisted`] also goes to [`ProcVms::unlisted`], for the watch.
    ///
    /// # Errors
    ///
    /// `exe_proc_down` when `ls` failed or its answer is unreadable; DB
    /// failures.
    pub async fn sweep(&self) -> Result<Swept, ErrorBody> {
        // Read before `ls`: a pass whose runner had asked by then has a VM
        // that `ls` lists, unless it is gone.
        let asked: std::collections::BTreeSet<_> = self
            .live()
            .await?
            .into_iter()
            .filter(|p| p.first_seen.is_some())
            .map(|p| (p.run, p.pass))
            .collect();
        let down = |e: String| {
            let hint = match self.driver.kind() {
                DriverKind::ExeDev => {
                    "check the daffy-exe-proc integration on the fleet VM (exe.dev integrations)"
                }
                DriverKind::Aws => {
                    "check the fleet VM's AWS credentials, the launcher role and network"
                }
            };
            ErrorBody::new(EXE_PROC_DOWN, e, Some(hint.into()))
        };
        let listed = match self.driver.as_ref() {
            Driver::ExeDev(_) => {
                let text = self.ls().await.map_err(down)?;
                vms::listed(&text).map_err(down)?
            }
            Driver::Aws(_) => self.ls_aws().await.map_err(down)?,
        };
        // Read after `ls`: a pass started since has its row, so its new VM
        // is never removed.
        let live = self.live().await?.into_iter().map(|p| (p.run, p.pass)).collect();
        let fleet_vm = &self.settings().fleet_vm;
        let mut swept =
            Swept { removed: Vec::new(), unlisted: vms::unlisted(fleet_vm, &listed, &asked) };
        for doomed in vms::sweep(fleet_vm, &listed, &live) {
            if self.remove(&doomed.vm, doomed.run, doomed.pass).await?.is_some() {
                swept.removed.push(doomed.vm);
            }
        }
        let inbox = self.fleet.shared(Unlisted::default);
        inbox.0.lock().unwrap_or_else(PoisonError::into_inner).extend(&swept.unlisted);
        Ok(swept)
    }

    /// The sweep task: at start, then every `sweepEvery`, until the stop.
    async fn sweeps(self) {
        loop {
            // An error is `exe_proc_down` (its alert is `failed`'s) or the DB's.
            let _ = self.sweep().await;
            tokio::select! {
                () = tokio::time::sleep(self.settings().sweep_every) => {}
                () = self.fleet.stopping() => return,
            }
        }
    }

    /// The passes the sweeps found unlisted since the last call: lost.
    #[must_use]
    pub fn unlisted(&self) -> Vec<(RunId, u32)> {
        let inbox = self.fleet.shared(Unlisted::default);
        std::mem::take(&mut *inbox.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Removes the VM of a pass that ended elsewhere (in the transaction
    /// that ended its run, or lost it). True when `rm` removed it; a
    /// failed `rm` is the sweep's.
    ///
    /// # Errors
    ///
    /// DB failures.
    pub async fn remove_ended(&self, run: RunId, pass: u32, vm: &str) -> Result<bool, ErrorBody> {
        self.remove(vm, run, pass).await.map(|removed| removed.is_some())
    }

    async fn is_live(&self, run: RunId, pass: u32) -> Result<bool, ErrorBody> {
        Ok(self.live().await?.iter().any(|p| (p.run, p.pass) == (run, pass)))
    }

    async fn live(&self) -> Result<Vec<Pass>, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            passes::live(db.db()).map_err(|e| error_body(&e))
        })
        .await
    }

    /// `rm` of `vm`; on success its row says so and an orphan raises
    /// `proc_vm_orphan`. `Some(orphan)` when removed.
    async fn remove(&self, vm: &str, run: RunId, pass: u32) -> Result<Option<bool>, ErrorBody> {
        let removed = match self.driver.as_ref() {
            Driver::ExeDev(_) => self.call(&vms::rm_command(vm)).await.is_ok(),
            Driver::Aws(_) => aws::terminate(self, vm).await.is_ok(),
        };
        if !removed {
            return Ok(None);
        }
        let (fleet, vm) = (self.fleet.clone(), vm.to_owned());
        let revoke = matches!(self.driver.as_ref(), Driver::Aws(_));
        let now = fleet.clock().now().as_millis().div_euclid(1000);
        blocking(move || {
            let orphan = fleet
                .write(|db| {
                    let orphan = db.transaction(|tx| passes::removed(tx, &vm, run, pass))?;
                    if revoke {
                        machines::revoke_machine(db, &vm, now)?;
                    }
                    if orphan {
                        let text = format!(
                            "fleetd removed {vm}, a run VM (tag daffy-proc) that no pass in fleet.db named: a lost fleet.db, or a VM made by hand"
                        );
                        alerts::raise(db, None, ORPHAN, &text)?;
                    }
                    Ok(orphan)
                })
                .map_err(|e| error_body(&e))?;
            Ok(Some(orphan))
        })
        .await
    }

    /// Runs `command` through `daffy-exe-proc`, counting the outage: a
    /// command that ran and failed is no outage.
    async fn call(&self, command: &str) -> Result<String, String> {
        let answer = self.exe.exec(command).await;
        if matches!(answer, Err(ExecError::Api(_))) {
            self.failed().await;
        } else {
            self.answered().await;
        }
        answer.map_err(|e| e.to_string())
    }

    /// A driver call, counting the outage as [`ProcVms::call`] does: an
    /// outage raises `exe_proc_down`; a call that ran and failed does not.
    async fn driver_call<T>(&self, answer: Result<T, DriverError>) -> Result<T, String> {
        let outage = matches!(&answer, Err(e) if e.is_outage());
        if outage {
            self.failed().await;
        } else {
            self.answered().await;
        }
        answer.map_err(|e| e.to_string())
    }

    /// `ls --json`, tried again while it fails and this outage's alert is
    /// not raised: the first sweep of a start can come before the fleet
    /// VM's network or its integration is up.
    async fn ls(&self) -> Result<String, String> {
        let mut answer = self.call("ls --json").await;
        for _ in 1..LS_ATTEMPTS {
            if answer.is_ok() || self.raised() || !self.pause().await {
                return answer;
            }
            answer = self.call("ls --json").await;
        }
        answer
    }

    /// `list_passes` for the AWS driver, tried again while it fails and
    /// this outage's alert is not raised, as [`ProcVms::ls`] does.
    async fn ls_aws(&self) -> Result<Vec<vms::Listed>, String> {
        let mut answer = aws::list(self).await;
        for _ in 1..LS_ATTEMPTS {
            if answer.is_ok() || self.raised() || !self.pause().await {
                return answer;
            }
            answer = aws::list(self).await;
        }
        answer
    }

    /// Waits five seconds before the next try of `ls`; false at a stop.
    async fn pause(&self) -> bool {
        tokio::select! {
            () = tokio::time::sleep(LS_RETRY) => true,
            () = self.fleet.stopping() => false,
        }
    }

    /// Whether this outage's `exe_proc_down` alert is raised.
    fn raised(&self) -> bool {
        self.lock().raised
    }

    fn lock(&self) -> MutexGuard<'_, Outage> {
        self.down.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A call that did not reach `daffy-exe-proc`: the third in a row
    /// raises `exe_proc_down`, once per outage.
    async fn failed(&self) {
        let raise = {
            let mut outage = self.lock();
            outage.fails += 1;
            outage.fails >= DOWN_AFTER && !std::mem::replace(&mut outage.raised, true)
        };
        if !raise {
            return;
        }
        let (fleet, quiet) = (self.fleet.clone(), self.fleet.settings().alert_quiet);
        let _ = blocking(move || {
            let text = "fleetd cannot reach daffy-exe-proc: no run VM can be made or removed, so runs wait queued. Check the integration on the fleet VM (exe.dev integrations).";
            fleet.write(|db| alerts::raise_quiet(db, None, EXE_PROC_DOWN, text, quiet)).map_err(|e| error_body(&e))
        })
        .await;
    }

    /// A call that `daffy-exe-proc` answered: it ends the outage, and the
    /// first answer of an outage or of a start acks the open
    /// `exe_proc_down` alert, one a restart left open too.
    async fn answered(&self) {
        let due = {
            let mut outage = self.lock();
            outage.fails = 0;
            let ended = std::mem::take(&mut outage.raised);
            let first = !std::mem::replace(&mut outage.checked, true);
            ended || first
        };
        if !due {
            return;
        }
        let fleet = self.fleet.clone();
        let _ = blocking(move || {
            let acked = fleet
                .write(|db| Ok(acks::ack_code(db, None, EXE_PROC_DOWN, &Actor::Fleetd, BACK)))
                .map_err(|e| error_body(&e))?;
            acked.map_err(|e| ErrorBody::new("error", e.to_string(), None))?;
            Ok(())
        })
        .await;
    }
}

/// The fleet's size named `name` (a version's `vm.size`).
fn sized<'a>(s: &'a ProcSettings, name: &str) -> Result<&'a vms::VmSize, String> {
    s.sizes.iter().find(|z| z.name == name).ok_or_else(|| {
        format!("vm.size {name:?} is not in daffy.fleet.proc.sizes; add it, or push the procedure with a size the fleet has")
    })
}

/// The registry credential, read at each `new` so a new one takes effect
/// without a restart. No file: a public image.
fn registry_auth(s: &ProcSettings) -> Result<Option<String>, ErrorBody> {
    let Some(path) = &s.registry_auth else { return Ok(None) };
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim().to_owned()).filter(|t| !t.is_empty())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ErrorBody::new(
            "error",
            format!("cannot read the registry credential {}: {e}", path.display()),
            Some("set daffy.fleet.proc.registryAuth to a file root can read".into()),
        )),
    }
}
