//! `daffy-pm` (`spec/agents/pm.md`, "Tests") on the real loop: the
//! definition in `agents/pm.toml` with the operator on `cli`, its paths
//! under the test root, and a local bare repo as `origin` of its clone.
//! Shared by `pm_assign` and `pm_nightly`.
//!
//! The agent runs `git` and other commands through `bash`, whose output
//! reaches the request bytes. So the repo's commits have fixed authors and
//! dates, the clone's own config pins what git prints, and every mtime
//! under `home/` is [`FakeClock::START`] before each model call. `bash`
//! still inherits the test's user, `TZ` and `HOME`, and one command that
//! changes and then lists files shows wall-clock mtimes (`ls -l`, `date`).
//! The shell tools differ too (BSD `wc` pads counts, BSD `sed -i` takes a
//! suffix, the Linux image has no `python3`), so the identity gets
//! [`PORTABLE`]. After recording, replay on Linux (`cargo xtask check-all
//! --linux`) as well as natively, and record again if a step differs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use daffy_core::control::{Chat, Line};
use daffy_core::log::EventKind;
use daffy_core::log::payloads::TimerSet;
use daffy_core::provider::{CallFuture, Provider, Request};
use daffy_core::timefmt::Zone;
use daffy_core::{FakeClock, Seq};

use super::{Scenario, fixture};

/// The time zone of `agents/pm.toml`.
pub(super) const TIMEZONE: &str = "America/Los_Angeles";

/// The start of the clone URL in the identity: it becomes the bare repo.
const CLONE_HOST: &str = "https://github.int.exe.xyz/";

/// Appended to the identity: replay needs the same tool output on macOS
/// and Linux, so `bash` keeps to commands whose output is the same on both.
const PORTABLE: &str = "\n\
    This machine is a test whose bash tools vary (GNU or BSD). In bash, run only\n\
    git, cat, ls (no -l), grep, head and tail; never wc, sed, awk, date, stat,\n\
    find or python. Change files only with the read, write and edit tools.\n";

/// The keys that a test sets itself: the operator on `cli`, `OpenRouter`
/// (the provider's default) for recording. The M7 children keys too: the
/// fixtures predate them, and a spawn tool adds the A18 text to the
/// identity, so the test runs `daffy-pm` as recorded, with the default
/// tools in `/home/agent` (re-recording drops this). The model and its
/// upstream too: the fixtures were recorded on Opus on Bedrock, before D12
/// moved `daffy-pm` to Neon ([`RECORDED`]).
const DROPPED: [&str; 13] = [
    "model",
    "provider.upstream",
    "provider.base_url",
    "channels.enabled",
    "operator.address",
    "operator.slack",
    "tools.workdir",
    "tools.enabled",
    "children.max_subsessions",
    "children.max_subagents",
    "children.result_max",
    "children.models",
    "children.upstreams",
];

/// The model and upstream that the fixtures were recorded on ([`DROPPED`]).
const RECORDED: &str =
    "model = \"anthropic/claude-opus-5.5\"\nprovider.upstream = \"amazon-bedrock\"\n";

/// The identity's last paragraph, on children (M7), which the fixtures
/// predate, as [`DROPPED`].
const CHILDREN: &str = "\n\nChildren: ";

/// The project on `main` in its first commit: a milestone, the tracker and
/// the changelog.
const FILES: [(&str, &str); 3] = [
    (
        "spec/milestones.md",
        "# Milestones\n\n\
         ## M6: PM agent live\n\n\
         Done when:\n\n\
         1. daffy-pm runs on its own VM.\n\
         2. The PM agent adds a row to ## Work for each request and reports in the same turn.\n\
         3. The nightly check fires on 7 nights in a row, each with a report.\n",
    ),
    (
        ".seeds/issues.jsonl",
        "{\"id\":\"daffy-1001\",\"title\":\"git relay for agent VMs\",\"status\":\"in_progress\",\"type\":\"task\",\"priority\":1}\n\
         {\"id\":\"daffy-1002\",\"title\":\"agents/pm.toml\",\"status\":\"closed\",\"type\":\"task\",\"priority\":2}\n\
         {\"id\":\"daffy-1003\",\"title\":\"M6 sign-off\",\"status\":\"open\",\"type\":\"task\",\"priority\":2}\n",
    ),
    (
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n- agents/pm.toml, the definition of daffy-pm.\n",
    ),
];

/// The date of the first commit.
const FIRST_COMMIT: &str = "2025-12-30T09:00:00-08:00";

/// What the clone's config pins, over any global config of the machine
/// that records or replays.
const CLONE_CONFIG: [(&str, &str); 8] = [
    ("core.pager", "cat"),
    ("color.ui", "never"),
    ("log.date", "default"),
    ("log.decorate", "auto"),
    ("format.pretty", "medium"),
    ("pull.rebase", "false"),
    ("fetch.prune", "false"),
    ("status.short", "false"),
];

/// A `daffy-pm` agent with the fixtures of `test`.
pub(super) struct Pm {
    pub m: Scenario,
}

impl Pm {
    pub fn new(test: &str) -> Self {
        let m = Scenario::rooted(
            |root| {
                repo(root);
                definition(root)
            },
            |def, root| {
                let home = root.join("home");
                Arc::new(Pinned { inner: fixture(test, def.provider, root), home })
            },
        );
        Self { m }
    }

    /// The text of `state.md`.
    pub fn state(&self) -> String {
        std::fs::read_to_string(self.m.home().join("state.md")).unwrap()
    }

    /// Each `send` that reached the operator (on `cli`): its seq and text.
    pub fn replies(&self) -> Vec<(Seq, String)> {
        let mut chat = Chat::new(false);
        self.m
            .events()
            .iter()
            .flat_map(|e| chat.push(e))
            .filter_map(|l| match l {
                Line::Reply { seq, text, .. } => Some((seq, text)),
                _ => None,
            })
            .collect()
    }

    /// Each `timer_set`, in order.
    pub fn timers_set(&self) -> Vec<TimerSet> {
        self.m
            .events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::TimerSet(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    /// A commit by the operator on `origin`'s `main` at `date`: `path` gets
    /// `text`.
    pub fn land(&self, date: &str, path: &str, text: &str, message: &str) {
        let work = self.m.root.join("work");
        std::fs::write(work.join(path), text).unwrap();
        git(&work, date, &["commit", "-q", "-a", "-m", message]);
        git(&work, date, &["push", "-q", "origin", "main"]);
    }
}

/// The zone of `agents/pm.toml`.
pub(super) fn zone() -> Zone {
    Zone::named(TIMEZONE).unwrap()
}

/// The rows of `## Work` in `state`, as their trimmed cells; no header or
/// separator.
pub(super) fn work_rows(state: &str) -> Vec<Vec<String>> {
    state
        .lines()
        .skip_while(|l| l.trim() != "## Work")
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .filter(|l| l.trim_start().starts_with('|'))
        .map(|l| l.trim().trim_matches('|').split('|').map(|c| c.trim().to_owned()).collect())
        .filter(|cells: &Vec<String>| {
            cells.first().is_some_and(|c| c != "id" && !c.starts_with('-'))
        })
        .collect()
}

/// Whether `text` names `id` as a word (`w1` is not in `w12`).
pub(super) fn names(text: &str, id: &str) -> bool {
    text.match_indices(id).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + id.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// `agents/pm.toml` for an agent in `root`: `/home/agent` is `root/home`,
/// the clone URL is the bare repo, [`PORTABLE`] takes the place of the
/// identity's [`CHILDREN`] paragraph, the operator is on `cli`, the provider
/// is the default and the tools are as recorded ([`DROPPED`]).
fn definition(root: &Path) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agents/pm.toml");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let head = "identity = \"\"\"\n";
    let open = text.find(head).expect("agents/pm.toml has an identity") + head.len();
    let close = open + text[open..].find("\"\"\"").expect("the identity ends");
    let children = open + text[open..close].find(CHILDREN).expect("the identity names children");
    let text = format!("{}\n{PORTABLE}{}", &text[..children], &text[close..]);
    assert!(text.contains("/home/agent"), "agents/pm.toml has no /home/agent path");
    let tz = format!("timezone = \"{TIMEZONE}\"");
    assert!(text.contains(&tz), "agents/pm.toml has no {tz}");
    let start = text.find(CLONE_HOST).expect("the identity names the clone URL");
    let end = start + text[start..].find(char::is_whitespace).unwrap();
    let text = text
        .replace(&text[start..end], &str(&root.join("origin.git")))
        .replace("/home/agent", &str(&root.join("home")));
    let mut out = String::new();
    let mut dropped = Vec::new();
    for line in text.lines() {
        match line.split_once(" =").map(|(k, _)| k.trim()) {
            Some(k) if DROPPED.contains(&k) => dropped.push(k),
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for key in [
        "model",
        "provider.upstream",
        "channels.enabled",
        "operator.address",
        "tools.workdir",
        "tools.enabled",
    ] {
        assert!(dropped.contains(&key), "agents/pm.toml has no {key}");
    }
    let workdir = str(&root.join("home"));
    out + RECORDED
        + &format!(
            "channels.enabled = [\"cli\"]\noperator.address = \"cli\"\ntools.workdir = \"{workdir}\"\n"
        )
}

/// `root/origin.git`, a bare repo whose `main` has [`FILES`]; `root/work`,
/// the operator's clone that pushes to it; and `root/home/daffy`, the
/// agent's clone.
fn repo(root: &Path) {
    let (origin, work) = (root.join("origin.git"), root.join("work"));
    git(root, FIRST_COMMIT, &["init", "-q", "--bare", "--initial-branch=main", &str(&origin)]);
    git(root, FIRST_COMMIT, &["init", "-q", "--initial-branch=main", &str(&work)]);
    for (path, text) in FILES {
        let file = work.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(&work, FIRST_COMMIT, &["add", "-A"]);
    git(&work, FIRST_COMMIT, &["commit", "-q", "-m", "docs: the M6 milestone and its seeds"]);
    git(&work, FIRST_COMMIT, &["remote", "add", "origin", &str(&origin)]);
    git(&work, FIRST_COMMIT, &["push", "-q", "origin", "main"]);
    let clone = root.join("home").join("daffy");
    git(root, FIRST_COMMIT, &["clone", "-q", &str(&origin), &str(&clone)]);
    for (key, value) in CLONE_CONFIG {
        git(&clone, FIRST_COMMIT, &["config", key, value]);
    }
}

/// Runs git in `dir` with no system or global config, as the operator, with
/// `date` as the author and commit date.
fn git(dir: &Path, date: &str, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Operator")
        .env("GIT_AUTHOR_EMAIL", "operator@example.com")
        .env("GIT_COMMITTER_NAME", "Operator")
        .env("GIT_COMMITTER_EMAIL", "operator@example.com")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn str(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// Before each model call, sets the mtime of every file and directory
/// under `home` to [`FakeClock::START`]: `read` and `ls -l` show mtimes,
/// and a wall-clock one would make the request bytes differ from the
/// fixture (mx-b65efd). Content, and so the files tracker's hash, stays.
struct Pinned {
    inner: Arc<dyn Provider>,
    home: PathBuf,
}

impl Provider for Pinned {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a> {
        let ms = u64::try_from(FakeClock::START.as_millis()).unwrap();
        pin(&self.home, UNIX_EPOCH + Duration::from_millis(ms));
        self.inner.call(req, step_id, attempt)
    }
}

/// Sets the mtime of `dir`, and of everything under it, to `at`.
fn pin(dir: &Path, at: SystemTime) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            pin(&entry.path(), at);
        } else if kind.is_file() {
            std::fs::File::open(entry.path()).unwrap().set_modified(at).unwrap();
        }
    }
    std::fs::File::open(dir).unwrap().set_modified(at).unwrap();
}
