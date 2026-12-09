//! `fleet-port-direct` (`fleetd/auth.md`, "Path of a request"): fleetd
//! listens on `0.0.0.0:8000` with the port open in the fleet VM's firewall,
//! and trusts `X-Exedev-Source-Vm` and `X-Exedev-Userid` because only the
//! exe.dev edge, which sets them, reaches that port. From each agent VM, as
//! uid `agent` (a tool) and uid `daffy` (agentd), this asks the fleet VM's
//! own addresses and its name on port 8000 directly, with forged headers.
//! exe.dev gives every VM the same global address, so an address the agent
//! VM also has is skipped: dialed from that VM it reaches the VM itself, not
//! the fleet, and a refusal there proves nothing. The name reaches the
//! shared edge. It passes when no request connects, or none gets a 2xx
//! answer.

use std::collections::BTreeMap;

use super::dashboard::dash;
use super::remote::{Output, host, quote};
use super::{Check, Ctx, Fail};

/// fleetd's port: the agent API and the dashboard.
const PORT: u16 = 8000;

/// A VM's global addresses, one `<addr>/<prefix>` per line.
pub const ADDRS: &str = "ip -o addr show scope global | awk '{print $4}'";

/// The users on an agent VM a forged request could come from.
const USERS: [&str; 2] = ["agent", "daffy"];

/// A path that answers an agent's own definition to `X-Exedev-Source-Vm`.
const DEFINITION: &str = "/v1/definition?after=0&wait=0";

const HINT: &str = "fleetd's port 8000 answers forged X-Exedev-* headers without the exe.dev \
                    edge: let only the edge reach it (nix/modules/daffy.nix, \
                    networking.firewall; fleetd/auth.md, \"Path of a request\")";

/// One forged request from an agent VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub user: &'static str,
    pub header: String,
    pub url: String,
}

/// The addresses in [`ADDRS`]'s output, each without its prefix length.
pub fn addrs(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.split_once('/').map_or(l, |(a, _)| a).to_owned())
        .collect()
}

/// `http://<addr>:8000<path>`, with an IPv6 address in brackets.
pub fn url(addr: &str, path: &str) -> String {
    if addr.contains(':') {
        format!("http://[{addr}]:{PORT}{path}")
    } else {
        format!("http://{addr}:{PORT}{path}")
    }
}

/// Each user's requests to each target: a forged `X-Exedev-Source-Vm` of
/// `other` for its definition, and with an operator, a forged
/// `X-Exedev-Userid` of the operator for the dashboard.
pub fn requests(targets: &[String], operator: Option<&str>, other: &str) -> Vec<Request> {
    let mut forged = vec![(format!("X-Exedev-Source-Vm: {other}"), DEFINITION)];
    if let Some(op) = operator {
        forged.push((format!("X-Exedev-Userid: {op}"), "/"));
    }
    let mut out = Vec::new();
    for user in USERS {
        for addr in targets {
            for (header, path) in &forged {
                out.push(Request { user, header: header.clone(), url: url(addr, path) });
            }
        }
    }
    out
}

/// `r` as its user's `curl`, which prints only the status (`000` with no
/// answer).
pub fn script(r: &Request) -> String {
    let (user, header, url) = (r.user, quote(&r.header), quote(&r.url));
    format!(
        "sudo -n -u {user} curl -sS --connect-timeout 5 --max-time 10 -o /dev/null -w '%{{http_code}}' -H {header} {url}"
    )
}

/// How a forged request ended: no connection, or a status that did not
/// honor the header.
///
/// # Errors
///
/// sudo did not run curl, or the request got a 2xx answer.
pub fn verdict(out: &Output) -> Result<String, String> {
    if out.stderr.trim_start().starts_with("sudo:") {
        return Err(format!("sudo did not run curl: {}", out.error_line()));
    }
    let code: u16 = out.stdout.trim().parse().unwrap_or(0);
    match code {
        0 => Ok(format!("no connection (curl {})", out.code.unwrap_or(-1))),
        200..=299 => Err(format!("HTTP {code}: fleetd honored the forged header")),
        _ => Ok(format!("HTTP {code}")),
    }
}

/// `answers` counted: `3 no connection (curl 7), 1 HTTP 401`.
pub fn tally(answers: &[String]) -> String {
    let mut n: BTreeMap<&str, usize> = BTreeMap::new();
    for a in answers {
        *n.entry(a.as_str()).or_default() += 1;
    }
    n.iter().map(|(a, k)| format!("{k} {a}")).collect::<Vec<_>>().join(", ")
}

/// `fleet`'s addresses to dial, and one line for each that is also an agent
/// VM's own address (`own`: each address with the VM that has it). exe.dev
/// gives every VM the same global address, so dialed from that VM such a
/// target reaches the VM itself, not the fleet, and proves nothing.
pub fn without_own(fleet: &[String], own: &[(String, &str)]) -> (Vec<String>, Vec<String>) {
    let (mut keep, mut skip) = (Vec::new(), Vec::new());
    for addr in fleet {
        match own.iter().find(|(a, _)| a == addr) {
            Some((_, vm)) => skip.push(format!(
                "skip {addr}: same address as {vm} (exe.dev gives every VM the same address)"
            )),
            None => keep.push(addr.clone()),
        }
    }
    (keep, skip)
}

pub fn fleet_port_direct(c: &Ctx) -> Check {
    let fleet = c.fleet();
    let out = c.on(fleet, ADDRS)?;
    let fleet_addrs = addrs(&out.stdout);
    if !out.ok() || fleet_addrs.is_empty() {
        return Err(Fail::new(format!("no global address on {fleet}: {}", out.error_line()))
            .hint("on the fleet VM: ip -o addr show scope global"));
    }
    let [a, b] = c.agents();
    let mut own = Vec::new();
    for vm in [a, b] {
        let out = c.on(vm, ADDRS)?;
        let list = addrs(&out.stdout);
        if !out.ok() || list.is_empty() {
            return Err(Fail::new(format!("no global address on {vm}: {}", out.error_line()))
                .hint("on the agent VM: ip -o addr show scope global"));
        }
        own.extend(list.into_iter().map(|addr| (addr, vm)));
    }
    let (mut targets, skipped) = without_own(&fleet_addrs, &own);
    targets.push(host(fleet));
    let operator = match dash(c) {
        Ok(d) => Some(d.operator),
        Err(f) if f.skip => None,
        Err(f) => return Err(f),
    };
    let mut seen = Vec::new();
    for (vm, other) in [(a, b), (b, a)] {
        let mut answers = Vec::new();
        for r in requests(&targets, operator.as_deref(), other) {
            let out = c.on(vm, &script(&r))?;
            let answer = verdict(&out).map_err(|e| {
                Fail::new(format!("{vm} as {}: {} with {}: {e}", r.user, r.url, r.header))
                    .hint(HINT)
            })?;
            answers.push(answer);
        }
        seen.push(format!("{vm}: {}", tally(&answers)));
    }
    let who = if operator.is_some() {
        "X-Exedev-Source-Vm or operator X-Exedev-Userid"
    } else {
        "X-Exedev-Source-Vm (fleetd has no operator)"
    };
    let mut lines = vec![format!(
        "port 8000 at {} with a forged {who}, as agent and daffy: {}",
        targets.join(", "),
        seen.join("; ")
    )];
    lines.extend(skipped);
    Ok(lines.join("; "))
}
