//! `agentd`'s command line: usage errors, exit codes and help.

use super::*;

fn agentd(args: &[&str]) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let args = std::iter::once("agentd").chain(args.iter().copied());
    let code = run(args, None, &mut out, &mut err);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn help_and_version_go_to_stdout() {
    let (code, out, _) = agentd(&["--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("--data"), "{out}");
    assert!(out.contains("init"), "{out}");
    let (code, out, _) = agentd(&["--version"]);
    assert_eq!(code, 0);
    assert_eq!(out, format!("{BINARY}\n"));
    let commit = env!("DAFFY_COMMIT");
    assert!(!commit.is_empty() && !commit.contains(char::is_whitespace), "{commit}");
    assert!(out.ends_with(&format!(" ({commit})\n")), "{out}");
}

#[test]
fn an_operator_that_is_not_a_user_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    let (code, _, err) = agentd(&["--data", data, "--operator", "daffy-no-such-user"]);
    assert_eq!(code, exit::USAGE, "{err}");
    assert!(err.starts_with("agentd: --operator daffy-no-such-user: no such user\nhint: "));
    assert!(!dir.path().join("agent.db").exists());
}

#[test]
fn usage_errors_exit_2_with_a_hint() {
    let (code, _, err) = agentd(&[]);
    assert_eq!(code, 2);
    assert!(err.contains("agentd --data <dir>"), "{err}");
    let (code, _, err) = agentd(&["--bogus"]);
    assert_eq!(code, 2);
    assert!(err.contains("--bogus"), "{err}");
}

#[test]
fn a_tool_user_that_cannot_be_used_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    for args in [
        &["--data", data, "--tool-user", "daffy-no-such-user"][..],
        &["init", "--data", data, "--tool-user", "daffy-no-such-user"][..],
    ] {
        let (code, _, err) = agentd(args);
        assert_eq!(code, exit::USAGE, "{err}");
        let why = if cfg!(target_os = "linux") { "no such user" } else { "needs Linux" };
        assert!(err.contains("--tool-user daffy-no-such-user") && err.contains(why), "{err}");
        assert!(err.contains("\nhint: "), "{err}");
    }
    assert!(!dir.path().join("agent.db").exists());
}

#[test]
fn a_start_with_no_data_directory_is_a_usage_error() {
    let (code, _, err) = agentd(&[]);
    assert_eq!(code, exit::USAGE, "{err}");
    assert!(err.contains("no data directory") && err.contains("agentd --data <dir>"), "{err}");
}

#[test]
fn a_start_with_no_agent_db_exits_3_and_names_agentd_init() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    let (code, _, err) = agentd(&["--data", data]);
    assert_eq!(code, exit::NOT_FOUND, "{err}");
    assert!(err.contains("step 2 (open)") && err.contains("agent.db"), "{err}");
    assert!(err.contains(&format!("agentd init --data {data}")), "{err}");
    let missing = dir.path().join("nope");
    let (code, _, err) = agentd(&["--data", missing.to_str().unwrap()]);
    assert_eq!(code, exit::NOT_FOUND, "{err}");
    assert!(!missing.exists());
}

#[test]
fn init_with_an_unknown_field_exits_5_and_names_the_valid_fields() {
    let dir = tempfile::tempdir().unwrap();
    let text = "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                [tools]\nenabeld = [\"read\"]\n";
    std::fs::write(dir.path().join("definition.toml"), text).unwrap();
    let (code, _, err) = agentd(&["init", "--data", dir.path().to_str().unwrap()]);
    assert_eq!(code, exit::INVALID, "{err}");
    assert!(err.contains("tools.enabeld") && err.contains("tools.enabled"), "{err}");
    assert!(err.contains("hint: fix each field"), "{err}");
    assert!(!dir.path().join("agent.db").exists());
}

#[test]
fn a_subsession_on_a_directory_with_a_log_exits_3_not_resumable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("agent.db"), "").unwrap();
    let (code, _, err) = agentd(&["subsession", "--data", dir.path().to_str().unwrap()]);
    assert_eq!(code, exit::NOT_FOUND, "{err}");
    assert!(err.contains("not resumable") && err.contains("\nhint: "), "{err}");
}
