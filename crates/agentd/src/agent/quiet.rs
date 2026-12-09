//! What an idle tick skips (daffy-4f8a23). The loop wakes at least every
//! [`POLL`](super::POLL); a tick with nothing new reads no definition file
//! and no tail. Each skip is keyed on all that its work reads, so it gives
//! what the work would give: `next()` stays a function of the log, the
//! clock and the definition, and a restart, which keeps nothing, reads the
//! same.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use daffy_core::Seq;
use daffy_core::log::payloads::Prefix;

use super::Now;

/// A file modified less than this long ago is read at every tick: a second
/// write within one tick of the file system's clock keeps its stamp.
const SETTLED: Duration = Duration::from_secs(2);

/// What `stat` gives of a file: a write changes one of these.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Stamp {
    /// The stamp of `path`; `None` when it has none, or its last
    /// modification is not [`SETTLED`].
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let m = fs::metadata(path).ok()?;
        let age = SystemTime::now().duration_since(m.modified().ok()?).ok()?;
        (age >= SETTLED).then(|| Self {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        })
    }
}

/// A read of the definition file that held the version in effect.
pub(crate) struct FileRead {
    stamp: Stamp,
    loaded: String,
    /// What the boundary gave for it: the version of a valid file.
    pub(crate) file: Option<String>,
}

/// What the last idle tick read: the log at `seq` and the definition.
pub(crate) struct Idle {
    seq: Seq,
    file: Option<String>,
    loaded: String,
    prefix: Prefix,
}

impl Idle {
    /// What `now` holds with the log at `seq`; `None` while a `daffy compact`
    /// waits, as that tick must not be skipped.
    pub(crate) fn of(seq: Seq, now: &Now<'_>) -> Option<Self> {
        (!now.operator).then(|| Self {
            seq,
            file: now.file.map(str::to_owned),
            loaded: now.loaded.to_owned(),
            prefix: now.prefix.clone(),
        })
    }
}

/// The skips of the loop.
#[derive(Default)]
pub(crate) struct Quiet {
    file: Option<FileRead>,
    idle: Option<Idle>,
    /// The reads of the definition file.
    #[cfg(test)]
    pub(crate) reads: u32,
}

impl Quiet {
    /// The last read of the definition file, while its stamp is `stamp`
    /// and the version in effect is `loaded`, the version it held. A file
    /// of another version is read at every tick: whether it is valid
    /// depends on more than its text (hook paths, directories).
    pub(crate) fn kept(&self, stamp: Option<Stamp>, loaded: &str) -> Option<&FileRead> {
        let stamp = stamp?;
        self.file.as_ref().filter(|f| f.stamp == stamp && f.loaded == loaded)
    }

    /// A read of the file at `stamp` (taken before the read) that found
    /// version `read` and gave `file`, with `loaded` in effect.
    pub(crate) fn keep(
        &mut self,
        stamp: Option<Stamp>,
        read: &str,
        loaded: &str,
        file: Option<String>,
    ) {
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let stamp = stamp.filter(|_| read == loaded);
        self.file = stamp.map(|stamp| FileRead { stamp, loaded: loaded.to_owned(), file });
    }

    /// Whether `now`, with the log at `seq`, is what the last idle tick
    /// read: `next()` then gives `GoIdle` again unless an item or the
    /// ambient wake is due (the only part that the clock changes), and
    /// `go_idle` waits, as its `on_idle` hooks ran for this idle.
    pub(crate) fn idle(&self, seq: Seq, now: &Now<'_>) -> bool {
        self.idle.as_ref().is_some_and(|i| {
            i.seq == seq
                && !now.operator
                && now.file == i.file.as_deref()
                && now.loaded == i.loaded
                && *now.prefix == i.prefix
        })
    }

    /// The last tick went idle and wrote nothing after it read `idle`, or
    /// (`None`) did something else.
    pub(crate) fn set_idle(&mut self, idle: Option<Idle>) {
        self.idle = idle;
    }
}
