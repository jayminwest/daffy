//! The helper pieces of `agentd`'s process entry: tool IO, the codemode
//! child, the tool user, the model, the stop signal and the loop that
//! serves one data directory (`agentd/startup.md`).

use std::io::Write;
use std::path::Path;

use daffy_core::provider::ApiKey;
use daffy_core::tools::ToolUser;

use crate::agent::Model;
use crate::exit;
use crate::startup::Options;

/// `agentd tool-io`: one file IO request of a tool from stdin, its
/// answer to `out`.
pub(crate) fn tool_io(out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut request = Vec::new();
    if let Err(e) = std::io::Read::read_to_end(&mut std::io::stdin(), &mut request) {
        let _ = writeln!(err, "agentd: tool-io: cannot read the request: {e}");
        return exit::ERROR;
    }
    match out.write_all(&daffy_core::tools::serve_io(&request)) {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(err, "agentd: tool-io: cannot write the answer: {e}");
            exit::ERROR
        }
    }
}

/// `agentd codemode`: one script, JSON lines on this process's stdin and
/// stdout (the sandbox's host functions need `'static` pipes, so not
/// `run`'s `out`).
pub(crate) fn codemode_child(err: &mut dyn Write) -> u8 {
    let input = Box::new(std::io::stdin().lock());
    match crate::codemode::serve(input, Box::new(std::io::stdout())) {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(err, "agentd: codemode: {e}");
            exit::ERROR
        }
    }
}

/// `--tool-user <name>` as a uid and gid (`agentd/vm.md`, "Users"), entered
/// through [`crate::TOOL_EXEC`]; file IO runs in this binary's `tool-io`.
/// No name: tools run as agentd.
pub(crate) fn tool_user(name: Option<&str>) -> Result<ToolUser, String> {
    let Some(name) = name else { return Ok(ToolUser::Agentd) };
    if !cfg!(target_os = "linux") {
        return Err(format!(
            "--tool-user {name}: a tool user needs Linux\nhint: run agentd without --tool-user; tools then run as agentd's user"
        ));
    }
    match nix::unistd::User::from_name(name) {
        Ok(Some(u)) if u.uid.is_root() || u.uid == nix::unistd::getuid() => Err(format!(
            "--tool-user {name}: uid {} is root or agentd's own uid\nhint: give an unprivileged user that is not agentd's",
            u.uid
        )),
        Ok(Some(u)) => {
            let io = std::env::current_exe().map_err(|e| {
                format!(
                    "--tool-user {name}: cannot find agentd's own binary: {e}\nhint: check /proc"
                )
            })?;
            Ok(ToolUser::Uid {
                uid: u.uid.as_raw(),
                gid: u.gid.as_raw(),
                exec: Path::new(crate::TOOL_EXEC),
                io: io.leak(),
            })
        }
        Ok(None) => Err(format!(
            "--tool-user {name}: no such user\nhint: create the user (NixOS option daffy.toolUser), or give an existing one"
        )),
        Err(e) => Err(format!(
            "--tool-user {name}: cannot look up the user: {e}\nhint: check /etc/passwd and NSS"
        )),
    }
}

/// Where model calls go: `OpenRouter` with the key of step 0.
#[cfg(not(feature = "failpoints"))]
#[expect(clippy::unnecessary_wraps, reason = "the failpoints build can fail here")]
pub(crate) fn model(key: Option<ApiKey>) -> Result<Model, String> {
    Ok(Model::OpenRouter(key))
}

/// Where model calls go. In the kill harness build, `DAFFY_SCRIPT` replaces
/// the model with `provider::Script` over that file; its step order is in
/// `<file>.state`.
#[cfg(feature = "failpoints")]
pub(crate) fn model(key: Option<ApiKey>) -> Result<Model, String> {
    let Some(path) = std::env::var_os(crate::SCRIPT_VAR).map(std::path::PathBuf::from) else {
        return Ok(Model::OpenRouter(key));
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {} {}: {e}", crate::SCRIPT_VAR, path.display()))?;
    let responses = serde_json::from_str(&text).map_err(|e| {
        format!("{} {} is not a JSON array of responses: {e}", crate::SCRIPT_VAR, path.display())
    })?;
    let mut state = path.into_os_string();
    state.push(".state");
    Ok(Model::Fixed(std::sync::Arc::new(daffy_core::provider::Script::new(responses, state))))
}

/// The first SIGTERM or SIGINT (`agentd/loop.md`, "Stop"). It listens from
/// this call on: a signal that comes before the future is polled is kept.
/// Call it on a runtime.
fn stop_signal() -> std::io::Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    })
}

/// Listens for SIGTERM and SIGINT, then startup, then the loop until the
/// first of them; the exit code. A signal that comes during startup is
/// kept: startup completes, and the loop stops at its first step boundary,
/// before any step (`agentd/startup.md`, "Stop during startup").
pub(crate) async fn supervise(options: Options, err: &mut dyn Write) -> u8 {
    let stop = match stop_signal() {
        Ok(stop) => stop,
        Err(e) => {
            let _ = writeln!(err, "agentd: cannot listen for SIGTERM: {e}");
            return exit::ERROR;
        }
    };
    let mut agent = match crate::startup::start(options, &tokio::runtime::Handle::current()) {
        Ok(agent) => agent,
        Err(e) => {
            e.write(err);
            return e.code;
        }
    };
    let shared = agent.shared().clone();
    let mut stop = Box::pin(stop);
    if std::future::poll_fn(|cx| std::task::Poll::Ready(stop.as_mut().poll(cx))).await.is_ready() {
        shared.request_stop();
    } else {
        tokio::spawn(async move {
            stop.await;
            shared.request_stop();
        });
    }
    match agent.run().await {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(
                err,
                "agentd: the loop stopped: {e}\nhint: fix the cause; the next start recovers"
            );
            exit::ERROR
        }
    }
}
