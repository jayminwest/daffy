//! Tests for `core/tools.md`. Each spec test has a test named after it.

mod bash;
mod files;
mod identity;
mod image;
mod registry;

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{FileView, Files, Output, PlainFiles, StepCtx, Tool, ToolError};
use crate::{FakeClock, Seq, Timestamp};

/// A temp work dir, a fake clock and a file tracker.
struct Fixture {
    dir: tempfile::TempDir,
    clock: FakeClock,
    files: Box<dyn Files>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_files(Box::new(PlainFiles))
    }

    fn with_files(files: Box<dyn Files>) -> Self {
        Self { dir: tempfile::tempdir().unwrap(), clock: FakeClock::default(), files }
    }

    fn workdir(&self) -> &Path {
        self.dir.path()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn ctx(&self) -> StepCtx<'_> {
        StepCtx {
            step_id: Seq(7),
            attempt: 1,
            workdir: self.dir.path(),
            clock: &self.clock,
            files: self.files.as_ref(),
        }
    }

    fn run(&self, tool: &dyn Tool, input: &Value) -> Result<Output, ToolError> {
        tool.run(input, &self.ctx())
    }
}

/// A tracker whose guard always refuses, with a header that shows it ran.
struct Refusing;

impl Files for Refusing {
    fn view(&self, path: &Path, step_id: Seq) -> Result<FileView, String> {
        PlainFiles.view(path, step_id)
    }

    fn header(&self, view: &FileView) -> String {
        format!("{} · tracked", view.path.display())
    }

    fn guard(&self, path: &Path, _content: Option<&[u8]>) -> Result<(), String> {
        Err(format!(
            "you have not read {} in this context. Read it, then try again.",
            path.display()
        ))
    }

    fn observe(
        &self,
        _tx: &mut crate::log::Tx<'_>,
        _step_id: Seq,
        _view: Option<&FileView>,
    ) -> crate::log::Result<()> {
        Ok(())
    }
}

/// The `[tools]` of a minimal definition plus `extra` TOML.
fn tools_config(extra: &str) -> crate::definition::Tools {
    let text = format!(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\ntimezone = \"UTC\"\n{extra}\n[provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"cli\"\n"
    );
    crate::definition::parse(&text).unwrap().tools
}

/// A time as `HH:MM` UTC, enough for permit texts in tests.
fn hhmm(ts: Timestamp) -> String {
    let minutes = ts.as_millis() / 60_000 % 1_440;
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// `FakeClock::START` (midnight UTC) plus `h` hours and `m` minutes.
fn at(h: i64, m: i64) -> Timestamp {
    Timestamp(FakeClock::START.as_millis() + (h * 60 + m) * 60_000)
}
