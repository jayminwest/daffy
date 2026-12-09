//! `cargo xtask dash-audit` (`fleetd/dashboard-design.md`, "Functions",
//! "Invariants"): the measured form of the design system's invariants 1
//! to 7, on charts and the page frame 11 to 15, and on the visual craft
//! (marks, cards, chart tables, labels, key-value values, rhythm,
//! heatmap columns, plot tops) 17 to 24. Each page of the stress fixture fleet, or of a running fleet with
//! `--url`, in both themes at the [`WIDTHS`], measured in one
//! headless Chrome; one line per finding (page, width, theme, selector,
//! measure), `--json` for machines. Exit 0 with nothing to say, 1 on any
//! finding, 2 when it cannot measure (no Chrome: the hint of `dash-shots`).
//!
//! Not a gate (decision L5): Chrome is not in CI or the Linux gate image.
//!
//! 1. The fleetd test `tests::dash_stress` renders each page of the page list
//!    (`dashboard-mocks/audit-pages.txt`, or `--pages <file>`) in each theme to
//!    `target/dash-audit/pages/`; with `--url <base>` Chrome asks the fleet
//!    instead (GET only, scripts off, a VM token as `vm-live` signs it).
//! 2. Chrome loads each page, and at each width `measure.js` measures it.
//! 3. [`rules`] turns the measures into findings, [`charts`] those of the
//!    charts and the frame, [`craft`] those of the visual craft (its own
//!    fixture, `craft-good.html` and `craft-bad.html`, proves each rule
//!    in Chrome).
//! 4. On a child page (`/agents/<a>/children/<c>`, a tab or none), [`child`]
//!    runs `vm-live`'s read-only check over its HTML: no form that writes, no
//!    link to the parent's `state.md` or definition outside its `Read only`
//!    lines. Each fault is a line of its own, after the findings.
//! 5. With `--open`, each page is measured again with every `<details>`
//!    open (chart detail tables, clamped bodies, raw JSON): its findings are
//!    the ones that pass adds, each marked `opened`. Without it the run is
//!    as before, so its counts stay comparable.

pub mod cdp;
mod charts;
mod child;
mod craft;
mod rules;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use rules::{Finding, Seen};

const OUT: &str = "target/dash-audit";
const PAGES: &str = "spec/fleetd/dashboard-mocks/audit-pages.txt";
const TEST: &str = "tests::dash_stress::every_page_of_the_audit_renders_from_the_stress_fleet";
/// A phone, the widths between the phone and a wide screen where panes
/// stack and tables drop columns, and a wide screen.
const WIDTHS: [u32; 7] = [390, 700, 850, 1024, 1150, 1280, 1440];
const THEMES: [&str; 2] = ["dark", "light"];
const MEASURE: &str = include_str!("measure.js");
/// Opens every closed `<details>` of the page; the value is how many.
const OPEN: &str = "(() => { const c = document.querySelectorAll('details:not([open])'); \
    c.forEach((d) => { d.open = true; }); return c.length; })()";
/// Text output: the findings shown of one page, width, theme and
/// invariant; `--json` has them all.
const SHOWN: usize = 5;
/// A VM token lives 300 s; a new one is signed after this.
const TOKEN_AGE: Duration = Duration::from_secs(240);
const USAGE: &str =
    "usage: cargo xtask dash-audit [--url <base>] [--pages <file>] [--open] [--json]";

#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    url: Option<String>,
    pages: Option<PathBuf>,
    open: bool,
    json: bool,
}

/// One line of a page list: its path, whether it is a file's own page, and
/// whether the fixture renders it with the kill switch on.
#[derive(Debug, Default, PartialEq, Eq)]
struct Page {
    path: String,
    file: bool,
    killed: bool,
}

/// One page in one theme, and where Chrome loads it.
struct Target {
    page: String,
    theme: String,
    url: String,
    file: bool,
}

pub fn cli(root: &Path, args: &[String]) -> ExitCode {
    let o = match options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("✗ {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(root, &o) {
        Ok(audit) => report(&audit, o.json),
        Err(errors) => {
            for e in errors {
                eprintln!("✗ {e}");
            }
            ExitCode::from(2)
        }
    }
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--url" => o.url = Some(value()?.trim_end_matches('/').to_owned()),
            "--pages" => o.pages = Some(value()?.into()),
            "--open" => o.open = true,
            "--json" => o.json = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

/// The pages of a list: one a line, its path then its tags; `#` starts a
/// comment.
fn pages(list: &str) -> Result<Vec<Page>, String> {
    let mut out = Vec::new();
    for line in list.lines().map(|l| l.split('#').next().unwrap_or_default()) {
        let mut words = line.split_whitespace();
        let Some(path) = words.next() else { continue };
        if !path.starts_with('/') {
            return Err(format!("a page is a path from /: {path}"));
        }
        let mut page = Page { path: path.into(), ..Page::default() };
        for tag in words {
            match tag {
                "file" => page.file = true,
                "killed" => page.killed = true,
                other => return Err(format!("{path}: unknown tag {other}")),
            }
        }
        out.push(page);
    }
    if out.is_empty() { Err("the page list names no page".into()) } else { Ok(out) }
}

/// How many pages were measured, at each width: as rendered, and again with
/// their details open.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Measured {
    closed: usize,
    opened: usize,
}

/// What a run found: the findings of the invariants, the faults of the
/// child pages, and how many pages it measured.
#[derive(Debug, Default)]
struct Audit {
    findings: Vec<Finding>,
    faults: Vec<String>,
    measured: Measured,
}

fn run(root: &Path, o: &Options) -> Result<Audit, Vec<String>> {
    let list = o.pages.clone().unwrap_or_else(|| root.join(PAGES));
    let text = std::fs::read_to_string(&list)
        .map_err(|e| vec![format!("cannot read {}: {e}", list.display())])?;
    let pages = pages(&text).map_err(|e| vec![format!("{}: {e}", list.display())])?;
    let chrome = crate::shots::chrome()?;
    let out = root.join(OUT);
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(out.join("pages"))
        .map_err(|e| vec![format!("cannot create {OUT}: {e}")])?;
    let targets = match &o.url {
        Some(base) => live_targets(base, &pages),
        None => fixture_targets(root, &list, &out.join("pages"), &pages)?,
    };
    let mut browser = cdp::Browser::launch(&chrome, &out.join("profile")).map_err(|e| vec![e])?;
    let mut token = o.url.as_deref().map(Token::new);
    let mut a = Audit::default();
    for t in &targets {
        if let (Some(token), Some(base)) = (&mut token, &o.url) {
            sign_in(&mut browser, token, base, &t.theme).map_err(|e| vec![e])?;
        }
        browser.navigate(&t.url).map_err(|e| vec![e])?;
        if t.theme == THEMES[0] && child::child_of(&t.page).is_some() {
            let html = browser.eval(child::HTML).map_err(|e| vec![e])?;
            a.faults.extend(child::faults(&t.page, html.as_str().unwrap_or_default()));
        }
        let closed = pass(&mut browser, t, false).map_err(|e| vec![e])?;
        a.measured.closed += WIDTHS.len();
        if o.open && opened(&mut browser).map_err(|e| vec![e])? > 0 {
            let open = pass(&mut browser, t, true).map_err(|e| vec![e])?;
            a.measured.opened += WIDTHS.len();
            a.findings.extend(added(&closed, open));
        }
        a.findings.extend(closed);
    }
    a.findings.sort_by_key(|f| f.opened);
    Ok(a)
}

/// The findings of target `t`, as loaded, at each width.
fn pass(browser: &mut cdp::Browser, t: &Target, opened: bool) -> Result<Vec<Finding>, String> {
    let mut out = Vec::new();
    for width in WIDTHS {
        browser.viewport(width)?;
        let m = browser.eval(MEASURE).map_err(|e| format!("{} {width}: {e}", t.page))?;
        let seen =
            Seen { page: t.page.clone(), theme: t.theme.clone(), width, file_page: t.file, opened };
        out.extend(rules::findings(&m, &seen));
    }
    Ok(out)
}

/// Opens every `<details>` of the loaded page; how many were closed.
fn opened(browser: &mut cdp::Browser) -> Result<u64, String> {
    Ok(browser.eval(OPEN)?.as_u64().unwrap_or_default())
}

/// The findings of the opened pass that the closed pass did not have: the
/// same width, invariant and element is the same finding, whatever its
/// measure now.
fn added(closed: &[Finding], open: Vec<Finding>) -> impl Iterator<Item = Finding> {
    let seen: HashSet<_> = closed.iter().map(Finding::key).collect();
    open.into_iter().filter(move |f| !seen.contains(&f.key()))
}

/// The fixture's pages, rendered by the fleetd test into `dir`.
fn fixture_targets(
    root: &Path,
    list: &Path,
    dir: &Path,
    pages: &[Page],
) -> Result<Vec<Target>, Vec<String>> {
    let out = Command::new("cargo")
        .args(["test", "--locked", "-p", "fleetd", "--lib", "--", TEST, "--exact"])
        .env("DASH_AUDIT_OUT", dir)
        .env("DASH_AUDIT_PAGES", list)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| vec![format!("cannot run cargo: {e}")])?;
    if !out.status.success() {
        let mut errors = vec![format!("the stress fixture's pages failed ({TEST})")];
        for stream in [&out.stdout, &out.stderr] {
            errors.extend(String::from_utf8_lossy(stream).lines().map(str::to_owned));
        }
        return Err(errors);
    }
    let manifest = crate::files::read_json(dir, "manifest.json")?;
    manifest_targets(&manifest, dir, pages).map_err(|e| vec![e])
}

/// The targets of the test's `manifest.json`: each file under `dir`.
fn manifest_targets(manifest: &Value, dir: &Path, pages: &[Page]) -> Result<Vec<Target>, String> {
    let mut out = Vec::new();
    for m in manifest["pages"].as_array().into_iter().flatten() {
        let (Some(page), Some(theme), Some(file)) =
            (m["path"].as_str(), m["theme"].as_str(), m["file"].as_str())
        else {
            return Err(format!("manifest.json: a page needs path, theme and file: {m}"));
        };
        // The page in the fixture's second state, named as its list line.
        let killed = m["killed"].as_bool() == Some(true);
        out.push(Target {
            page: if killed { format!("{page} killed") } else { page.into() },
            theme: theme.into(),
            url: crate::shots::file_url(&dir.join(file)),
            file: pages.iter().any(|p| p.path == page && p.file),
        });
    }
    if out.is_empty() { Err("manifest.json names no page".into()) } else { Ok(out) }
}

/// The pages of the fleet at `base` in each theme; a path of the fixture's
/// workdir has no meaning there, nor the fixture's kill switch.
fn live_targets(base: &str, pages: &[Page]) -> Vec<Target> {
    let mut out = Vec::new();
    for p in pages.iter().filter(|p| !p.path.contains("{workdir}") && !p.killed) {
        for theme in THEMES {
            out.push(Target {
                page: p.path.clone(),
                theme: theme.into(),
                url: format!("{base}{}", p.path),
                file: p.file,
            });
        }
    }
    out
}

/// A VM token for the fleet's host, signed again before it expires.
struct Token {
    host: String,
    value: String,
    at: Option<Instant>,
}

impl Token {
    fn new(base: &str) -> Self {
        Self { host: host(base).to_owned(), value: String::new(), at: None }
    }

    fn get(&mut self, base: &str) -> Result<&str, String> {
        if self.at.is_none_or(|at| at.elapsed() > TOKEN_AGE) {
            self.value = sign(&self.host, base)?;
            self.at = Some(Instant::now());
        }
        Ok(&self.value)
    }
}

/// The host of `https://host:port/...`.
fn host(base: &str) -> &str {
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    let rest = rest.split('/').next().unwrap_or(rest);
    rest.split(':').next().unwrap_or(rest)
}

/// Sends the token and the theme cookie with every request of the page.
fn sign_in(b: &mut cdp::Browser, token: &mut Token, base: &str, theme: &str) -> Result<(), String> {
    let bearer = format!("Bearer {}", token.get(base)?);
    b.call("Network.enable", &json!({}))?;
    b.call("Network.setExtraHTTPHeaders", &json!({"headers": {"X-Exedev-Authorization": bearer}}))?;
    b.call("Network.setCookie", &json!({"name": "theme", "value": theme, "url": base}))?;
    Ok(())
}

/// A VM token for `host` that the exe.dev proxy takes at `base`, as
/// `vm-live` signs it (`live/token.rs`).
fn sign(host: &str, base: &str) -> Result<String, String> {
    let script = crate::live::vm_token(host, "", &format!("{base}/"), crate::live::Print::Token);
    let out = Command::new("sh")
        .args(["-c", &script])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run sh: {e}"))?;
    let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() && !token.is_empty() {
        Ok(token)
    } else {
        Err(format!(
            "no ssh key made a VM token that {host} takes: one of the keys `ssh -G {host}` \
             names must be on your exe.dev account"
        ))
    }
}

fn report(a: &Audit, json: bool) -> ExitCode {
    if json {
        let all: Vec<Value> = a.findings.iter().map(Finding::json).collect();
        let (closed, opened) = (a.measured.closed, a.measured.opened);
        println!(
            "{}",
            json!({"measured": closed, "opened": opened, "findings": all, "child_faults": a.faults})
        );
    } else {
        for line in text(&a.findings).iter().chain(&a.faults) {
            println!("{line}");
        }
    }
    if a.findings.is_empty() && a.faults.is_empty() {
        return ExitCode::SUCCESS;
    }
    if !a.findings.is_empty() {
        eprintln!("{}", summary(&a.findings, a.measured));
    }
    if !a.faults.is_empty() {
        eprintln!("dash-audit: {} faults of read-only child pages", a.faults.len());
    }
    ExitCode::FAILURE
}

/// The last line of a run with findings; the opened pass's are counted apart.
fn summary(findings: &[Finding], measured: Measured) -> String {
    let opened = findings.iter().filter(|f| f.opened).count();
    let closed = findings.len() - opened;
    let line = format!("dash-audit: {closed} findings in {} page measurements", measured.closed);
    if measured.opened == 0 {
        return line;
    }
    format!("{line}; with details open, {opened} more in {} page measurements", measured.opened)
}

/// One line per finding, but at most [`SHOWN`] of one page, width, theme and
/// invariant, then how many more.
fn text(findings: &[Finding]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < findings.len() {
        let f = &findings[i];
        let key = |g: &Finding| (g.opened, g.page.clone(), g.width, g.theme.clone(), g.invariant);
        let same = findings[i..].iter().take_while(|g| key(g) == key(f)).count();
        out.extend(findings[i..i + same.min(SHOWN)].iter().map(Finding::line));
        if same > SHOWN {
            out.push(format!(
                "{} {} {}{} ... and {} more of invariant {}",
                f.page,
                f.width,
                f.theme,
                if f.opened { " opened" } else { "" },
                same - SHOWN,
                f.invariant
            ));
        }
        i += same;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn options_take_a_url_a_page_list_and_json() {
        let args = strings(&["--url", "https://f.exe.xyz:8000/", "--pages", "p.txt", "--json"]);
        let want = Options {
            url: Some("https://f.exe.xyz:8000".into()),
            pages: Some("p.txt".into()),
            open: false,
            json: true,
        };
        assert!(options(&strings(&["--open"])).unwrap().open);
        assert_eq!(options(&args).unwrap(), want);
        assert_eq!(options(&[]).unwrap(), Options::default());
        assert!(options(&strings(&["--url"])).unwrap_err().contains("needs a value"));
        assert!(options(&strings(&["--write"])).unwrap_err().contains("unknown argument"));
    }

    #[test]
    fn a_page_list_has_paths_tags_and_comments() {
        let list = "# the pages\n/\n\n/agents/pm/context/files?path={workdir}/a.md file  # one file\n\
                    / killed\n";
        assert_eq!(
            pages(list).unwrap(),
            [
                Page { path: "/".into(), ..Page::default() },
                Page {
                    path: "/agents/pm/context/files?path={workdir}/a.md".into(),
                    file: true,
                    killed: false
                },
                Page { path: "/".into(), file: false, killed: true },
            ]
        );
        assert!(pages("agents/pm").unwrap_err().contains("from /"));
        assert!(pages("/ big").unwrap_err().contains("unknown tag big"));
        assert!(pages("# none\n").is_err());
    }

    #[test]
    fn the_repos_page_list_parses_and_has_a_file_page() {
        let root = crate::repo_root();
        let p = pages(&std::fs::read_to_string(root.join(PAGES)).unwrap()).unwrap();
        assert!(p.iter().any(|p| p.path == "/"));
        assert!(p.iter().any(|p| p.file));
        assert!(p.iter().any(|p| p.path == "/" && p.killed));
        // Every page of a child that vm-live checks, so the audit checks it
        // offline too (daffy-0a85af).
        for tab in child::TABS {
            let path = format!("/agents/pm/children/sub-1001{tab}");
            assert!(p.iter().any(|p| p.path == path), "{path} is not in {PAGES}");
        }
    }

    #[test]
    fn a_live_audit_asks_each_page_in_both_themes_but_none_of_the_workdir_or_the_kill_switch() {
        let p =
            pages("/\n/agents/pm/context/files?path={workdir}/x file\n/inbox\n/ killed\n").unwrap();
        let t = live_targets("https://f.exe.xyz:8000", &p);
        let urls: Vec<(&str, &str)> =
            t.iter().map(|t| (t.url.as_str(), t.theme.as_str())).collect();
        assert_eq!(
            urls,
            [
                ("https://f.exe.xyz:8000/", "dark"),
                ("https://f.exe.xyz:8000/", "light"),
                ("https://f.exe.xyz:8000/inbox", "dark"),
                ("https://f.exe.xyz:8000/inbox", "light"),
            ]
        );
        assert_eq!(host("https://f.exe.xyz:8000"), "f.exe.xyz");
        assert_eq!(host("http://localhost/x"), "localhost");
    }

    #[test]
    fn the_manifest_gives_each_file_and_its_tag() {
        let p = pages("/\n/f file\n").unwrap();
        let m = json!({"pages": [
            {"path": "/", "theme": "dark", "file": "p00-dark.html"},
            {"path": "/f", "theme": "light", "file": "p01-light.html"},
            {"path": "/", "theme": "dark", "file": "p02-dark.html", "killed": true}]});
        let t = manifest_targets(&m, Path::new("/o/pages"), &p).unwrap();
        assert_eq!((t[0].page.as_str(), t[2].page.as_str()), ("/", "/ killed"));
        assert_eq!(t[0].url, "file:///o/pages/p00-dark.html");
        assert_eq!((t[1].theme.as_str(), t[0].file, t[1].file), ("light", false, true));
        let partial = json!({"pages": [{"path": "/"}]});
        assert!(manifest_targets(&partial, Path::new("/o"), &p).is_err());
        assert!(manifest_targets(&json!({}), Path::new("/o"), &p).is_err());
    }

    #[test]
    fn text_shows_a_few_of_each_kind_and_counts_the_rest() {
        let f = |invariant: u8| Finding {
            page: "/agents/pm".into(),
            theme: "dark".into(),
            width: 1024,
            invariant,
            selector: "td".into(),
            measure: "4 chars on 4 lines, 32px wide".into(),
            opened: false,
        };
        let mut all: Vec<Finding> = (0..8).map(|_| f(3)).collect();
        all.push(f(5));
        let lines = text(&all);
        assert_eq!(lines.len(), SHOWN + 2, "{lines:?}");
        assert_eq!(lines[SHOWN], "/agents/pm 1024 dark ... and 3 more of invariant 3");
        assert!(lines[SHOWN + 1].ends_with("(invariant 5)"));
        assert_eq!(text(&[]), Vec::<String>::new());
        let opened: Vec<Finding> = (0..7).map(|_| Finding { opened: true, ..f(3) }).collect();
        assert_eq!(
            text(&opened)[SHOWN],
            "/agents/pm 1024 dark opened ... and 2 more of invariant 3"
        );
    }

    fn finding(width: u32, selector: &str, measure: &str, opened: bool) -> Finding {
        Finding {
            page: "/inbox".into(),
            theme: "dark".into(),
            width,
            invariant: 2,
            selector: selector.into(),
            measure: measure.into(),
            opened,
        }
    }

    #[test]
    fn the_opened_pass_adds_only_the_breaches_the_closed_pass_had_not() {
        let closed = [finding(390, "div.tbox", "scrolls sideways: 600px in 366px", false)];
        let open = vec![
            finding(390, "div.tbox", "scrolls sideways: 900px in 366px", true),
            finding(1024, "div.tbox", "scrolls sideways: 1200px in 900px", true),
            finding(390, "details.more > div.tbox", "scrolls sideways: 700px in 340px", true),
        ];
        let got: Vec<(u32, String)> = added(&closed, open).map(|f| (f.width, f.selector)).collect();
        assert_eq!(got, [(1024, "div.tbox".into()), (390, "details.more > div.tbox".into())]);
    }

    #[test]
    fn the_summary_counts_the_opened_pass_apart() {
        let all = [finding(390, "a", "m", false), finding(390, "b", "m", true)];
        let only = Measured { closed: 6, opened: 0 };
        assert_eq!(summary(&all[..1], only), "dash-audit: 1 findings in 6 page measurements");
        assert_eq!(
            summary(&all, Measured { closed: 6, opened: 3 }),
            "dash-audit: 1 findings in 6 page measurements; \
             with details open, 1 more in 3 page measurements"
        );
    }
}
