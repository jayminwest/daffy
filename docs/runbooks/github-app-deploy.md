# Runbook: the GitHub App key and the fleetd deploy

For seed `daffy-1614f9` (`spec/fleetd/github-app.md`, PROPOSED). This
puts the App's key (`daffy-fleet[bot]`, App ID 6003610) on the fleet
VM, deploys the fleetd that loads it, and runs the live checks Q-A and
Q-D with `fleetd github-app check`.

What this deploy changes on the fleet VM: `fleetd.service` gets
`LoadCredential=github-app.pem:/etc/daffy/github-app.pem` and the
`--github-*` flags (the flake sets `daffy.fleet.githubApp.appId =
6003610`), and tmpfiles makes `/etc/daffy` (root, 0755). Nothing uses a
token yet: git and the gateway keep their exe.dev integrations.

**A missing key does not stop fleetd** (spec, Failures). With `appId` set and
`/etc/daffy/github-app.pem` missing, `SetCredential` gives fleetd an empty
credential: fleetd starts and raises `github_app_no_key`. Install the key
(step 2) before the deploy (step 3) so the App works at once.

## How a deploy works (from the repo)

- CI publishes the prerelease `build-<sha12>` for each push to `main`
  once the VM tests and `check-all` pass (`.github/workflows/ci.yml`,
  `spec/agentd/vm.md`, "Deploy"). A pull request publishes nothing: the
  build exists only after the merge.
- On the VM, as root: `daffy-deploy <sha12>` (`nix/scripts/daffy-deploy.sh`)
  downloads the fleet role's two files of `build-<sha12>` through the
  `daffy-builds` integration, `nix copy`s the signed closure (no
  evaluation, no build: the VM has no substituter and builds nothing),
  sets the system profile and runs `switch-to-configuration switch`. It
  prints `generation: <old> -> <new>` and `fleetd <semver> (<sha12>)`.
- The build holds everything merged to `main` up to `<sha12>`, not only
  this change.

## Shell on the fleet VM

The login shell of `exedev@my-fleet.exe.xyz` is BusyBox with no NixOS
`PATH`, so every command below starts with:

```sh
PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH
```

There is no openssl and no python on the VM. Below, `ssh fleet '...'`
stands for:

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; ...'
```

## 1. Before: note the running generation

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; readlink /nix/var/nix/profiles/system; fleetd --version; systemctl is-active fleetd'
```

Keep the output: `system-<N>-link` is the generation to roll back to,
and the `(<sha12>)` of `fleetd --version` is the build to redeploy.

## 2. Install the key (root, 0600)

The key was installed on 2026-12-01 (07:36). Run only the check below; if
it already shows `root:root 600` and the BEGIN line, skip the install command.

From the machine that holds the App's private key (`<key.pem>`, the
file GitHub gave, `BEGIN RSA PRIVATE KEY`), a `daffy` with `daffy github
key install` does it all: it checks the PEM, streams the key over ssh's
stdin (no temp file on the VM), writes the file `root:root` `0600`,
restarts fleetd and prints `daffy github status`:

```sh
daffy github key install <key.pem> --host exedev@my-fleet.exe.xyz
```

With an older CLI, the same by hand; the key goes over ssh's stdin, so no
copy of it is left in a shell history or on disk but the one root file:

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; sudo install -d -o root -g root -m 0755 /etc/daffy && sudo sh -c "umask 077; cat > /etc/daffy/github-app.pem" && sudo chown root:root /etc/daffy/github-app.pem && sudo chmod 0600 /etc/daffy/github-app.pem' < <key.pem>
```

Check (prints no key byte):

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; sudo stat -c "%U:%G %a %s bytes" /etc/daffy/github-app.pem; sudo head -c 31 /etc/daffy/github-app.pem; echo'
```

Want: `root:root 600 <about 1675> bytes` and `-----BEGIN RSA PRIVATE KEY-----`.

## 3. Deploy

`<sha12>`: the first 12 hex digits of the `main` commit that holds this
change (`git rev-parse --short=12 origin/main` after the merge), once
its CI run on `main` passed and `build-<sha12>` is listed in the repo's
releases.

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; sudo /run/current-system/sw/bin/daffy-deploy <sha12>'
```

Want: `generation: /nix/var/nix/profiles/system-<N>-link -> ...-<N+1>-link`
and `fleetd <semver> (<sha12>)`. The switch restarts fleetd; agents
retry the model proxy for the few seconds it is down.

## 4. Verify

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; systemctl status fleetd --no-pager | head -n 5; systemctl show fleetd -p LoadCredential; daffy fleet alerts --open'
```

Want: `active (running)`; `LoadCredential=github-app.pem:/etc/daffy/github-app.pem`;
no open `github_app_no_key` alert (that alert means fleetd started but
could not read or parse the key: its text says why).

Then the live check, as root (it reads `/etc/daffy/github-app.pem`; give
`--key <path>` for another file):

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; sudo fleetd github-app check --repo jayminwest/daffy'
```

It prints only statuses, seconds and counts, pushes nothing, and
revokes every token it minted. Each line and what it answers:

| line | want | answers |
|---|---|---|
| `key: loaded` | | the key parses (PKCS#1 or PKCS#8) |
| `installation: <id>` | a number | the App is installed on `jayminwest` |
| `mint 1: http 201, prefix ghs_: yes, expires in <s> s` | about 3600 | a mint works; a 401 means a wrong key or App id, or the VM's clock |
| `Q-A mcp initialize: http <code>` | 200 | Q-A: `api.githubcopilot.com/mcp/` takes a `ghs_` token (401/403: it does not) |
| `Q-D1 mints 2-5: http <code>, ...` | four 201 | Q-D: back-to-back mints are not limited at 5 |
| `Q-D1 rate_limit: http 200, x-ratelimit-limit <n>, x-ratelimit-remaining <n>` | | the installation token's API limit |
| `Q-D2 info/refs: http 200, <n> bytes` | | the token reads the repo by git |
| `Q-D2 fetch: http 200, <n> bytes, then revoke: http 204` | | a clone-sized fetch started, then its token was revoked |
| `Q-D2 in-flight fetch completed: yes/no (<n> bytes after the revoke)` | | Q-D: whether GitHub checks a token only at a request's start |
| `Q-D2 revoked token: git info/refs http <code>, api http <code>` | 401, 401 | a revoke holds for the next request |
| `revoke of mints 2-5: http 204, ...` | four 204 | no token outlives the check |

Exit 0: every step ran (the codes are the answers). Exit 1 with
`fleetd github-app check: ...`: a step the rest needs failed (no key,
no installation, no first token); the text names it, with no secret.

## 5. Rollback

To the generation noted in step 1, with no download and no build:

```sh
ssh exedev@my-fleet.exe.xyz 'PATH=/run/wrappers/bin:/run/current-system/sw/bin:$PATH; sudo nix-env -p /nix/var/nix/profiles/system --rollback && sudo /nix/var/nix/profiles/system/bin/switch-to-configuration switch; readlink /nix/var/nix/profiles/system; fleetd --version'
```

`--rollback` steps back one generation: run it once, right after the
deploy. To go to a named generation instead, use
`sudo nix-env -p /nix/var/nix/profiles/system --switch-generation <N>`
then the same `switch-to-configuration switch`. Or redeploy the build
noted in step 1: `sudo /run/current-system/sw/bin/daffy-deploy <old sha12>`
(it must still be a kept `build-*` release).

The key can stay: the old generation has no `LoadCredential` and never
reads it. To remove it too: `sudo shred -u /etc/daffy/github-app.pem`.
To retire the key itself, delete it in the App's settings on GitHub.

## Unknowns

- That `SetCredential` serves as the fallback when `LoadCredential` cannot
  read its source is systemd.exec(5)'s documented behavior, not checked
  live on this VM; the NixOS VM test (with the git-proxy seed) should cover it.
- `fleetd github-app check` has run only against the fake GitHub of its
  unit tests; GitHub's real answers (the mint's headers, the MCP
  server's answer to `initialize`, the pack's timing) are what it is
  for.
