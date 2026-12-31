# daffy-provision (agentd/vm.md, "New VM"), as root, once per agent VM: gets
# this VM's definition from fleetd, writes it, writes the tool user's git
# author (agentd/git.md, "Git config"), makes the agent with `agentd init` as
# daffy (with agentd.service's groups and bounding set), then starts
# agentd.service. Exit 4 if agent.db exists (O21): it never touches an
# agent. Set by Nix above: data, agentd, tool_user, fleetd_url, groups,
# bounding, git_email_domain (empty: no git relay), git_email (empty:
# <agent>@<git_email_domain>), machine_key_file (empty: unsigned curl).
[ $# -eq 0 ] || { echo "usage: daffy-provision" >&2; exit 2; }
if [ "$(id -u)" != 0 ]; then
  echo "daffy-provision: must run as root" >&2
  echo "hint: sudo daffy-provision" >&2
  exit 2
fi
if [ -e "$data/agent.db" ]; then
  echo "daffy-provision: $data/agent.db exists" >&2
  echo "hint: this VM already has an agent; start it with: systemctl start agentd" >&2
  exit 4
fi

tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
url="$fleetd_url/v1/definition?after=0&wait=0"
if [ -n "$machine_key_file" ]; then
  if ! "$agentd" signed-get --machine-key "$machine_key_file" --max-time 30 -o "$tmp" --url "$url"; then
    echo "daffy-provision: failed to fetch $url with machine key $machine_key_file" >&2
    echo "hint: enroll this VM and add its definition on the fleet VM: daffy def add <agent> <file>" >&2
    exit 1
  fi
else
  status=$(curl -sS --max-time 30 -o "$tmp" -w '%{http_code}' "$url") || {
    echo "daffy-provision: cannot reach fleetd at $fleetd_url" >&2
    echo "hint: attach the fleetd integration to this VM (tag daffy-agent)" >&2
    exit 1
  }
  if [ "$status" != 200 ]; then
    echo "daffy-provision: fleetd answered $status for $url: $(head -c 500 "$tmp")" >&2
    echo "hint: on the fleet VM, add this VM's definition: daffy def add <agent> <file>" >&2
    exit 1
  fi
fi
def="$data/definition.toml"
jq -ej .text "$tmp" > "$def.tmp" || { echo "daffy-provision: fleetd's answer has no text" >&2; exit 1; }
chown daffy:daffy-op "$def.tmp"
chmod 0640 "$def.tmp"
mv "$def.tmp" "$def"

# The agent is the VM: fleetd served this definition by the VM's name. The
# file is the tool user's, written as that user (root never writes in its
# home), so the agent can change it: it is not a control.
if [ -n "$git_email" ] || [ -n "$git_email_domain" ]; then
  agent=$(uname -n)
  email=${git_email:-"$agent@$git_email_domain"}
  printf '[user]\n\tname = %s\n\temail = %s\n' "$agent" "$email" \
    | systemd-run --quiet --wait --pipe --collect --uid="$tool_user" --gid="$tool_user" \
        --property=UMask=0022 -- "$(command -v tee)" "/home/$tool_user/.gitconfig" > /dev/null
fi

systemd-run --quiet --wait --pipe --collect --uid=daffy --gid=daffy-op \
  --property="SupplementaryGroups=$groups" --property="CapabilityBoundingSet=$bounding" \
  --property=UMask=0077 -- "$agentd" init --data "$data" --tool-user "$tool_user"
systemctl start agentd.service
