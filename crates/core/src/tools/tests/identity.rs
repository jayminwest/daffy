//! `ToolUser` (`agentd/vm.md`, "How a tool runs as `agent`"). The real drop
//! is `daffy-tool-exec` under its NixOS wrapper: the VM tests prove it.
//! Here: no tool user changes nothing; a tool user whose helper cannot run
//! fails the effect instead of running it as agentd; the file IO protocol
//! (`serve_io` and its client) gives the same results and texts as in place.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::{Fixture, tools_config};
use crate::Seq;
use crate::files::expand;
use crate::tools::identity::serve_io;
use crate::tools::{Bash, Edit, Read, ToolError, ToolUser, Write};

/// A tool user whose helper does not exist.
fn unenterable() -> ToolUser {
    ToolUser::Uid {
        uid: 901,
        gid: 901,
        exec: Path::new("/nonexistent/daffy-tool-exec"),
        io: Path::new("/nonexistent/agentd"),
    }
}

/// A tool user whose helper is [`tool_exec`](crate::testing::tool_exec) (it
/// does what the real one does after the drop) and whose io program is a
/// script in `dir`.
fn scripted(dir: &Path, script: &str) -> ToolUser {
    let io = dir.join("io");
    std::fs::write(&io, format!("#!/bin/sh\ncat >/dev/null\n{script}\n")).unwrap();
    std::fs::set_permissions(&io, std::fs::Permissions::from_mode(0o755)).unwrap();
    ToolUser::Uid {
        uid: 901,
        gid: 901,
        exec: crate::testing::tool_exec(),
        io: Box::leak(io.into_boxed_path()),
    }
}

#[test]
fn without_a_tool_user_io_runs_in_place_and_every_workdir_passes() {
    let fx = Fixture::new();
    assert_eq!(ToolUser::default(), ToolUser::Agentd);
    std::fs::write(fx.path("a.txt"), "hi\n").unwrap();
    assert_eq!(ToolUser::Agentd.read_text(&fx.path("a.txt")), Ok("hi\n".into()));
    assert_eq!(ToolUser::Agentd.check_writable(&fx.path("missing")), Ok(()));
    assert_eq!(ToolUser::Agentd.command("bash").get_program(), "bash");
    let out = fx
        .run(&Bash::new(&tools_config(""), ToolUser::Agentd, None), &json!({"command": "echo hi"}));
    assert_eq!(out.unwrap().text, "hi\nexit 0");
}

#[test]
fn a_tool_user_runs_each_process_through_its_helper() {
    let cmd = unenterable().command("bash");
    assert_eq!(cmd.get_program(), "/nonexistent/daffy-tool-exec");
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["bash"]);
}

#[test]
fn a_tilde_is_the_home_of_the_user_that_runs_the_effect() {
    let fx = Fixture::new();
    let user = ToolUser::Agentd;
    let home = user.home();
    assert_eq!(user.resolve(fx.workdir(), "~"), home);
    assert_eq!(user.resolve(fx.workdir(), "~/notes.md"), home.join("notes.md"));
    assert_eq!(user.resolve(fx.workdir(), "notes.md"), fx.workdir().join("notes.md"));
    assert_eq!(user.resolve(fx.workdir(), "/abs/x"), PathBuf::from("/abs/x"));
    // `daffy files` expands `~` with this same rule (`fleetd/dashboard.md`,
    // "Files"), so a view's path is the path the page asks for.
    let tilde = Path::new("~/notes.md");
    assert_eq!(user.resolve(fx.workdir(), "~/notes.md"), expand(tilde, &home));
    // A user with no home in `/etc/passwd` gets `/`: no panic, no error.
    let nobody = ToolUser::Uid {
        uid: 4_000_000,
        gid: 4_000_000,
        exec: Path::new("/nonexistent/daffy-tool-exec"),
        io: Path::new("/nonexistent/agentd"),
    };
    assert_eq!(nobody.resolve(fx.workdir(), "~/x"), PathBuf::from("/x"));
}

#[test]
fn a_tool_user_that_cannot_be_entered_runs_no_effect() {
    let user = unenterable();
    let fx = Fixture::new();
    std::fs::write(fx.path("a.txt"), "old\n").unwrap();
    let bash = Bash::new(&tools_config(""), user, None);
    let err = fx.run(&bash, &json!({"command": "touch made"})).unwrap_err();
    assert!(err.0.starts_with("cannot run bash: "), "{err}");
    let err = fx.run(&Write::new(user), &json!({"path": "b.txt", "content": "x"})).unwrap_err();
    assert!(err.0.starts_with("cannot run as tool user uid 901: "), "{err}");
    assert!(err.0.contains("/nonexistent/daffy-tool-exec"), "{err}");
    let err = fx.run(&Edit::new(user), &json!({"path": "a.txt", "old": "old", "new": "new"}));
    assert!(err.unwrap_err().0.contains("cannot run as tool user uid"));
    let err = fx.run(&Read::new(user), &json!({"path": "a.txt"})).unwrap_err();
    assert!(err.0.contains("cannot run as tool user uid"), "{err}");
    assert!(!fx.path("made").exists() && !fx.path("b.txt").exists());
    assert_eq!(std::fs::read_to_string(fx.path("a.txt")).unwrap(), "old\n");
    let err = user.check_writable(fx.workdir()).unwrap_err();
    assert!(err.starts_with("the tool user (uid 901) cannot write it: "), "{err}");
}

#[test]
fn the_client_takes_the_answer_an_error_text_and_a_failed_helper() {
    let fx = Fixture::new();
    let ok = scripted(fx.workdir(), r#"printf '{"Ok":{"text":"hi"}}'"#);
    assert_eq!(ok.read_text(Path::new("/x")), Ok("hi".into()));
    let wrong = ok.check_writable(Path::new("/x")).unwrap_err();
    assert!(wrong.contains("wrong kind of answer"), "{wrong}");
    let err = scripted(fx.workdir(), r#"printf '{"Err":"permission denied for /x."}'"#);
    assert_eq!(err.read_text(Path::new("/x")), Err(ToolError("permission denied for /x.".into())));
    let failed = scripted(fx.workdir(), "echo 'daffy-tool-exec: no tool user' >&2; exit 125");
    let e = failed.read_text(Path::new("/x")).unwrap_err().0;
    assert!(e.starts_with("cannot run as tool user uid 901: "), "{e}");
    assert!(e.ends_with("daffy-tool-exec: no tool user"), "{e}");
    let garbled = scripted(fx.workdir(), "echo nonsense");
    let e = garbled.read_text(Path::new("/x")).unwrap_err().0;
    assert!(e.contains("answer is not valid"), "{e}");
}

fn serve(request: &serde_json::Value) -> serde_json::Value {
    serde_json::from_slice(&serve_io(request.to_string().as_bytes())).unwrap()
}

#[test]
fn serve_io_runs_each_op_as_the_tools_do_in_place() {
    let fx = Fixture::new();
    let a = fx.path("a.txt");
    let step = Seq(7);
    let r = serve(
        &json!({"op": "replace", "path": a, "content": "one\n", "step_id": step, "attempt": 1}),
    );
    assert_eq!(r, json!({"Ok": "done"}));
    assert_eq!(serve(&json!({"op": "read_text", "path": a})), json!({"Ok": {"text": "one\n"}}));
    let edit =
        json!({"op": "edit", "path": a, "old": "one", "new": "two", "step_id": step, "attempt": 2});
    assert_eq!(serve(&edit), json!({"Ok": "done"}));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "two\n");
    let again = serve(&edit);
    assert!(again["Err"].as_str().unwrap().starts_with("0 matches for old in "), "{again}");
    let s = fx.path("state.md");
    assert_eq!(serve(&json!({"op": "read_or_create", "path": s})), json!({"Ok": {"bytes": []}}));
    assert!(s.exists());
    let tmp = fx.path(".state.md.restore");
    let made = json!({"op": "create_if_absent", "path": s, "tmp": tmp, "content": "x"});
    assert_eq!(serve(&made), json!({"Ok": {"made": false}}));
    std::fs::remove_file(&s).unwrap();
    assert_eq!(serve(&made), json!({"Ok": {"made": true}}));
    assert_eq!(std::fs::read_to_string(&s).unwrap(), "x");
    assert_eq!(serve(&json!({"op": "writable", "dir": fx.workdir()})), json!({"Ok": "done"}));
    let missing = serve(&json!({"op": "read_text", "path": fx.path("nope")}));
    assert!(missing["Err"].as_str().unwrap().contains("does not exist"), "{missing}");
    let gone = serve(&json!({"op": "writable", "dir": fx.path("nope")}));
    assert!(gone["Err"].is_string(), "{gone}");
}

#[test]
fn serve_io_refuses_a_request_it_does_not_know() {
    for bad in [
        json!({"op": "chmod", "path": "/etc/shadow"}),
        json!({"op": "read_text", "path": "/x", "uid": 0}),
    ] {
        let r = serve(&bad);
        assert!(r["Err"].as_str().unwrap().starts_with("the file IO request is not valid"), "{r}");
    }
}
