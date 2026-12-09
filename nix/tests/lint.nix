# The checks the NixOS test driver runs on a testScript before any VM starts
# (nixpkgs nixos/lib/testing/driver.nix, `driver`): it writes
# testScriptWithTypes (test-script-prepend.py, one fake machine per node and
# vlan, then the script), runs `ty check` on it, then `ruff check --select F`.
# Here they run on the build host's pkgs from the same flake.lock, so the
# tools are the driver's own versions, with no VM, daffy or Linux builder.
# The gate check:vm-script builds this; so does `nix flake check`.
#
# Stricter than the driver: ruff --select F also checks the Python helpers
# the VMs run (fake_fleet.py), which no driver lints.
{ pkgs, nixpkgs, tests, helpers }:
let
  lib = pkgs.lib;

  # The replica of driver.nix below holds only while driver.nix still runs
  # these lines; a flake.lock bump that changes them fails here, not in CI.
  driverNix = builtins.readFile "${nixpkgs}/nixos/lib/testing/driver.nix";
  driverRuns = [
    ''cat "''${../test-script-prepend.py}" >> testScriptWithTypes''
    ''echo "''${toString typeHints}" >> testScriptWithTypes''
    "ty check testScriptWithTypes"
    "ruff check --select F testScriptWithTypes"
  ];
  drifted = lib.filter (l: !lib.hasInfix l driverNix) driverRuns;

  # driver.nix `pythonizeName`.
  pythonize = name:
    let
      head = lib.substring 0 1 name;
      tail = lib.substring 1 (-1) name;
    in
    (if builtins.match "[A-z_]" head == null then "_" else head)
    + lib.stringAsChars (c: if builtins.match "[A-z0-9_]" c == null then "_" else c) tail;

  # driver.nix `typeHints`.
  typeHints = config:
    let
      d = config.driverConfiguration;
      vms = lib.attrNames d.vms;
      only = lib.optional
        (lib.length (lib.attrValues config.nodes) == 1 && !lib.elem "machine" (lib.attrNames config.allMachines))
        "machine";
    in
    lib.concatStringsSep "\n" (
      map (i: "vlan${toString i} = create_fake_vlan()") d.vlans
      ++ map (n: "${pythonize n} = create_fake_qemu_machine()") (vms ++ only)
      ++ map (n: "${pythonize n} = create_fake_nspawn_machine()") (lib.attrNames d.containers)
    );

  # The script as text: its store paths are never built (the linters read
  # them as strings), so a check on any host needs no x86_64-linux build.
  script = name: test:
    let config = test.config;
    in
    assert lib.assertMsg (!config.skipLint && !config.skipTypeCheck)
      "VM test ${name}: skipLint and skipTypeCheck must stay false; the driver's checks are the ones this gate runs";
    {
      inherit name;
      hints = typeHints config;
      script = pkgs.writeText "${name}-test-script" (builtins.unsafeDiscardStringContext config.testScriptString);
      driver = pkgs.nixos-test-driver.override {
        inherit (config) enableOCR extraPythonPackages;
        enableNspawn = config.containers != { };
      };
    };
  scripts = lib.mapAttrsToList script tests;

  check = s: ''
    echo "== ${s.name}"
    rm -f testScriptWithTypes
    cat "${nixpkgs}/nixos/lib/test-script-prepend.py" >> testScriptWithTypes
    echo ${lib.escapeShellArg s.hints} >> testScriptWithTypes
    cat "${s.script}" >> testScriptWithTypes
    ty check testScriptWithTypes
    ruff check --select F testScriptWithTypes
  '';
in
assert lib.assertMsg (drifted == [ ])
  "nix/tests/lint.nix: nixpkgs driver.nix no longer runs ${lib.concatStringsSep "; " drifted}; update the replica to match";
pkgs.runCommand "vm-script-lint"
  {
    nativeBuildInputs = [ pkgs.ty pkgs.ruff ];
    buildInputs = map (s: s.driver) scripts;
  }
  ''
    ${lib.concatMapStrings check scripts}
    echo "== helpers"
    ruff check --select F ${lib.escapeShellArgs helpers}
    touch $out
  ''
