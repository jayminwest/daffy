# agentd's own unit settings, which the module's agentd.service (daffy.nix)
# and its daffy-child@ (children.nix) both have: a subagent is a full agentd
# (agentd/vm.md, "Units", the table of agentd.service's settings). Not a
# module: both modules take these values, so that the two units cannot drift
# apart. daffy-proc.service takes the user, group, supplementary groups,
# bounding set, PATH and UMask of the same settings, and daffy-bg-start@ the
# PATH, as agentd/vm.md says.
{ pkgs, cfg }:
let
  # agentd/vm.md, "How a tool runs as agent": agentd has no capability.
  # Only daffy-tool-exec can drop to the tool user, and agentd reads the
  # tool user's files and kills its processes through it. The bounding set
  # keeps CAP_SETUID and CAP_SETGID (and CAP_SETPCAP, for the NixOS wrapper)
  # only so that the wrapper's file capabilities take effect.
  bounding = "CAP_SETUID CAP_SETGID CAP_SETPCAP";
  # Group daffy runs daffy-tool-exec; the tool user's group lets hooks enter
  # tools.workdir (/home/agent, 0750), their working directory. Tools enter
  # it as the tool user (daffy-tool-exec, after its drop), so it may be 0700.
  groups = "daffy ${cfg.toolUser}";
  # The `bash` tool and background jobs get agentd's PATH (core/step.md), and
  # a child's agentd is agentd's: bash, awk, diffutils, tar, gzip, which,
  # procps, util-linux, git, curl and getent. NixOS appends
  # systemd.defaultPath to every unit's path itself, and that is coreutils,
  # findutils, grep, sed and systemd (nixpkgs systemd.nix): those come from
  # there, not from here, or PATH would hold each of them twice (the child
  # once more, before daffy-c1ec). agentd/vm.md, "Units", lists all of them.
  toolPath = with pkgs; [
    bashInteractive gawk diffutils gnutar gzip which procps util-linux git curl getent
  ];
in
{
  inherit bounding groups toolPath;
  # Every setting of agentd.service but ExecStart, which differs for a child,
  # and the condition, which is each unit's unitConfig. agentd/vm.md,
  # "Units".
  serviceConfig = {
    User = "daffy";
    # agentd.sock (0660) takes the process's group: daffy-op, so the
    # operator can connect; agentd checks the peer uid on top. As fleetd.
    Group = "daffy-op";
    SupplementaryGroups = groups;
    CapabilityBoundingSet = bounding;
    # Every start is a recovery (agentd/startup.md).
    Restart = "always";
    RestartSec = cfg.restartSec;
    # These need the operator. A restart does not fix them.
    RestartPreventExitStatus = "3 5 6 7";
    # SIGTERM to agentd only: background jobs, subsessions and subagents are
    # their own units and live on (O8, A20).
    KillMode = "mixed";
    # loop.stop_grace (default 10s) + 10s.
    TimeoutStopSec = "20s";
    UMask = "0077";
  };
}
