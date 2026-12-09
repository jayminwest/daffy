# The edge's TLS in the VM tests that reach fleetd as exe.dev's `fleetd`
# integration does (https only): a test CA and its cert for
# fleetd.int.exe.xyz. Each VM that calls it trusts ca.pem.
{ pkgs }:
pkgs.runCommand "edge-tls" { nativeBuildInputs = [ pkgs.openssl ]; } ''
  mkdir $out && cd $out
  key() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1"; }
  key ca.key
  key fleetd.key
  printf '%s\n' basicConstraints=critical,CA:TRUE keyUsage=critical,keyCertSign > ca.ext
  printf '%s\n' subjectAltName=DNS:fleetd.int.exe.xyz basicConstraints=CA:FALSE \
    keyUsage=critical,digitalSignature extendedKeyUsage=serverAuth > fleetd.ext
  openssl req -new -key ca.key -subj /CN=edge-test-ca \
    | openssl x509 -req -signkey ca.key -days 3650 -extfile ca.ext -out ca.pem
  openssl req -new -key fleetd.key -subj /CN=fleetd.int.exe.xyz \
    | openssl x509 -req -CA ca.pem -CAkey ca.key -set_serial 2 -days 3650 \
        -extfile fleetd.ext -out fleetd.pem
''
