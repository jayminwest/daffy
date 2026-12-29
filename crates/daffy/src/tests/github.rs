//! `daffy github` (`fleetd/github-app.md`, "Commands"): the key install's
//! ssh calls, and the App's status. A fake ssh records its argv and stdin, so
//! the tests can say the key went over stdin and never into an argument.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use super::def::Fleet;
use super::{daffy, json, path};
use crate::output::exit;

/// The fleet's test key: a real RSA private key in PEM (PKCS#1).
const KEY: &str =
    include_str!("../../../fleetd/src/github_app/testdata/test-key-rfc9500-testRSA2048.pem");

/// A fake `ssh`: logs its argv, captures stdin for the install call, prints a
/// status line for `daffy github status`, and fails on anything else.
fn fake_ssh(dir: &Path) -> PathBuf {
    let log = dir.display();
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         printf '%s\\n' \"$*\" >> '{log}/argv'\n\
         case \"$*\" in\n\
           *'daffy github status'*) printf 'app id: 6003610\\nkey loaded: yes\\n' ;;\n\
           *'systemctl restart'*) ;;\n\
           *'install'*) cat > '{log}/stdin' ;;\n\
           *) printf 'unexpected: %s\\n' \"$*\" >&2; exit 9 ;;\n\
         esac\n"
    );
    let program = dir.join("ssh");
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    program
}

fn key_file(dir: &Path) -> PathBuf {
    let file = dir.join("key.pem");
    std::fs::write(&file, KEY).unwrap();
    file
}

#[test]
fn install_streams_the_key_on_stdin_and_prints_the_status() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = fake_ssh(dir.path());
    let key = key_file(dir.path());
    let r = daffy(&[
        "github",
        "key",
        "install",
        path(&key),
        "--host",
        "exedev@my-fleet.exe.xyz",
        "--ssh",
        path(&ssh),
    ]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert_eq!(r.err, "");
    assert_eq!(r.out, "app id: 6003610\nkey loaded: yes\n");

    let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
    let lines: Vec<&str> = argv.lines().collect();
    assert_eq!(lines.len(), 3, "{argv}");
    for line in &lines {
        assert!(line.contains("exedev@my-fleet.exe.xyz"), "{line}");
    }
    let body = KEY.lines().nth(1).unwrap();
    assert!(!argv.contains(body), "no byte of the key is in argv");
    assert!(!r.out.contains(body) && !r.err.contains(body), "no byte of the key is printed");

    let sent = std::fs::read(dir.path().join("stdin")).unwrap();
    assert_eq!(sent.as_slice(), KEY.as_bytes(), "the key went over stdin");
}

#[test]
fn a_file_that_is_not_a_pem_exits_2_and_shows_no_byte_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = fake_ssh(dir.path());
    let secret = "TOP-SECRET-NOT-A-KEY-9f3a";
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, format!("{secret}\n")).unwrap();
    let r = daffy(&["--json", "github", "key", "install", path(&file), "--ssh", path(&ssh)]);
    assert_eq!(r.code, exit::USAGE, "{}", r.err);
    assert!(!r.out.contains(secret), "{}", r.out);
    assert!(!r.err.contains(secret), "{}", r.err);
    assert!(!dir.path().join("argv").exists(), "ssh never ran");
    let doc = json(&r);
    assert_eq!(doc["code"].as_str(), Some("usage"));
    assert!(doc["error"].as_str().unwrap().contains("not an RSA private key"), "{doc}");
}

#[test]
fn a_pem_with_a_body_that_is_not_base64_exits_2_without_the_body() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = fake_ssh(dir.path());
    let body = "not-base64-and-a-secret-7c1d";
    let file = dir.path().join("bad.pem");
    std::fs::write(
        &file,
        format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n"),
    )
    .unwrap();
    let r = daffy(&["github", "key", "install", path(&file), "--ssh", path(&ssh)]);
    assert_eq!(r.code, exit::USAGE, "{}", r.err);
    assert!(!r.out.contains(body) && !r.err.contains(body), "{}{}", r.out, r.err);
    assert!(r.err.contains("not base64"), "{}", r.err);
    assert!(!dir.path().join("argv").exists(), "ssh never ran");
}

#[test]
fn a_missing_key_file_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = fake_ssh(dir.path());
    let file = dir.path().join("missing.pem");
    let r = daffy(&["github", "key", "install", path(&file), "--ssh", path(&ssh)]);
    assert_eq!(r.code, exit::USAGE, "{}", r.err);
    assert!(r.err.contains("cannot read"), "{}", r.err);
    assert!(!dir.path().join("argv").exists(), "ssh never ran");
}

#[test]
fn status_with_no_app_says_so() {
    let f = Fleet::start();
    let r = f.daffy(&["github", "status"]);
    assert_eq!(r.code, exit::OK, "{}", r.err);
    assert_eq!(
        r.out,
        concat!(
            "app id: none\nkey loaded: no\ninstallations: none\n",
            "tokens: 0\nlast mint error: none\n"
        )
    );
    let doc = json(&f.daffy(&["--json", "github", "status"]));
    assert_eq!(doc["command"].as_str(), Some("github status"));
    assert_eq!(doc["key_loaded"].as_bool(), Some(false));
    assert_eq!(doc["app_id"], serde_json::Value::Null);
}
