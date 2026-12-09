//! `git-*`: git as uid agent on daffy-pm through the relay, a branch
//! pushed and deleted, and a push to `main` the D4 ruleset refuses.

use super::super::git;
use super::super::{Options, Status, TESTS, Tier, run, selected};
use super::{Fake, Output, ctx, ok, opts};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const NEW: &str = "fedcba9876543210fedcba9876543210fedcba98";
const BRANCH: &str = "agent/pm/live-N1";

fn with_repo() -> Options {
    Options { github_repo: Some("o/daffy".into()), write: true, ..opts() }
}

fn err(code: i32, stdout: &str, stderr: &str) -> Output {
    Output { code: Some(code), stdout: stdout.into(), stderr: stderr.into() }
}

/// daffy-pm answers ssh, has a clock, and the relay's journal has `lines`.
fn pm(lines: &str) -> Fake {
    Fake::default()
        .on("pm", "date +%s", &[ok("1700000000\n")])
        .on("pm", "journalctl -u daffy-git-relay --since @1700000000", &[ok(lines)])
        .on("pm", "true", &[ok("")])
}

#[test]
fn the_git_tests_are_registered_on_daffy_pm_and_only_ls_remote_reads() {
    let tiers: Vec<(&str, Tier)> =
        TESTS.iter().filter(|t| t.name.starts_with("git-")).map(|t| (t.name, t.tier)).collect();
    assert_eq!(
        tiers,
        [
            ("git-ls-remote", Tier::Read),
            ("git-push", Tier::Write),
            ("git-main-refused", Tier::Write)
        ]
    );
    let o = Options { only: vec!["git-push".into(), "git-main-refused".into()], ..opts() };
    let fake = Fake::default();
    let out = run(&ctx(&fake, &o), &selected(&o), &std::time::Instant::now);
    assert!(out.iter().all(|t| t.status == Status::Skip && t.detail == "needs --write"));
    assert_eq!(fake.calls.borrow().len(), 0);
}

#[test]
fn git_runs_as_the_tool_user_with_its_config_and_no_prompt() {
    assert_eq!(git::url("o/daffy"), "https://github.int.exe.xyz/o/daffy.git");
    assert_eq!(git::branch("daffy-pm", "vmlive1"), "agent/daffy-pm/live-vmlive1");
    assert_eq!(
        git::as_agent("git ls-remote 'x y'"),
        "sudo -n -u agent env GIT_TERMINAL_PROMPT=0 GIT_CONFIG_GLOBAL=/home/agent/.gitconfig sh -c 'cd /tmp && git ls-remote '\\''x y'\\'''"
    );
}

#[test]
fn the_parsers_read_git_the_journal_and_github() {
    let heads = format!(
        "{SHA}\trefs/heads/main\n{NEW}\trefs/heads/agent/x\nnot a line\nabc\trefs/heads/short\n"
    );
    assert_eq!(
        git::heads(&heads),
        [("main".to_owned(), SHA.to_owned()), ("agent/x".to_owned(), NEW.to_owned())]
    );
    let journal = "git-relay GET o/daffy git-upload-pack 200 120 900 31\n\
                   git-relay POST o/daffy git-receive-pack 403 10 0 12 hint: attach\n\
                   git-relay GET o/other git-upload-pack 200 1 1 1\n";
    assert_eq!(git::relayed(journal, "GET", "o/daffy", "git-upload-pack"), 1);
    assert_eq!(git::relayed(journal, "POST", "o/daffy", "git-receive-pack"), 0);
    let out = format!("commit {NEW} pm <pm@agents.daffy.invalid>\n{NEW}\trefs/heads/{BRANCH}\n");
    assert_eq!(
        git::pushed(&out, BRANCH).unwrap(),
        (NEW.to_owned(), "pm <pm@agents.daffy.invalid>".to_owned())
    );
    let moved = format!("commit {NEW} pm <p@x>\n{SHA}\trefs/heads/{BRANCH}\n");
    assert!(git::pushed(&moved, BRANCH).unwrap_err().contains("not the pushed"));
    assert!(git::pushed(&format!("commit {NEW} a\n"), BRANCH).unwrap_err().contains("no agent/pm"));
    assert!(git::pushed("", BRANCH).is_err());
    let acts = r#"[{"activity_type":"branch_creation","actor":{"login":"exe-dev-github-integration[bot]"}}]"#;
    assert_eq!(
        git::activities(acts).unwrap(),
        [("branch_creation".to_owned(), "exe-dev-github-integration[bot]".to_owned())]
    );
    assert!(git::activities("{}").is_err());
    assert_eq!(
        git::rules(r#"[{"type":"deletion"},{"type":"pull_request"}]"#).unwrap(),
        ["deletion", "pull_request"]
    );
    assert!(git::rules("nope").is_err());
}

#[test]
fn each_git_error_gets_its_own_hint() {
    let h = |e: &str| git::hint("pm", "o/daffy", e);
    assert!(h("fatal: unable to access 'http://127.0.0.1:7418/o/daffy.git/': Failed to connect to 127.0.0.1 port 7418").contains("daffy-git-relay"));
    assert!(h("fatal: unable to access 'http://127.0.0.1:7418/o/daffy.git/': The requested URL returned error: 403").contains("integrations add github --name github-pm --repository o/daffy --attach vm:pm"));
    assert!(h("Failed to connect to github.int.exe.xyz port 443").contains("insteadOf"));
    assert!(
        h("fatal: unable to auto-detect email address. *** Please tell me who you are.")
            .contains(".gitconfig")
    );
    assert!(h("something else").contains("journalctl -u daffy-git-relay"));
}

#[test]
fn git_tests_skip_without_a_repo_or_daffy_pm() {
    let fake = pm("");
    let o = Options { write: true, ..opts() };
    for t in [git::ls_remote, git::push, git::main_refused] {
        let f = t(&ctx(&fake, &o)).unwrap_err();
        assert!(f.skip && f.hint.unwrap().contains("--github-repo"), "{}", f.detail);
    }
    let gone = Fake::default().on("pm", "true", &[err(255, "", "ssh: connect: timed out")]);
    let f = git::ls_remote(&ctx(&gone, &with_repo())).unwrap_err();
    assert!(f.skip, "{}", f.detail);
    assert_eq!(gone.ran("git"), 0);
}

#[test]
fn ls_remote_wants_branches_and_the_relays_line() {
    let line = "git-relay GET o/daffy git-upload-pack 200 120 900 31\n";
    let fake = pm(line).on("pm", "refs/heads/*", &[ok(&format!("{SHA}\trefs/heads/main\n"))]);
    let o = with_repo();
    assert_eq!(
        git::ls_remote(&ctx(&fake, &o)).unwrap(),
        "pm: as uid agent, git ls-remote https://github.int.exe.xyz/o/daffy.git through the relay: 1 branch(es); main at 0123456789ab"
    );
    let script =
        fake.calls.borrow().iter().find(|(_, s)| s.contains("ls-remote")).unwrap().1.clone();
    assert!(script.starts_with("sudo -n -u agent "), "{script}");
    let bypass = pm("").on("pm", "refs/heads/*", &[ok(&format!("{SHA}\trefs/heads/main\n"))]);
    let f = git::ls_remote(&ctx(&bypass, &o)).unwrap_err();
    assert!(
        !f.skip && f.detail.contains("logged no ok GET o/daffy git-upload-pack"),
        "{}",
        f.detail
    );
    let refused = pm("").on(
        "pm",
        "refs/heads/*",
        &[err(128, "", "fatal: unable to access 'http://127.0.0.1:7418/o/daffy.git/': The requested URL returned error: 404\n")],
    );
    let f = git::ls_remote(&ctx(&refused, &o)).unwrap_err();
    assert!(f.detail.starts_with("pm: git ls-remote exited Some(128)"), "{}", f.detail);
    assert!(f.hint.unwrap().contains("integrations add github"));
    let sudo = pm("").on("pm", "git ls-remote", &[err(1, "", "sudo: a password is required\n")]);
    assert!(
        git::ls_remote(&ctx(&sudo, &o)).unwrap_err().hint.unwrap().contains("passwordless sudo")
    );
}

const BOT: &str = r#"[{"activity_type":"branch_deletion","actor":{"login":"exe-dev-github-integration[bot]"}},{"activity_type":"branch_creation","actor":{"login":"exe-dev-github-integration[bot]"}}]"#;

fn push_fake(push: Output, left: &str, activity: &[Output]) -> Fake {
    pm("git-relay POST o/daffy git-receive-pack 200 900 120 80\n")
        .on("pm", "git clone", &[push])
        .on("pm", "git init", &[ok("")])
        .on("pm", "git ls-remote https", &[ok(left)])
        .on("local", "/activity?ref=refs/heads/agent/pm/live-N1", activity)
}

fn pushed_ok() -> Output {
    ok(&format!("commit {NEW} pm <pm@agents.daffy.invalid>\n{NEW}\trefs/heads/{BRANCH}\n"))
}

#[test]
fn push_makes_deletes_and_checks_the_bot_pushed() {
    let o = with_repo();
    let fake = push_fake(pushed_ok(), "", &[ok("[]"), ok(BOT)]);
    assert_eq!(
        git::push(&ctx(&fake, &o)).unwrap(),
        "pm: as uid agent, pushed fedcba987654 (pm <pm@agents.daffy.invalid>) to agent/pm/live-N1 through the relay and deleted it; GitHub's pusher: branch_deletion by exe-dev-github-integration[bot], branch_creation by exe-dev-github-integration[bot]"
    );
    let calls = fake.calls.borrow();
    let push = &calls.iter().find(|(_, s)| s.contains("git clone")).unwrap().1;
    assert!(push.contains("git push -q origin HEAD:refs/heads/agent/pm/live-N1"), "{push}");
    let delete = &calls.iter().find(|(_, s)| s.contains("git init")).unwrap().1;
    assert!(
        delete.contains(
            "push -q https://github.int.exe.xyz/o/daffy.git :refs/heads/agent/pm/live-N1"
        ),
        "{delete}"
    );
}

#[test]
fn push_deletes_the_branch_even_when_a_check_fails() {
    let o = with_repo();
    let failed = err(
        1,
        "",
        "fatal: unable to access 'http://127.0.0.1:7418/o/daffy.git/': The requested URL returned error: 403\n",
    );
    let fake = push_fake(failed, "", &[ok(BOT)]);
    let f = git::push(&ctx(&fake, &o)).unwrap_err();
    assert!(f.detail.starts_with("pm: the clone, commit and push exited Some(1)"), "{}", f.detail);
    assert!(f.hint.unwrap().contains("no --readonly"));
    assert_eq!(fake.ran("git init"), 1);
    let left = push_fake(pushed_ok(), &format!("{NEW}\trefs/heads/{BRANCH}\n"), &[ok(BOT)]);
    let f = git::push(&ctx(&left, &o)).unwrap_err();
    assert!(f.detail.contains("still in o/daffy"), "{}", f.detail);
    assert!(
        f.hint.unwrap().contains("gh api -X DELETE repos/o/daffy/git/refs/heads/agent/pm/live-N1")
    );
}

#[test]
fn push_fails_when_github_shows_a_person() {
    let person = r#"[{"activity_type":"branch_creation","actor":{"login":"operator"}}]"#;
    let fake = push_fake(pushed_ok(), "", &[ok(person)]);
    let f = git::push(&ctx(&fake, &with_repo())).unwrap_err();
    assert_eq!(
        f.detail,
        "GitHub shows a person, not the bot, on agent/pm/live-N1: branch_creation by operator"
    );
    assert!(f.hint.unwrap().contains("--act-as-user"));
    let none = push_fake(pushed_ok(), "", &[ok("[]")]);
    let f = git::push(&ctx(&none, &with_repo())).unwrap_err();
    assert!(f.detail.starts_with("GitHub lists no activity on agent/pm/live-N1"), "{}", f.detail);
}

const GH013: &str = "remote: error: GH013: Repository rule violations found for refs/heads/main.\n\
remote: Review all repository rules at https://github.com/o/daffy/rules?ref=refs%2Fheads%2Fmain\n\
remote: \n\
remote: - Changes must be made through a pull request.\n\
remote: \n\
To http://127.0.0.1:7418/o/daffy.git\n \
! [remote rejected] HEAD -> main (push declined due to repository rule violations)\n\
error: failed to push some refs to 'http://127.0.0.1:7418/o/daffy.git'\n";

fn main_fake(rules: &str, push: Output) -> Fake {
    pm("git-relay POST o/daffy git-receive-pack 200 900 300 80\n")
        .on("local", "rules/branches/main", &[ok(rules)])
        .on("pm", "git clone", &[push])
}

fn tried(stdout: &str, stderr: &str) -> Output {
    err(0, &format!("old {SHA}\nnew {NEW}\n{stdout}"), stderr)
}

#[test]
fn main_refused_skips_until_a_rule_refuses_pushes() {
    let o = with_repo();
    for (rules, have) in [("[]", "none"), (r#"[{"type":"deletion"}]"#, "deletion")] {
        let fake = main_fake(rules, tried("accepted\n", ""));
        let f = git::main_refused(&ctx(&fake, &o)).unwrap_err();
        assert!(f.skip, "{}", f.detail);
        assert!(f.detail.contains(&format!("(rules: {have})")), "{}", f.detail);
        assert!(f.hint.unwrap().contains("daffy-93da"));
        assert_eq!(fake.ran("git clone"), 0);
    }
}

#[test]
fn main_refused_passes_on_a_ruleset_refusal_through_the_relay() {
    let o = with_repo();
    let fake =
        main_fake(r#"[{"type":"deletion"},{"type":"pull_request"}]"#, tried("refused\n", GH013));
    assert_eq!(
        git::main_refused(&ctx(&fake, &o)).unwrap(),
        "pm: as uid agent, a push to main of o/daffy through the relay was refused (rules on main: deletion, pull_request): remote: error: GH013: Repository rule violations found for refs/heads/main. remote: Review all repository rules at https://github.com/o/daffy/rules?ref=refs%2Fheads%2Fmain remote: - Changes must be made through a pull request."
    );
    let script =
        fake.calls.borrow().iter().find(|(_, s)| s.contains("git clone")).unwrap().1.clone();
    assert!(
        script.contains("--force-with-lease=refs/heads/main:$new origin $old:refs/heads/main"),
        "{script}"
    );
}

#[test]
fn main_refused_fails_loudly_when_the_push_lands_or_fails_otherwise() {
    let o = with_repo();
    let rules = r#"[{"type":"update"}]"#;
    let landed = main_fake(rules, tried("accepted\nrestored\n", ""));
    let f = git::main_refused(&ctx(&landed, &o)).unwrap_err();
    assert!(!f.skip);
    assert_eq!(
        f.detail,
        format!("pm: GitHub accepted the push to main of o/daffy; the test put main back at {SHA}")
    );
    assert!(f.hint.unwrap().contains("bypass actor"));
    let stuck = main_fake(rules, tried("accepted\n", "error: failed to push some refs\n"));
    let f = git::main_refused(&ctx(&stuck, &o)).unwrap_err();
    assert!(f.detail.contains("putting main back at"), "{}", f.detail);
    let readonly = main_fake(
        rules,
        tried(
            "refused\n",
            "fatal: unable to access 'http://127.0.0.1:7418/o/daffy.git/': The requested URL returned error: 403\n",
        ),
    );
    let f = git::main_refused(&ctx(&readonly, &o)).unwrap_err();
    assert!(f.detail.contains("git failed before GitHub answered"), "{}", f.detail);
    assert!(f.hint.unwrap().contains("integrations add github"));
    let hook = main_fake(
        rules,
        tried("refused\n", " ! [remote rejected] HEAD -> main (pre-receive hook declined)\n"),
    );
    let f = git::main_refused(&ctx(&hook, &o)).unwrap_err();
    assert!(f.detail.contains("not by a ruleset"), "{}", f.detail);
    let clone = main_fake(rules, err(128, "", "fatal: repository not found\n"));
    let f = git::main_refused(&ctx(&clone, &o)).unwrap_err();
    assert!(f.detail.starts_with("pm: the clone and commit exited Some(128)"), "{}", f.detail);
}
