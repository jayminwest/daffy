//! `cargo xtask dash-shots` (`spec/fleetd/dashboard.md`, "Look"): each
//! dashboard page of a fixture fleet beside the artboard it must look like,
//! as PNGs from headless Chrome. A review tool, never a gate: it needs a
//! local Chrome (or Chromium, or `CHROME=<binary>`).
//!
//! 1. The fleetd test `tests::dash_shots` writes each page that
//!    `spec/fleetd/dashboard-mocks/shots.json` names to `pages/`.
//! 2. Chrome screenshots each page and each artboard at the artboard's
//!    size (`canvas.json`; 1440x900 with no artboard) to `png/`, over its
//!    debugging protocol as `dash-audit` drives it: `CHROME` may be the same
//!    Docker wrapper. The artboards render from disk with `support.js`.
//! 3. Chrome screenshots each pair side by side to `<name>.png`;
//!    `index.html` shows them all.
//!
//! Everything lands in `target/dash-shots/`, made anew on each run.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use serde_json::Value;

use crate::audit::cdp;
use crate::files;

const MOCKS: &str = "spec/fleetd/dashboard-mocks";
const OUT: &str = "target/dash-shots";
/// The fleetd test that renders the pages, and its output directory.
const TEST: &str = "tests::dash_shots::every_page_of_the_shots_renders_from_the_fixture_fleet";
const TEST_OUT: &str = "DASH_SHOTS_OUT";
/// The size of a page with no artboard.
const NO_ARTBOARD: (u32, u32) = (1440, 900);
/// Chromes at once, each taking its share of the screenshots.
const PARALLEL: usize = 4;
/// The space around and between the two images of a pair, and its caption.
const PAD: u32 = 16;
const CAPTION: u32 = 28;

const HINT: &str = "install Google Chrome or Chromium, or set CHROME to a Chrome-compatible \
                    binary. dash-shots is a review tool, never a gate";

/// Where to look for Chrome when `CHROME` is not set.
const MAC_APPS: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
];
const ON_PATH: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome-headless-shell",
    "chrome",
    "microsoft-edge",
    "brave-browser",
];

/// One page beside its artboard, both at `width` x `height`.
#[derive(Debug, PartialEq, Eq)]
struct Shot {
    name: String,
    path: String,
    artboard: Option<String>,
    width: u32,
    height: u32,
}

/// One screenshot: `url` at `size` to `png`.
struct Job {
    url: String,
    png: PathBuf,
    size: (u32, u32),
}

pub fn cli(root: &Path, args: &[String]) -> ExitCode {
    if !args.is_empty() {
        eprintln!("usage: cargo xtask dash-shots   (writes {OUT}/index.html)");
        return ExitCode::from(2);
    }
    match run(root) {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(errors) => {
            for e in errors {
                eprintln!("✗ {e}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(root: &Path) -> Result<String, Vec<String>> {
    let shots = plan(
        &files::read_json(root, &format!("{MOCKS}/shots.json"))?,
        &files::read_json(root, &format!("{MOCKS}/canvas.json"))?,
    )?;
    let chrome = chrome()?;
    let out = root.join(OUT);
    let _ = std::fs::remove_dir_all(&out);
    for dir in ["pages", "png", "pairs"] {
        std::fs::create_dir_all(out.join(dir))
            .map_err(|e| vec![format!("cannot create {OUT}/{dir}: {e}")])?;
    }
    render_pages(root, &out.join("pages"))?;

    let mut jobs = Vec::new();
    let mut artboards: Vec<&Shot> = shots.iter().filter(|s| s.artboard.is_some()).collect();
    artboards.sort_by_key(|s| s.artboard.as_deref());
    artboards.dedup_by_key(|s| s.artboard.as_deref());
    for s in &artboards {
        let a = s.artboard.as_deref().unwrap_or_default();
        let mock = root.join(MOCKS).join(format!("{a}.dc.html"));
        jobs.push(Job {
            url: file_url(&mock),
            png: out.join(format!("png/{a}.mock.png")),
            size: (s.width, s.height),
        });
    }
    for s in &shots {
        jobs.push(Job {
            url: file_url(&out.join(format!("pages/{}.html", s.name))),
            png: out.join(format!("png/{}.page.png", s.name)),
            size: (s.width, s.height),
        });
    }
    screenshots(&chrome, &out, &jobs)?;

    let mut pairs = Vec::new();
    for s in &shots {
        let html = out.join(format!("pairs/{}.html", s.name));
        std::fs::write(&html, pair(s)).map_err(|e| vec![format!("cannot write pair: {e}")])?;
        pairs.push(Job {
            url: file_url(&html),
            png: out.join(format!("{}.png", s.name)),
            size: pair_size(s),
        });
    }
    screenshots(&chrome, &out, &pairs)?;
    std::fs::write(out.join("index.html"), index(&shots))
        .map_err(|e| vec![format!("cannot write index.html: {e}")])?;
    Ok(format!(
        "dash-shots: {} pages beside {} artboards: {OUT}/index.html",
        shots.len(),
        artboards.len()
    ))
}

/// The shots of `shots.json`, each at its artboard's size in `canvas.json`.
fn plan(shots: &Value, canvas: &Value) -> Result<Vec<Shot>, Vec<String>> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for s in shots["shots"].as_array().into_iter().flatten() {
        let (Some(name), Some(path)) = (s["name"].as_str(), s["path"].as_str()) else {
            errors.push(format!("shots.json: every shot needs a name and a path: {s}"));
            continue;
        };
        let artboard = s["artboard"].as_str().map(str::to_owned);
        let size = match &artboard {
            None => Some(NO_ARTBOARD),
            Some(a) => {
                let board = &canvas["boards"][format!("{a}.dc.html")];
                let dim = |k: &str| board[k].as_u64().and_then(|v| u32::try_from(v).ok());
                dim("w").zip(dim("h"))
            }
        };
        let Some((width, height)) = size else {
            errors.push(format!("shots.json: {name}: no artboard {artboard:?} in canvas.json"));
            continue;
        };
        out.push(Shot { name: name.into(), path: path.into(), artboard, width, height });
    }
    if out.is_empty() && errors.is_empty() {
        errors.push("shots.json: no shots".into());
    }
    if errors.is_empty() { Ok(out) } else { Err(errors) }
}

/// `CHROME`, else the first Chrome found.
pub fn chrome() -> Result<PathBuf, Vec<String>> {
    find_chrome(std::env::var_os("CHROME"), &std::env::var_os("PATH").unwrap_or_default(), MAC_APPS)
}

/// `chrome` if set, else the first of `apps`, then of [`ON_PATH`] in `path`,
/// that is a file.
fn find_chrome(
    chrome: Option<OsString>,
    path: &OsStr,
    apps: &[&str],
) -> Result<PathBuf, Vec<String>> {
    if let Some(c) = chrome {
        return Ok(c.into());
    }
    let on_path = std::env::split_paths(path)
        .flat_map(|dir| ON_PATH.iter().map(move |name| dir.join(name)))
        .collect::<Vec<_>>();
    apps.iter()
        .map(PathBuf::from)
        .chain(on_path)
        .find(|p| p.is_file())
        .ok_or_else(|| vec![format!("no Chrome found: {HINT}")])
}

/// The fleetd test, with the pages written to `dir`. Its output only on a
/// failure.
fn render_pages(root: &Path, dir: &Path) -> Result<(), Vec<String>> {
    let out = Command::new("cargo")
        .args(["test", "--locked", "-p", "fleetd", "--lib", "--", TEST, "--exact"])
        .env(TEST_OUT, dir)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| vec![format!("cannot run cargo: {e}")])?;
    if out.status.success() {
        return Ok(());
    }
    let mut errors = vec![format!("the fixture fleet's pages failed ({TEST})")];
    for stream in [&out.stdout, &out.stderr] {
        errors.extend(String::from_utf8_lossy(stream).lines().map(str::to_owned));
    }
    Err(errors)
}

/// `file://` URL of an absolute path.
pub fn file_url(path: &Path) -> String {
    format!("file://{}", path.display().to_string().replace(' ', "%20"))
}

/// Runs `jobs` on `PARALLEL` Chromes, each with its own profile under
/// `out`, over the debugging protocol (`audit::cdp`): the PNGs come back
/// over the socket, so a Docker `CHROME` wrapper needs no output path mapped.
fn screenshots(chrome: &Path, out: &Path, jobs: &[Job]) -> Result<(), Vec<String>> {
    let errors: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..PARALLEL.min(jobs.len()))
            .map(|w| {
                let profile = out.join(format!("profile-{w}"));
                scope.spawn(move || {
                    let mut browser = match cdp::Browser::launch_scripted(chrome, &profile) {
                        Ok(b) => b,
                        Err(e) => return vec![format!("{e}; {HINT}")],
                    };
                    jobs.iter()
                        .skip(w)
                        .step_by(PARALLEL)
                        .filter_map(|job| screenshot(&mut browser, job).err())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
    });
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

fn screenshot(browser: &mut cdp::Browser, job: &Job) -> Result<(), String> {
    browser.window(job.size.0, job.size.1)?;
    browser.navigate(&job.url)?;
    let png = browser.screenshot().map_err(|e| format!("{}: {e}", job.url))?;
    std::fs::write(&job.png, png).map_err(|e| format!("cannot write {}: {e}", job.png.display()))
}

/// The page left, its artboard right, each under a caption.
fn pair(s: &Shot) -> String {
    let figure = |caption: &str, png: &str| {
        format!(
            "<figure><figcaption>{caption}</figcaption>\
             <img src=\"../png/{png}\" width=\"{}\" height=\"{}\"></figure>",
            s.width, s.height
        )
    };
    let mock = s
        .artboard
        .as_ref()
        .map(|a| figure(&format!("artboard {a}"), &format!("{a}.mock.png")))
        .unwrap_or_default();
    format!(
        "<!doctype html>\n<meta charset=\"utf-8\">\n<style>\
         body {{ margin: 0; background: #777; font: 16px sans-serif; }}\
         main {{ display: flex; gap: {PAD}px; padding: 0 {PAD}px {PAD}px; }}\
         figure {{ margin: 0; }} figcaption {{ height: {CAPTION}px; line-height: {CAPTION}px; }}\
         img {{ display: block; }}</style>\n<main>{}{mock}</main>\n",
        figure(&format!("page {} ({})", s.name, s.path), &format!("{}.page.png", s.name)),
    )
}

fn pair_size(s: &Shot) -> (u32, u32) {
    let images = if s.artboard.is_some() { 2 } else { 1 };
    (images * s.width + (images + 1) * PAD, s.height + CAPTION + PAD)
}

fn index(shots: &[Shot]) -> String {
    let mut html = String::from(
        "<!doctype html>\n<meta charset=\"utf-8\">\n<title>dash-shots</title>\n<style>\
         body { font: 14px sans-serif; margin: 16px; } img { max-width: 100%; }</style>\n\
         <h1>Dashboard pages beside their artboards</h1>\n",
    );
    for s in shots {
        let a = s.artboard.as_deref().unwrap_or("no artboard");
        let _ = write!(
            html,
            "<h2>{0} <small>{1} beside {a}</small></h2>\n\
             <a href=\"{0}.png\"><img src=\"{0}.png\" alt=\"{0}\"></a>\n",
            s.name, s.path
        );
    }
    html
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_shot_takes_its_artboards_size_or_the_default() {
        let shots = json!({"shots": [
            {"name": "fleet", "path": "/", "artboard": "Main"},
            {"name": "event", "path": "/agents/pm/events/3"}
        ]});
        let canvas = json!({"boards": {"Main.dc.html": {"w": 1440, "h": 1100}}});
        let plan = plan(&shots, &canvas).unwrap();
        assert_eq!(
            plan[0],
            Shot {
                name: "fleet".into(),
                path: "/".into(),
                artboard: Some("Main".into()),
                width: 1440,
                height: 1100
            }
        );
        assert_eq!((plan[1].width, plan[1].height), NO_ARTBOARD);
        assert_eq!(plan[1].artboard, None);
    }

    #[test]
    fn an_unknown_artboard_or_a_shot_without_a_path_fails() {
        let shots = json!({"shots": [
            {"name": "a", "path": "/", "artboard": "Nope"},
            {"name": "b"}
        ]});
        let errors = plan(&shots, &json!({"boards": {}})).unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("no artboard Some(\"Nope\")"), "{errors:?}");
        assert!(plan(&json!({"shots": []}), &json!({})).is_err());
    }

    #[test]
    fn every_shot_names_an_artboard_in_the_repo() {
        let root = crate::repo_root();
        let read = |f: &str| files::read_json(&root, &format!("{MOCKS}/{f}")).unwrap();
        let shots = plan(&read("shots.json"), &read("canvas.json")).unwrap();
        for s in &shots {
            if let Some(a) = &s.artboard {
                assert!(root.join(MOCKS).join(format!("{a}.dc.html")).is_file(), "{a}");
            }
        }
        assert!(root.join(MOCKS).join("support.js").is_file());
        assert!(shots.iter().any(|s| s.artboard.is_none()), "the event page has no artboard");
    }

    #[test]
    fn a_file_url_escapes_spaces() {
        assert_eq!(file_url(Path::new("/r/my dir/a.html")), "file:///r/my%20dir/a.html");
    }

    #[test]
    fn a_pair_has_room_for_both_images_and_a_lone_page_for_one() {
        let shot = |artboard: Option<&str>| Shot {
            name: "fleet".into(),
            path: "/".into(),
            artboard: artboard.map(Into::into),
            width: 390,
            height: 844,
        };
        let both = shot(Some("PhoneFleet"));
        assert_eq!(pair_size(&both), (2 * 390 + 3 * PAD, 844 + CAPTION + PAD));
        let html = pair(&both);
        assert!(html.contains("src=\"../png/fleet.page.png\""), "{html}");
        assert!(html.contains("src=\"../png/PhoneFleet.mock.png\""), "{html}");
        let alone = shot(None);
        assert_eq!(pair_size(&alone), (390 + 2 * PAD, 844 + CAPTION + PAD));
        assert!(!pair(&alone).contains(".mock.png"));
    }

    #[test]
    fn chrome_is_the_variable_else_the_first_found_else_the_fix() {
        let dir = std::env::temp_dir().join(format!("xtask-chrome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("chromium"), "").unwrap();
        let only_shell = std::env::temp_dir().join(format!("xtask-shell-{}", std::process::id()));
        std::fs::create_dir_all(&only_shell).unwrap();
        std::fs::write(only_shell.join("chrome-headless-shell"), "").unwrap();
        assert_eq!(
            find_chrome(None, only_shell.as_os_str(), &[]).unwrap(),
            only_shell.join("chrome-headless-shell")
        );
        std::fs::remove_dir_all(&only_shell).unwrap();
        let path = std::env::join_paths([Path::new("/nonexistent"), &dir]).unwrap();
        assert_eq!(find_chrome(None, &path, &[]).unwrap(), dir.join("chromium"));
        let set = find_chrome(Some("/my/chrome".into()), &path, &[]).unwrap();
        assert_eq!(set, PathBuf::from("/my/chrome"));
        let errors = find_chrome(None, OsStr::new("/nonexistent"), &["/no/such/app"]).unwrap_err();
        assert!(errors[0].contains("set CHROME"), "{errors:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
