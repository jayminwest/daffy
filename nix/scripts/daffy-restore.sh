# daffy-restore (agentd/replication.md, "Restore", step 2), as root, on the
# agent VM after `daffy restore <agent>` on the fleet VM: stops
# agentd.service, moves agent.db to agent.db.broken-<time>, downloads the
# replica (it holds the new epoch), puts it in place as daffy's 0600 file,
# then starts agentd.service. Set by Nix above: data, agentd, fleetd_url,
# machine_key_file (empty: unsigned curl).
[ $# -eq 0 ] || { echo "usage: daffy-restore" >&2; exit 2; }
if [ "$(id -u)" != 0 ]; then
  echo "daffy-restore: must run as root" >&2
  echo "hint: sudo daffy-restore" >&2
  exit 2
fi

tmp=$(mktemp "$data/agent.db.restore-XXXXXX")
trap 'rm -f "$tmp"' EXIT
url="$fleetd_url/v1/replica/restore"
if [ -n "$machine_key_file" ]; then
  if ! "$agentd" signed-get --machine-key "$machine_key_file" --max-time 600 -o "$tmp" --url "$url"; then
    echo "daffy-restore: failed to fetch $url with machine key $machine_key_file" >&2
    echo "hint: enroll this VM and run first on the fleet VM: daffy restore <agent>" >&2
    exit 1
  fi
else
  status=$(curl -sS --max-time 600 -o "$tmp" -w '%{http_code}' "$url") || {
    echo "daffy-restore: cannot reach fleetd at $fleetd_url" >&2
    echo "hint: attach the fleetd integration to this VM (tag daffy-agent)" >&2
    exit 1
  }
  if [ "$status" != 200 ]; then
    echo "daffy-restore: fleetd answered $status for $url: $(head -c 500 "$tmp")" >&2
    echo "hint: on the fleet VM, run first: daffy restore <agent>" >&2
    exit 1
  fi
fi

systemctl stop agentd.service
broken="$data/agent.db.broken-$(date -u +%Y%m%dT%H%M%SZ)"
for suffix in "" -wal -shm; do
  if [ -e "$data/agent.db$suffix" ]; then
    mv "$data/agent.db$suffix" "$broken$suffix"
  fi
done
chown daffy:daffy-op "$tmp"
chmod 0600 "$tmp"
mv "$tmp" "$data/agent.db"
systemctl start agentd.service
echo "daffy-restore: agentd started on the replica; the broken log is $broken"
