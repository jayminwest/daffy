# The boot settings of a self-hosted VM: a non-container NixOS machine with
# its own kernel (spec/fleetd/self-hosted.md, "Supporting cutover changes"
# item 6; daffy-61eadb). It complements nix/exe-dev.nix, which holds the
# exe.dev boot settings (boot.isContainer = true, no DHCP, no firewall, DNS
# at 169.254.169.254) for the same daffy NixOS module (nix/modules/daffy.nix:
# users, units, nftables rule, fleetd/agentd). Use one or the other, never
# both: the module is the same either way, and the NixOS VM tests boot that
# module as is with neither file.
#
# Host-agnostic: no hostname, IP, AMI, account id or SSH port is set here. A
# deployment (a cloud image or a fleet VM's role config) adds those and the
# firewall ports it needs (fleetd's public :8001 trigger listener, private
# :8081 agent/pass + /v1/git listener; a TLS proxy fronts loopback :8000);
# every value below is mkDefault so that config can override it cleanly.
{ lib, ... }: {
  # A real VM, not a container: the kernel and systemd own the network and
  # the clock (nix/exe-dev.nix is a container).
  boot.isContainer = lib.mkDefault false;

  # DHCP on every interface; the VPC's resolver comes in through DHCP and
  # resolvconf writes /etc/resolv.conf. Never hardcode 169.254.169.254 there
  # as exe-dev.nix does: it is the cloud metadata address, not a DNS server
  # on this host.
  networking.useDHCP = lib.mkDefault true;
  networking.resolvconf.enable = lib.mkDefault true;

  # Closed by default: no SSH port is opened, so a deployment opens only the
  # ports it serves (fleetd :8001, the private :8081, and so on) through
  # networking.firewall.allowedTCPPorts.
  networking.firewall.enable = lib.mkDefault true;
  networking.firewall.allowedTCPPorts = lib.mkDefault [ ];

  # Note: the daffy module's nftables table (role agent and proc, never
  # fleet) blocks non-root uids from the cloud metadata addresses
  # (169.254.169.254 and fd00:ec2::254); on a self-hosted proc (pass) VM
  # (machineKeyFile set) only root (uid 0) may reach them, so the pass
  # bootstrap can read IMDSv2 user_data while daffy and the tool user cannot.
  # The fleet role keeps its IMDS access for IAM/STS credentials.
  # Deployment-specific nftables rules stay out of this host-agnostic profile.

  # Keep the clock in sync: Ed25519 signed requests fail on clock skew
  # (daffy-4f47ad; spec/fleetd/self-hosted.md, "Agent/Pass auth on :8081").
  # NixOS defaults timesyncd to !boot.isContainer, so this makes it explicit.
  services.timesyncd.enable = lib.mkDefault true;

  system.stateVersion = lib.mkDefault "25.11";
}
