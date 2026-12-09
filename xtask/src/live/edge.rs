//! `edge-secret` (`fleetd/auth.md`, "Edge secret", daffy-435929): only
//! under `daffy.fleet.edgeSecret.enforce` (fleetd's `--edge-secret-enforce`);
//! a skip, with the reason, otherwise.
//!
//! 1. From each agent VM, as agentd's user, the `fleetd` integration gets
//!    2xx: the edge adds the bearer.
//! 2. The same with an `Authorization` the VM sends itself: still 2xx, so
//!    the edge's bearer replaced it (an appended one is a duplicate, 401;
//!    the VM's alone is wrong, 401).
//! 3. On the fleet VM, a request to `127.0.0.1:8000` with a forged
//!    `X-Exedev-Source-Vm` and no bearer, or a guessed one, gets 401 with
//!    code `edge_secret`: the case a loopback exemption would miss.

use super::dashboard::ARGV;
use super::parse::curl_status;
use super::read::{agentd_call, as_agentd, curl};
use super::remote::quote;
use super::{Check, Ctx, Fail};

/// The flag of `daffy.fleet.edgeSecret.enforce` in fleetd's argv.
pub const ENFORCE: &str = "--edge-secret-enforce";

/// An agent path that answers the agent's own definition.
const DEFINITION: &str = "/definition?after=0&wait=0";

/// fleetd on the fleet VM's loopback: the edge's own path to it.
const LOOPBACK: &str = "http://127.0.0.1:8000/v1/definition?after=0&wait=0";

const APPENDS: &str = "the edge appends or keeps the VM's Authorization instead of replacing it: \
                       see docs/runbooks/edge-secret.md, \"If the edge appends\"";

const HINT: &str = "install the secret at exe.dev with the one command of \
                    docs/runbooks/edge-secret.md, \"A2. Make the secret and install it\"";

/// `true` when fleetd's argv (one argument per line) has [`ENFORCE`].
pub fn enforced(argv: &str) -> bool {
    argv.lines().any(|a| a.trim() == ENFORCE)
}

/// The `Authorization` an agent VM sends itself, which the edge must
/// replace; and the guess sent to the loopback.
fn guess(nonce: &str) -> String {
    format!("Authorization: Bearer daffy-live-guess-{nonce}")
}

pub fn edge_secret(c: &Ctx) -> Check {
    let fleet = c.fleet();
    let argv = c.on(fleet, ARGV)?;
    if !argv.ok() {
        return Err(Fail::new(format!("{fleet}: no fleetd argv: {}", argv.error_line()))
            .hint("on the fleet VM: systemctl status fleetd"));
    }
    if !enforced(&argv.stdout) {
        return Err(Fail::skip(format!(
            "fleetd runs without {ENFORCE} (daffy.fleet.edgeSecret.enforce = false): a missing or \
             wrong secret is answered, so nothing here can fail"
        )));
    }
    let own = guess(&c.nonce);
    let mut seen = Vec::new();
    for vm in c.agents() {
        through_the_edge(c, vm, &own)?;
        seen.push(format!("{vm}: 2xx, also with its own bearer"));
    }
    seen.push(loopback(c, &own)?);
    Ok(seen.join("; "))
}

/// Steps 1 and 2 from agent VM `vm`.
fn through_the_edge(c: &Ctx, vm: &str, own: &str) -> Result<(), Fail> {
    for (label, args) in [("no header", String::new()), ("its own bearer", own_header(own))] {
        let out = c.on(vm, &as_agentd(&args, DEFINITION))?;
        let (body, code) = agentd_call(vm, "GET /v1/definition", &out)?;
        if (200..300).contains(&code) {
            continue;
        }
        let hint = if args.is_empty() { HINT } else { APPENDS };
        return Err(Fail::new(format!(
            "{vm} with {label}: GET /v1/definition answered {code}: {}",
            clip(body)
        ))
        .hint(hint));
    }
    Ok(())
}

/// Step 3 on the fleet VM.
fn loopback(c: &Ctx, own: &str) -> Check {
    let fleet = c.fleet();
    let claimed = c.agents()[0];
    let forged = format!("-H {}", quote(&format!("X-Exedev-Source-Vm: {claimed}")));
    for (label, extra) in [("no bearer", String::new()), ("a guessed bearer", own_header(own))] {
        let out = c.on(fleet, &curl(&format!("{forged}{extra}"), LOOPBACK))?;
        let (body, code) = curl_status(&out.stdout);
        if code != 401 || !body.contains("edge_secret") {
            return Err(Fail::new(format!(
                "{fleet}: 127.0.0.1:8000 with a forged X-Exedev-Source-Vm and {label} answered \
                 {code}, not 401 edge_secret: {}",
                clip(body)
            ))
            .hint("fleetd must check the edge secret on every peer address, loopback included"));
        }
    }
    Ok(format!("{fleet} loopback, forged {claimed}: 401 without and with a guessed bearer"))
}

/// ` -H '<header>'`, for a `curl` argument list.
fn own_header(header: &str) -> String {
    format!(" -H {}", quote(header))
}

fn clip(body: &str) -> String {
    body.chars().take(200).collect()
}
