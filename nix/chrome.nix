# The browser of daffy.agent.extraPackages (daffy-db597a): Google's
# headless-only Chrome as nixpkgs' Playwright packages it, 328 MB on top of
# the agent closure against 1376 MB for full Chromium.
# It speaks CDP and takes --screenshot, which is all dash-audit and dash-shots
# use; xtask finds it as `chrome-headless-shell` on the PATH.
{ pkgs }:
let
  shell = pkgs.playwright-driver.passthru.components.chromium-headless-shell;
in rec {
  chrome = pkgs.runCommand "chrome-headless-shell" { } ''
    mkdir -p $out/bin
    ln -s ${shell}/chrome-headless-shell-linux64/chrome-headless-shell $out/bin/chrome-headless-shell
  '';

  # Proof in `nix flake check` (vm-tests) that it does what the tools ask:
  # a screenshot of a mock with dash-shots' flags, and a CDP endpoint with a
  # page on dash-audit's flags.
  check = pkgs.runCommand "chrome-headless-shell-check"
    { nativeBuildInputs = [ chrome pkgs.curl pkgs.file pkgs.gnugrep ]; } ''
    export HOME=$TMPDIR
    common="--headless --disable-gpu --hide-scrollbars --no-first-run --no-default-browser-check --allow-file-access-from-files"
    cp -r ${../spec/fleetd/dashboard-mocks} mocks
    chrome-headless-shell $common --force-device-scale-factor=1 --virtual-time-budget=3000 \
      --user-data-dir=$TMPDIR/p1 --window-size=1280,800 --screenshot=$TMPDIR/shot.png \
      "file://$PWD/mocks/Agent.dc.html"
    file shot.png | tee file.txt
    grep -q "PNG image data, 1280 x 800" file.txt

    chrome-headless-shell $common --remote-debugging-port=9333 --user-data-dir=$TMPDIR/p2 about:blank &
    pid=$!
    for i in $(seq 60); do
      curl -sf http://127.0.0.1:9333/json/list > list.json && grep -q webSocketDebuggerUrl list.json && break
      sleep 1
    done
    kill $pid || true
    grep -q '"type": *"page"' list.json
    mkdir -p $out
    cp shot.png list.json file.txt $out/
  '';
}
