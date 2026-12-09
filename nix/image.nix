# One OCI image per role (agentd/vm.md, "Image and boot"): the system
# closure, a Nix DB, and the profile /nix/var/nix/profiles/system ->
# generation 1. Cmd is the profile's init, never a store path, so a restart
# boots the current generation.
{ pkgs, role, toplevel }:
pkgs.dockerTools.buildImageWithNixDb {
  name = "daffy-${role}";
  tag = "latest";
  copyToRoot = [
    (pkgs.runCommand "daffy-${role}-root" { } ''
      mkdir -p $out/sbin
      ln -s ${toplevel}/init $out/sbin/init
    '')
  ];
  extraCommands = ''
    mkdir -p etc tmp root nix/var/nix/profiles
    ln -s ${toplevel} nix/var/nix/profiles/system-1-link
    ln -s system-1-link nix/var/nix/profiles/system
    touch etc/NIXOS
    chmod 1777 tmp
  '';
  config = {
    Cmd = [ "/nix/var/nix/profiles/system/init" ];
    Labels = { "exe.dev/login-user" = "exedev"; };
  };
}
