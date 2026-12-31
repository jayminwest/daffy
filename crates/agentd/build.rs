// Sets `DAFFY_COMMIT` (12 hex digits) and `DAFFY_BUILD_DATE` (`YYYY-Mon-DD`)
// for `agentd --version`, `fleetd --version`, `fleetd_started`, and the
// dashboard version badge. The Nix build has no `.git`, so the flake passes
// `DAFFY_COMMIT` (and optionally `DAFFY_BUILD_DATE` / `SOURCE_DATE_EPOCH`);
// a cargo build in a checkout asks git; anything else is `unknown`.

use std::path::Path;
use std::process::Command;

const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn main() {
    println!("cargo:rerun-if-env-changed=DAFFY_COMMIT");
    println!("cargo:rerun-if-env-changed=DAFFY_BUILD_DATE");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let commit = std::env::var("DAFFY_COMMIT")
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".to_owned());
    let build_date = std::env::var("DAFFY_BUILD_DATE")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(git_date)
        .or_else(source_epoch_date)
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=DAFFY_COMMIT={commit}");
    println!("cargo:rustc-env=DAFFY_BUILD_DATE={build_date}");
}

/// `HEAD` as 12 hex digits. Reruns when `HEAD` or the branch it names
/// moves.
fn git_commit() -> Option<String> {
    let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
    for file in ["HEAD", "packed-refs"] {
        watch(&git(&["rev-parse", "--git-path", file])?);
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watch(&git(&["rev-parse", "--git-path", &branch])?);
    }
    Some(commit)
}

/// Commit date of `HEAD` formatted as `YYYY-Mon-DD`.
fn git_date() -> Option<String> {
    let iso = git(&["show", "-s", "--format=%cs", "HEAD"])?;
    format_iso_date(&iso)
}

/// Converts `YYYY-MM-DD` to `YYYY-Mon-DD`.
fn format_iso_date(iso: &str) -> Option<String> {
    let mut parts = iso.split('-');
    let year = parts.next()?;
    let month: usize = parts.next()?.parse().ok()?;
    let day = parts.next()?;
    if year.len() != 4 || day.len() != 2 || !(1..=12).contains(&month) || parts.next().is_some() {
        return None;
    }
    Some(format!("{year}-{}-{day}", MONTHS[month - 1]))
}

/// `SOURCE_DATE_EPOCH` (Unix seconds) formatted as UTC `YYYY-Mon-DD`.
fn source_epoch_date() -> Option<String> {
    let secs: i64 = std::env::var("SOURCE_DATE_EPOCH").ok()?.trim().parse().ok()?;
    let days = secs.div_euclid(86_400);
    // Howard Hinnant's civil_from_days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = u64::try_from(z - era * 146_097).ok()?;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).ok()? + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let idx = usize::try_from(m.checked_sub(1)?).ok()?;
    Some(format!("{year:04}-{}-{d:02}", MONTHS.get(idx)?))
}

/// A file that changes the commit. A missing one would rerun every build.
fn watch(path: &str) {
    if Path::new(path).exists() {
        println!("cargo:rerun-if-changed={path}");
    }
}

/// The trimmed stdout of a successful `git` run in this crate, if any.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_owned())
}
