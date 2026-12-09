# What an exe.dev VM needs to boot a NixOS image (agentd/vm.md, "Image and
# boot", from spec/spike/nixos). Not in the NixOS VM tests: the test driver
# boots its own kernel.
{ ... }: {
  boot.isContainer = true;
  networking.hostName = "";
  networking.useDHCP = false;
  networking.firewall.enable = false;
  networking.resolvconf.enable = false;
  environment.etc."resolv.conf".text = "nameserver 169.254.169.254\n";
  systemd.services."serial-getty@hvc0".enable = false;
  system.stateVersion = "25.11";
}
