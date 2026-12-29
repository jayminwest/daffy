//! Tests for `core/hooks.md`. Hooks are real `/bin/sh` scripts, run as
//! `cmd = ["/bin/sh", "<script>"]` ([`sh_hook`]): macOS assesses a new
//! executable on its first exec, which takes seconds while other builds
//! write executables, longer than a hook's timeout (daffy-9d2b84);
//! `/bin/sh` itself starts in milliseconds. A hook that a test expects to
//! answer gets 60 s unless the test sets its own timeout: under load (a
//! parallel build, `check:coverage`) a spawn can take seconds, and the 5 s
//! default would kill a hook that was about to answer (daffy-12ca). The
//! timeout test waits 3 s of wall time, because a process timeout is wall
//! time; its hook sleeps 60 s, so no load can end the sleep first.

mod gate;
mod js;
mod paths;
mod protocol;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Hooks, StepInfo, Subject};
use crate::definition::{self, Definition};
use crate::log::Source;
use crate::log::payloads::WakeVerdict;
use crate::{FakeClock, Seq};

/// A temp dir with `bin/` (hook scripts) and `work/` (`tools.workdir`).
struct Fixture {
    dir: tempfile::TempDir,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        Self { dir, lines: Arc::default() }
    }

    fn workdir(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    /// Writes `bin/<name>`, a `/bin/sh` script with `body`, mode 755.
    fn script(&self, name: &str, body: &str) -> String {
        let path = self.dir.path().join("bin").join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    /// The text of `work/<name>`, or empty.
    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.workdir().join(name)).unwrap_or_default()
    }

    /// `Hooks` of a definition with `extra` TOML (the `[hooks]` part).
    fn hooks(&self, extra: &str) -> Hooks {
        let def = definition(extra);
        let lines = self.lines.clone();
        Hooks::new(
            &def.hooks,
            &def.name,
            self.workdir(),
            self.dir.path().to_path_buf(),
            Arc::new(FakeClock::default()),
            Arc::new(move |l: &str| lines.lock().unwrap().push(l.to_owned())),
        )
    }

    /// Lines the notify hooks wrote to the stderr sink.
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

fn definition(extra: &str) -> Definition {
    let text = format!(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\ntimezone = \"UTC\"\n[provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"cli\"\n{extra}\n"
    );
    definition::parse(&text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

/// One hook table at `point` running `cmd`, with `more` TOML lines.
fn hook(point: &str, name: &str, cmd: &str, more: &str) -> String {
    format!("[[hooks.{point}]]\nname = \"{name}\"\ncmd = [\"{cmd}\"]\n{more}\n")
}

/// The same, running `script` (a [`Fixture::script`]) as `/bin/sh <script>`:
/// every test that runs a hook process uses it (see the module doc). The hook
/// times out at 60 s unless `more` sets its own: a test that wants a timeout
/// sets one, and every other test must survive a spawn that load slows down.
fn sh_hook(point: &str, name: &str, script: &str, more: &str) -> String {
    let more = if more.contains("timeout =") {
        more.to_owned()
    } else {
        format!("{more}\ntimeout = \"60s\"")
    };
    format!("[[hooks.{point}]]\nname = \"{name}\"\ncmd = [\"/bin/sh\", \"{script}\"]\n{more}\n")
}

/// A script body that prints a verdict.
fn says(verdict: &str, reason: &str) -> String {
    format!("cat >/dev/null; echo '{{\"verdict\": \"{verdict}\", \"reason\": \"{reason}\"}}'")
}

/// The same, after it appends one line to `work/<marker>` to show it ran.
fn says_marked(verdict: &str, marker: &str) -> String {
    format!("echo ran >> {marker}; {}", says(verdict, "because"))
}

fn tool_step(name: &str, input: Value, output: Option<&str>) -> Subject {
    Subject::Step {
        step_id: Seq(7),
        attempt: 1,
        step: StepInfo::Tool { name: name.into(), input },
        output: output.map(str::to_owned),
    }
}

fn model_step() -> Subject {
    Subject::Step {
        step_id: Seq(7),
        attempt: 1,
        step: StepInfo::Model { model: "m".into(), tokens: 1234, turn_steps: 5 },
        output: None,
    }
}

fn item(body: &str) -> Subject {
    Subject::Item {
        source: Source::new("slack:#daffy"),
        item: json!({"source": "slack:#daffy", "sender": "ada"}),
        body: body.into(),
        wake: WakeVerdict::Wake,
    }
}

fn bash_step() -> Subject {
    tool_step("bash", json!({"command": "rm -rf /"}), None)
}

fn exists(p: &Path) -> bool {
    p.exists()
}
