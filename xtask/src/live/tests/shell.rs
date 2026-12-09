//! The real shell's command lines: what ssh sends to a VM.

use std::ffi::OsStr;
use std::path::PathBuf;

use super::super::remote::{Ssh, Target};

#[test]
fn every_vm_command_gets_the_nixos_path_first() {
    let ssh = Ssh { root: PathBuf::from("/repo") };
    let cmd = ssh.command(&Target::Vm("my-fleet".into()), "daffy --json status | head -1");
    assert_eq!(cmd.get_program(), "ssh");
    let args: Vec<&OsStr> = cmd.get_args().collect();
    let host = args.iter().position(|a| *a == "my-fleet.exe.xyz").unwrap();
    assert_eq!(args[host + 1], "--");
    assert_eq!(
        args[host + 2],
        "PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; export PATH; daffy --json status | head -1"
    );
    assert_eq!(args.len(), host + 3);
    let local = ssh.command(&Target::Local, "gh release list");
    assert_eq!(local.get_args().collect::<Vec<_>>(), ["-c", "gh release list"]);
    assert_eq!(local.get_current_dir(), Some(PathBuf::from("/repo").as_path()));
}
