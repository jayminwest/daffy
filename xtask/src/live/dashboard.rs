//! The dashboard's live tests (`fleetd/auth.md`, `fleetd/dashboard.md`):
//! the exe.dev proxy in front of port 8000, and the pages that need the
//! edge (`daffy-exe-api`, a real agent's replication).
//!
//! The proxy tests run here, through `https://<fleet>.exe.xyz:8000`. The
//! others reach port 8000 on the fleet VM itself (`127.0.0.1:8000`, no
//! proxy) as an operator: the first id of fleetd's own `--operators` or of
//! its [`OPERATORS`] file, and the origin of its `--dashboard-url` for a
//! write. Kill agent
//! (`dashboard-stop`, `--destructive`) is in `destructive.rs`, on [`dash`]
//! and [`post`].

use std::fmt::Write as _;
use std::time::Duration;

use serde_json::Value;

use super::parse::{clip, curl_status};
use super::read::curl;
use super::remote::{Target, quote};
use super::token::{Print, vm_token};
use super::{Check, Ctx, Fail};

const EVERY: Duration = Duration::from_secs(1);

/// NixOS's system profile on a VM.
const SW: &str = "/run/current-system/sw/bin";

/// The spec's bound for a new event in an open page (M4 test 1).
const LIVE_MS: i64 = 2000;

/// How a test asks fleetd's port 8000 as an operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dash {
    pub operator: String,
    pub origin: String,
}

/// fleetd's argv on the fleet VM, one argument per line.
pub(super) const ARGV: &str =
    "tr '\\0' '\\n' < /proc/$(systemctl show -p MainPID --value fleetd)/cmdline";

/// fleetd's operators file (`fleetd/auth.md`): one entry per line, `"<id>"`
/// or `"<id> ro"`, `#` for a comment. `sudo`: the data directory is `0710`.
pub(super) const OPERATORS: &str = "sudo -n cat /var/lib/fleetd/operators 2>/dev/null";

/// The id of an operator entry, `"<id>"` or `"<id> ro"`, and whether it is
/// read-only (`fleetd/auth.md`, "Operators"): `None` for any other entry,
/// which fleetd refuses to start on.
fn operator_entry(entry: &str) -> Option<(String, bool)> {
    let mut fields = entry.split_ascii_whitespace();
    let id = fields.next()?;
    let read_only = match (fields.next(), fields.next()) {
        (None, _) => false,
        (Some("ro"), None) => true,
        _ => return None,
    };
    Some((id.to_owned(), read_only))
}

/// The ids of an [`OPERATORS`] file that may write: a read-only one
/// (`"<id> ro"`) is left out, as the live checks post the dashboard's forms.
fn operators_file(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(operator_entry)
        .filter_map(|(id, read_only)| (!read_only).then_some(id))
}

/// `--operators` (comma-separated, repeatable) and `--dashboard-url` from
/// fleetd's argv, one argument per line. The operators are those that may
/// write: a read-only one (`"<id> ro"`) is left out.
pub fn fleetd_args(text: &str) -> (Vec<String>, Option<String>) {
    let args: Vec<&str> = text.lines().map(str::trim).collect();
    let (mut operators, mut url) = (Vec::new(), None);
    for (i, a) in args.iter().enumerate() {
        let value = |flag: &str| match a.strip_prefix(flag) {
            Some("") => args.get(i + 1).copied(),
            Some(v) => v.strip_prefix('='),
            None => None,
        };
        if let Some(v) = value("--operators") {
            operators.extend(
                v.split(',')
                    .filter_map(operator_entry)
                    .filter_map(|(id, read_only)| (!read_only).then_some(id)),
            );
        } else if let Some(v) = value("--dashboard-url") {
            url = Some(v.to_owned());
        }
    }
    (operators, url)
}

/// The origin of `url`: scheme, host and port, no path.
pub fn origin(url: &str) -> &str {
    let rest = url.find("://").map_or(0, |i| i + 3);
    url[rest..].find('/').map_or(url, |end| &url[..rest + end])
}

/// The operator and origin fleetd runs with: its `--operators`, else its
/// [`OPERATORS`] file. A fleetd with no operator is a skip: nobody may use
/// its dashboard yet.
pub fn dash(c: &Ctx) -> Result<Dash, Fail> {
    let fleet = c.fleet();
    let out = c.on(fleet, ARGV)?;
    let (operators, url) = fleetd_args(&out.stdout);
    if !out.ok() || out.stdout.trim().is_empty() {
        return Err(Fail::new(format!(
            "cannot read fleetd's argv on {fleet}: {}",
            out.error_line()
        ))
        .hint("on the fleet VM: systemctl status fleetd"));
    }
    let from_file = || -> Result<Option<String>, Fail> {
        let out = c.on(fleet, OPERATORS)?;
        Ok(if out.ok() { operators_file(&out.stdout).next() } else { None })
    };
    let operator = match operators.into_iter().next() {
        Some(o) => o,
        None => from_file()?.ok_or_else(|| {
            Fail::skip("fleetd has no operators: nobody may use the dashboard").hint(
                "add your exe.dev user id to /var/lib/fleetd/operators on the fleet VM and \
                 restart fleetd",
            )
        })?,
    };
    let url = url.unwrap_or_else(|| format!("https://{fleet}.exe.xyz:8000"));
    Ok(Dash { operator, origin: origin(&url).to_owned() })
}

/// A fleetd before the dashboard answers every page with this JSON 404.
fn no_dashboard(body: &str, code: u16) -> bool {
    code == 404 && body.contains("\"no such path\"")
}

fn old_fleetd(c: &Ctx) -> Fail {
    Fail::new(format!("fleetd on {} serves no dashboard: it runs a build before M4", c.fleet()))
        .hint("deploy a build with the dashboard to the fleet VM (daffy-deploy)")
}

/// `curl` on the fleet VM to port 8000 as the operator; `args` adds flags.
pub fn ask(c: &Ctx, d: &Dash, args: &str, path: &str) -> Result<(String, u16), Fail> {
    let user = quote(&format!("X-Exedev-Userid: {}", d.operator));
    let script = curl(&format!("-H {user} {args}"), &format!("http://127.0.0.1:8000{path}"));
    let out = c.on(c.fleet(), &script)?;
    let (body, code) = curl_status(&out.stdout);
    if code == 0 {
        return Err(Fail::new(format!(
            "port 8000 on {}: no answer: {}",
            c.fleet(),
            out.error_line()
        )));
    }
    if no_dashboard(body, code) {
        return Err(old_fleetd(c));
    }
    Ok((body.to_owned(), code))
}

/// A dashboard form post from the dashboard's own origin: 303, or the
/// refusal's page.
pub fn post(c: &Ctx, d: &Dash, path: &str, form: &[(&str, &str)]) -> Result<(), Fail> {
    let fields = form.iter().fold(String::new(), |mut out, (k, v)| {
        let _ = write!(out, " --data-urlencode {}", quote(&format!("{k}={v}")));
        out
    });
    let args = format!("-X POST -H {}{fields}", quote(&format!("Origin: {}", d.origin)));
    match ask(c, d, &args, path)? {
        (_, 303) => Ok(()),
        (body, code) => Err(Fail::new(format!(
            "POST {path} answered {code}, not 303: {}",
            clip(body.trim(), 300)
        ))),
    }
}

/// `curl ... -w '\n%{http_code} %{redirect_url}'` output: body, status, location.
pub fn redirect(stdout: &str) -> (&str, u16, &str) {
    let text = stdout.trim_end_matches('\n');
    let (body, last) = text.rsplit_once('\n').unwrap_or(("", text));
    let (code, to) = last.split_once(' ').unwrap_or((last, ""));
    (body, code.trim().parse().unwrap_or(0), to.trim())
}

pub fn login_redirect(c: &Ctx) -> Check {
    let base = format!("https://{}.exe.xyz:8000", c.fleet());
    let agent = c.agents()[0];
    let forged = format!(
        "-H {} -H {}",
        quote(&format!("X-Exedev-Userid: vmlive-{}", c.nonce)),
        quote(&format!("X-Exedev-Source-Vm: {agent}"))
    );
    let mut seen = Vec::new();
    for (path, args) in [("/".to_owned(), String::new()), (format!("/agents/{agent}"), forged)] {
        let url = format!("{base}{path}");
        let script = format!(
            "curl -sS --max-time 40 -w '\\n%{{http_code}} %{{redirect_url}}' {args} {}",
            quote(&url)
        );
        let out = c.run(&Target::Local, &script)?;
        let (body, code, to) = redirect(&out.stdout);
        if !(300..400).contains(&code) || !to.contains("/__exe.dev/login") {
            return Err(Fail::new(format!(
                "{url} answered {code} {to}, not a redirect to the exe.dev login: {}",
                clip(body.trim(), 200)
            ))
            .hint(format!("port 8000 must be private: ssh exe.dev share show {}", c.fleet())));
        }
        seen.push(format!("{path} {code}"));
    }
    Ok(format!("no login, forged headers or not: {} to /__exe.dev/login", seen.join(", ")))
}

/// The user id a 403 page names: `exe.dev user <id> (...) is not a daffy operator`.
pub fn refused_user(body: &str) -> Option<&str> {
    let at = body.find("exe.dev user ")? + "exe.dev user ".len();
    body[at..].split_whitespace().next()
}

pub fn forged_user(c: &Ctx) -> Check {
    let host = format!("{}.exe.xyz", c.fleet());
    let forged_id = format!("vmlive-forged-{}", c.nonce);
    let headers = [
        format!("X-Exedev-Userid: {forged_id}"),
        "X-Exedev-Email: vmlive@example.com".into(),
        format!("X-Exedev-Source-Vm: {}", c.agents()[0]),
    ]
    .iter()
    .map(|h| format!("-H {}", quote(h)))
    .collect::<Vec<_>>()
    .join(" ");
    let out = c.run(
        &Target::Local,
        &vm_token(&host, &headers, &format!("https://{host}:8000/"), Print::Answer),
    )?;
    let (body, code) = curl_status(&out.stdout);
    let forged = |what: &str| {
        Fail::new(format!("fleetd saw a forged {what}: the exe.dev proxy passes it from a client"))
            .hint("fleetd/auth.md must not trust the header alone")
    };
    if body.contains(&forged_id) {
        return Err(forged("X-Exedev-Userid"));
    }
    if body.contains("agent_not_allowed") {
        return Err(forged("X-Exedev-Source-Vm"));
    }
    match (code, refused_user(body)) {
        (0, _) => Err(Fail::skip("no ssh key made a VM token that the proxy takes").hint(
            "vm-live signs with the keys `ssh -G <fleet>.exe.xyz` names; one must be on your exe.dev account (ssh exe.dev whoami)",
        )),
        _ if no_dashboard(body, code) => Err(old_fleetd(c)),
        (200, _) => Ok("the token's user is an operator: 200; the forged id and Source-Vm did not reach fleetd".into()),
        (403, Some(user)) if body.contains("is not a daffy operator") => {
            Ok(format!("fleetd saw the token's user {user}, not the forged id; 403"))
        }
        _ => Err(Fail::new(format!("port 8000 answered {code}: {}", clip(body.trim(), 200)))),
    }
}

/// The `<form` tags of `html` that neither sign out nor only read (a
/// `method="get"` filter or search bar): forms that write.
pub fn writing_forms(html: &str) -> Vec<&str> {
    html.match_indices("<form")
        .map(|(at, _)| &html[at..html[at..].find('>').map_or(html.len(), |e| at + e + 1)])
        .filter(|tag| !tag.contains("/__exe.dev/logout") && !tag.contains("method=\"get\""))
        .collect()
}

pub fn files(c: &Ctx) -> Check {
    let d = dash(c)?;
    let agent = c.agents()[0];
    let dir = "/home/agent";
    let (body, code) = ask(c, &d, "", &format!("/agents/{agent}/context/files?path={dir}"))?;
    if code != 200 {
        return Err(Fail::new(format!(
            "the files page of {agent} answered {code}: {}",
            clip(&body, 300)
        ))
        .hint("its error box names the code: exe_api_down, vm_<state> or daffy files' own"));
    }
    let ls = c.on(agent, &format!("sudo -n -u agent ls -A {dir}"))?;
    if !ls.ok() {
        return Err(Fail::new(format!("{agent}: ls {dir} as agent failed: {}", ls.error_line())));
    }
    let names: Vec<&str> =
        ls.stdout.lines().filter(|n| !n.contains(['&', '<', '>', '"', '\''])).collect();
    if let Some(missing) = names.iter().find(|n| !body.contains(&format!(">{n}"))) {
        return Err(Fail::new(format!(
            "the page lists no {missing}, which user agent sees in {dir} on {agent}"
        )));
    }
    let forms = writing_forms(&body);
    if !forms.is_empty() || body.contains("<textarea") {
        return Err(Fail::new(format!(
            "the files page has a form that writes: {}",
            forms.join(" ")
        )));
    }
    Ok(format!(
        "{agent} {dir}: the {} entries user agent sees, through daffy-exe-api; no form writes",
        names.len()
    ))
}

/// One SSE `patch` a capture holds: when it arrived (ms) and its data.
#[derive(Debug, Clone, PartialEq)]
pub struct Patch {
    pub at_ms: i64,
    pub op: String,
    pub id: String,
    pub html: String,
}

/// The `patch` events of a capture whose lines are `<unix ms> <SSE line>`.
pub fn patches(capture: &str) -> Vec<Patch> {
    capture
        .lines()
        .filter_map(|l| {
            let (at, line) = l.split_once(' ')?;
            let v: Value = serde_json::from_str(line.strip_prefix("data:")?.trim()).ok()?;
            Some(Patch {
                at_ms: at.parse().ok()?,
                op: v["op"].as_str()?.into(),
                id: v["id"].as_str()?.into(),
                html: v["html"].as_str().unwrap_or("").into(),
            })
        })
        .collect()
}

/// Whether a capture is an SSE stream: its first line is a field or a
/// comment. `None` while it is empty.
pub fn is_stream(capture: &str) -> Option<bool> {
    let first = capture.lines().next()?;
    let line = first.split_once(' ').map_or("", |(_, l)| l);
    Some(["event:", "data:", "id:", "retry:", ":"].iter().any(|f| line.starts_with(f)))
}

/// Opens `paths`' streams on the fleet VM as the operator, each in the
/// background into `<file>.<i>`, a line per SSE line with its arrival (ms).
/// Each runs in a session of its own, so it outlives the ssh command, and
/// in NixOS's `sh`: exe.dev's busybox `sh` runs its own `date` (no `%N`)
/// whatever `PATH` says.
fn open_streams(c: &Ctx, d: &Dash, file: &str, paths: &[String]) -> Result<(), Fail> {
    let inner = "curl -sN --max-time \"$3\" -H \"$2\" \"http://127.0.0.1:8000$1\" \
                 | while IFS= read -r l; do printf '%s %s\\n' \"$(date +%s%3N)\" \"$l\"; done";
    let user = quote(&format!("X-Exedev-Userid: {}", d.operator));
    let secs = c.opts.wait.as_secs() + 60;
    let mut script = format!("rm -f {file}.*; ");
    for (i, p) in paths.iter().enumerate() {
        let _ = write!(
            script,
            "setsid {SW}/sh -c {} _ {} {user} {secs} > {file}.{i} 2>&1 < /dev/null & echo $! >> {file}.pids; ",
            quote(inner),
            quote(p)
        );
    }
    let out = c.on(c.fleet(), &script)?;
    if out.ok() {
        Ok(())
    } else {
        Err(Fail::new(format!("cannot open the streams: {}", out.error_line())))
    }
}

/// Each capture's text, in `paths` order.
fn captures(c: &Ctx, file: &str, n: usize) -> Result<Vec<String>, Fail> {
    let script: Vec<String> =
        (0..n).map(|i| format!("cat {file}.{i} 2>/dev/null; echo '@@@'")).collect();
    let out = c.on(c.fleet(), &script.join("; "))?;
    Ok(out.stdout.split("@@@\n").take(n).map(str::to_owned).collect())
}

/// A patch of `capture` whose html holds every one of `needles`.
fn find<'a>(capture: &'a [Patch], needles: &[&str]) -> Option<&'a Patch> {
    capture.iter().find(|p| needles.iter().all(|n| p.html.contains(n)))
}

pub fn live_event(c: &Ctx) -> Check {
    let d = dash(c)?;
    let agent = c.agents()[0];
    let status = c.daffy(agent, "status")?;
    if let Some(by) = status["paused"]["by"].as_str() {
        return Err(Fail::skip(format!("{agent} is already paused by {by}")));
    }
    let file = format!("/tmp/{}", c.nonce);
    let paths = ["/stream".to_owned(), format!("/agents/{agent}/stream")];
    open_streams(c, &d, &file, &paths)?;
    let mut paused = false;
    let result = paused_in_pages(c, agent, &file, &paths, &mut paused);
    // Always resumed, also after a failure once paused.
    let resumed = if paused { c.daffy(agent, "resume").map(drop) } else { Ok(()) };
    let _ = c.on(
        c.fleet(),
        &format!("for p in $(cat {file}.pids); do pkill -s $p; done; rm -f {file}.*"),
    );
    let got = result?;
    resumed?;
    Ok(got)
}

/// Waits for both streams, pauses `agent`, and checks that the pause is
/// in each page within [`LIVE_MS`] of the event's time. Sets `paused`
/// once it paused the agent.
fn paused_in_pages(c: &Ctx, agent: &str, file: &str, paths: &[String], paused: &mut bool) -> Check {
    let open = c.poll(EVERY, || {
        let caps = captures(c, file, paths.len())?;
        if let Some((p, cap)) = paths.iter().zip(&caps).find(|(_, t)| is_stream(t) == Some(false)) {
            return Err(Fail::new(format!("{p} is not a stream: {}", clip(cap.trim(), 200)))
                .hint("deploy a build with the dashboard's live updates to the fleet VM"));
        }
        Ok(caps.iter().all(|t| !patches(t).is_empty()).then_some(()))
    })?;
    open.ok_or_else(|| Fail::new(format!("the streams {} sent no patch", paths.join(", "))))?;
    let pause = c.daffy(agent, &format!("pause vm-live {}", c.nonce))?;
    *paused = true;
    let seq = pause["seq"].as_u64().ok_or_else(|| Fail::new("daffy pause gave no seq"))?;
    let log =
        c.daffy(agent, &format!("log --since {} --kinds agent_paused", seq.saturating_sub(1)))?;
    let ts = log["events"]
        .as_array()
        .and_then(|e| e.iter().find(|e| e["seq"] == seq))
        .and_then(|e| e["ts"].as_i64())
        .ok_or_else(|| Fail::new(format!("{agent}'s log has no agent_paused at seq {seq}")))?;
    let (row, line) = (format!("id=\"agent-{agent}\""), format!(">{seq}<"));
    let needles = [vec![row.as_str(), "agent_paused", &line], vec!["agent_paused", &line]];
    let found = c.poll(EVERY, || {
        let caps = captures(c, file, paths.len())?;
        let hits: Vec<Option<Patch>> =
            caps.iter().zip(&needles).map(|(t, n)| find(&patches(t), n).cloned()).collect();
        Ok(hits.iter().all(Option::is_some).then(|| hits.into_iter().flatten().collect::<Vec<_>>()))
    })?;
    let found = found.ok_or_else(|| {
        Fail::new(format!(
            "agent_paused (seq {seq}) is not in both pages' streams within {}s",
            c.opts.wait.as_secs()
        ))
    })?;
    let mut seen = Vec::new();
    for (p, hit) in paths.iter().zip(&found) {
        let lag = hit.at_ms - ts;
        if lag > LIVE_MS {
            return Err(Fail::new(format!(
                "{p}: agent_paused (seq {seq}) came {lag} ms after the event, over {LIVE_MS}"
            ))
            .hint("the VMs' clocks may differ: compare `date +%s%3N` on both"));
        }
        seen.push(format!("{p} {} {} after {lag} ms", hit.op, hit.id));
    }
    Ok(format!("{agent} paused (seq {seq}): {}", seen.join("; ")))
}
