//! The client of fleetd's control socket (`fleetd/supervision.md`,
//! "Process and files"), for the commands that run on the fleet VM
//! (`daffy def`, later `daffy fleet` and `daffy slack`). The protocol is
//! agentd's: one JSON line with an `op` and its fields, one answer line,
//! `{error, code, hint}` on failure. No answer is `fleetd_down` (exit 9); a
//! user that is not the operator gets `not_operator` (exit 1).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use daffy_core::control::ErrorBody;
use serde_json::{Map, Value};

use crate::client::{Options, Remote, reason};

/// fleetd's data directory on the fleet VM: `--fleet`'s default.
pub const DEFAULT_DIR: &str = "/var/lib/fleetd";

/// The client of one fleetd data directory.
#[derive(Debug, Clone)]
pub struct FleetClient {
    socket: PathBuf,
    opts: Options,
}

impl FleetClient {
    /// The client of `<dir>/fleetd.sock`.
    pub fn new(dir: &Path, opts: Options) -> Self {
        Self { socket: dir.join(daffy_core::fleet::SOCKET), opts }
    }

    /// The same client with answers awaited for `timeout`: for an op that
    /// waits on purpose (`slack_wait`).
    pub fn waiting(&self, timeout: std::time::Duration) -> Self {
        let mut c = self.clone();
        c.opts.timeout = timeout;
        c
    }

    fn down(&self, why: &str) -> Remote {
        Remote(ErrorBody::new(
            "fleetd_down",
            format!("fleetd is not running: {why}"),
            Some(format!(
                "no answer on {}. Run daffy on the fleet VM, check 'systemctl status fleetd', or give --fleet <dir>",
                self.socket.display()
            )),
        ))
    }

    /// Sends op `op` with the fields of `args` (an object) and returns the
    /// answer.
    ///
    /// # Errors
    ///
    /// fleetd's error answer, or `fleetd_down`.
    pub fn call(&self, op: &str, args: Value) -> Result<Value, Remote> {
        let mut request = match args {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        request.insert("op".into(), Value::String(op.to_owned()));
        let mut s = UnixStream::connect(&self.socket).map_err(|e| self.refused(&e))?;
        s.set_read_timeout(Some(self.opts.timeout)).map_err(|e| self.down(&reason(&e)))?;
        // A peer that is not the operator gets fleetd's `not_operator` line
        // and a close, maybe before this write: read the line either way.
        let sent = writeln!(s, "{}", Value::Object(request));
        let mut answer = String::new();
        let v: Value = match (BufReader::new(s).read_line(&mut answer), sent) {
            (Ok(n), _) if n > 0 => serde_json::from_str(&answer)
                .map_err(|e| self.down(&format!("it gave a line that is not JSON: {e}")))?,
            (_, Err(e)) | (Err(e), Ok(())) => return Err(self.down(&reason(&e))),
            (Ok(_), Ok(())) => return Err(self.down("it closed the connection")),
        };
        ErrorBody::of(&v).map_or(Ok(v), |e| Err(Remote(e)))
    }

    /// A failed connect: `not_operator` when the socket's mode keeps this
    /// user out (`0660`, group `daffy-op`), else `fleetd_down`.
    fn refused(&self, e: &std::io::Error) -> Remote {
        if e.kind() != std::io::ErrorKind::PermissionDenied {
            return self.down(&reason(e));
        }
        Remote(ErrorBody::new(
            "not_operator",
            format!("this user may not use fleetd's socket {}", self.socket.display()),
            Some("run daffy as the operator (exedev), without sudo".to_owned()),
        ))
    }
}
