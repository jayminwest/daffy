//! The cleanup before each `check-all --linux` run: it removes the
//! `daffy-check` images and cache volumes no checkout is likely to use again.
//! Every step is best effort: a failure warns and the run goes on.
//!
//! An image is stale when its tag is not this checkout's, no container
//! (running or stopped) uses it, and it was built more than [`KEEP_DAYS`]
//! days ago. Another clone or worktree with other pins can share the Docker
//! host, and its tag cannot be computed from here (the pins are compiled
//! into its xtask), so a recent image is kept for it; an old one it still
//! needs is only rebuilt.

use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{PREFIX, hash, is_hash, run};

/// The label that names the checkout of a target volume.
const CHECKOUT_LABEL: &str = "daffy.checkout";
/// An image of another tag younger than this is kept.
const KEEP_DAYS: i64 = 3;
const IMAGE: &str = "daffy-check";

/// A docker volume: its name and the checkout its label names, if any.
struct Volume {
    name: String,
    checkout: Option<String>,
}

/// A `daffy-check` image: its tag and when it was built (unix seconds), if
/// known.
struct Image {
    tag: String,
    created: Option<i64>,
}

/// What `stale` decides from: the host's docker volumes, images and mounts.
struct Host {
    volumes: Vec<Volume>,
    /// The paths of this repository's worktrees, the main checkout included.
    worktrees: Vec<String>,
    /// The `daffy-check` images.
    images: Vec<Image>,
    /// The volumes a container (running or stopped) mounts.
    mounted: Vec<String>,
    /// The images (`name:tag`) a container (running or stopped) uses.
    used: Vec<String>,
}

/// The tags of the stale images (module docs): not `current`, used by no
/// container, built more than [`KEEP_DAYS`] before `now`. An image with no
/// hash tag or no known build time is never stale.
fn stale_images(host: &Host, current: &str, now: i64) -> Vec<String> {
    host.images
        .iter()
        .filter(|i| is_hash(&i.tag) && i.tag != current)
        .filter(|i| !host.used.contains(&format!("{IMAGE}:{}", i.tag)))
        .filter(|i| i.created.is_some_and(|c| now - c > KEEP_DAYS * 86_400))
        .map(|i| i.tag.clone())
        .collect()
}

/// The cache volumes no checkout can use again. A target volume is stale when
/// its labelled checkout does not exist, or, with no label (made before the
/// label), when its hash is no worktree's path. A Nix volume is stale when no
/// image has its tag. A volume a container mounts, the registry and git
/// volumes, and every other name are never stale.
fn stale(host: &Host, exists: impl Fn(&str) -> bool) -> Vec<String> {
    let live: Vec<String> = host.worktrees.iter().map(|w| hash(w)).collect();
    let is_stale = |v: &Volume| {
        let Some(rest) = v.name.strip_prefix(PREFIX) else { return false };
        if let Some(h) = rest.strip_prefix("target-").filter(|h| is_hash(h)) {
            return match &v.checkout {
                Some(path) => !exists(path),
                None => !live.iter().any(|l| l == h),
            };
        }
        let tag = rest.strip_prefix("nix-cache-").or_else(|| rest.strip_prefix("nix-"));
        tag.filter(|t| is_hash(t)).is_some_and(|t| !host.images.iter().any(|i| i.tag == t))
    };
    host.volumes
        .iter()
        .filter(|v| !host.mounted.contains(&v.name) && is_stale(v))
        .map(|v| v.name.clone())
        .collect()
}

/// Removes the stale images, then the stale cache volumes (with the Nix
/// volumes of the removed images). `image` is this checkout's tag.
pub(super) fn prune(root: &Path, image: &str) {
    let mut host = match host_lists(root) {
        Ok(host) => host,
        Err(e) => {
            eprintln!("check-all --linux: warning: cannot list volumes to prune: {e}");
            return;
        }
    };
    host.worktrees.push(root.to_string_lossy().into_owned());
    let current = image.trim_start_matches("daffy-check:");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let mut gone = Vec::new();
    for tag in stale_images(&host, current, now) {
        let name = format!("{IMAGE}:{tag}");
        match run("docker", &["image", "rm", &name]) {
            Ok(_) => gone.push(tag),
            Err(e) => eprintln!("check-all --linux: warning: cannot remove {name}: {e}"),
        }
    }
    if !gone.is_empty() {
        let names: Vec<String> = gone.iter().map(|t| format!("{IMAGE}:{t}")).collect();
        eprintln!("check-all --linux: removed unused images: {}", names.join(" "));
        host.images.retain(|i| !gone.contains(&i.tag));
    }
    let mut removed = Vec::new();
    for name in stale(&host, |p| Path::new(p).is_dir()) {
        match run("docker", &["volume", "rm", &name]) {
            Ok(_) => removed.push(name),
            Err(e) => eprintln!("check-all --linux: warning: cannot remove {name}: {e}"),
        }
    }
    if !removed.is_empty() {
        eprintln!("check-all --linux: removed unused volumes: {}", removed.join(" "));
    }
}

fn host_lists(root: &Path) -> Result<Host, String> {
    let format = format!("{{{{.Name}}}}\t{{{{.Label \"{CHECKOUT_LABEL}\"}}}}");
    let volumes = run(
        "docker",
        &["volume", "ls", "--filter", &format!("name={PREFIX}"), "--format", &format],
    )?
    .lines()
    .map(|l| {
        let (name, label) = l.split_once('\t').unwrap_or((l, ""));
        Volume { name: name.to_owned(), checkout: (!label.is_empty()).then(|| label.to_owned()) }
    })
    .collect();
    let list = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("git worktree list: {e}"))?;
    if !list.status.success() {
        return Err("git worktree list failed".into());
    }
    let worktrees = String::from_utf8_lossy(&list.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(str::to_owned)
        .collect();
    let images = run("docker", &["image", "ls", IMAGE, "--format", "{{.Tag}}\t{{.CreatedAt}}"])?
        .lines()
        .map(|l| {
            let (tag, created) = l.split_once('\t').unwrap_or((l, ""));
            Image { tag: tag.to_owned(), created: unix_time(created) }
        })
        .collect();
    let mounted = run("docker", &["ps", "--all", "--no-trunc", "--format", "{{.Mounts}}"])?
        .split(['\n', ','])
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .collect();
    let used = run("docker", &["ps", "--all", "--format", "{{.Image}}"])?
        .lines()
        .map(str::to_owned)
        .collect();
    Ok(Host { volumes, worktrees, images, mounted, used })
}

/// Unix seconds of docker's `CreatedAt` (`2026-10-26 19:06:42 -0700 PDT`).
fn unix_time(created: &str) -> Option<i64> {
    let mut parts = created.split_whitespace();
    let (date, time, offset) = (parts.next()?, parts.next()?, parts.next()?);
    let num = |part: &str| part.parse::<i64>().ok();
    let ymd: Vec<i64> = date.split('-').map(num).collect::<Option<_>>()?;
    let hms: Vec<i64> = time.split(':').map(num).collect::<Option<_>>()?;
    let (&[year, month, day], &[hour, min, sec]) = (ymd.as_slice(), hms.as_slice()) else {
        return None;
    };
    let sign = match offset.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hhmm = offset.get(1..5).and_then(num)?;
    let east = sign * ((hhmm / 100) * 3600 + (hhmm % 100) * 60);
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + min * 60 + sec - east)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Makes the target volume with the label that names its checkout, so a
/// later prune from any checkout knows when the checkout is gone. An
/// existing volume keeps its labels; `docker run` makes the volume anyway.
pub(super) fn create_target(root: &Path, target: &str) {
    let label = format!("{CHECKOUT_LABEL}={}", root.display());
    let _made =
        run("docker", &["volume", "create", "--label", &label, &format!("{PREFIX}{target}")]);
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIVE: &str = "/src/daffy";
    const GONE: &str = "/src/daffy/.claude/worktrees/gone";
    const TAG: &str = "e53964eb4c10f32c";
    const OLD_TAG: &str = "436804af9ae329b4";
    const DAY: i64 = 86_400;
    const NOW: i64 = 1_800_000_000;

    fn vol(name: &str, checkout: Option<&str>) -> Volume {
        Volume { name: name.to_owned(), checkout: checkout.map(str::to_owned) }
    }

    fn img(tag: &str, created: Option<i64>) -> Image {
        Image { tag: tag.to_owned(), created }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn host(volumes: Vec<Volume>, images: Vec<Image>, mounted: &[&str], used: &[&str]) -> Host {
        Host {
            volumes,
            worktrees: strings(&[LIVE]),
            images,
            mounted: strings(mounted),
            used: strings(used),
        }
    }

    fn stale_of(volumes: impl Into<Vec<Volume>>, mounted: &[&str]) -> Vec<String> {
        stale(&host(volumes.into(), vec![img(TAG, Some(NOW))], mounted, &[]), |p| p != GONE)
    }

    #[test]
    fn an_old_image_of_another_tag_no_container_uses_is_stale() {
        let old = NOW - KEEP_DAYS * DAY - 1;
        let images = vec![
            img(TAG, Some(old)),
            img(OLD_TAG, Some(old)),
            img("aaaaaaaaaaaaaaaa", Some(old)),
            img("bbbbbbbbbbbbbbbb", Some(NOW - KEEP_DAYS * DAY)),
            img("cccccccccccccccc", None),
            img("latest", Some(old)),
            img("<none>", Some(old)),
        ];
        let h = host(Vec::new(), images, &[], &["daffy-check:aaaaaaaaaaaaaaaa", "other:x"]);
        assert_eq!(stale_images(&h, TAG, NOW), [OLD_TAG]);
    }

    #[test]
    fn docker_created_at_is_read_as_unix_time() {
        assert_eq!(unix_time("1970-01-01 00:00:00 +0000 UTC"), Some(0));
        assert_eq!(unix_time("2026-10-26 19:06:42 -0700 PDT"), Some(1_793_066_802));
        assert_eq!(unix_time("2026-10-27 07:36:42 +0530 IST"), Some(1_793_066_802));
        assert_eq!(unix_time("2024-02-29 00:00:00 +0000 UTC"), Some(1_709_164_800));
        assert_eq!(unix_time(""), None);
        assert_eq!(unix_time("2 days ago"), None);
        assert_eq!(unix_time("2026-10-26 19:06 -0700"), None);
    }

    #[test]
    fn an_unlabelled_target_volume_of_no_worktree_is_stale() {
        let live = format!("daffy-check-target-{}", hash(LIVE));
        let gone = format!("daffy-check-target-{}", hash(GONE));
        let vols = [vol(&live, None), vol(&gone, None)];
        assert_eq!(stale_of(vols, &[]), [gone]);
    }

    #[test]
    fn a_labelled_target_volume_is_stale_only_when_its_checkout_is_gone() {
        // Another clone on the host: not a worktree here, but it exists.
        let other = vol(&format!("daffy-check-target-{}", hash("/elsewhere")), Some("/elsewhere"));
        let gone = vol(&format!("daffy-check-target-{}", hash(GONE)), Some(GONE));
        let name = gone.name.clone();
        assert_eq!(stale_of([other, gone], &[]), [name]);
    }

    #[test]
    fn a_nix_volume_is_stale_when_no_image_has_its_tag() {
        let vols = [
            vol(&format!("daffy-check-nix-{TAG}"), None),
            vol(&format!("daffy-check-nix-cache-{TAG}"), None),
            vol(&format!("daffy-check-nix-{OLD_TAG}"), None),
            vol(&format!("daffy-check-nix-cache-{OLD_TAG}"), None),
        ];
        assert_eq!(
            stale_of(vols, &[]),
            [format!("daffy-check-nix-{OLD_TAG}"), format!("daffy-check-nix-cache-{OLD_TAG}")]
        );
    }

    #[test]
    fn a_mounted_volume_and_other_names_are_never_stale() {
        let gone = format!("daffy-check-target-{}", hash(GONE));
        let vols = [
            vol(&gone, None),
            vol("daffy-check-registry", None),
            vol("daffy-check-git", None),
            vol("daffy-check-target-notahash", None),
            vol("daffy-target", None),
            vol(&format!("other-check-target-{}", hash(GONE)), None),
        ];
        assert_eq!(stale_of(vols, &[&gone]), Vec::<String>::new());
    }
}
