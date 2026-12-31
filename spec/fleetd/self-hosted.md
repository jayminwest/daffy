# fleetd/self-hosted

Status: Accepted 2026-12-30 (daffy-61eadb). Strictly host-agnostic contract;
no deployment-specific identifiers belong in this file.

## Purpose

Defines the host-agnostic self-hosted contract for `fleetd` and `agentd`
(listeners, machine identity, operator proxy auth, `VmDriver`, AWS EC2/SSM
driver requirements, ephemeral pass bootstrap, direct model proxy, git relay,
and release fetch) so a fleet runs outside exe.dev without weakening isolation.

Complements `plans/self-hosted/` (design types and invariants). Does not
modify `spec/core/log.md` or app-bus work (`pl-d577e7`).

## Data

### Listeners

A self-hosted fleet separates three traffic planes onto three listeners:

| listener | flag | default bind | routes | auth |
|---|---|---|---|---|
| operator | `--listen` | `127.0.0.1:8000` | dashboard, `/chat`, operator API | reverse-proxy identity + shared loopback secret + allowlist |
| public | `--public-listen` | `0.0.0.0:8001` | `POST /proc/<name>` only | per-procedure trigger auth (`fleetd/procedures.md`) |
| agent | `--agent-listen` | private network `:8081` | `/v1/*` and `POST /v1/enroll` only | per-machine Ed25519 signed requests (enrollment via one-time join token) |

Rules:

- `:8000` serves **no** `/v1/*` routes in self-hosted mode.
- `:8081` serves **no** dashboard or `/chat` routes and ignores all
  `X-Daffy-Proxy-Secret` and `X-Daffy-Operator-*` headers.
- `:8001` remains scoped to `POST /proc/<name>` only.
- In proxy-auth mode, `fleetd` refuses to start if `--listen` is not loopback
  (`127.0.0.1` or `[::1]`) or if `proxy-secret` is missing or empty.

### Agent/Pass auth on `:8081` (Ed25519)

Every authenticated request to `:8081` (every `/v1/*` route except
`POST /v1/enroll`) carries these headers:

| header | format | meaning |
|---|---|---|
| `X-Daffy-Machine` | ASCII name | `<agent-name>` for durable agents, `<fleet>-r<run_id>-pass<pass>` for ephemeral passes |
| `X-Daffy-Timestamp` | decimal Unix seconds | request creation time; default skew window `±300s` |
| `X-Daffy-Nonce` | 32 lowercase hex chars | 16 CSPRNG bytes; unique per `(machine, nonce)` within `2 × skew_window` |
| `X-Daffy-Body-SHA256` | 64 lowercase hex chars | SHA-256 of raw request body bytes (empty body: `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`) |
| `X-Daffy-Signature` | 128 lowercase hex chars | Ed25519 signature over the canonical string below |

`X-Daffy-Agent` continues to identify a child subagent path inside a durable
agent VM; it is **not** a replacement for `X-Daffy-Machine`. `fleetd` trusts
`X-Daffy-Agent` only as a child of the authenticated `X-Daffy-Machine`.

#### Canonical string to sign

UTF-8 bytes, `\n`-separated, **no trailing newline**:

```text
daffy-v1
<METHOD>
<PATH_AND_QUERY>
<X-Daffy-Machine>
<X-Daffy-Timestamp>
<X-Daffy-Nonce>
<X-Daffy-Body-SHA256>
```

- `<METHOD>`: uppercase HTTP method (`GET`, `POST`, `PUT`, `DELETE`, ...).
- `<PATH_AND_QUERY>`: exact raw path and query string beginning with `/`
  (no scheme, host, or port; e.g. `/v1/commands?wait=25`).
- Verification checks, in order (`plans/self-hosted` `proven`):
  1. Request arrived on `--agent-listen` (private fleet network).
  2. `X-Daffy-Machine` exists in `machines` with `standing = enrolled`.
  3. All required headers are present and well-formed.
  4. `|now - timestamp| <= skew_window` (default `300s`).
  5. `(machine, nonce)` has not been seen inside the active replay window.
  6. `SHA-256(body) == X-Daffy-Body-SHA256` (enforced before handler runs;
     oversized bodies return `413 Payload Too Large` before buffering).
  7. Ed25519 signature verifies against the machine's stored public key.

For `POST /v1/git/*` smart HTTP, the agent-side git relay computes
`X-Daffy-Body-SHA256` and signs the request within the configured body cap.

#### One-time enrollment (`POST /v1/enroll`)

`POST /v1/enroll` on `:8081` is the sole unauthenticated machine route.
Request (`Content-Type: application/json`):

```json
{
  "machine": "<fleet>-r42-pass1",
  "join_token": "<32-byte-base64url-token>",
  "public_key": "<64-char-lowercase-hex-ed25519-pubkey>"
}
```

Response (`200 OK`):

```json
{
  "machine": "<fleet>-r42-pass1",
  "kind": "pass",
  "enrolled_at": 1735600000
}
```

- `kind` is `"agent"` or `"pass"`.
- `fleetd` stores only `SHA-256(join_token)` and compares in constant time.
- Consumption is atomic: `consumed_at IS NULL AND expires_at > now` inside a
  transaction; setting `standing = enrolled`, `public_key`, and `consumed_at`.
- Default join-token TTL: `24h` for durable agents (operator-issued), `10m`
  for ephemeral passes (minted by `fleetd` immediately before launch).
- Private keys are generated on the VM as `0600` owned by `daffy` and never
  sent over the network or readable by the `agent` tool user.
- Errors: `401` (`invalid_token`, `expired_token`), `409`
  (`already_enrolled`), `400` (`invalid_key`, `invalid_request`).
- Revoking a machine sets `standing = revoked`, immediately rejecting both
  future `/v1/*` requests (`401 revoked`) and re-enrollment (`409`).

#### Machine registry schema (`fleet.db`)

```sql
CREATE TABLE IF NOT EXISTS machines (
    name           TEXT PRIMARY KEY,
    kind           TEXT NOT NULL CHECK (kind IN ('agent', 'pass')),
    standing       TEXT NOT NULL CHECK (standing IN ('invited', 'enrolled', 'revoked')),
    public_key     BLOB,
    join_hash      BLOB,
    join_expires   INTEGER,
    consumed_at    INTEGER,
    created_at     INTEGER NOT NULL,
    revoked_at     INTEGER
);

CREATE TABLE IF NOT EXISTS machine_nonces (
    machine        TEXT NOT NULL,
    nonce          BLOB NOT NULL,
    expires_at     INTEGER NOT NULL,
    PRIMARY KEY (machine, nonce)
);
```

### Operator auth on `:8000` (Reverse-proxy identity)

When configured with `--operator-auth proxy`, a TLS-terminating reverse proxy
in front of `127.0.0.1:8000` injects:

| header | required | meaning |
|---|---|---|
| `X-Daffy-Proxy-Secret` | yes | shared secret (>= 32 bytes), compared in constant time against `LoadCredential=proxy-secret` (with optional `proxy-secret.previous` for zero-downtime rotation) |
| `X-Daffy-Operator-Id` | yes | stable operator identifier mapped by the proxy (client-supplied values must be stripped by the proxy) |
| `X-Daffy-Operator-Email` | no | display email injected by the proxy (client-supplied values must be stripped by the proxy) |

Rules:

- Missing or mismatched `X-Daffy-Proxy-Secret` returns `401 Unauthorized`
  before any route or allowlist check (closes `daffy-8783e7`).
- `X-Daffy-Operator-Id` is matched against `--operators` plus
  `<data>/operators` (`<id>` for read-write, `<id> ro` for read-only).
  Unlisted identities return `403 Forbidden`.
- Existing `Origin` and `Sec-Fetch-Site` checks remain mandatory on all
  non-`GET`/`HEAD` requests.
- `X-Exedev-*` headers are not read in `proxy` mode.
- The exe.dev logout route (`/__exe.dev/logout`) is omitted in `proxy` mode
  (optional configurable `--logout-url`, empty by default).

### `VmDriver` trait

`fleetd` replaces direct `ExeApi` shell calls with a host-agnostic `VmDriver`
trait implemented by `Driver::ExeDev` (during migration) and `Driver::Aws`:

- Durable supervision:
  - `list_agents() -> Vec<AgentVm>` (name, state, provider instance id)
  - `unit_status(agent, unit) -> UnitState`
  - `unit_action(agent, unit, start | stop)`
  - `journal_tail(agent, unit, lines) -> String`
  - `files_command(agent, args) -> CommandOutput`
- Ephemeral procedure passes:
  - `launch_pass(spec, user_data) -> PassVm`
  - `list_passes() -> Vec<PassVm>`
  - `terminate_pass(machine_ref)`

No cloud-specific types (instance types, ARNs, subnet IDs) cross the trait
boundary; they live strictly inside the driver configuration.

### AWS driver contract (`Driver::Aws`)

#### Instance tags

Every EC2 instance managed by `Driver::Aws` carries:

| tag | value | applies to |
|---|---|---|
| `daffy:fleet` | `<fleet-name>` | agent, pass |
| `daffy:role` | `agent` or `pass` | agent, pass |
| `daffy:agent` | `<agent-name>` | agent |
| `daffy:run` | `<run-id>` | pass |
| `daffy:pass` | `<pass-number>` | pass |
| `Name` | `<fleet-name>-<agent-name>` or `<fleet-name>-r<run-id>-pass<pass-number>` | agent, pass |

Default pass instance size: `t4g.small` (configurable via driver size map).

#### IAM actions required on launcher roles

Two least-privilege roles are assumed by `fleetd` (one for durable agents,
one for ephemeral passes):

1. **Durable-agent supervision role** (zero SSH ports, no terminate/launch):
   - `ec2:DescribeInstances` (filtered to `daffy:fleet = <fleet>`, `daffy:role = agent`)
   - `ssm:SendCommand` scoped to document `arn:aws:ssm:<region>::document/AWS-RunShellScript`
     and instances conditioned on `ssm:resourceTag/daffy:fleet = <fleet>` and
     `ssm:resourceTag/daffy:role = agent`
   - `ssm:GetCommandInvocation`
   - `ssm:ListCommandInvocations`
   - *Durable-agent instance profile*: `AmazonSSMManagedInstanceCore` only (no
     access to S3, KMS, EC2, IAM, or secrets).
2. **Ephemeral-pass launcher role**:
   - `ec2:RunInstances` scoped to the pass AMI, subnet, security group, and
     instances conditioned on `aws:RequestTag/daffy:fleet = <fleet>` and
     `aws:RequestTag/daffy:role = pass`
   - `ec2:CreateTags` conditioned on `ec2:CreateAction = RunInstances`
   - `ec2:DescribeInstances`, `ec2:DescribeInstanceStatus`
   - `ec2:TerminateInstances` conditioned on
     `ec2:ResourceTag/daffy:fleet = <fleet>` and
     `ec2:ResourceTag/daffy:role = pass`
   - *Pass instance profile*: **none** (zero AWS credentials on pass VMs).

### Ephemeral pass `user_data` schema (v1)

Delivered as plain UTF-8 JSON (base64-encoded by EC2 `RunInstances`, max
16 KB). Contains **no** model, GitHub, or cloud secrets — only the single-use
`join_token`:

```json
{
  "schema": 1,
  "fleet": "<fleet-name>",
  "machine": "<fleet>-r42-pass1",
  "role": "pass",
  "run_id": 42,
  "pass": 1,
  "fleetd_url": "http://<fleet-private-host>:8081",
  "join_token": "<32-byte-base64url-token>",
  "join_expires_at": 1735600600,
  "release_tag": "build-<sha12>"
}
```

Boot sequence on the pass VM:

1. Read `user_data` during early boot. **Important IMDS constraint:** EC2
   `HttpEndpoint = disabled` blocks `user_data` retrieval over
   `169.254.169.254` as well as credentials. Choose one of:
   - *(a)* Enable IMDSv2 only (`HttpEndpoint = enabled`,
     `HttpTokens = required`, `HttpPutResponseHopLimit = 1`) with **zero IAM
     instance profile** and firewall uid `agent` off `169.254.169.254`; or
   - *(b)* Deliver `user_data` via a non-IMDS mechanism supported by the
     baked AMI.
2. Generate an Ed25519 keypair at `/var/lib/daffy/machine.key` (`0600`,
   owned by `daffy`).
3. Call `POST <fleetd_url>/v1/enroll` with `machine`, `join_token`, and hex
   `public_key`; clear the `join_token` from memory/tmp immediately on `200`.
4. Run `agentd` in pass mode, signing every `/v1/*` call to `:8081`.
5. On completion or timeout, `fleetd` revokes the machine key and calls
   `ec2:TerminateInstances`.

### Supporting cutover changes

1. **Direct model proxy**: `fleetd` loads the provider key via
   `LoadCredential=model-key:/etc/daffy/model-key` and injects
   `Authorization: Bearer <key>` only when forwarding to the configured
   provider origin. Logs and errors never include the key.
2. **Git relay (`daffy-1884e6`)**: agent-side `--upstream` and
   `daffy.git.upstream` accept a path component (e.g.
   `http://<fleet-private-host>:8081/v1/git`). Error hints on 403/404 point
   to `daffy git grant`. Add optional `daffy.git.email`.
3. **Release fetch (`daffy-deploy`)**: download release assets directly over
   HTTPS from public GitHub Releases (overridable base URL), verified against
   the pinned `buildKey` signature. No GitHub token required for public repos.
4. **Alerts / notify**: web-chat alerts only on self-hosted fleets initially;
   `notify` integration is optional and omitted when unconfigured.
5. **Gateway backends**: decouple backend host validation from
   `*.int.exe.xyz` so `auth = github-app` and `auth = header` work without
   exe.dev integration domains.
6. **Non-container NixOS boot profile**: provide a host-agnostic VM boot
   module alongside `nix/exe-dev.nix` with firewall enabled, DHCP/VPC DNS,
   and `systemd-timesyncd` (or `chrony`) enabled to fix clock skew
   (`daffy-4f47ad`).

### Cutover order

1. Deploy `fleetd` on the self-hosted fleet VM behind TLS proxy on `:8000`
   and private listener `:8081`. Configure `model-key`, `proxy-secret`,
   `github-app.pem`, `registry-auth`, operator allowlist, and git grants.
2. Canary **`daffy-researcher`** first; verify model proxy, replication,
   web-chat DM, `/v1/git` push/pull, files browser, SSM `stop`/`start`/journal,
   and one ephemeral pass run.
3. Migrate remaining active agents in order: `daffy-kencoach`,
   `flick-steward`, `daffy-humand`, **`daffy-pm` last**.
4. Migrate `fleet.db` + replicas, verify WORM backup & restore drill, then
   remove exe.dev code paths and retire legacy VMs.

## Functions

- `sign_request(key, method, path_and_query, machine, timestamp, nonce, body) -> SignatureHeaders`
- `verify_request(store, headers, method, path_and_query, body, now) -> Result<Caller, NotProven>`
- `enroll_machine(store, req, now) -> Result<Enrolled, EnrollError>`
- `revoke_machine(store, name, now)`
- `verify_proxy_operator(headers, secrets, allowlist) -> Result<Operator, AuthError>`
- `VmDriver` trait (`Driver::ExeDev`, `Driver::Aws`)

## Invariants

1. No `/v1/*` route is reachable without a valid Ed25519 signature from an
   `enrolled` machine (except `POST /v1/enroll`, which requires a valid
   single-use unexpired `join_token`).
2. No operator route on `:8000` is reachable without matching
   `X-Daffy-Proxy-Secret` **and** an allowlisted `X-Daffy-Operator-Id`.
3. Every `(machine, nonce)` is accepted at most once inside `2 × skew_window`.
4. `X-Daffy-Body-SHA256` matches the exact bytes passed to the handler.
5. Ephemeral pass VMs hold zero AWS IAM permissions and zero long-lived
   provider, GitHub, or fleet secrets.
6. `Driver::Aws` never terminates an instance lacking both
   `daffy:fleet = <fleet>` and `daffy:role = pass`.
7. Durable agent VMs expose zero inbound SSH ports; supervision uses SSM Run
   Command restricted to `AWS-RunShellScript` and fleet/role tags.
8. `model-key` and `proxy-secret` never appear in logs, errors, or dashboard
   responses.

## Failures

- Clock skew > `skew_window` on `:8081`: `401 stale` with server Unix time in
  error hint (enables NTP diagnosis).
- Replayed nonce: `401 replayed`.
- Revoked machine: `401 revoked`; re-enrollment returns `409`.
- Missing/wrong `X-Daffy-Proxy-Secret`: `401 unauthorized`.
- Proxy auth configured with non-loopback `--listen`: `fleetd` exits non-zero
  at startup with the offending address.
- Oversized request body before SHA-256 verification: `413 Payload Too Large`.
- SSM invocation failure or timeout: maps to driver outage/error alert with
  command id and instance id (no raw secret leakage).

## Tests

- Given a valid enrolled machine and canonical signature, when calling
  `/v1/replica/state` on `:8081`, then `200 OK`.
- Given any single tampered byte in method, path, query, timestamp, nonce,
  machine, or body, then `401 bad_signature`.
- Given a reused `(machine, nonce)` inside `±300s`, then `401 replayed`.
- Given a timestamp outside `±300s`, then `401 stale`.
- Given a valid one-time `join_token`, when calling `POST /v1/enroll` twice,
  then first returns `200` and second returns `409 already_enrolled`.
- Given an expired `join_token`, then `401 expired_token`.
- Given a revoked machine signing with its old valid key, then `401 revoked`.
- Given a request on `:8000` with `X-Daffy-Operator-Id` but no or wrong
  `X-Daffy-Proxy-Secret`, then `401 unauthorized`.
- Given a request on `:8081` carrying `X-Daffy-Proxy-Secret` and
  `X-Daffy-Operator-Id` for a dashboard path, then `404`.
- Given `--operator-auth proxy` with `--listen 0.0.0.0:8000`, then startup
  fails loudly.
- Given a `pass` EC2 instance lacking `daffy:role = pass`, then `Driver::Aws`
  refuses termination.
- Given `daffy.git.upstream` with a path (`/v1/git`), then the git relay
  accepts it and signs requests to `:8081`.

## Host configuration

Configured via `fleetd` CLI flags, NixOS module options, and systemd
`LoadCredential`:

- `--agent-listen <addr>:8081`
- `--operator-auth exe-dev|proxy`
- `--machine-skew-seconds` (default `300`)
- `--logout-url` (default empty in `proxy` mode)
- `LoadCredential=proxy-secret:/etc/daffy/proxy-secret`
- `LoadCredential=proxy-secret.previous:/etc/daffy/proxy-secret.previous`
- `LoadCredential=model-key:/etc/daffy/model-key`
- `--vm-driver exe-dev|aws` (region, role ARNs, pass AMI/subnet/SG, size map)

## Config

No per-agent definition fields are added.

## Not in scope

- Multi-`fleetd` active-active HA (`FLEETDS = 1`).
- Own-nodes QEMU driver (`Driver::OwnNodes`).
- Built-in passkey/WebAuthn login inside `fleetd` (reverse-proxy identity
  covers operator login for this cutover).
- App-bus / `app_event` v1 (`pl-d577e7`).
