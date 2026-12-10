# agentd, daffy and fleetd for x86_64-linux, with
# the toolchain that rust-toolchain.toml pins. Tests run in `cargo xtask
# check-all`, not here. `commit` (12 hex digits) goes into `agentd --version`
# (crates/agentd/build.rs): the sandbox has no .git.
#
# Two derivations (crane): `deps` builds only the dependencies, from the
# Cargo.toml and Cargo.lock files, so its hash changes only when they (or
# flake.lock) do; the package builds the workspace on top of it. CI keeps
# `deps` in its Nix store cache (ci.yml), so a commit rebuilds only the
# workspace crates. `commit` stays out of `deps`.
#
# `passthru.xtask` (flake output `packages.xtask`): the xtask binary alone, on
# the same `deps`, for an agent VM that runs `xtask dash-audit --url` without
# cargo (`daffy.agent.extraPackages`, agentd/vm.md, "NixOS options";
# daffy-db597a). It finds the repo by DAFFY_REPO or the working directory.
{ lib, pkgs, crane, cmake, perl, src, commit ? "unknown" }:
let
  pin = (builtins.fromTOML (builtins.readFile (src + "/rust-toolchain.toml"))).toolchain.channel;
  craneLib = (crane.mkLib pkgs).overrideToolchain (p: p.rust-bin.stable.${pin}.minimal);
  cargo = builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"));
  bins = [ "agentd" "daffy" "fleetd" ];
  common = {
    pname = "daffy";
    version = cargo.workspace.package.version;
    src = lib.fileset.toSource {
      root = src;
      fileset = lib.fileset.unions [
        (src + "/Cargo.toml")
        (src + "/Cargo.lock")
        (src + "/crates")
        (src + "/xtask")
      ];
    };
    cargoExtraArgs = lib.concatStringsSep " " ([ "--locked" ] ++ lib.concatMap (b: [ "--package" b ]) bins);
    # aws-lc-sys (rustls) builds C.
    nativeBuildInputs = [ cmake perl ];
    dontUseCmakeConfigure = true;
    doCheck = false;
  };
  deps = craneLib.buildDepsOnly (common // {
    # `cargo build` alone: the package never runs `cargo check`.
    cargoCheckCommand = "true";
  });
  xtask = craneLib.buildPackage (common // {
    pname = "xtask";
    cargoArtifacts = deps;
    cargoExtraArgs = "--locked --package xtask";
    meta.mainProgram = "xtask";
  });
in
craneLib.buildPackage (common // {
  cargoArtifacts = deps;
  env.DAFFY_COMMIT = commit;
  passthru = { inherit xtask; };
  meta.mainProgram = "daffy";
})
