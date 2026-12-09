{ pkgs, lib, ... }: {
  boot.isContainer = true;
  networking.hostName = "";
  networking.useDHCP = false;
  networking.firewall.enable = false;
  networking.resolvconf.enable = false;
  environment.etc."resolv.conf".text = "nameserver 169.254.169.254\n";
  nix.settings.experimental-features = [ "nix-command" "flakes" ];
  users.users.exedev = {
    isNormalUser = true;
    uid = 1000;
    extraGroups = [ "wheel" ];
  };
  security.sudo.wheelNeedsPassword = false;
  environment.systemPackages = with pkgs; [ git curl vim ];
  services.nginx = {
    enable = true;
    virtualHosts.default = { listen = [{ addr = "0.0.0.0"; port = 8000; }]; locations."/".return = "200 'hello from nixos\\n'"; };
  };
  systemd.services."serial-getty@hvc0".enable = false;
  system.stateVersion = "25.11";
}
