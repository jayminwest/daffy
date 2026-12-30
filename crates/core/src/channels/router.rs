//! [`Router`]: the adapters of this binary and `core/channels.md`'s
//! `resolve`, `send`, `verify` and `start_all`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use rusqlite::Connection;

use super::{
    AdapterError, Address, Attachment, Channel, ChannelError, IdemKey, InboxHandle, MAX_FILE_BYTES,
    MAX_FILES, Outgoing, SentId, VerifyResult,
};
use crate::Seq;
use crate::children::{Kind, permit_send, subagent};
use crate::definition::{CHANNEL_FAMILIES, Definition};
use crate::log::{LogError, Store};

/// How many recent channel items the "no operator address" error lists.
const RECENT_ITEMS: usize = 10;

type Result<T, E = ChannelError> = std::result::Result<T, E>;

/// The channel fields of the loaded definition.
#[derive(Debug, Clone, Default)]
struct Config {
    enabled: Vec<String>,
    send_to: Vec<String>,
    operator: Option<String>,
}

impl Config {
    fn of(def: &Definition) -> Self {
        Self {
            enabled: def.channels.enabled.clone(),
            send_to: def.channels.send_to.clone(),
            operator: def.operator.address.clone(),
        }
    }
}

/// Every channel adapter of this binary, and the channel fields of the
/// definition loaded at the last step boundary. The `send` tool's effect.
pub struct Router {
    adapters: BTreeMap<&'static str, Arc<dyn Channel>>,
    store: Arc<Mutex<Store>>,
    agent: String,
    epoch: u64,
    config: RwLock<Config>,
}

impl Router {
    /// A router with no adapters over `store` (read for the sources of
    /// delivered items, and the `agent` row for idempotency keys).
    ///
    /// # Errors
    ///
    /// Log failures reading the `agent` row.
    pub fn new(store: Arc<Mutex<Store>>, def: &Definition) -> Result<Self> {
        let agent = lock(&store)?.agent()?;
        Ok(Self {
            adapters: BTreeMap::new(),
            store,
            agent: agent.name,
            epoch: agent.epoch,
            config: RwLock::new(Config::of(def)),
        })
    }

    /// Adds `channel`.
    ///
    /// # Errors
    ///
    /// [`ChannelError::Duplicate`] when its family has an adapter.
    pub fn add(&mut self, channel: Arc<dyn Channel>) -> Result<()> {
        let family = channel.family();
        if self.adapters.contains_key(family) {
            return Err(ChannelError::Duplicate { family: family.to_owned() });
        }
        self.adapters.insert(family, channel);
        Ok(())
    }

    /// Takes the channel fields of `def`, the definition loaded at a step
    /// boundary.
    pub fn load(&self, def: &Definition) {
        let config = Config::of(def);
        match self.config.write() {
            Ok(mut c) => *c = config,
            Err(poisoned) => *poisoned.into_inner() = config,
        }
    }

    fn config(&self) -> Config {
        match self.config.read() {
            Ok(c) => c.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn families(&self) -> String {
        self.adapters.keys().copied().collect::<Vec<_>>().join(", ")
    }

    /// Startup's check that every family in `def`'s `channels.enabled` has
    /// an adapter in this binary (`agentd/startup.md`).
    ///
    /// # Errors
    ///
    /// [`ChannelError::NoAdapter`] for the first family with none.
    pub fn check_enabled(&self, def: &Definition) -> Result<()> {
        match def.channels.enabled.iter().find(|f| !self.adapters.contains_key(f.as_str())) {
            Some(family) => {
                Err(ChannelError::NoAdapter { family: family.clone(), adapters: self.families() })
            }
            None => Ok(()),
        }
    }

    /// `start_all()`: starts the inbound side of each enabled channel,
    /// except the families in `started` (startup starts `cli` earlier).
    ///
    /// # Errors
    ///
    /// The first adapter that cannot start.
    pub fn start_all(&self, inbox: &Arc<dyn InboxHandle>, started: &[&str]) -> Result<()> {
        for family in self.config().enabled {
            if started.contains(&family.as_str()) {
                continue;
            }
            if let Some(adapter) = self.adapters.get(family.as_str()) {
                adapter.start(inbox.clone())?;
            }
        }
        Ok(())
    }

    /// The allowed addresses (`core/channels.md`, "Allowed addresses"):
    /// `operator`, `channels.send_to`, the addresses of the parent link
    /// (`children::subagent::links`), then the sources of delivered channel
    /// items in the order they first arrived, each followed by its
    /// conversation (the source without its thread: a top-level post). A
    /// thread of one is allowed too.
    ///
    /// # Errors
    ///
    /// Log failures.
    pub fn allowed(&self) -> Result<Vec<String>> {
        let config = self.config();
        let mut out = vec![Address::OPERATOR.to_owned()];
        out.extend(config.send_to);
        let store = lock(&self.store)?;
        out.extend(subagent::links(store.db(), &self.agent)?);
        for source in delivered_sources(store.db())? {
            let conversation = Address::parse(&source)
                .ok()
                .filter(|a| a.thread().is_some())
                .map(|a| a.without_thread().to_string());
            out.push(source);
            out.extend(conversation);
        }
        drop(store);
        let mut seen = std::collections::BTreeSet::new();
        out.retain(|a| seen.insert(a.clone()));
        Ok(out)
    }

    /// `resolve(address)`: maps `operator` to `operator.address`, checks
    /// "Allowed addresses" and a child's `permit_send`, then finds the
    /// enabled adapter of the family. An address of the parent link needs
    /// no entry in `channels.enabled`.
    ///
    /// # Errors
    ///
    /// [`ChannelError`]: a bad address, no operator address, not allowed
    /// (or refused in a child), not enabled, or no adapter.
    pub fn resolve(&self, to: &str) -> Result<(Arc<dyn Channel>, Address)> {
        let config = self.config();
        let parsed = Address::parse(to)?;
        let operator = config.operator.as_deref().map(Address::parse).transpose()?;
        let address = if parsed.is_operator() {
            match &operator {
                Some(a) => a.clone(),
                None => return Err(ChannelError::NoOperator { addresses: self.suggest(&config)? }),
            }
        } else {
            if operator.as_ref() != Some(&parsed) {
                let allowed = self.allowed()?;
                if !is_allowed(&allowed, &parsed) {
                    return Err(ChannelError::NotAllowed {
                        address: parsed.to_string(),
                        allowed: allowed.join(", "),
                    });
                }
            }
            parsed
        };
        permit_send(Kind::of(&self.agent), &address.to_string()).map_err(ChannelError::Refused)?;
        let family = address.family();
        let link =
            subagent::links(lock(&self.store)?.db(), &self.agent)?.contains(&address.to_string());
        let adapter = self.adapters.values().find(|a| a.address_family() == family).cloned();
        let enabled_family = adapter.as_ref().map_or(family, |a| a.family());
        if !link && !config.enabled.iter().any(|f| f == enabled_family) {
            let enabled = config.enabled.join(", ");
            return Err(ChannelError::NotEnabled { family: enabled_family.to_owned(), enabled });
        }
        adapter.map(|a| (a, address)).ok_or_else(|| ChannelError::NoAdapter {
            family: family.to_owned(),
            adapters: self.families(),
        })
    }

    /// The list of the "no operator address" error: each enabled family
    /// with no detail, then the distinct sources of the last 10 channel items.
    fn suggest(&self, config: &Config) -> Result<String> {
        let mut out = config.enabled.clone();
        for source in recent_sources(lock(&self.store)?.db(), RECENT_ITEMS)? {
            if !out.contains(&source) {
                out.push(source);
            }
        }
        Ok(out.join(", "))
    }

    /// The idempotency key of `step_id`.
    #[must_use]
    pub fn key(&self, step_id: Seq) -> IdemKey {
        IdemKey::step(self.agent.clone(), self.epoch, step_id)
    }

    /// `send(to, text, step_id)`: `resolve`, the `max_text` check, then the
    /// adapter's `send` with the step's idempotency key. Returns the
    /// resolved address and the medium's id.
    ///
    /// # Errors
    ///
    /// As [`Router::resolve`]; [`ChannelError::TooLong`] with no adapter
    /// call; the adapter's own failure.
    pub fn send(&self, to: &str, text: &str, step_id: Seq) -> Result<(Address, SentId)> {
        self.send_files(to, text, &[], step_id)
    }

    /// `send(to, text, files, step_id)`: as [`Router::send`], with files to
    /// attach. After the `max_text` check: an adapter that takes no files
    /// gives [`ChannelError::NoFiles`], then each file is checked
    /// ([`attachments`]). Both with no adapter call.
    ///
    /// # Errors
    ///
    /// As [`Router::send`]; [`ChannelError::NoFiles`];
    /// [`ChannelError::File`].
    pub fn send_files(
        &self,
        to: &str,
        text: &str,
        files: &[PathBuf],
        step_id: Seq,
    ) -> Result<(Address, SentId)> {
        let (adapter, address) = self.resolve(to)?;
        let max = adapter.max_text();
        if text.len() > max {
            let family = adapter.family().to_owned();
            return Err(ChannelError::TooLong { family, len: text.len(), max });
        }
        if !files.is_empty() && !adapter.files() {
            return Err(ChannelError::NoFiles { family: adapter.family().to_owned() });
        }
        let msg = Outgoing { text: text.to_owned(), files: attachments(files)? };
        let id = adapter.send(&address, &msg, &self.key(step_id)).map_err(adapter_error)?;
        Ok((address, id))
    }

    /// `verify(to, step_id)`: `resolve`, then the adapter's `verify` with
    /// the time of the step's first `step_started`.
    ///
    /// # Errors
    ///
    /// As [`Router::resolve`].
    pub fn verify(&self, to: &str, step_id: Seq) -> Result<(Address, VerifyResult)> {
        let (adapter, address) = self.resolve(to)?;
        let started = lock(&self.store)?.read(step_id..=step_id)?.first().map(|e| e.ts);
        let verified = adapter.verify(&address, &self.key(step_id), started);
        Ok((address, verified))
    }
}

/// `to` is in `allowed`, or is a thread of an address in it.
fn is_allowed(allowed: &[String], to: &Address) -> bool {
    let has = |a: &Address| allowed.iter().any(|s| *s == a.to_string());
    has(to) || (to.thread().is_some() && has(&to.without_thread()))
}

fn adapter_error(e: AdapterError) -> ChannelError {
    ChannelError::Adapter(e)
}

/// The checked [`Attachment`] of each of `files`, in order: at most
/// [`MAX_FILES`], each a regular file that opens for reading, of at most
/// [`MAX_FILE_BYTES`].
///
/// # Errors
///
/// [`ChannelError::File`] for the first file that fails, with the fix.
pub fn attachments(files: &[PathBuf]) -> Result<Vec<Attachment>> {
    if files.len() > MAX_FILES {
        return Err(ChannelError::File(format!(
            "send attaches at most {MAX_FILES} files, and files has {}. Send the rest in another send.",
            files.len()
        )));
    }
    files.iter().map(PathBuf::as_path).map(attachment).collect()
}

fn attachment(path: &Path) -> Result<Attachment> {
    let shown = path.display();
    let fail = |e: std::io::Error| {
        ChannelError::File(format!(
            "cannot attach {shown}: {e}. Give the path of a file on this VM; a relative path is in tools.workdir."
        ))
    };
    let meta = std::fs::metadata(path).map_err(fail)?;
    if !meta.is_file() {
        return Err(ChannelError::File(format!(
            "cannot attach {shown}: it is not a regular file. Give the path of a file."
        )));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(ChannelError::File(format!(
            "{shown} is {} bytes, over the limit of 20 MB ({MAX_FILE_BYTES} bytes) per file. Attach a smaller file, for example a JPEG or a smaller screenshot.",
            meta.len()
        )));
    }
    std::fs::File::open(path).map_err(fail)?;
    let name =
        path.file_name().map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
    Ok(Attachment { path: path.to_owned(), name, len: meta.len() })
}

fn lock(store: &Mutex<Store>) -> Result<MutexGuard<'_, Store>, LogError> {
    store.lock().map_err(|_| LogError::Storage { detail: "the store lock is poisoned".into() })
}

/// SQL: whether the `source` column is in a channel family. The `web`
/// adapter's addresses are `chat:<room>` (`agentd/channels/web.md`).
fn channel_family_sql() -> String {
    let mut list: Vec<String> = CHANNEL_FAMILIES.iter().map(|f| format!("'{f}'")).collect();
    list.push("'chat'".to_owned());
    format!("substr(source, 1, instr(source || ':', ':') - 1) IN ({})", list.join(", "))
}

/// The distinct sources of delivered channel items, in first-arrival order.
fn delivered_sources(db: &Connection) -> Result<Vec<String>, LogError> {
    let sql = format!(
        "SELECT source FROM inbox WHERE status = 'delivered' AND {} GROUP BY source ORDER BY MIN(item_seq)",
        channel_family_sql()
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The distinct sources of the last `n` channel items, newest first.
fn recent_sources(db: &Connection, n: usize) -> Result<Vec<String>, LogError> {
    let sql = format!(
        "SELECT source FROM inbox WHERE {} ORDER BY item_seq DESC LIMIT ?1",
        channel_family_sql()
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map([i64::try_from(n).unwrap_or(i64::MAX)], |r| r.get::<_, String>(0))?;
    let mut out: Vec<String> = Vec::new();
    for s in rows {
        let s = s?;
        if !out.contains(&s) {
            out.push(s);
        }
    }
    Ok(out)
}
