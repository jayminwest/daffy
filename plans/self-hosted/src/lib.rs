//! self-hosted, planned in fern.
//!
//! Every declaration is specified (`djinn!`), delegated (`delegate!`) or
//! open (`open!`). `fern todo` says what is owed, and by whom.

use fern_macros::{delegate, open};

mod delegated;

// ----------------------------------------------------------------
// decided
// ----------------------------------------------------------------

/// Where a daffy fleet runs
///
/// 2026-12-14: Daffy shouldn't need exe.dev. Exe.dev will stay an option, but we want a self hosted
/// option for users who cannot run agents on exe.dev. This is not a replacement of exe.dev.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Host {
    /// exe.dev VMs
    ExeDev,
    /// Machines that the user runs
    SelfHosted,
}

/// A secret that some part of daffy needs
///
/// 2026-12-14: fleetd holds every credential, on both hosts. Self-hosted has no host that could
/// hold one, and one path on both hosts is less to build and test than two.
///
/// Cost: a fleet machine that is taken over leaks every key. On exe.dev today it could use them
/// but not read them. We took this trade once already for the GitHub App key (spec/decisions.md I1)
///
/// Removed by this: the `Holder` type and the `holder` question. Who keeps a credential no
/// longer depends on the host
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Credential {
    /// The model provider key
    ModelKey,
    /// Lets an interface post (Slack's bot token). One per interface
    InterfaceToken,
    /// Proves that an event came from the interface (Slack's signing secret). One per interface
    InterfaceSigning,
    /// The token of the operator's push alerts
    Notify,
    /// What a tool backend asks for
    ToolBackend,
    /// The GitHub App's Private key
    GitHubApp,
    // <human>
    // Do we expect every agent to always have ALL of these? NEEDING each agent to have
    // its own slackbot seems like a bad design choice. I understand that this is a daffy
    // decision, not a self-hosting decision but that's the whole point of writing behavior
    // out in code like this.
    // </human>
    //
    // Answered 2026-12-16: one bot for the whole fleet, and no interface is required (`Interface`)
}

// -- Who is asking --
//
// 2026-12-16: a key pair per machine, the same on every host. Replaces exe.dev's edge header
// Signed requests and not mutual TLS: exe.dev's proxy sits between agents and fleetd

/// Works once. `join` takes it by value and there is no `Clone`
pub struct JoinToken(());

/// Made on the machine and never sent. Only the `daffy` user can read it, so tools cannot
pub struct PrivateKey(());

/// All that fleetd keeps. A copy of fleet.db cannot pose as a machine
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PublicKey(());

/// Who a machine can turn out to be
pub enum Caller {
    Agent(Agent),
    Pass(Pass),
}

/// What fleetd knows about a machine's key
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Standing {
    /// Has a join token, no key yet
    Invited,
    Enrolled(PublicKey),
    Revoked,
}

/// What fleetd checks on every request
pub struct Evidence {
    /// The second lock, never enough alone: an agent's tools share its address
    pub from_fleet_network: bool,
    /// `None`: no machine has this name
    pub standing: Option<Standing>,
    pub signature_matches: bool,
    pub recent: bool,
    pub seen_before: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotProven {
    OutsideNetwork,
    UnknownMachine,
    NotEnrolled,
    Revoked,
    BadSignature,
    Stale,
    Replayed,
}

/// The whole rule. Every line has to pass
pub fn proven(e: &Evidence) -> Result<(), NotProven> {
    if !e.from_fleet_network {
        return Err(NotProven::OutsideNetwork);
    }
    match e.standing {
        None => return Err(NotProven::UnknownMachine),
        Some(Standing::Invited) => return Err(NotProven::NotEnrolled),
        Some(Standing::Revoked) => return Err(NotProven::Revoked),
        Some(Standing::Enrolled(_)) => {}
    }
    if !e.signature_matches {
        return Err(NotProven::BadSignature);
    }
    if !e.recent {
        return Err(NotProven::Stale);
    }
    if e.seen_before {
        return Err(NotProven::Replayed);
    }
    Ok(())
}

// -- Which person is asking --
//
// 2026-12-16: the platform team uses the dashboard. Everyone else comes through an app that uses
// daffy as its backend. daffy never assumes which login system an app has

/// What someone may do. Each one includes the ones before it
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Access {
    /// See agents, logs and runs
    Look,
    /// Talk to agents, pause one, run procedures, dispatch tasks
    Work,
    /// Budgets, credentials, grants, definitions, people, the kill switch
    Govern,
}

/// What the team decided about one person
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Grant {
    Allow(Access),
    Block,
}

/// Every grant that matches a person
pub struct Grants {
    pub individual: Option<Grant>,
    /// One per group they are in, if their login says which groups
    pub groups: Vec<Access>,
    /// For all people that one issuer signs for
    pub everyone: Option<Access>,
}

/// The closest grant wins, so one person can get less than their group. `None`: refuse
pub fn person_access(grants: &Grants) -> Option<Access> {
    match grants.individual {
        Some(Grant::Allow(access)) => Some(access),
        Some(Grant::Block) => None,
        None => grants.groups.iter().copied().max().or(grants.everyone),
    }
}

/// One person in one system (Sam in Slack)
pub struct Identity {
    pub issuer: Issuer,
    pub id: String,
}

/// One person in all of them. Grants are on this, so they are set once
pub struct Member {
    pub identities: Vec<Identity>,
}

/// Why we believe two identities are one person. The same email is not a reason
pub enum LinkProof {
    /// They got a code in one and gave it back signed in to the other. Good enough for now, another
    /// proof can replace it
    Code(LinkCode),
    /// An operator linked them on the dashboard
    Operator(Access),
}

/// Works once
pub struct LinkCode(());

/// The most an app can ever do. No `Govern`: that only happens on the dashboard
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ceiling {
    Look,
    Work,
}

/// How an app shows which person it acts for. The platform team sets it, a request cannot
pub enum PersonProof {
    /// Signed by anyone the team trusts: a company's login system, or Slack for its own events
    Signed(Issuer),
    /// The app's word. A breached app can name anyone
    Vouched,
    /// No person, the app acts as itself (a bot, a CI job)
    Itself,
}

/// What a request says about the person
pub enum Person {
    /// fleetd checked the signature, and the team gave this person this access
    Verified(Access),
    /// A name with nothing behind it
    Named,
    Nobody,
}

/// How an app shows it is that app. Any app can send one, not every app could sign its requests
///
/// Shown once, when the platform team adds the app
pub struct AppSecret(());

/// All that fleetd keeps of an `AppSecret`
pub struct SecretHash(());

/// Two can work at once, so a secret is swapped with no downtime
pub struct AppSecrets {
    pub current: SecretHash,
    pub next: Option<SecretHash>,
}

/// An app that uses daffy as its backend
pub struct App {
    pub secrets: AppSecrets,
    pub ceiling: Ceiling,
    pub proof: PersonProof,
}

/// The whole rule for apps. `None`: refuse
pub fn through_app(app: &App, person: &Person) -> Option<Access> {
    let ceiling = match app.ceiling {
        Ceiling::Look => Access::Look,
        Ceiling::Work => Access::Work,
    };
    match (&app.proof, person) {
        (PersonProof::Signed(_), Person::Verified(access)) => Some(ceiling.min(*access)),
        (PersonProof::Vouched, Person::Named) => Some(ceiling),
        (PersonProof::Itself, Person::Nobody) => Some(ceiling),
        // An app cannot offer less proof than it was set up with
        (PersonProof::Signed(_), Person::Named | Person::Nobody)
        | (PersonProof::Vouched, Person::Verified(_) | Person::Nobody)
        | (PersonProof::Itself, Person::Verified(_) | Person::Named) => None,
    }
}

// -- The app bus --
//
// 2026-12-29: an app keeps a log in the shape of `daffy-core::log` and pushes it to fleetd as a
// replica. fleetd reads it as it reads an agent's: the same upcast, the same FTS5 index, the same
// dashboard. One kind for every app, so a new app never recompiles `daffy-core`

/// One thing that happened inside an app. Kind `app_event`, `v` 1 (`core/log.md`, "App events")
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AppEvent {
    pub app: AppName,
    /// The app's release that wrote it, so a digest can compare `vN` with `vN+1`
    pub app_version: String,
    /// The app's own name for the event (`verify_release`, `page_view`), never daffy's
    pub event_type: String,
    /// Ties the events of one conversation, release or check together
    pub thread: Option<Thread>,
    /// Which event or task in daffy caused this one. `None`: the app acted on its own
    pub causation: Option<Causation>,
    /// The app's own fields, at most `limits.app_event_bytes`
    pub data: Data,
}

/// The only kind an app's log holds. Another kind would need a newer `daffy-core` to read it, and
/// `check_versions` would exit 6
pub const APP_KINDS: [&str; 1] = ["app_event"];

/// Which daffy event or task caused this one, and how far it is from a person's ask
///
/// The cap is `plans/factory`'s `MAX_DEPTH`: a wake past it reports and starts nothing
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Causation {
    /// The seq of the event in daffy's log, or the task. `None`: a person, or the app's own clock
    pub from: Option<Seq>,
    /// A person's ask is 0
    pub depth: u8,
}

/// Every way fleetd refuses an app's request. `agentd/replication.md`'s `Reject` says the same for
/// an agent, with `WrongAgent` in place of `WrongApp`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReplicaRefusal {
    /// No app has this secret
    UnknownApp,
    /// The secret is this app's, the name in the path is another app's
    WrongApp,
    /// A kind that is not in `APP_KINDS`
    UnknownKind,
    /// fleetd has rows the app does not: send the whole log, as an agent does
    Behind,
    /// The app sends a row that fleetd has with other bytes
    Diverged,
    /// The app's epoch is older than the replica's (`agentd/replication.md`, "Restore")
    StaleEpoch,
    TooLarge,
    /// The replica is at `REPLICA_BUDGET.replica_bytes`
    Full,
    /// A push that carries a blob, which an app's log has none of
    NoBlobs,
    RateLimited,
    /// A read for a person, and the app may not prove one (`PersonProof`)
    NoPerson,
}

/// What one release of daffy does with a new `(kind, v)`: it ships in two (`core/log.md`, "Schema
/// rollout")
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppEventRelease {
    /// Release N: decodes, upcasts and indexes `app_event`, writes none
    Reads,
    /// Release N+1: reads it and writes it
    Writes,
}

/// Why a release of a new kind is refused
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotRolledOut {
    /// Release N must read the kind before any release writes it, or a rollback of one release
    /// stops at `check_versions`
    CannotRead,
}

/// The two-release rule. A reader always ships first, so release N reads a log N+1 wrote
pub fn app_event_release(reads: bool, writes: bool) -> Result<AppEventRelease, NotRolledOut> {
    match (reads, writes) {
        (true, false) => Ok(AppEventRelease::Reads),
        (true, true) => Ok(AppEventRelease::Writes),
        (false, _) => Err(NotRolledOut::CannotRead),
    }
}

/// The whole rule for a kind an app sends
pub fn app_kind(kind: &str) -> Result<(), ReplicaRefusal> {
    if APP_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(ReplicaRefusal::UnknownKind)
    }
}

/// The paths an app may call. `<app>` is the app's name, and it must be the app the secret names.
/// They mount on fleetd's public port, or behind the auth proxy's app path (`open!`, `app_port`)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExtPath {
    /// `POST /ext/replica/<app>`
    Push,
    /// `GET /ext/replica/<app>/state`
    State,
    /// `GET /ext/replica/<app>/summary`, for an embedded `/agent/` view
    Summary,
    /// `GET /ext/replica/<app>/events?after=<seq>`
    Events,
}

/// What a path checks before any handler runs
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gate {
    /// The app's secret only
    Secret,
    /// The app's secret and a person, and no more than `Look` (`may_look`)
    SecretAndLook,
}

pub fn gate(path: ExtPath) -> Gate {
    match path {
        ExtPath::Push | ExtPath::State => Gate::Secret,
        ExtPath::Summary | ExtPath::Events => Gate::SecretAndLook,
    }
}

/// One push of an app's log: the request an agentd sends, with the app's secret in place of the
/// VM's header, and no `agent.parent` (`agentd/replication.md`, "Push")
pub struct ReplicaPush;

/// What fleetd answers to a push: the seq it stored and that row's hash
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReplicaAnswer {
    pub replicated_seq: Seq,
    pub last_hash: Hash,
}

/// What an app's replica has, as `GET /v1/replica/state` gives it for an agent
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReplicaState {
    pub epoch: u64,
    pub replicated_seq: Seq,
    pub last_hash: Hash,
}

/// What fleetd's bounds look at, before `Replica::accept` checks the rest
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PushSize {
    pub bytes: u64,
    pub events: u32,
    /// The replica's `events` table, as it is now
    pub stored_bytes: u64,
}

/// What one app's replica may take. fleetd keeps an app's replica as it keeps an agent's
pub struct ReplicaBudget {
    /// Bytes in one push
    pub push_bytes: u64,
    /// Events in one push
    pub push_events: u32,
    /// Bytes of the replica's events. Over it fleetd refuses and alerts
    pub replica_bytes: u64,
}

pub const REPLICA_BUDGET: ReplicaBudget = ReplicaBudget {
    push_bytes: 1024 * 1024,
    push_events: 500,
    replica_bytes: 2 * 1024 * 1024 * 1024,
};

/// How many of a `Call` an app has made in the windows a `RateLimit` counts
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Counts {
    pub pushes_this_minute: u32,
    pub pushes_today: u32,
    pub reads_this_minute: u32,
}

/// What one app may do, so a broken app fills neither the fleet's disk nor its CPU
pub struct RateLimit {
    pub pushes_per_minute: u32,
    pub pushes_per_day: u32,
    pub reads_per_minute: u32,
}

pub const RATE_LIMIT: RateLimit = RateLimit {
    pushes_per_minute: 60,
    pushes_per_day: 20_000,
    reads_per_minute: 600,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Call {
    Push,
    Read,
}

/// The whole rule for one push's size
pub fn within(budget: &ReplicaBudget, size: PushSize) -> Result<(), ReplicaRefusal> {
    if size.bytes > budget.push_bytes || size.events > budget.push_events {
        return Err(ReplicaRefusal::TooLarge);
    }
    if size.stored_bytes >= budget.replica_bytes {
        return Err(ReplicaRefusal::Full);
    }
    Ok(())
}

/// The whole rule for one rate limit
pub fn allowed(call: Call, counts: Counts, limit: &RateLimit) -> Result<(), ReplicaRefusal> {
    match call {
        Call::Push if counts.pushes_this_minute >= limit.pushes_per_minute => {
            Err(ReplicaRefusal::RateLimited)
        }
        Call::Push if counts.pushes_today >= limit.pushes_per_day => {
            Err(ReplicaRefusal::RateLimited)
        }
        Call::Read if counts.reads_this_minute >= limit.reads_per_minute => {
            Err(ReplicaRefusal::RateLimited)
        }
        Call::Push | Call::Read => Ok(()),
    }
}

/// Which of an app's two secrets a request presented. Two work at once, so a swap has no downtime
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SecretSlot {
    Current,
    Next,
}

/// `None`: no secret of this app matches
pub fn slot(secrets: &AppSecrets, presented: &AppSecret) -> Option<SecretSlot> {
    if opens(&secrets.current, presented) {
        return Some(SecretSlot::Current);
    }
    match &secrets.next {
        Some(next) if opens(next, presented) => Some(SecretSlot::Next),
        Some(_) | None => None,
    }
}

/// Promote `next` to `current` and forget the one it replaces
pub fn rotate(secrets: AppSecrets) -> AppSecrets {
    AppSecrets { current: secrets.next.unwrap_or(secrets.current), next: None }
}

/// Only the platform team: an app cannot replace its own secret
pub fn may_rotate(who: Access) -> bool {
    who == Access::Govern
}

/// What an embedded `/agent/` view may read from an app's replica
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LookRead {
    /// Versions, counts, the last event, lag
    Summary,
    /// Events after a seq, at most `LOOK_EVENTS` of them
    Events { after: Seq, limit: u16 },
}

/// How many events one `LookRead::Events` gives
pub const LOOK_EVENTS: u16 = 200;

/// What a `LookRead` answers
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LookAnswer {
    Summary(LookSummary),
    /// Oldest first, at most `LOOK_EVENTS`
    Events(Vec<AppEvent>),
}

/// What a summary says about an app's replica
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LookSummary {
    pub app: AppName,
    /// The app's newest release, from its last `app_event`
    pub app_version: Option<String>,
    pub replicated_seq: Seq,
    pub last_hash: Hash,
    /// `now` minus the last event's `ts`
    pub lag_ms: u64,
}

/// A read never does more than look, whatever the app's ceiling. `Err`: no person, or no app
pub fn may_look(app: &App, person: &Person) -> Result<Access, ReplicaRefusal> {
    through_app(app, person)
        .map(|access| access.min(Access::Look))
        .ok_or(ReplicaRefusal::NoPerson)
}

/// Everything fleetd knows before it writes a push
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ExtPush {
    /// The app the secret named
    pub sent: AppName,
    /// The app in the path
    pub named: AppName,
    /// `None`: no secret of any app matches
    pub secret: Option<SecretSlot>,
    pub counts: Counts,
    pub size: PushSize,
}

/// One app cannot read or write another's replica
pub fn scoped(sent: &AppName, named: &AppName) -> Result<(), ReplicaRefusal> {
    if sent == named { Ok(()) } else { Err(ReplicaRefusal::WrongApp) }
}

/// The app's own checks, then `Replica::accept` does the rest as for an agent: epoch, `after` and
/// contiguous seqs (`agentd/replication.md`, "Push")
pub fn ext_accept(facts: &ExtPush) -> Result<(), ReplicaRefusal> {
    if facts.secret.is_none() {
        return Err(ReplicaRefusal::UnknownApp);
    }
    scoped(&facts.sent, &facts.named)?;
    allowed(Call::Push, facts.counts, &RATE_LIMIT)?;
    within(&REPLICA_BUDGET, facts.size)
}

// -- Interfaces --
//
// 2026-12-16: Slack is the first interface, not a special one. A fleet with none still works,
// through the API and the `daffy` command

/// All that daffy knows about an interface. If Slack needs more than this, this is wrong
pub trait Interface {
    /// What people see: the team picks the name and picture
    fn face(&self) -> &Face;
    /// Its limit and its proof of who is asking, the same rules as any other app
    fn app(&self) -> &App;
    /// `None`: not meant for the fleet
    fn receive(&self, event: &Request) -> Option<Message>;
    fn deliver(&self, to: &Conversation, from: &Agent, text: &Text) -> Result<(), Refused>;
}

/// One per interface for the whole fleet, never one per agent
pub struct Face {
    pub name: String,
    pub picture: Option<String>,
}

pub struct Message {
    pub from: Person,
    pub to: Addressed,
    pub conversation: Conversation,
    pub text: Text,
}

/// Every hint of which agent a message is for
pub struct Addressed {
    /// The message names it
    pub named: Option<Agent>,
    /// It already answers in this conversation
    pub answering: Option<Agent>,
    /// The team set it up for this place (a Slack channel)
    pub resident: Option<Agent>,
}

/// Which agent gets the message. `None`: ask the person, never guess
pub fn route(to: &Addressed) -> Option<&Agent> {
    to.named.as_ref().or(to.answering.as_ref()).or(to.resident.as_ref())
}

/// An agent to agent message. Goes through fleetd and no interface, the dashboard shows it
pub struct Between {
    pub from: Agent,
    pub to: Agent,
    pub text: Text,
}

/// An agent can do what its furthest reaching tool can do
pub fn agent_access(tools: &[Access]) -> Access {
    tools.iter().copied().max().unwrap_or(Access::Look)
}

/// You can only talk to an agent that can do no more than you can. Also when an agent is asking
///
/// 2026-12-16: not checked per action, that would trust an agent to remember who asked for what
pub fn may_talk_to(asker: Access, agent: Access) -> bool {
    asker >= Access::Work && asker >= agent
}

/// Who wants a machine made or removed
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AskedBy {
    /// fleetd on its own
    Fleetd,
    Someone(Access),
}

pub fn may_create(lifetime: Lifetime, by: AskedBy) -> bool {
    match lifetime {
        Lifetime::Pass => by == AskedBy::Fleetd,
        Lifetime::Durable => by == AskedBy::Someone(Access::Govern),
    }
}

/// The same people who may create it
pub fn may_remove(lifetime: Lifetime, by: AskedBy) -> bool {
    may_create(lifetime, by)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Disk {
    Gone,
    /// fleetd has no permission to delete it sooner, so a bug or a wrong click can't
    KeptFor { days: u16 },
}

/// `keep_days`: the team's setting, 30 unless they change it
pub fn disk_after(removed: Lifetime, keep_days: u16) -> Disk {
    match removed {
        Lifetime::Pass => Disk::Gone,
        Lifetime::Durable => Disk::KeptFor { days: keep_days },
    }
}

/// What the cloud says about a machine
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CloudSays {
    Running,
    StoppedOrGone,
    NoAnswer,
}

/// What the machine's `reporter` says about agentd
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReporterSays {
    Fine,
    OutOfMemory,
    Crashed,
    Nothing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Signs {
    pub cloud: CloudSays,
    pub reporter: ReporterSays,
    pub removed_by_fleetd: bool,
}

/// Why an agent went quiet
///
/// 2026-12-16: warren read every failure as the same one and retried the wrong things. To add detail,
/// add a cause: nothing builds until `response` says what to do about it
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cause {
    Removed,
    MachineLost,
    OutOfMemory,
    Crashed,
    /// agentd runs but doesn't get through to fleetd
    CutOff,
    /// We don't know, and say so
    Unknown,
}

pub fn cause(signs: Signs) -> Cause {
    match (signs.cloud, signs.reporter) {
        (CloudSays::NoAnswer, _) => Cause::Unknown,
        (CloudSays::StoppedOrGone, _) if signs.removed_by_fleetd => Cause::Removed,
        (CloudSays::StoppedOrGone, _) => Cause::MachineLost,
        (CloudSays::Running, ReporterSays::OutOfMemory) => Cause::OutOfMemory,
        (CloudSays::Running, ReporterSays::Crashed) => Cause::Crashed,
        (CloudSays::Running, ReporterSays::Fine) => Cause::CutOff,
        (CloudSays::Running, ReporterSays::Nothing) => Cause::Unknown,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnDeath {
    Nothing,
    /// And alert. `recovery` decides how
    Recover,
    /// The machine restarts agentd itself
    AlertIfItRepeats,
    /// And touch nothing
    Alert,
}

pub fn response(cause: Cause) -> OnDeath {
    match cause {
        Cause::Removed => OnDeath::Nothing,
        Cause::MachineLost => OnDeath::Recover,
        Cause::OutOfMemory | Cause::Crashed => OnDeath::AlertIfItRepeats,
        Cause::CutOff | Cause::Unknown => OnDeath::Alert,
    }
}

/// The event we keep
pub struct Death {
    pub agent: Agent,
    pub at: Time,
    pub cause: Cause,
    pub signs: Signs,
    /// Word for word what the cloud and the reporter said, also what we don't understand yet. A cause
    /// we add later can then be found in old deaths
    pub raw: Vec<Text>,
    pub last_logs: Text,
}

/// All that runs on an agent's machine. When memory runs out the first in this list is killed first
///
/// 2026-12-16: no fixed limit per child, an agent may use all that is free. Only a full machine kills
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Occupant {
    /// A command or a build
    Tool,
    Subsession,
    Subagent,
    Agent,
    Reporter,
}

/// Memory that nothing else can take, so these two can always say what happened
pub fn has_reserve(occupant: Occupant) -> bool {
    occupant >= Occupant::Agent
}

/// Told to the agent that started it, so it can try a smaller job or ask for a bigger machine
pub struct Killed {
    pub occupant: Occupant,
    pub at: Time,
    pub memory: Bytes,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Bytes(pub u64);

/// What the `reporter` measures for the machine, and for each `Occupant` on it
pub struct Usage {
    pub at: Time,
    pub memory: Bytes,
    pub memory_peak: Bytes,
    pub cpu_millis: u64,
    pub disk_read: Bytes,
    pub disk_written: Bytes,
    /// How long work stood still for lack of memory. Shows trouble before anything is killed
    pub memory_stall_millis: u64,
}

/// What fleetd keeps, and what happens to it when fleetd can't be reached for a while
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Record {
    /// A death, a kill, an approval
    Event,
    /// A `Usage`
    Reading,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WhenUnreachable {
    KeepAndSendLater,
    Drop,
}

pub fn when_unreachable(record: Record) -> WhenUnreachable {
    match record {
        Record::Event => WhenUnreachable::KeepAndSendLater,
        Record::Reading => WhenUnreachable::Drop,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Store {
    FleetDb,
    /// A file of its own, so a flood of readings can't slow down or fill `fleet.db`
    MetricsDb,
}

pub fn store(record: Record) -> Store {
    match record {
        Record::Event => Store::FleetDb,
        Record::Reading => Store::MetricsDb,
    }
}

/// The team can change both
pub struct KeepReadings {
    pub every_one_days: u16,
    pub hourly_days: u16,
}

pub const KEEP_READINGS: KeepReadings = KeepReadings { every_one_days: 7, hourly_days: 365 };

/// Lets another monitoring system read the readings, in the Prometheus format
pub enum MetricsEndpoint {
    /// Until the team turns it on
    Off,
    /// Read only, with a secret like any other app
    On(AppSecrets),
}

/// Where an agent's machine may want to connect to
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Fleetd,
    /// `listed`: on the team's list of approved sites
    Internet { listed: bool },
    /// They talk through fleetd
    OtherAgent,
    /// `opened`: an admin opened this address for this agent
    InternalNetwork { opened: bool },
    /// The cloud's own address on every machine, it can hand out cloud permissions
    CloudControl,
}

/// 2026-12-16: the list is off by default. Agents need package registries, docs and search, so it
/// would break them all the time
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InternetRule {
    Open,
    ListedOnly,
}

pub fn may_connect(to: Target, internet: InternetRule) -> bool {
    match to {
        Target::Fleetd => true,
        Target::Internet { listed } => internet == InternetRule::Open || listed,
        Target::InternalNetwork { opened } => opened,
        Target::OtherAgent | Target::CloudControl => false,
    }
}

/// Who holds an agent's machine to `may_connect`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Enforcer {
    /// Outside the machine, so an agent that took over its machine can't switch it off
    Network,
    /// Inside it, the network never sees this traffic. So the machine has no cloud permissions either
    Machine,
}

pub fn enforcer(to: Target) -> Enforcer {
    match to {
        Target::CloudControl => Enforcer::Machine,
        _ => Enforcer::Network,
    }
}

/// Nothing connects in to an agent's machine, it calls fleetd
pub const OPEN_PORTS: [u16; 0] = [];

/// A release of daffy, in order
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Version(pub u32);

/// An admin said yes to this version. Without one nothing updates
pub struct Rollout {
    pub version: Version,
}

/// The order of a rollout. It stops at the first machine that goes back
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Wave {
    FleetMachine,
    /// One agent, to see if it works
    Trial,
    Rest,
}

/// Whether agentd is between two steps. agentd says so, the agent (the model) has no part in this
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Moment {
    Safe,
    Busy { waited_minutes: u16 },
}

/// After this the updater goes ahead. The log is saved as it goes, so the agent loses one step at most
pub const LONGEST_WAIT_MINUTES: u16 = 60;

/// What the `updater` looks at. It checks the signature itself and doesn't take fleetd's word
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Offer {
    pub version: Version,
    pub signed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Update {
    Switch,
    WaitForAgentd,
    /// Not signed, or too old: it may have holes we know of
    Refuse,
}

/// The `updater` is a process of its own. agentd can't do this: a broken one can't put the old one
/// back, and what reads the model's output must not control the machine
///
/// `previous`: the version before the one that runs. Further back needs an admin on the machine
pub fn update(offer: Offer, previous: Version, agentd: Moment) -> Update {
    if !offer.signed || offer.version < previous {
        return Update::Refuse;
    }
    match agentd {
        Moment::Busy { waited_minutes } if waited_minutes < LONGEST_WAIT_MINUTES => {
            Update::WaitForAgentd
        }
        Moment::Safe | Moment::Busy { .. } => Update::Switch,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AfterSwitch {
    Keep,
    /// And stop the rollout
    GoBack,
}

pub fn after_switch(healthy: bool) -> AfterSwitch {
    if healthy { AfterSwitch::Keep } else { AfterSwitch::GoBack }
}

/// Where the backups go. The team picks, anything that speaks the S3 protocol
pub struct BackupLocation(());

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BackupHealth {
    Good,
    /// Runs anyway, so that trying daffy out stays easy. Keeps warning
    NoLocation,
    /// Changes don't arrive there any more
    Behind { seconds: u32 },
    /// The latest one is not complete
    Damaged,
}

/// Changes go out every few seconds, so more than this is a fault
pub const BACKUP_BEHIND_SECONDS: u32 = 60;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Notice {
    None,
    Warning,
    Alert,
}

pub fn backup_notice(health: BackupHealth) -> Notice {
    match health {
        BackupHealth::Good => Notice::None,
        BackupHealth::NoLocation => Notice::Warning,
        BackupHealth::Behind { seconds } if seconds <= BACKUP_BEHIND_SECONDS => Notice::None,
        BackupHealth::Behind { .. } | BackupHealth::Damaged => Notice::Alert,
    }
}

/// Encrypted on the fleet machine, only the `RecoveryKey` opens it. The storage never sees inside
pub struct Backup {
    pub taken: Time,
    pub sealed: Vec<u8>,
}

/// A fleet that came back from a backup. Only the admin who restored it can sign in
///
/// The backup can be older than the last block, so someone could have access again
pub struct Restored {
    pub backup_taken: Time,
}

/// The admin looked at who has access. `reopen` needs one, so this step can't be skipped
pub struct AccessConfirmed {
    pub by: Operator,
}

/// How many fleetds a fleet runs
///
/// 2026-12-16: one. A few hundred agents at a time is the most we expect for a long while, not load
/// tested yet. If it dies, `restore` or its old disk brings it back and agents wait
///
/// Only fleetd touches `fleet.db`, so if one is not enough the change stays inside fleetd
pub const FLEETDS: u8 = 1;

/// What is left when a machine is lost
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Survivors {
    /// The cloud says the old machine is stopped. Unreachable is not stopped
    pub stopped: bool,
    /// Everything, also work that was not pushed
    pub disk: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Recovery {
    /// It may still run, and two of one agent is worse than none. Alert and look again
    Wait,
    /// A new machine takes the old disk, nobody has to ask
    MoveDisk,
    /// Only fleetd's copy of the log is left and the files are gone, so an admin decides
    AskAdmin,
    /// The procedure's own `on_lost` decides: resume, restart or fail (K5 in spec/decisions.md)
    OnLost,
}

pub fn recovery(lifetime: Lifetime, left: Survivors) -> Recovery {
    match (lifetime, left.stopped, left.disk) {
        (Lifetime::Pass, _, _) => Recovery::OnLost,
        (Lifetime::Durable, false, _) => Recovery::Wait,
        (Lifetime::Durable, true, true) => Recovery::MoveDisk,
        (Lifetime::Durable, true, false) => Recovery::AskAdmin,
    }
}

/// The old machine's key is cancelled. A replacement can't be made without one of these, so the old
/// machine is refused if it comes back
pub struct Revoked(());

/// All that fleetd can ask a machine. There is no way to send it a command
///
/// 2026-12-16: this limits fleetd, not the agent. An agent runs what it likes on its own machine
pub enum Question {
    /// Is agentd running, and how did it last stop?
    UnitState,
    LastLogs { lines: u16 },
    ListFiles(FilePath),
    ReadFile(FilePath),
}

/// From the machine's `reporter`: its own process, so it still answers when agentd is dead.
/// It calls fleetd, so the machine needs no open port
pub enum Report {
    UnitState(Text),
    Logs(Text),
    Files(Vec<FilePath>),
    File(Vec<u8>),
}

/// What an agent gets back from a tool, always at once. It never waits for a person
///
/// 2026-12-16: we don't constrain an agent more than this. Only `Govern` asks, the rest just runs
pub enum ToolAnswer {
    Ran(Output),
    /// Not done. fleetd opened the request itself, the agent carries on
    Asked(ApprovalId),
}

/// Does this tool call run now, or does fleetd open a request for a person?
pub fn needs_person(action: Access) -> bool {
    action == Access::Govern
}

/// Asking for the same thing twice gives the same one
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ApprovalId(());

/// What a person sees, and exactly what runs if they say yes. The agent cannot change it after
pub struct Approval {
    pub id: ApprovalId,
    pub agent: Agent,
    pub call: ToolCall,
}

/// Arrives in the agent's inbox like any other message
pub enum Decision {
    /// fleetd ran it, the agent doesn't call again
    Approved(Output),
    Rejected(Text),
}

pub fn may_decide(who: Access) -> bool {
    who == Access::Govern
}

/// The text of a procedure, so a changed script is another version
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ScriptHash(());

/// An admin vouched that anyone with `Work` may run this script, with any input
pub struct Opened {
    pub script: ScriptHash,
}

/// `needs`: the furthest reaching thing the procedure does
pub fn may_run(asker: Access, needs: Access, script: &ScriptHash, opened: Option<&Opened>) -> bool {
    // A changed script closes it again
    let is_open = opened.is_some_and(|o| o.script == *script);
    asker >= Access::Work && (asker >= needs || is_open)
}

/// Who may open a procedure to everyone with `Work`
pub fn may_open(who: Access) -> bool {
    who == Access::Govern
}

/// Who may resume an agent that someone paused. A stop by `Govern` stays a stop
pub fn may_resume(paused_by: Access, who: Access) -> bool {
    who >= Access::Work && who >= paused_by
}

// -- Credentials --
//
// 2026-12-16: encrypted in fleet.db, with the master key outside it. A copied disk or a leaked
// backup opens nothing

/// What can be done with a stored credential. There is no `Read`, nobody gets one back
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CredentialAction {
    Add,
    Replace,
    Destroy,
    /// Attach it to a request that goes there
    SendTo(Destination),
    /// Check that an event came from the interface it claims
    CheckEvent,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Destination {
    ModelProvider,
    Interface,
    PushService,
    ToolBackend,
    GitHub,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Actor {
    Person(Access),
    Fleetd,
}

/// The one thing each credential is for
pub fn purpose(credential: Credential) -> CredentialAction {
    match credential {
        Credential::ModelKey => CredentialAction::SendTo(Destination::ModelProvider),
        Credential::InterfaceToken => CredentialAction::SendTo(Destination::Interface),
        Credential::InterfaceSigning => CredentialAction::CheckEvent,
        Credential::Notify => CredentialAction::SendTo(Destination::PushService),
        Credential::ToolBackend => CredentialAction::SendTo(Destination::ToolBackend),
        Credential::GitHubApp => CredentialAction::SendTo(Destination::GitHub),
    }
}

/// The whole rule for the store
pub fn may_touch(actor: Actor, action: CredentialAction, credential: Credential) -> bool {
    use CredentialAction::{Add, CheckEvent, Destroy, Replace, SendTo};
    match (actor, action) {
        (Actor::Person(access), Add | Replace | Destroy) => access == Access::Govern,
        // No person can use one, only give one
        (Actor::Person(_), SendTo(_) | CheckEvent) => false,
        (Actor::Fleetd, SendTo(_) | CheckEvent) => action == purpose(credential),
        // fleetd asks for these (`AddInterface`), the keeper gets them from the service
        (Actor::Fleetd, Add | Replace | Destroy) => {
            matches!(credential, Credential::InterfaceToken | Credential::InterfaceSigning)
        }
    }
}

/// The fleet machine runs three processes, each as its own user
///
/// 2026-12-16: the only one that faces the internet holds nothing worth stealing. The keeper opens
/// the credentials and has no port. A taken over fleetd can misuse a credential while it lasts, but
/// not steal one
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Process {
    /// Ends HTTPS, signs people in, passes on only what `auth_proxy` lets through. Small, so that
    /// it can be read closely
    AuthProxy,
    Fleetd,
    Keeper,
}

/// Who can connect to a process
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// People need no VPN. A team that has one can turn this into `PrivateNetwork`
    Internet,
    PrivateNetwork,
    /// Only fleetd, on the same machine
    Fleetd,
}

pub fn reach(process: Process, internet: bool) -> Reach {
    match process {
        Process::AuthProxy if internet => Reach::Internet,
        // For fleetd: agents' machines, and the auth proxy
        Process::AuthProxy | Process::Fleetd => Reach::PrivateNetwork,
        Process::Keeper => Reach::Fleetd,
    }
}

/// What the auth proxy makes of a request before fleetd sees any of it
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arrival {
    SignedInOperator,
    /// With a valid secret
    App,
    /// Slack's events, a procedure's trigger. Their signature is checked behind the proxy
    KnownEventPath,
    SignIn,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Passage {
    ToFleetd,
    /// The proxy answers, fleetd never sees it
    AnswerHere,
    NotFound,
}

pub fn auth_proxy(arrival: Arrival) -> Passage {
    match arrival {
        Arrival::SignedInOperator | Arrival::App | Arrival::KnownEventPath => Passage::ToFleetd,
        Arrival::SignIn => Passage::AnswerHere,
        Arrival::Other => Passage::NotFound,
    }
}

/// Ask for the passkey again, and fleetd checks it itself: a taken over proxy can borrow a session
/// but not a passkey
pub fn needs_fresh_passkey(action: Access) -> bool {
    action == Access::Govern
}

/// The fleet's public name. Passkeys are tied to it: rename the fleet and every operator enrols again
pub struct FleetName(());

/// For the auth proxy's HTTPS
pub enum Certificate {
    /// The proxy gets and renews one itself
    Automatic,
    /// The team brings its own
    Given(FilePath),
}

/// Who can read the master key, so who can open a `Sealed`
pub fn opens(process: Process) -> bool {
    match process {
        Process::Keeper => true,
        Process::Fleetd | Process::AuthProxy => false,
    }
}

/// What locks the master key on the fleet machine's disk
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MasterLock {
    /// The fleet machine's security chip. A copied disk doesn't open anywhere else
    Tpm,
    /// Nothing but file permissions. A copied disk opens
    PlainFile,
}

/// Why the keeper doesn't start: no TPM, and nobody accepted a `PlainFile`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NoTpm;

/// Which lock the keeper starts with. The weaker one only if the operator said so
pub fn master_lock(has_tpm: bool, plain_file_accepted: bool) -> Result<MasterLock, NoTpm> {
    match (has_tpm, plain_file_accepted) {
        (true, _) => Ok(MasterLock::Tpm),
        (false, true) => Ok(MasterLock::PlainFile),
        (false, false) => Err(NoTpm),
    }
}

/// Opens the store on a new fleet machine. Shown once at setup, daffy keeps no copy
pub struct RecoveryKey(());

/// All that the keeper can be asked
pub enum KeeperRequest {
    /// From the `daffy` command, straight to the keeper and never through fleetd
    Store(Credential, Plaintext),
    /// The keeper talks to the service itself and stores what it hands out
    AddInterface(InterfaceName),
    Destroy(Credential),
    /// Attach the credential and send it to its `purpose`, nowhere else
    Send(Credential, Outgoing),
    CheckEvent(InterfaceName, Request),
}

/// All that the keeper can answer. No variant holds a credential
pub enum KeeperAnswer {
    Done,
    Response(Response),
    EventIsReal(bool),
    Refused(Refused),
}

/// A credential in the clear. Only the keeper ever holds one. No `Clone` and no `Debug`, so it cannot be copied or logged
pub struct Plaintext(());

/// What is in fleet.db
pub struct Sealed {
    /// Sealed in with the bytes, so a row swapped for another one doesn't open
    pub credential: Credential,
    /// Which master key opens it, so the master key can be replaced too
    pub master: MasterVersion,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MasterVersion(pub u32);

/// One per action, refused ones too. It has no field that could hold the credential
pub struct AuditLine {
    pub actor: Actor,
    pub action: CredentialAction,
    pub credential: Credential,
    pub allowed: bool,
}

/// How long a machine lives, which decides how it is placed
///
/// 2026-12-14: agents and procedure passes are both machines but they do not behave alike, so
/// every machine question has to be answered for both
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lifetime {
    /// An agent's machine. Placed once, lives for months, its disk matters
    Durable,
    /// One pass of a procedure. Made on a trigger, removed at the end, can arrive in bursts
    Pass,
}

/// A machine that runs one agent, or one pass of a procedure
///
/// 2026-12-14: a machine is a VM, on both hosts. Nothing in agentd changes. Whatever runs the VM
/// holds it to its memory.
///
/// The exe.dev image has no kernel of its own (nix/exe-dev.nix), so self-hosted needs a second boot
/// config. The rest of the NixOS system is the same
///
/// Not a pod: warren's pod security rested on users and capabilities and broke twice (a node
/// upgrade, gVisor). Daffy rests on users, units and firewall rules far more than warren did
///
/// Subagents and subsessions are not machines. They run inside their parent's machine
pub struct Machine;

/// What makes the machines of a self-hosted fleet
///
/// 2026-12-16: the cloud driver comes first, on AWS. One machine is one cloud VM and the cloud picks
/// the hardware, so there is no scheduler to write. A box at home may come later and must not be a
/// major overhaul.
///
/// What keeps us from overfitting to AWS:
///     a driver is only `create`, `remove` and `machines`
///     no AWS word in `MachineSpec`, `Machine` or `Refused` (no instance types, no ARNs)
///     who is asking, credentials and ingress never depend on an AWS service
///     exe.dev goes through the same three, so there are two drivers from the start
///
/// No Kubernetes yet. Look again when a user shows up who already has a cluster
///
/// Watch: Agent Substrate (github.com/agent-substrate/substrate, CNCF sandbox). It snapshots idle
/// agents off Kubernetes workers and restores them on the next call. Its APIs are still changing
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Driver {
    /// One cloud VM per machine. Built first
    Aws,
    /// VMs on computers the user owns. Not built until someone needs it
    ///
    /// To decide then: which node gets a machine, how fleetd asks a node for a VM, and what makes
    /// the VM (QEMU is the likely answer, our NixOS tests already boot under it)
    OwnNodes,
}

// ----------------------------------------------------------------
// placeholders
// ----------------------------------------------------------------

/// A request that reached fleetd
pub struct Request;
/// An agent's name
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Agent;
/// An app's name, as the platform team added it and as the path and the secret both say it
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AppName;
/// A position in a log
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Seq;
/// A row hash, as the wire holds it (`sha256:` and 64 hex characters)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hash;
/// Ties the events of one conversation, release or check together
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Thread;
/// The app's own JSON, never decoded by daffy
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Data;
/// What the team calls an interface
pub struct InterfaceName;
/// Where a conversation happens, in the interface's own terms (a Slack thread)
pub struct Conversation;
/// What was said
pub struct Text;
/// One pass of a procedure's run
pub struct Pass;
/// A person on the platform team who may use the dashboard
pub struct Operator {
    pub access: Access,
}
/// How an operator logs in, on every host. No password to leak or phish
pub struct Passkey;
/// Works once. Only `daffy` on the fleet machine prints one, so that machine is the root of trust
pub struct EnrolLink(());
/// Who signs for a person, and how fleetd checks it
pub struct Issuer;
/// What a new machine must be (role, size, build, `Lifetime`)
pub struct MachineSpec;
/// When something happened
pub struct Time;
/// A path on an agent's machine, only inside what the agent itself can read
pub struct FilePath;
/// A tool and its full input
pub struct ToolCall;
/// A request that leaves the fleet, without its credential
pub struct Outgoing;
/// What came back
pub struct Response;
/// What a command printed and how it ended
pub struct Output;
/// Why the host didn't do what fleetd asked
pub struct Refused;

// ----------------------------------------------------------------
// agreed, not built
// ----------------------------------------------------------------

delegate! {
    /// Swap a join token for a place in the fleet
    pub fn join(token: JoinToken, key: PublicKey) -> Result<Caller, NotProven>;

    /// Gather the `Evidence` for a request, then `proven` decides
    pub fn caller(request: &Request) -> Result<Caller, NotProven>;

    /// Swap a one-time link for a place on the platform team
    pub fn enrol(link: EnrolLink, passkey: Passkey) -> Result<Operator, Refused>;

    /// Which operator sent this request to the dash?
    ///
    /// `None`: refuse the request
    pub fn operator(request: &Request) -> Option<Operator>;

    /// Which app sent this request? Matches its `AppSecret` against the hashes we keep
    ///
    /// `None`: refuse the request
    pub fn app(request: &Request) -> Option<App>;

    /// Whether `presented` is `kept`'s secret. A hash, compared in constant time, never the secret
    pub fn opens(kept: &SecretHash, presented: &AppSecret) -> bool;

    /// Write one push of an app's log into its replica: `ext_accept`, then
    /// `Replicas::find_or_create` opens `replicas/<app>.db` and `Replica::accept` checks and writes
    /// it, as for an agent
    pub fn push(app: &App, push: ReplicaPush) -> Result<ReplicaAnswer, ReplicaRefusal>;

    /// What an app's replica has, as `GET /v1/replica/state` gives it for an agent
    pub fn state(app: &App) -> Result<ReplicaState, ReplicaRefusal>;

    /// A `Ceiling::Look` read for an embedded `/agent/` view. `may_look` first
    pub fn look(app: &App, person: &Person, read: LookRead) -> Result<LookAnswer, ReplicaRefusal>;

    /// Make two identities one person, for good
    pub fn link(a: Identity, b: Identity, proof: LinkProof) -> Result<Member, Refused>;

    /// Create a machine, for a pass or for an agent. `may_create` first
    ///
    /// exe.dev:
    ///     `new` through the `daffy-exe-proc` integration
    ///
    /// self-hosted:
    ///     the `Driver`. Aws: launch an instance
    pub fn create(host: Host, spec: &MachineSpec) -> Result<Machine, Refused>;

    /// Remove a machine that fleetd made. `may_remove` first, and `disk_after` says what stays
    ///
    /// exe.dev:
    ///     `rm` through `daffy-exe-proc`, only for machines with its tag and fleetd name
    ///
    /// self-hosted:
    ///     the `Driver`. Aws: terminate the instance, only one that fleetd tagged
    pub fn remove(host: Host, machine: &Machine) -> Result<(), Refused>;

    /// All machines of the fleet and whether it runs
    ///     fleetd polls this to tell a stopped machine from a silent agent
    ///
    /// exe.dev:
    ///     `ls` through `daffy-exe-api` integration
    ///
    /// self-hosted:
    ///     the `Driver`. Aws: list the instances with the fleet's tag
    pub fn machines(host: Host) -> Result<Vec<Machine>, Refused>;

    /// Cancel a lost machine's key
    pub fn revoke(lost: &Machine) -> Revoked;

    /// Bring an agent back on a new machine, as `recovery` decided
    pub fn replace(agent: &Agent, how: Recovery, old: Revoked) -> Result<Machine, Refused>;

    /// Ask a machine's reporter. `None`: it didn't answer, so only the `Driver` knows more
    pub fn ask(machine: &Machine, question: Question) -> Option<Report>;

    /// Bring the fleet back on a new fleet machine when the old disk is gone too
    pub fn restore(backup: Backup, key: RecoveryKey) -> Result<Restored, Refused>;

    /// Let everyone sign in again after a restore
    pub fn reopen(fleet: Restored, confirmed: AccessConfirmed);

    /// Open the store on a new fleet machine, then lock the master key to that machine
    pub fn recover(key: RecoveryKey) -> Result<MasterLock, Refused>;
}

// ----------------------------------------------------------------
// open
// ----------------------------------------------------------------

open! {
    // -- The app bus -------------------------------------------------------

    /// Which port serves an app's replica push and read?
    ///
    /// proposed:
    ///     the public port, where a procedure's trigger URL already arrives; on a self-hosted
    ///     fleet the auth proxy passes an app through (`Arrival::App`)
    ///     this widens the public port's charter, which today is Slack's alone (`fleetd/auth.md`)
    decision app_port;

    /// How long does fleetd keep one app's events?
    ///
    /// proposed:
    ///     until the app purges them, and never past `REPLICA_BUDGET.replica_bytes`
    ///     fleetd deletes no app's row on its own
    decision app_retention;

    /// May an app purge an event at or after its head?
    ///
    /// proposed:
    ///     yes. An agent may not, because its cached context would change (`core/log.md`,
    ///     invariant 12); an app's replica has no context
    decision app_purge_after_head;

    /// Are these the right bounds?
    ///
    /// proposed:
    ///     one push of 1 MB and 500 events, 60 pushes a minute, 2 GB a replica
    decision replica_budget;

    /// Who promotes `next` to `current`, and when?
    ///
    /// proposed:
    ///     the platform team, on the dashboard, once the app runs with the new secret
    ///     no clock: a swap that depends on a timer fails at the worst moment
    decision secret_rotation;

    /// Does an embedded `/agent/` view read fleetd, or the app's own store?
    ///
    /// proposed:
    ///     fleetd, scoped by `Ceiling::Look`, so the view shows what the dashboard shows and the
    ///     app keeps no second copy of its log
    decision embedded_reads;
}
