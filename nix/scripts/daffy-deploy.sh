# daffy-deploy <sha12> [--from <dir>] [--reboot] (agentd/vm.md, "Deploy"),
# as root. Switches this VM to the closure of build-<sha12> for its role.
# Nix checks the closure's signature against daffy.buildKey; nothing is
# evaluated or compiled. --from takes the two files from <dir> instead of
# the release (the same files, fetched another way). --reboot then reboots
# the VM, once its running subsessions end or after subsession_wait
# seconds, whichever is first (A20). Set by Nix above: role, repo, bin,
# subsession_wait, releases_api.
usage() {
  echo "usage: daffy-deploy <sha12> [--from <dir>] [--reboot]" >&2
  exit 2
}
[ $# -ge 1 ] || usage
sha=$1
shift
[[ $sha =~ ^[0-9a-f]{12}$ ]] || { echo "daffy-deploy: '$sha' is not a 12-digit commit prefix" >&2; usage; }
from=
reboot=
while [ $# -gt 0 ]; do
  case $1 in
    --from)
      if [ $# -lt 2 ] || [ -n "$from" ]; then usage; fi
      from=$2
      shift 2
      ;;
    --reboot)
      if [ -n "$reboot" ]; then usage; fi
      reboot=1
      shift
      ;;
    *) usage ;;
  esac
done
if [ "$(id -u)" != 0 ]; then
  echo "daffy-deploy: must run as root" >&2
  echo "hint: sudo daffy-deploy $sha" >&2
  exit 2
fi

tag="build-$sha"
name="daffy-$role-$sha"
tmp=$(mktemp -d /var/tmp/daffy-deploy.XXXXXX)
trap 'rm -rf "$tmp"' EXIT

if [ -n "$from" ]; then
  cp "$from/$name.path" "$from/$name.cache.tar.zst" "$tmp/" || {
    echo "daffy-deploy: $from has no $name.path and $name.cache.tar.zst" >&2
    exit 1
  }
else
  # Releases come straight from public GitHub Releases over HTTPS by default
  # (api.github.com); daffy.deploy.releasesApi overrides the base for a proxy
  # or private mirror (such as an integration's /api/v3/repos). Assets are
  # fetched by id with Accept: application/octet-stream, which works on both:
  # api.github.com redirects to the asset's storage, a proxy answers directly.
  api="${releases_api:-https://api.github.com/repos}/$repo"
  if ! release=$(curl -sS --fail-with-body --max-time 60 -H 'User-Agent: daffy-deploy' "$api/releases/tags/$tag"); then
    echo "daffy-deploy: cannot find release $tag of $repo: $(head -c 300 <<<"$release")" >&2
    kept=$(curl -sS --fail --max-time 60 -H 'User-Agent: daffy-deploy' "$api/releases?per_page=100" 2>/dev/null \
      | jq -r '.[].tag_name | select(startswith("build-"))' 2>/dev/null | tr '\n' ' ' || true)
    echo "hint: kept builds: ${kept:-none listed}" >&2
    exit 1
  fi
  for file in "$name.path" "$name.cache.tar.zst"; do
    id=$(jq -er --arg f "$file" 'first(.assets[] | select(.name == $f) | .id)' <<<"$release") || {
      echo "daffy-deploy: release $tag of $repo has no $file" >&2
      exit 1
    }
    curl -sS --fail --location --max-time 1800 -H 'Accept: application/octet-stream' \
      -H 'User-Agent: daffy-deploy' \
      -o "$tmp/$file" "$api/releases/assets/$id" || {
      echo "daffy-deploy: cannot download $file of release $tag" >&2
      exit 1
    }
  done
fi

path=$(tr -d '[:space:]' < "$tmp/$name.path")
[[ $path =~ ^/nix/store/[a-z0-9]{32}-[^/]+$ ]] || { echo "daffy-deploy: $name.path holds no store path" >&2; exit 1; }
mkdir "$tmp/cache"
tar --zstd -xf "$tmp/$name.cache.tar.zst" -C "$tmp/cache"
if ! nix copy --from "file://$tmp/cache" "$path"; then
  echo "daffy-deploy: the closure of $tag is not valid or not signed by daffy.buildKey" >&2
  echo "hint: deploy a build that CI published; the running generation keeps running" >&2
  exit 1
fi

if [ ! -x "$path/bin/switch-to-configuration" ]; then
  echo "daffy-deploy: $path is not a NixOS system (no bin/switch-to-configuration)" >&2
  echo "hint: deploy a build that CI published; the running generation keeps running" >&2
  exit 1
fi

old=$(readlink /nix/var/nix/profiles/system || echo none)
nix-env -p /nix/var/nix/profiles/system --set "$path"
"$path/bin/switch-to-configuration" switch
new=$(readlink /nix/var/nix/profiles/system)
rm -rf "$tmp"
echo "generation: $old -> $new"
"$path/sw/bin/$bin" --version
[ -n "$reboot" ] || exit 0

# The running subsession units, daffy-sub-<step_id> and
# daffy-sub-<name>-<step_id> (not the helpers daffy-sub-start@ and
# daffy-sub-thaw@). Each is transient: the switch left it running, and the
# reboot ends it, so its parent gets a lost item after the start.
subsessions() {
  systemctl list-units --plain --no-legend --state=active,activating,deactivating 'daffy-sub-*' \
    | cut -d' ' -f1 | grep -v @ | tr '\n' ' ' || true
}
deadline=$((SECONDS + subsession_wait))
running=$(subsessions)
if [ -n "$running" ]; then
  echo "daffy-deploy: waiting up to ${subsession_wait}s for the subsessions: $running"
fi
while [ -n "$running" ] && [ "$SECONDS" -lt "$deadline" ]; do
  sleep 5
  running=$(subsessions)
done
if [ -n "$running" ]; then
  echo "daffy-deploy: rebooting after ${subsession_wait}s; these subsessions are lost: $running" >&2
fi
systemctl reboot
