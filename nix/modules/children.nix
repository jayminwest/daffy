# The agent role's units for children (M7; agentd/vm.md, "Units", "How a
# tool runs as agent"; core/children.md), part of the daffy module: a
# subagent's daffy-child@<name>, the root helpers daffy-sub-start@ and
# daffy-sub-thaw@ of subsession units, their paths and the polkit rule
# that lets daffy start and stop only these. The helpers' arguments are
# those of agentd sub-start (crates/agentd/src/systemd/sub.rs).
{ config, lib, pkgs, utils, ... }:
let
  cfg = config.daffy;
  # daffy.nix's <data>.
  data = config.users.users.daffy.home;
  agentd = config.systemd.services.agentd;
  # agentd's own settings, which a child has too (agentd/vm.md, "Units").
  agentdUnit = import ../agentd-unit.nix { inherit pkgs cfg; };
  fleetd = utils.escapeSystemdExecArg cfg.fleetdUrl;
  machineKeyArg = lib.optionalString (cfg.machineKeyFile != null)
    " --machine-key ${utils.escapeSystemdExecArg cfg.machineKeyFile}";
in
{
  config = lib.mkIf (cfg.role == "agent") {
    # agentd makes sub/<step_id>/ (0700) and children/<name>/ (0710) in
    # these. exedev (group daffy-op) reaches a subagent's socket through
    # children/; nothing of daffy's in sub/ is the group's.
    systemd.tmpfiles.rules = [
      "d ${data}/sub 0700 daffy daffy-op -"
      "d ${data}/children 0710 daffy daffy-op -"
    ];

    # A subagent: a full agentd on <data>/children/<name>, with agentd's own
    # settings (nix/agentd-unit.nix) and its environment, test overrides
    # too, but these: its ExecStart, its condition and its instance. agentd
    # starts it after subagent_started, and at its own start for each
    # subagent that did not end, so no target wants it. --parent is the
    # VM's name, the agent's (daffy-provision takes it from uname -n too).
    systemd.services."daffy-child@" = {
      description = "daffy subagent %i";
      inherit (agentd) after wants;
      # Not agentd.path: that option already ends in systemd.defaultPath,
      # which NixOS appends to a unit's PATH itself, so a child that took it
      # had coreutils, findutils, grep, sed and systemd in PATH twice
      # (daffy-c1ec).
      path = agentdUnit.toolPath;
      environment = removeAttrs agentd.environment [ "PATH" ];
      # Not agentd's unitConfig: NixOS puts its Description, After and
      # Wants there too.
      unitConfig = {
        ConditionPathExists = "${data}/children/%i/definition.toml";
        StartLimitIntervalSec = cfg.startLimit.intervalSec;
        StartLimitBurst = cfg.startLimit.burst;
      };
      serviceConfig = agentdUnit.serviceConfig // {
        ExecStart = "${cfg.package}/bin/agentd --data ${data}/children/%i --parent %l"
          + " --tool-user ${cfg.toolUser} --operator ${cfg.operatorUser} --fleetd ${fleetd}"
          + machineKeyArg;
      };
    };

    # A subsession: the transient unit daffy-sub-<instance>, where the
    # instance is <step_id> or <name>-<step_id> (a subagent's). As for a
    # background job, daffy may not make it: this root oneshot makes it
    # as agentd's user, groups and bounding set, with Restart=no. Its
    # data directory comes from the instance, never from the job file.
    systemd.services."daffy-sub-start@" = {
      description = "daffy subsession %i: start its unit as daffy";
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${cfg.package}/bin/agentd sub-start --data ${data} --user daffy --group daffy-op"
          + " --tool-user ${cfg.toolUser} --operator ${cfg.operatorUser} --fleetd ${fleetd}"
          + "${machineKeyArg} %i";
      };
    };
    systemd.services."daffy-sub-thaw@" = {
      description = "daffy subsession %i: thaw its unit";
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${pkgs.systemd}/bin/systemctl thaw daffy-sub-%i.service";
      };
    };

    # As the background jobs' rule (daffy.nix): daffy may start only the
    # fixed helpers and daffy-child@<name> (transient units of their names
    # are refused: each is a template), and stop and kill (a freeze is a
    # stop) only daffy-sub-<instance> and daffy-child@<name>.
    security.polkit.extraConfig = ''
      polkit.addRule(function(action, subject) {
        if (action.id == "org.freedesktop.systemd1.manage-units" && subject.user == "daffy") {
          var unit = action.lookup("unit") || "";
          var verb = action.lookup("verb") || "";
          var child = /^daffy-child@[a-z0-9-]+\.service$/.test(unit);
          if (verb == "start" && (child || /^daffy-sub-(start|thaw)@([a-z0-9-]+-)?[0-9]+\.service$/.test(unit))) {
            return polkit.Result.YES;
          }
          if ((child || /^daffy-sub-([a-z0-9-]+-)?[0-9]+\.service$/.test(unit)) && ["stop", "kill"].indexOf(verb) >= 0) {
            return polkit.Result.YES;
          }
        }
      });
    '';
  };
}
