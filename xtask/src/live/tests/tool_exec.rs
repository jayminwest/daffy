//! `tool-exec-caps`: the wrapper's file capability and what a program run
//! through it holds.

use super::super::{parse, read};
use super::{Fake, Output, ctx, ok, opts};

fn seen(caps: &str, uid: &str, eff: &str) -> String {
    status(caps, uid, eff, "NoNewPrivs:\t1\n")
}

fn status(caps: &str, uid: &str, eff: &str, nnp: &str) -> String {
    format!(
        "/run/wrappers/bin/daffy-tool-exec {caps}\nuser 901 901\nuid {uid}\nName:\tcat\n\
         CapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t{eff}\n\
         CapBnd:\t000001ffffffffff\nCapAmb:\t0000000000000000\n{nnp}"
    )
}

const NONE: &str = "0000000000000000";

#[test]
fn the_wrapper_has_its_caps_and_the_program_none() {
    let t = parse::tool_exec(&seen("cap_setgid,cap_setuid,cap_setpcap=ep", "901", NONE)).unwrap();
    assert_eq!((t.caps.as_str(), t.uid), ("cap_setgid,cap_setuid,cap_setpcap=ep", 901));
    assert!(
        parse::tool_exec(&seen("", "901", NONE)).unwrap_err().contains("drops file capabilities")
    );
    assert!(parse::tool_exec(&seen("cap_setuid=ep", "901", NONE)).is_err());
    assert_eq!(
        parse::tool_exec(&seen("cap_setgid,cap_setuid=ep", "900", NONE)).unwrap_err(),
        "the program ran as uid 900, not the tool user 901"
    );
    assert_eq!(
        parse::tool_exec(&seen("cap_setgid,cap_setuid=ep", "901", "00000000000000c0")).unwrap_err(),
        "the program has CapEff: 00000000000000c0, not 0"
    );
    assert!(
        parse::tool_exec("/run/wrappers/bin/daffy-tool-exec cap_setgid,cap_setuid=ep\n").is_err()
    );
}

#[test]
fn the_program_must_have_no_new_privs() {
    let caps = "cap_setgid,cap_setuid=ep";
    assert!(parse::tool_exec(&status(caps, "901", NONE, "NoNewPrivs:\t1\n")).is_ok());
    let off = parse::tool_exec(&status(caps, "901", NONE, "NoNewPrivs:\t0\n")).unwrap_err();
    assert!(off.starts_with("the program has NoNewPrivs 0, not 1"), "{off}");
    let gone = parse::tool_exec(&status(caps, "901", NONE, "")).unwrap_err();
    assert!(gone.starts_with("the program has NoNewPrivs (missing), not 1"), "{gone}");
}

#[test]
fn tool_exec_caps_runs_as_agentd_on_each_agent() {
    assert!(
        read::TOOL_EXEC.contains("sudo -n -u daffy /run/wrappers/bin/daffy-tool-exec /bin/sh -c")
    );
    let fake = Fake::default().on(
        "agent-",
        "getcap",
        &[ok(&seen("cap_setgid,cap_setuid=ep", "901", NONE))],
    );
    let o = opts();
    assert_eq!(
        read::tool_exec_caps(&ctx(&fake, &o)).unwrap(),
        "agent-1 cap_setgid,cap_setuid=ep -> uid 901, no caps, NoNewPrivs 1; agent-2 cap_setgid,cap_setuid=ep -> uid 901, no caps, NoNewPrivs 1"
    );
    let dropped = Output {
        code: Some(125),
        stdout: "/run/wrappers/bin/daffy-tool-exec cap_setgid,cap_setuid=ep\nuser 901 901\n".into(),
        stderr: "daffy-tool-exec: cannot become the tool user: setresuid: EPERM\n".into(),
    };
    let fake = Fake::default()
        .on("agent-1", "getcap", &[ok(&seen("cap_setgid,cap_setuid=ep", "901", NONE))])
        .on(
            "agent-2",
            "getcap",
            &[ok(&status("cap_setgid,cap_setuid=ep", "901", NONE, "NoNewPrivs:\t0\n"))],
        );
    let f = read::tool_exec_caps(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.starts_with("agent-2: the program has NoNewPrivs 0, not 1"), "{}", f.detail);
    let fake = Fake::default().on("agent-1", "getcap", &[dropped]);
    let f = read::tool_exec_caps(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(
        f.detail,
        "agent-1: no tool user or no uid in the output (daffy-tool-exec: cannot become the tool user: setresuid: EPERM)"
    );
}
