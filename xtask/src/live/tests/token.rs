//! The VM-token script, run by `sh` against stand-ins for `ssh`,
//! `ssh-keygen` and `curl` on `PATH`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::super::{Print, vm_token};

/// A bin dir whose `ssh -G` names keys `a`, a missing one and `b`,
/// whose `ssh-keygen` signs with the key's name, and whose `curl` takes
/// only the tokens in `takes`.
fn stand_ins(name: &str, takes: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xtask-token-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let d = dir.display();
    for key in ["a", "b"] {
        fs::write(dir.join(key), "").unwrap();
    }
    let scripts = [
        (
            "ssh",
            format!("printf 'identityfile {d}/a\\nidentityfile {d}/gone\\nidentityfile {d}/b\\n'"),
        ),
        (
            "ssh-keygen",
            format!(
                "echo \"$*\" >> {d}/signed; cat > /dev/null; k=$(basename \"$4\")\n\
                 printf -- '-----BEGIN SSH SIGNATURE-----\\nsig%s\\n-----END SSH SIGNATURE-----\\n' \"$k\""
            ),
        ),
        (
            "curl",
            format!(
                "case \"$*\" in {takes}) printf 'page for %s\\n200' \"$*\" ;; *) printf '\\n401' ;; esac"
            ),
        ),
    ];
    for (bin, body) in scripts {
        let path = dir.join(bin);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    }
    dir
}

fn run(dir: &Path, print: Print) -> (i32, String) {
    let script = vm_token("fleet.example", "-H 'X-Test: 1'", "https://fleet.example:8000/", print);
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default());
    let out = Command::new("sh").args(["-c", &script]).env("PATH", path).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn the_first_key_the_proxy_takes_signs_the_token() {
    let dir = stand_ins("takes-b", "*.sigb\\ *");
    let (code, token) = run(&dir, Print::Token);
    assert_eq!(code, 0, "{token}");
    let parts: Vec<&str> = token.trim().split('.').collect();
    assert_eq!(parts[0], "exe0");
    assert_eq!(parts[2], "sigb", "key a was refused, b taken: {token}");
    let payload = String::from_utf8(URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    assert!(payload.starts_with("{\"exp\":") && payload.ends_with('}'), "{payload}");
    let signed = fs::read_to_string(dir.join("signed")).unwrap();
    assert_eq!(signed.lines().count(), 2, "the missing key is skipped: {signed}");
    assert!(signed.lines().all(|l| l.contains("-n v0@fleet.example")), "{signed}");

    let (code, answer) = run(&dir, Print::Answer);
    assert_eq!(code, 0);
    assert!(answer.starts_with("page for "), "{answer}");
    assert!(answer.contains("X-Test: 1") && answer.ends_with("\n200\n"), "{answer}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn no_key_the_proxy_takes_prints_status_0_and_fails() {
    let dir = stand_ins("takes-none", "never");
    assert_eq!(run(&dir, Print::Token), (1, "\n0\n".into()));
    assert_eq!(run(&dir, Print::Answer), (1, "\n0\n".into()));
    fs::remove_dir_all(dir).unwrap();
}
