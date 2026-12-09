{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      nixos = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [ ./configuration.nix ];
      };
      toplevel = nixos.config.system.build.toplevel;
    in {
      nixosConfigurations.spike = nixos;
      packages.${system}.image = pkgs.dockerTools.buildImageWithNixDb {
        name = "nixos-spike";
        tag = "v2";
        copyToRoot = [
          (pkgs.runCommand "nixos-root" {} ''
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
      };
    };
}
