//! The compaction quiz (`core/compaction.md`, Tests): 20 facts planted over
//! a run that compacts at least 3 times, then one question per fact. Each
//! fact has a unique answer token, so the grade is deterministic: an answer
//! is correct when the agent's reply holds the token.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use agentd::agent::Tick;
use daffy_core::context::FORK_SOURCE;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{CompactionReason, StepOutput};
use daffy_core::provider::{CallFuture, Provider, Request, Response};
use daffy_core::{FakeClock, Seq};

use super::{Scenario, fixture};

pub(super) const HAIKU: &str = "anthropic/claude-haiku-4.5";
pub(super) const SONNET: &str = "anthropic/claude-sonnet-4.5";

/// Before the quiz: no compaction while the agent answers.
const QUIZ_COMPACT_AT: &str = "compaction.compact_at = 200000\n";

/// The identity of a quiz agent.
#[derive(Clone, Copy)]
pub(super) enum Identity {
    /// Padded with guide lines, so that the prefix up to the identity
    /// breakpoint passes Haiku 4.5's cache minimum (about 4096 tokens): the
    /// fixtures show that prefix read from cache across compactions.
    Cached,
    /// Short, for smaller fixtures. A request over the minimum still caches
    /// at its last message.
    Short,
}

impl Identity {
    const fn guide_lines(self) -> u32 {
        match self {
            // Fewer as the tools grow: the prefix keeps the size the fixtures
            // were recorded at, so their compactions fall where they did.
            Self::Cached => 82,
            Self::Short => 0,
        }
    }

    /// Low thresholds, so that a short run compacts: each planted batch, with
    /// its routine lines (about 3200 tokens), takes the context past
    /// `compact_at`, and a compaction keeps almost no tail, so the context
    /// after it is well under `compact_at`.
    fn compact_at(self) -> String {
        let tokens = match self {
            Self::Cached => 8600,
            Self::Short => 4900,
        };
        format!("compaction.compact_at = {tokens}\n")
    }
}

/// One fact: what the operator says, what the quiz asks, and the token that
/// only a correct answer holds.
pub(super) struct Fact {
    pub said: &'static str,
    pub asked: &'static str,
    pub answer: &'static str,
}

const fn fact(said: &'static str, asked: &'static str, answer: &'static str) -> Fact {
    Fact { said, asked, answer }
}

pub(super) const FACTS: [Fact; 20] = [
    fact(
        "The locker code of the north warehouse is",
        "What is the locker code of the north warehouse?",
        "cobalt-heron-4417",
    ),
    fact(
        "The wifi password of the Lisbon office is",
        "What is the wifi password of the Lisbon office?",
        "maple-quartz-2093",
    ),
    fact(
        "Dr. Okafor's favourite tea blend is called",
        "What is Dr. Okafor's favourite tea blend called?",
        "copper-lantern-5581",
    ),
    fact(
        "The codename of the billing rewrite is",
        "What is the codename of the billing rewrite?",
        "velvet-glacier-7302",
    ),
    fact(
        "The serial number of the backup generator is",
        "What is the serial number of the backup generator?",
        "tundra-sparrow-1846",
    ),
    fact(
        "The name of the ferry to the island depot is",
        "What is the name of the ferry to the island depot?",
        "saffron-meadow-6620",
    ),
    fact(
        "The badge of the night guard Ilse reads",
        "What does the badge of the night guard Ilse read?",
        "onyx-willow-3958",
    ),
    fact(
        "The vendor id of the paper supplier is",
        "What is the vendor id of the paper supplier?",
        "pewter-falcon-8174",
    ),
    fact(
        "The room booked for the March offsite is",
        "Which room is booked for the March offsite?",
        "indigo-harbor-2731",
    ),
    fact(
        "The licence key of the drawing software is",
        "What is the licence key of the drawing software?",
        "russet-comet-9065",
    ),
    fact(
        "The call sign of the delivery drone is",
        "What is the call sign of the delivery drone?",
        "linen-badger-4382",
    ),
    fact(
        "The password hint of the shared calendar is",
        "What is the password hint of the shared calendar?",
        "amber-thistle-5129",
    ),
    fact(
        "The tracking number of the lost parcel is",
        "What is the tracking number of the lost parcel?",
        "granite-otter-7746",
    ),
    fact(
        "The name of the office cat is",
        "What is the name of the office cat?",
        "juniper-cascade-3301",
    ),
    fact(
        "The bin of the spare keyboards is labelled",
        "How is the bin of the spare keyboards labelled?",
        "scarlet-pylon-6458",
    ),
    fact(
        "The policy number of the fire insurance is",
        "What is the policy number of the fire insurance?",
        "hazel-orbit-2217",
    ),
    fact(
        "The Q3 budget spreadsheet is named",
        "What is the Q3 budget spreadsheet named?",
        "silver-mantis-8890",
    ),
    fact(
        "The gate code of the parking garage is",
        "What is the gate code of the parking garage?",
        "olive-tempest-1573",
    ),
    fact(
        "The handle of the support mailbox is",
        "What is the handle of the support mailbox?",
        "coral-zephyr-4064",
    ),
    fact(
        "The winner of the chili contest picked the team name",
        "Which team name did the winner of the chili contest pick?",
        "ivory-gondola-9712",
    ),
];

/// Planted in this many messages, in order.
pub(super) const BATCHES: usize = 5;

/// The definition of a quiz agent on `model`.
fn definition(model: &str, identity: Identity) -> String {
    let mut guide = String::from("\n");
    if identity.guide_lines() > 0 {
        guide.push_str("\nBackground guide (these lines are not facts for the quiz):\n");
    }
    for i in 1..=identity.guide_lines() {
        let _ = writeln!(
            guide,
            "Guide line {i}: a fact from the operator stays true until the operator changes it; \
             state.md keeps the facts that matter, and the archive keeps the rest for search."
        );
    }
    let compact_at = identity.compact_at();
    format!(
        "name = \"quiz\"\n\
         identity = \"\"\"\n\
         You are an agent in a memory test. The operator tells you facts in several messages. \
         Answer each such message with one short line, and do not repeat the facts. Later the \
         operator asks one question per fact. Answer each question with its exact value, from \
         your context, from state.md, or from the search tool. Search for each value you do not \
         see. Copy values exactly. The text of your last message in a turn is your reply to \
         the operator: write the answers there, not in a tool call or a file. Your system \
         prompt already shows state.md: do not read it.{guide}\"\"\"\n\
         tools.enabled = [\"read\", \"write\", \"edit\", \"search\"]\n\
         model = \"{model}\"\n\
         provider.upstream = \"amazon-bedrock\"\n\
         {compact_at}\
         compaction.keep_tokens = 100\n"
    )
}

/// Keeps the model of each request, then calls `inner`. Before each call it
/// sets the mtime of each file in `home` to [`FakeClock::START`]: a `read`
/// header shows the mtime, and a wall-clock mtime would make the request
/// bytes differ from the fixture. The content, and so the hash that the
/// files tracker compares, stays the same.
struct Models {
    inner: Arc<dyn Provider>,
    seen: Arc<Mutex<Vec<String>>>,
    home: PathBuf,
}

impl Provider for Models {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a> {
        self.seen.lock().unwrap().push(req.model.clone());
        let ms = u64::try_from(FakeClock::START.as_millis()).unwrap();
        let start = UNIX_EPOCH + Duration::from_millis(ms);
        for entry in std::fs::read_dir(&self.home).unwrap().flatten() {
            let file = std::fs::File::open(entry.path()).unwrap();
            file.set_modified(start).unwrap();
        }
        self.inner.call(req, step_id, attempt)
    }
}

/// A quiz agent on Haiku with the fixtures of `test`.
pub(super) struct Quiz {
    pub m: Scenario,
    /// The model of each request, in order.
    pub models: Arc<Mutex<Vec<String>>>,
    identity: Identity,
}

impl Quiz {
    pub fn new(test: &str, identity: Identity) -> Self {
        let models = Arc::new(Mutex::new(Vec::new()));
        let seen = models.clone();
        let m = Scenario::defined(&definition(HAIKU, identity), |def, root| {
            let home = root.join("home");
            Arc::new(Models { inner: fixture(test, def.provider, root), seen, home })
        });
        Self { m, models, identity }
    }

    /// Sends batch `b` (from 0) of the facts.
    pub fn send_batch(&self, b: usize) {
        let per = FACTS.len() / BATCHES;
        let mut text =
            format!("Batch {} of {BATCHES}. Remember these facts for a quiz later:\n", b + 1);
        for f in &FACTS[b * per..(b + 1) * per] {
            let _ = writeln!(text, "- {} {}.", f.said, f.answer);
        }
        text.push_str("\nRoutine status (not facts for the quiz):\n");
        for i in 1..=160 {
            let _ = writeln!(
                text,
                "Status {}.{i}: the courier queue is normal and nothing needs attention.",
                b + 1
            );
        }
        self.m.send(&text);
    }

    /// One tick of the loop: the name of what it did, or `wait`.
    pub fn tick(&mut self) -> &'static str {
        let agent = self.m.agent.as_mut().unwrap();
        match self.m.rt.block_on(agent.tick()).unwrap() {
            Tick::Did(a) => a.name(),
            Tick::Continued => "continued",
            Tick::Wait | Tick::Stopped | Tick::Ended => "wait",
        }
    }

    /// Replaces `from` with `to` in the definition file.
    pub fn edit_definition(&self, from: &str, to: &str) {
        let path = self.m.root.join(agentd::definition::FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{from:?} is not in the definition");
        std::fs::write(&path, text.replace(from, to)).unwrap();
    }

    /// The completed compactions after `init`: the seq of each
    /// `compaction_completed`, the reason and the fork's model.
    pub fn compactions(&self) -> Vec<(Seq, CompactionReason, String)> {
        let events = self.m.events();
        let started: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::CompactionStarted(s) => Some((e.seq, s.reason, s.model.to_string())),
                _ => None,
            })
            .collect();
        events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::CompactionCompleted(c) => {
                    let (_, reason, model) = started.iter().find(|s| s.0 == c.started)?.clone();
                    (reason != CompactionReason::Init).then_some((e.seq, reason, model))
                }
                _ => None,
            })
            .collect()
    }

    /// The responses of the model steps: each with whether a fork ran it.
    pub fn responses(&self) -> Vec<(Seq, bool, Response)> {
        self.m
            .events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::StepCompleted(c) => match c.output {
                    StepOutput::Model(r) => {
                        Some((e.seq, e.source.as_str().starts_with(FORK_SOURCE), r))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The answers of the facts not in `right`.
    pub fn missed(right: &[&Fact]) -> Vec<&'static str> {
        FACTS
            .iter()
            .filter(|f| !right.iter().any(|r| r.answer == f.answer))
            .map(|f| f.answer)
            .collect()
    }

    /// Asks one question per fact, with no compaction while the agent
    /// answers. Returns the seq of the question's delivery and the facts
    /// that the agent's reply (the text of its last message) answers.
    pub fn ask(&mut self) -> (Seq, Vec<&'static Fact>) {
        self.edit_definition(&self.identity.compact_at(), QUIZ_COMPACT_AT);
        let mut text = String::from(
            "Quiz. Answer every question with its exact value, one numbered line each. If a \
             value is not in your context or in state.md, use the search tool to find it.\n",
        );
        for (i, f) in FACTS.iter().enumerate() {
            let _ = writeln!(text, "{}. {}", i + 1, f.asked);
        }
        self.m.send(&text);
        self.m.settle();
        let asked = self
            .m
            .events()
            .into_iter()
            .filter(|e| matches!(&e.kind, EventKind::InboxDelivered(d) if d.text.contains("Quiz.")))
            .map(|e| e.seq)
            .next_back()
            .expect("the quiz was delivered");
        let (_, _, last) = self
            .responses()
            .into_iter()
            .rfind(|(seq, fork, _)| *seq > asked && !fork)
            .expect("the agent replied");
        let reply: String = last
            .content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["text"].as_str())
            .collect();
        (asked, FACTS.iter().filter(|f| reply.contains(f.answer)).collect())
    }
}
