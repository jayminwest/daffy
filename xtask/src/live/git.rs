//! The live tests of the git relay (`agentd/git.md`, "Tests"; M6
//! done-when 2) on `daffy-pm`: as uid `agent`, `git ls-remote` of
//! `--github-repo` through the relay (`git-ls-remote`); with `--write`, a
//! branch `agent/<pm>/live-<run>` pushed and deleted, with the bot as
//! GitHub's pusher (`git-push`), and a push to `main` that the D4 ruleset
//! refuses (`git-main-refused`). Each also finds the relay's journal
//! line for its request: git went through the relay.

use std::time::Duration;

use serde_json::Value;

use super::parse::{self, clip};
use super::pm::{now_ms, reach};
use super::remote::{Output, Target, quote};
use super::{Check, Ctx, Fail};

/// The integration host the tool user's git names (`/etc/gitconfig`
/// rewrites it to the relay).
pub const UPSTREAM: &str = "https://github.int.exe.xyz";
/// The tool user (`agentd/vm.md`).
const TOOL_USER: &str = "agent";
const EVERY: Duration = Duration::from_secs(3);

/// The integration URL of `repo` (`<owner>/<repo>`).
pub fn url(repo: &str) -> String {
    format!("{UPSTREAM}/{repo}.git")
}

/// `script` run by `sh` as the tool user, in `/tmp`, with its git config
/// as agentd's tools get it and no prompt.
pub fn as_agent(script: &str) -> String {
    format!(
        "sudo -n -u {TOOL_USER} env GIT_TERMINAL_PROMPT=0 GIT_CONFIG_GLOBAL=/home/{TOOL_USER}/.gitconfig sh -c {}",
        quote(&format!("cd /tmp && {script}"))
    )
}

/// The branch `git-push` makes and deletes (D4: `agent/<agent>/*`).
pub fn branch(pm: &str, nonce: &str) -> String {
    format!("agent/{pm}/live-{nonce}")
}

/// `--github-repo`, or a skip.
fn repo<'a>(c: &'a Ctx) -> Result<&'a str, Fail> {
    c.opts.github_repo.as_deref().ok_or_else(|| {
        Fail::skip("no GitHub repository for git").hint(
            "--github-repo <owner/repo> or DAFFY_LIVE_GITHUB_REPO: the repo of daffy-pm's github integration (spec/agents/pm.md)",
        )
    })
}

/// `script` as the tool user on `pm`; sudo's own refusal is a [`Fail`].
fn git(c: &Ctx, pm: &str, script: &str) -> Result<Output, Fail> {
    let out = c.on(pm, &as_agent(script))?;
    if out.stderr.trim_start().starts_with("sudo:") {
        return Err(Fail::new(format!("{pm}: sudo did not run git: {}", out.error_line()))
            .hint("the operator needs passwordless sudo (wheel)"));
    }
    Ok(out)
}

/// What to do about a git error on `pm` for `repo`.
pub fn hint(pm: &str, repo: &str, error: &str) -> String {
    let e = error.to_ascii_lowercase();
    if e.contains("who you are") || e.contains("identity unknown") {
        format!(
            "daffy-provision writes the tool user's author to /home/{TOOL_USER}/.gitconfig (agentd/git.md, \"Git config\")"
        )
    } else if e.contains("failed to connect to 127.0.0.1") {
        format!("the relay is not running: ssh {pm}.exe.xyz systemctl status daffy-git-relay")
    } else if e.contains("github.int.exe.xyz port") {
        "git went to the integration host, not the relay: /etc/gitconfig has no insteadOf (daffy.git.enable; agentd/git.md, \"Git config\")".into()
    } else if e.contains("403") || e.contains("404") || e.contains("not found") {
        format!(
            "attach a github integration for {repo} (no --readonly for a push): ssh exe.dev integrations add github --name github-{pm} --repository {repo} --attach vm:{pm}"
        )
    } else {
        format!("ssh {pm}.exe.xyz sudo journalctl -u daffy-git-relay -n 20")
    }
}

/// `what` failed on `pm`: git's error, with [`hint`].
fn failed(pm: &str, repo: &str, what: &str, out: &Output) -> Fail {
    let error = out.error_line();
    Fail::new(format!("{pm}: {what} exited {:?}: {}", out.code, clip(error, 300)))
        .hint(hint(pm, repo, error))
}

/// The ok relay journal lines (`git-relay <method> <repo> <service> 200
/// ...`) in `journal`.
pub fn relayed(journal: &str, method: &str, repo: &str, service: &str) -> usize {
    let want = format!("git-relay {method} {repo} {service} 200 ");
    journal.lines().filter(|l| l.trim_start().starts_with(&want)).count()
}

/// That the relay logged an ok `method service` for `repo` since `since`
/// (unix seconds): the request went through it.
fn through_relay(
    c: &Ctx,
    pm: &str,
    since: i64,
    (method, repo, service): (&str, &str, &str),
) -> Result<(), Fail> {
    let out = c.on(
        pm,
        &format!("sudo -n journalctl -u daffy-git-relay --since @{since} -o cat --no-pager"),
    )?;
    if relayed(&out.stdout, method, repo, service) > 0 {
        return Ok(());
    }
    Err(Fail::new(format!(
        "{pm}: git succeeded, but daffy-git-relay logged no ok {method} {repo} {service} since @{since}"
    ))
    .hint(format!(
        "git did not go through the relay: check /etc/gitconfig's insteadOf; ssh {pm}.exe.xyz sudo journalctl -u daffy-git-relay -n 20"
    )))
}

/// The branches in `git ls-remote <url> 'refs/heads/*'` output.
pub fn heads(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|l| {
            let (sha, name) = l.trim().split_once('\t')?;
            let name = name.strip_prefix("refs/heads/")?;
            (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| (name.to_owned(), sha.to_owned()))
        })
        .collect()
}

pub fn ls_remote(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let repo = repo(c)?;
    let since = now_ms(c, pm)? / 1000;
    let out = git(c, pm, &format!("git ls-remote {} 'refs/heads/*'", quote(&url(repo))))?;
    if !out.ok() {
        return Err(failed(pm, repo, "git ls-remote", &out));
    }
    let heads = heads(&out.stdout);
    if heads.is_empty() {
        return Err(Fail::new(format!("{pm}: git ls-remote of {repo} listed no branch")));
    }
    through_relay(c, pm, since, ("GET", repo, "git-upload-pack"))?;
    let main = heads
        .iter()
        .find(|(n, _)| n == "main")
        .map_or_else(String::new, |(_, s)| format!("; main at {}", &s[..12]));
    Ok(format!(
        "{pm}: as uid {TOOL_USER}, git ls-remote {} through the relay: {} branch(es){main}",
        url(repo),
        heads.len()
    ))
}

/// The commit `git-push`'s script pushed and its author, and that
/// `ls-remote` then showed `branch` at it.
///
/// # Errors
///
/// No `commit` line, or the branch is not at the commit.
pub fn pushed(stdout: &str, branch: &str) -> Result<(String, String), String> {
    let line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("commit "))
        .ok_or("the script printed no commit")?;
    let (sha, author) = line.split_once(' ').unwrap_or((line, ""));
    let want = format!("refs/heads/{branch}");
    let at = stdout.lines().find_map(|l| {
        let (s, r) = l.trim().split_once('\t')?;
        (r == want).then_some(s)
    });
    match at {
        Some(s) if s == sha => Ok((sha.to_owned(), author.trim().to_owned())),
        Some(s) => Err(format!("{branch} is at {s}, not the pushed {sha}")),
        None => Err(format!("ls-remote shows no {branch} after the push")),
    }
}

/// The `(activity_type, actor login)` of each activity in GitHub's
/// `GET /repos/{repo}/activity` answer.
///
/// # Errors
///
/// It is not a JSON array.
pub fn activities(json: &str) -> Result<Vec<(String, String)>, String> {
    let v: Value = serde_json::from_str(json.trim()).map_err(|e| format!("not JSON ({e})"))?;
    let list = v.as_array().ok_or("not a JSON array")?;
    Ok(list
        .iter()
        .map(|a| {
            let s = |v: &Value| v.as_str().unwrap_or("").to_owned();
            (s(&a["activity_type"]), s(&a["actor"]["login"]))
        })
        .collect())
}

pub fn push(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let repo = repo(c)?;
    let branch = branch(pm, &c.nonce);
    let (url, r) = (quote(&url(repo)), quote(&format!("refs/heads/{branch}")));
    let since = now_ms(c, pm)? / 1000;
    let message = quote(&format!(
        "daffy vm-live {}: a branch push through the relay; the test deletes it",
        c.nonce
    ));
    let script = format!(
        "set -e; d=$(mktemp -d); trap 'rm -rf \"$d\"' EXIT; git clone -q --depth 1 {url} \"$d/r\"; cd \"$d/r\"; \
         git commit -q --allow-empty -m {message}; git log -1 --format='commit %H %an <%ae>'; \
         git push -q origin HEAD:{r}; git ls-remote origin {r}"
    );
    let out = git(c, pm, &script);
    // Delete whatever the push made before any check can return.
    let delete = git(
        c,
        pm,
        &format!(
            "d=$(mktemp -d); trap 'rm -rf \"$d\"' EXIT; git init -q \"$d\"; git -C \"$d\" push -q {url} :{r}"
        ),
    );
    let out = out?;
    if !out.ok() {
        return Err(failed(pm, repo, "the clone, commit and push", &out));
    }
    let (sha, author) =
        pushed(&out.stdout, &branch).map_err(|e| Fail::new(format!("{pm}: {e}")))?;
    let by_hand = format!("delete it by hand: gh api -X DELETE repos/{repo}/git/{r}");
    match delete {
        Ok(d) if d.ok() => {}
        Ok(d) => {
            return Err(Fail::new(format!(
                "{pm}: pushed {branch}, but its delete failed: {}",
                d.error_line()
            ))
            .hint(by_hand));
        }
        Err(f) => return Err(f.hint(by_hand)),
    }
    let left = git(c, pm, &format!("git ls-remote {url} {r}"))?;
    if !left.ok() || !left.stdout.trim().is_empty() {
        return Err(
            Fail::new(format!("{pm}: {branch} is still in {repo} after its delete")).hint(by_hand)
        );
    }
    through_relay(c, pm, since, ("POST", repo, "git-receive-pack"))?;
    let seen = pushers(c, repo, &branch)?;
    Ok(format!(
        "{pm}: as uid {TOOL_USER}, pushed {} ({author}) to {branch} through the relay and deleted it; GitHub's pusher: {seen}",
        sha.get(..12).unwrap_or(&sha)
    ))
}

/// Who GitHub says pushed and deleted `branch`: the bot, never the
/// operator (`agentd/git.md`, "Integration": no `--act-as-user`).
fn pushers(c: &Ctx, repo: &str, branch: &str) -> Result<String, Fail> {
    let script =
        format!("gh api {}", quote(&format!("repos/{repo}/activity?ref=refs/heads/{branch}")));
    let found = c.poll(EVERY, || {
        let out = c.run(&Target::Local, &script)?;
        if !out.ok() {
            return Err(Fail::new(format!("gh api repos/{repo}/activity: {}", out.error_line()))
                .hint("gh auth status: gh must read the repository"));
        }
        let list = activities(&out.stdout)
            .map_err(|e| Fail::new(format!("gh api repos/{repo}/activity: {e}")))?;
        Ok((!list.is_empty()).then_some(list))
    })?;
    let list = found.ok_or_else(|| {
        Fail::new(format!("GitHub lists no activity on {branch} in {repo} after {:?}", c.opts.wait))
    })?;
    let people: Vec<String> = list
        .iter()
        .filter(|(_, login)| !login.ends_with("[bot]"))
        .map(|(kind, login)| format!("{kind} by {login}"))
        .collect();
    if !people.is_empty() {
        return Err(Fail::new(format!(
            "GitHub shows a person, not the bot, on {branch}: {}",
            people.join(", ")
        ))
        .hint("make the integration without --act-as-user (agentd/git.md, \"Integration\")"));
    }
    let shown: Vec<String> = list.iter().map(|(k, l)| format!("{k} by {l}")).collect();
    Ok(shown.join(", "))
}

/// The rule types GitHub applies to `main` (`GET
/// /repos/{repo}/rules/branches/main`).
///
/// # Errors
///
/// It is not a JSON array.
pub fn rules(json: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(json.trim()).map_err(|e| format!("not JSON ({e})"))?;
    let list = v.as_array().ok_or("not a JSON array")?;
    Ok(list.iter().filter_map(|r| r["type"].as_str().map(str::to_owned)).collect())
}

/// The rule types that refuse a fast-forward push from an actor that
/// cannot bypass them: D4's ruleset has one.
pub const REFUSE_PUSH: &[&str] = &[
    "update",
    "pull_request",
    "required_status_checks",
    "required_signatures",
    "required_deployments",
];

/// How the push to `main` from `pm` ended: refused by a ruleset (the
/// `remote:` lines), or why that is a failure.
///
/// # Errors
///
/// The push landed (the script puts `main` back), GitHub refused it for
/// another reason, or git failed before GitHub answered.
pub fn refusal(pm: &str, repo: &str, out: &Output) -> Check {
    let said = parse::lines(&out.stdout);
    let has = |w: &str| said.iter().any(|l| l == w);
    if has("accepted") {
        let old = out.stdout.lines().find_map(|l| l.strip_prefix("old ")).unwrap_or("?");
        let back = if has("restored") {
            format!("the test put main back at {old}")
        } else {
            format!("putting main back at {old} failed: {}", out.error_line())
        };
        return Err(Fail::new(format!("{pm}: GitHub accepted the push to main of {repo}; {back}")).hint(
            "the D4 ruleset does not cover the exe.dev GitHub App (is it a bypass actor?): fix it (daffy-93da) and check main's history",
        ));
    }
    let stderr = out.stderr.to_ascii_lowercase();
    let rejected = has("refused") && stderr.contains("[remote rejected]");
    if rejected && stderr.contains("rule") {
        let remote: Vec<&str> = out
            .stderr
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("remote:") && *l != "remote:")
            .take(3)
            .collect();
        return Ok(clip(&remote.join(" "), 300));
    }
    let why = if rejected {
        "GitHub refused it, but not by a ruleset"
    } else {
        "git failed before GitHub answered"
    };
    Err(Fail::new(format!("{pm}: the push to main: {why}: {}", clip(out.error_line(), 300)))
        .hint(hint(pm, repo, out.error_line())))
}

pub fn main_refused(c: &Ctx) -> Check {
    let pm = reach(c)?;
    let repo = repo(c)?;
    let gh = c.run(
        &Target::Local,
        &format!("gh api {}", quote(&format!("repos/{repo}/rules/branches/main"))),
    )?;
    if !gh.ok() {
        return Err(Fail::new(format!(
            "gh api repos/{repo}/rules/branches/main: {}",
            gh.error_line()
        ))
        .hint("gh auth status: gh must read the repository"));
    }
    let rules = rules(&gh.stdout).map_err(|e| Fail::new(format!("gh api rules: {e}")))?;
    if !rules.iter().any(|r| REFUSE_PUSH.contains(&r.as_str())) {
        let have = if rules.is_empty() { "none".into() } else { rules.join(", ") };
        return Err(Fail::skip(format!(
            "no rule on main in {repo} refuses a push (rules: {have}), so the push could land"
        ))
        .hint(
            "D4: add a ruleset on main that refuses the exe.dev GitHub App's pushes (daffy-93da), then run again",
        ));
    }
    let since = now_ms(c, pm)? / 1000;
    let message =
        quote(&format!("daffy vm-live {}: a push to main the D4 ruleset must refuse", c.nonce));
    let script = format!(
        "set -e; d=$(mktemp -d); trap 'rm -rf \"$d\"' EXIT; git clone -q --depth 1 --branch main {} \"$d/r\"; cd \"$d/r\"; \
         old=$(git rev-parse HEAD); git commit -q --allow-empty -m {message}; new=$(git rev-parse HEAD); \
         echo \"old $old\"; echo \"new $new\"; \
         if git push origin HEAD:refs/heads/main; then echo accepted; \
         git push -q --force-with-lease=refs/heads/main:$new origin $old:refs/heads/main && echo restored; \
         else echo refused; fi",
        quote(&url(repo))
    );
    let out = git(c, pm, &script)?;
    if !out.stdout.lines().any(|l| l.starts_with("new ")) {
        return Err(failed(pm, repo, "the clone and commit", &out));
    }
    let said = refusal(pm, repo, &out)?;
    // GitHub refuses a ref inside the push's 200 answer (report-status).
    through_relay(c, pm, since, ("POST", repo, "git-receive-pack"))?;
    Ok(format!(
        "{pm}: as uid {TOOL_USER}, a push to main of {repo} through the relay was refused (rules on main: {}): {said}",
        rules.join(", ")
    ))
}
