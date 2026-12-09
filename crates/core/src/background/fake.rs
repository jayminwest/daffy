//! [`FakeUnits`]: [`Units`] for tests, on hosts with no systemd. A started
//! unit runs until the test ends it with [`FakeUnits::finish`] (the wrapper
//! wrote the output and the exit code), [`FakeUnits::vanish`] (it died
//! with no exit code and no record, or a subsession exited) or
//! [`FakeUnits::fail`] (it died with no exit code and the manager keeps how,
//! until [`Units::discard`]), or [`Units::stop`] stops it.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, PoisonError};

use super::{Outcome, SubUnit, Unit, UnitState, Units};
use crate::tools::ToolUser;

#[derive(Debug, Default)]
struct FakeUnit {
    unit: Option<Unit>,
    sub: Option<SubUnit>,
    running: bool,
    frozen: bool,
    outcome: Option<Outcome>,
}

/// Units that live in memory. The wrapper's files are written by
/// [`FakeUnits::finish`], to the paths that [`Units::start`] got.
#[derive(Debug, Default)]
pub struct FakeUnits {
    units: Mutex<BTreeMap<String, FakeUnit>>,
    starts: Mutex<Vec<String>>,
    stops: Mutex<Vec<String>>,
    discards: Mutex<Vec<String>>,
    /// Every call fails while set.
    broken: Mutex<bool>,
}

impl FakeUnits {
    fn units(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, FakeUnit>> {
        self.units.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check(&self) -> io::Result<()> {
        if *self.broken.lock().unwrap_or_else(PoisonError::into_inner) {
            return Err(io::Error::other("the fake manager is down"));
        }
        Ok(())
    }

    /// Makes every later call fail (`true`) or work again.
    pub fn set_broken(&self, broken: bool) {
        *self.broken.lock().unwrap_or_else(PoisonError::into_inner) = broken;
    }

    /// The name of each start, in order, also of starts that failed.
    #[must_use]
    pub fn starts(&self) -> Vec<String> {
        self.starts.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The name of each stop, in order.
    #[must_use]
    pub fn stops(&self) -> Vec<String> {
        self.stops.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The subsession unit `name` as it was started.
    #[must_use]
    pub fn subsession(&self, name: &str) -> Option<SubUnit> {
        self.units().get(name).and_then(|u| u.sub.clone())
    }

    /// The name of each discard, in order.
    #[must_use]
    pub fn discards(&self) -> Vec<String> {
        self.discards.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The unit `name` as it was started.
    #[must_use]
    pub fn unit(&self, name: &str) -> Option<Unit> {
        self.units().get(name).and_then(|u| u.unit.clone())
    }

    /// Whether the unit `name` is frozen.
    #[must_use]
    pub fn frozen(&self, name: &str) -> bool {
        self.units().get(name).is_some_and(|u| u.frozen)
    }

    /// Ends the unit `name` as the wrapper does: the output, then the exit
    /// code and a newline.
    ///
    /// # Errors
    ///
    /// The unit was never started, or its files cannot be written.
    pub fn finish(&self, name: &str, output: &str, code: i32) -> io::Result<()> {
        let mut units = self.units();
        let Some(u) = units.get_mut(name) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("no unit {name}")));
        };
        if let Some(unit) = &u.unit {
            std::fs::write(&unit.output, output)?;
            std::fs::write(&unit.exit_code, format!("{code}\n"))?;
        }
        u.running = false;
        Ok(())
    }

    /// Ends the unit `name` with no exit code: a VM restart or a kill.
    pub fn vanish(&self, name: &str) {
        if let Some(u) = self.units().get_mut(name) {
            u.running = false;
        }
    }

    /// Ends the unit `name` with no exit code, and the manager keeps how it
    /// failed: a kill by `MemoryMax`, say.
    pub fn fail(&self, name: &str, outcome: Outcome) {
        if let Some(u) = self.units().get_mut(name) {
            u.running = false;
            u.outcome = Some(outcome);
        }
    }
}

impl Units for FakeUnits {
    fn start(&self, unit: &Unit) -> io::Result<()> {
        self.starts.lock().unwrap_or_else(PoisonError::into_inner).push(unit.name.clone());
        self.check()?;
        let mut units = self.units();
        if units.get(&unit.name).is_some_and(|u| u.running) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("unit {} already exists", unit.name),
            ));
        }
        // The helper makes their directory (root's, with a tool user), and
        // systemd opens both files when the unit starts.
        if let Some(dir) = unit.output.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&unit.output, "")?;
        std::fs::write(&unit.exit_code, "")?;
        units.insert(
            unit.name.clone(),
            FakeUnit { unit: Some(unit.clone()), running: true, ..FakeUnit::default() },
        );
        Ok(())
    }

    fn start_subsession(&self, unit: &SubUnit) -> io::Result<()> {
        self.starts.lock().unwrap_or_else(PoisonError::into_inner).push(unit.name.clone());
        self.check()?;
        let mut units = self.units();
        if units.get(&unit.name).is_some_and(|u| u.running) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("unit {} already exists", unit.name),
            ));
        }
        units.insert(
            unit.name.clone(),
            FakeUnit { sub: Some(unit.clone()), running: true, ..FakeUnit::default() },
        );
        Ok(())
    }

    fn start_subagent(&self, name: &str, _user: ToolUser) -> io::Result<()> {
        let unit = crate::children::subagent::unit(name);
        self.starts.lock().unwrap_or_else(PoisonError::into_inner).push(unit.clone());
        self.check()?;
        let mut units = self.units();
        let u = units.entry(unit).or_default();
        u.running = true;
        Ok(())
    }

    fn state(&self, name: &str, _user: ToolUser) -> io::Result<UnitState> {
        self.check()?;
        let running = self.units().get(name).is_some_and(|u| u.running);
        Ok(if running { UnitState::Running } else { UnitState::Gone })
    }

    fn outcome(&self, name: &str, _user: ToolUser) -> io::Result<Option<Outcome>> {
        self.check()?;
        Ok(self.units().get(name).and_then(|u| u.outcome.clone()))
    }

    fn hold(&self, name: &str, _user: ToolUser, frozen: bool) -> io::Result<()> {
        self.check()?;
        match self.units().get_mut(name) {
            Some(u) if u.running => {
                u.frozen = frozen;
                Ok(())
            }
            _ => Err(io::Error::new(io::ErrorKind::NotFound, format!("unit {name} is not loaded"))),
        }
    }

    fn stop(&self, name: &str, _user: ToolUser) -> io::Result<()> {
        self.stops.lock().unwrap_or_else(PoisonError::into_inner).push(name.to_owned());
        self.check()?;
        if let Some(u) = self.units().get_mut(name) {
            u.running = false;
        }
        Ok(())
    }

    /// Forgets how the unit failed and removes the directory of its two
    /// files, as root's helper does.
    fn discard(&self, name: &str, _user: ToolUser) -> io::Result<()> {
        self.discards.lock().unwrap_or_else(PoisonError::into_inner).push(name.to_owned());
        self.check()?;
        if let Some(u) = self.units().get_mut(name) {
            u.outcome = None;
        }
        let unit = self.unit(name);
        match unit.as_ref().and_then(|u| u.output.parent()) {
            Some(dir) => std::fs::remove_dir_all(dir),
            None => Err(io::Error::new(io::ErrorKind::NotFound, format!("no unit {name}"))),
        }
    }
}
