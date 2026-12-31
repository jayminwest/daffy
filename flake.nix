# The VM flake (spec/agentd/vm.md): the x86_64-linux binaries, the three NixOS
# systems (roles `agent`, `fleet` and `proc`), their OCI images, and the NixOS VM
# tests. CI builds all of it (.github/workflows/ci.yml); a VM never
# evaluates it (invariant 6). Modules and scripts live in nix/.
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The Rust build in two derivations, dependencies first (nix/package.nix).
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, rust-overlay, crane }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
      lib = nixpkgs.lib;
      # The build's commit for `agentd --version` (agentd/vm.md, "Deploy"):
      # <sha12> as in build-<sha12>; a dirty tree adds -dirty.
      commit =
        if self ? rev then builtins.substring 0 12 self.rev
        else if self ? dirtyRev then builtins.substring 0 12 self.dirtyRev + "-dirty"
        else "unknown";
      # The build's date as YYYY-Mon-DD for the version badge (daffy-60985b):
      # Nix builds have no .git and pin SOURCE_DATE_EPOCH=315532800.
      months = {
        "01" = "Jan"; "02" = "Feb"; "03" = "Mar"; "04" = "Apr";
        "05" = "May"; "06" = "Jun"; "07" = "Jul"; "08" = "Aug";
        "09" = "Sep"; "10" = "Oct"; "11" = "Nov"; "12" = "Dec";
      };
      buildDate =
        if self ? lastModifiedDate && builtins.stringLength self.lastModifiedDate >= 8 then
          let
            d = self.lastModifiedDate;
            m = months.${builtins.substring 4 2 d} or null;
          in
          if m != null then "${builtins.substring 0 4 d}-${m}-${builtins.substring 6 2 d}"
          else "unknown"
        else "unknown";
      daffy = pkgs.callPackage ./nix/package.nix { src = ./.; inherit commit buildDate crane; };

      # The operator's settings for this fleet (agentd/vm.md, "NixOS options").
      site = {
        daffy.fleetVm = "daffy-fleet";
        daffy.buildsRepo = "jayminwest/daffy";
        daffy.buildKey = "daffy-builds-1:41alMp1khAJhsR9CWB6bWBklUutIxphgVXoLh4OLmaY=";
        # Dashboard operators: /var/lib/fleetd/operators on the fleet VM
        # (fleetd/auth.md, "Operators"), never in git.
        # The fleet's GitHub App, daffy-fleet[bot] (fleetd/github-app.md): its key
        # goes at /etc/daffy/github-app.pem on the fleet VM; if missing, fleetd
        # starts and raises github_app_no_key
        # (docs/runbooks/github-app-deploy.md).
        daffy.fleet.githubApp.appId = 6003610;
        # Refuse an agent request without the edge secret (fleetd/auth.md,
        # "Edge secret"); rollback: false and deploy
        # (docs/runbooks/edge-secret.md, A4). Secret installed 2026-12-01.
        daffy.fleet.edgeSecret.enforce = true;
        # Run procedures (fleetd/procedures.md, "Run VMs"; daffy-99fdc1). The
        # run VMs' image is private: <user>:<token> (read:packages) goes at
        # /etc/daffy/registry-auth on the fleet VM, root's, 0600; if missing,
        # fleetd starts and each pass ends vm_failed at the pull.
        daffy.fleet.proc.enable = true;
        daffy.fleet.proc.registryAuth = "/etc/daffy/registry-auth";
      };

      role = name: lib.nixosSystem {
        inherit system;
        modules = [
          self.nixosModules.daffy
          ./nix/exe-dev.nix
          site
          { daffy.role = name; daffy.package = daffy; }
        ];
      };
      # The NixOS VM tests; CI runs them (ci.yml, job vm-tests).
      vmTests = {
        agent-vm = import ./nix/tests/agent.nix {
          inherit pkgs daffy;
          module = self.nixosModules.daffy;
        };
        fleet-vm = import ./nix/tests/fleet.nix {
          inherit pkgs daffy;
          module = self.nixosModules.daffy;
        };
        git-vm = import ./nix/tests/git.nix {
          inherit pkgs daffy;
          module = self.nixosModules.daffy;
        };
        children-vm = import ./nix/tests/children.nix {
          inherit pkgs daffy;
          module = self.nixosModules.daffy;
        };
        github-app-vm = import ./nix/tests/github-app.nix {
          inherit pkgs daffy;
          module = self.nixosModules.daffy;
        };
        proc-vm = import ./nix/tests/proc.nix {
          inherit pkgs daffy;
          module = self.nixosModules.daffy;
        };
      };
      # check:vm-script builds checks.<host>.vm-script on the host of the
      # gates: CI's x86_64-linux, or `check-all --linux` (aarch64-linux) and
      # check-all (aarch64-darwin) on an Apple silicon Mac.
      lint = host: {
        vm-script = import ./nix/tests/lint.nix {
          inherit nixpkgs;
          pkgs = nixpkgs.legacyPackages.${host};
          tests = vmTests;
          helpers = [
            ./nix/tests/fake_fleet.py ./nix/tests/fake_notify.py ./nix/tests/fake_mcp.py ./nix/tests/fake_git.py ./nix/tests/fake_exe.py
          ];
        };
      };
      image = name: import ./nix/image.nix {
        inherit pkgs;
        role = name;
        toplevel = self.nixosConfigurations.${name}.config.system.build.toplevel;
      };
    in
    {
      nixosModules.daffy = import ./nix/modules/daffy.nix;
      # The host-agnostic self-hosted VM boot profile (nix/self-hosted.nix;
      # spec/fleetd/self-hosted.md, "Supporting cutover changes" item 6):
      # non-container boot, DHCP, firewall and timesyncd. Use it instead of
      # nix/exe-dev.nix; the role configurations below stay on exe.dev until
      # the cutover.
      nixosModules.self-hosted = import ./nix/self-hosted.nix;

      nixosConfigurations.agent = role "agent";
      nixosConfigurations.fleet = role "fleet";
      # A procedure run's VM (fleetd/procedures.md, "Run VMs"): fleetd makes it
      # from proc-image at its own build and removes it when the pass ends.
      nixosConfigurations.proc = role "proc";

      packages.${system} = {
        default = daffy;
        inherit daffy;
        agent-system = self.nixosConfigurations.agent.config.system.build.toplevel;
        fleet-system = self.nixosConfigurations.fleet.config.system.build.toplevel;
        proc-system = self.nixosConfigurations.proc.config.system.build.toplevel;
        agent-image = image "agent";
        fleet-image = image "fleet";
        proc-image = image "proc";
      };

      # vm-script (nix/tests/lint.nix): the NixOS test driver's type check
      # and lint of every VM test's script, on each host the gates run on.
      checks = lib.genAttrs [ "aarch64-linux" "aarch64-darwin" ] lint
        // { ${system} = vmTests // lint system; };
    };
}
