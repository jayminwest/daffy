# The daffy NixOS module (spec/agentd/vm.md; roles agent, fleet and proc): users, paths, units, the
# nftables rule, polkit, the git relay (agentd/git.md), and the daffy-deploy / daffy-provision /
# daffy-restore scripts of a role. The units of children (M7) are children.nix. The exe.dev boot settings are nix/exe-dev.nix, not here, so the NixOS
# VM tests use this module as is.
{ config, lib, pkgs, utils, ... }:
let
  cfg = config.daffy;
  fleet = cfg.fleet;
  inherit (lib) mkOption types mkIf mkMerge;
  data = "/var/lib/daffy";
  fleetData = "/var/lib/fleetd";
  uids = { daffy = 900; agent = 901; fleetd = 902; };
  # The public trigger listener's address (--public-listen :8001): its own,
  # or fleet.listenAddress when null.
  publicListen = if fleet.publicListenAddress != null then fleet.publicListenAddress else fleet.listenAddress;
  # The uids allowed to reach the cloud metadata addresses: on a self-hosted
  # pass VM (role proc with machineKeyFile) only root, for the pass bootstrap's
  # IMDSv2 user_data read; on exe.dev (agent and proc without machineKeyFile)
  # root and daffy (the integration proxy and git relay).
  imdsUids = if cfg.role == "proc" && cfg.machineKeyFile != null then "0" else "{ 0, ${toString uids.daffy} }";
  # agentd's own settings, which daffy-child@ has too (children.nix): a
  # subagent is a full agentd (agentd/vm.md, "Units").
  agentdUnit = import ../agentd-unit.nix { inherit pkgs cfg; };
  inherit (agentdUnit) bounding groups toolPath;
  # agentd's TOOL_EXEC and JOB_OUTPUT (crates/agentd/src/lib.rs).
  toolExec = "/run/wrappers/bin/daffy-tool-exec";
  jobOutput = "/var/lib/daffy-bg";
  # The binary whose version daffy-deploy prints.
  roleBinary = if cfg.role == "fleet" then "fleetd" else "agentd";
  # parse_duration's form (core::units): "90s", "10m", "1h30m".
  duration = types.strMatching "([0-9]+(ms|s|m|h|d))+";
  # A duration whose every part is over 0, such as a keep-alive.
  positiveDuration = types.strMatching "([0-9]*[1-9][0-9]*(ms|s|m|h|d))+";
  url = types.strMatching "https?://[^[:space:]]+";
  # The relay's upstream: http or https, a host, an optional port and an
  # optional path prefix (such as https://host/v1/git), no query, fragment
  # or userinfo (agentd/git.md; spec/fleetd/github-app.md, "Path").
  gitUpstream = types.strMatching "https?://[A-Za-z0-9.-]+(:[0-9]+)?(/[A-Za-z0-9._~/-]*)?";
  percent = types.strMatching "(100|[1-9]?[0-9])%";
  # Size::parse's form (core::units): one integer and KB, MB or GB.
  size = types.strMatching "[0-9]+(KB|MB|GB)";
  # A host of gateway.backend_hosts (core backends::allowed): `*.<suffix>`
  # for any host under it, else the host itself.
  hostPattern = types.strMatching "(\\*\\.)?[A-Za-z0-9.-]+";
  # exe.dev new's --memory and --disk: a count over 0, in GB.
  gigabytes = types.strMatching "[0-9]*[1-9][0-9]*(G|GB)?";
  # fleetd --proc-sizes's form of one size (core procedure::vms::VmSize).
  procSize = name: s: lib.concatStringsSep ":" ([ name ]
    ++ lib.optional (s.cpu != null) "cpu=${toString s.cpu}"
    ++ lib.optional (s.memory != null) "memory=${s.memory}"
    ++ lib.optional (s.disk != null) "disk=${s.disk}");
  fleetOption = type: default: description: mkOption { inherit type default description; };

  script = name: file: env: pkgs.writeShellApplication {
    inherit name;
    runtimeInputs = with pkgs; [ coreutils curl jq gnutar zstd nix systemd gnugrep ];
    text = lib.concatStrings (lib.mapAttrsToList (k: v: "${k}=${lib.escapeShellArg v}\n") env)
      + builtins.readFile file;
  };
  # Whole seconds of a `duration`, rounded up.
  seconds = d:
    let
      ms = { ms = 1; s = 1000; m = 60000; h = 3600000; d = 86400000; };
      parts = builtins.filter builtins.isList (builtins.split "([0-9]+)(ms|s|m|h|d)" d);
      total = lib.foldl' (n: p: n + lib.toIntBase10 (lib.head p) * ms.${lib.last p}) 0 parts;
    in
    (total + 999) / 1000;
  deploy = script "daffy-deploy" ../scripts/daffy-deploy.sh {
    role = cfg.role;
    repo = cfg.buildsRepo;
    bin = roleBinary;
    subsession_wait = toString (seconds cfg.deploy.subsessionWait);
    releases_api = cfg.deploy.releasesApi;
  };
  provision = script "daffy-provision" ../scripts/daffy-provision.sh {
    data = data;
    agentd = "${cfg.package}/bin/agentd";
    tool_user = cfg.toolUser;
    fleetd_url = cfg.fleetdUrl;
    groups = groups;
    bounding = bounding;
    # Empty: no git relay, so no commit author to write.
    git_email_domain = if cfg.git.enable then cfg.git.emailDomain else "";
    # Empty: <agent>@<git_email_domain>, as before.
    git_email = if cfg.git.enable && cfg.git.email != null then cfg.git.email else "";
    machine_key_file = if cfg.machineKeyFile != null then cfg.machineKeyFile else "";
  };
  restore = script "daffy-restore" ../scripts/daffy-restore.sh {
    data = data;
    agentd = "${cfg.package}/bin/agentd";
    fleetd_url = cfg.fleetdUrl;
    machine_key_file = if cfg.machineKeyFile != null then cfg.machineKeyFile else "";
  };
  # The pass VM's bootstrap (fleetd/self-hosted.md, "Ephemeral pass user_data
  # schema (v1)"): as root, fetch the IMDSv2 token and user_data, enroll with
  # `agentd pass-bootstrap`, and leave the key (0600) owned by daffy, which
  # daffy-proc runs as. The token and user_data are never printed.
  passBootstrap = pkgs.writeShellApplication {
    name = "daffy-pass-bootstrap";
    runtimeInputs = [ pkgs.coreutils pkgs.curl ];
    text = ''
      tmp="$(mktemp /run/daffy-pass-user-data.XXXXXX)"
      trap 'rm -f "$tmp"' EXIT
      token="$(curl --fail --silent --show-error --max-time 5 --retry 3 \
        --request PUT \
        --header 'X-aws-ec2-metadata-token-ttl-seconds: 21600' \
        http://169.254.169.254/latest/api/token)"
      curl --fail --silent --show-error --max-time 5 --retry 3 \
        --header "X-aws-ec2-metadata-token: $token" \
        --output "$tmp" \
        http://169.254.169.254/latest/user-data
      chmod 0600 "$tmp"
      unset token
      ${cfg.package}/bin/agentd pass-bootstrap \
        --user-data "$tmp" \
        --key-path ${lib.escapeShellArg cfg.machineKeyFile}
      chown daffy:daffy ${lib.escapeShellArg cfg.machineKeyFile}
      chmod 0600 ${lib.escapeShellArg cfg.machineKeyFile}
    '';
  };
in
{
  imports = [ ./children.nix ];

  options.daffy = {
    role = mkOption {
      type = types.enum [ "agent" "fleet" "proc" ];
      description = "The one role this VM runs: agentd, fleetd, or a procedure run's agentd proc (fleetd/procedures.md).";
    };
    fleetVm = mkOption {
      type = types.strMatching "[a-z0-9-]+";
      description = "The name of the fleet VM.";
    };
    operatorUser = mkOption {
      type = types.str;
      default = "exedev";
      description = "The operator's login (exe.dev logs in as it): wheel, daffy-op, uid 1000.";
    };
    toolUser = mkOption {
      type = types.str;
      default = "agent";
      description = "The uid that runs tools (agentd --tool-user).";
    };
    buildKey = mkOption {
      type = types.str;
      description = "Public key that signs build closures. The only key this VM's Nix trusts.";
    };
    buildsRepo = mkOption {
      type = types.strMatching "[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+";
      description = "<owner>/<repo> that holds the build-* releases.";
    };
    fleetdUrl = mkOption {
      type = url;
      default = "https://fleetd.int.exe.xyz";
      description = ''
        fleetd's agent API as an agent VM reaches it: the `fleetd` peer integration,
        with no `/v1` (agentd --fleetd, daffy-provision, daffy-restore).
      '';
    };
    # fleetd/self-hosted.md, "Agent/Pass auth on :8081": agentd's machine key.
    # The default null keeps exe.dev's X-Exedev-* auth untouched.
    machineKeyFile = mkOption {
      type = types.nullOr (types.strMatching "/[^[:space:]]+");
      default = null;
      description = "The agent's Ed25519 machine key (0600, owned by daffy), which agentd, daffy-child@, daffy-sub-start@ (and its subsessions), daffy-proc (and its proc-call runs), agentd git-relay, daffy-provision and daffy-restore sign /v1/* requests to the private :8081 listener with (--machine-key; the scripts through agentd signed-get). A self-hosted fleet puts it at /var/lib/daffy/machine.key, in the daffy:daffy-op 0710 data directory, which daffy enroll or the pass bootstrap writes. Never in the store. null: no machine key (exe.dev; the scripts use unsigned curl).";
    };
    # fleetd/supervision.md, "NixOS options": the fleetd flags of the fleet role.
    fleet = {
      vmPoll = fleetOption duration "60s" "supervision.vm_poll (fleetd --vm-poll).";
      silentAfter = fleetOption duration "90s"
        "supervision.silent_after (fleetd --silent-after): 3 x replication.heartbeat.";
      alertQuiet = fleetOption duration "10m" "supervision.alert_quiet (fleetd --alert-quiet).";
      providerDownAfter = fleetOption duration "2m"
        "supervision.provider_down_after: an upstream outage this old raises `provider_down` (fleetd --provider-down-after).";
      replicaWait = fleetOption duration "5s" "proxy.replica_wait (fleetd --replica-wait).";
      upstream = fleetOption url "https://llm.int.exe.xyz/openrouter/v1/messages"
        "The model upstream: the `llm` integration's Anthropic-shape endpoint (fleetd --upstream).";
      modelKeyFile = fleetOption (types.nullOr (types.strMatching "/[^[:space:]]+")) null
        "The file with the model provider's API key, root's, 0600: the LoadCredential source of model-key, which fleetd reads as $CREDENTIALS_DIRECTORY/model-key and injects as a bearer token upstream. SetCredential=model-key:\\n gives a blank when the file is missing, as github-app.pem. Never in the store. null: no key file.";
      publicUrl = mkOption {
        type = url;
        default = "https://${cfg.fleetVm}.exe.xyz";
        defaultText = lib.literalExpression ''"https://''${config.daffy.fleetVm}.exe.xyz"'';
        description = "The public port for POST /proc/<name> (fleetd --public-url).";
      };
      exeApiUrl = fleetOption url "https://daffy-exe-api.int.exe.xyz"
        "The `daffy-exe-api` integration (fleetd --exe-api-url).";
      notifyUrl = fleetOption (types.nullOr url) "https://notify.int.exe.xyz/"
        "The `notify` integration: alerts to the operator's devices (fleetd --notify-url); null: none (an empty --notify-url).";
      diskAlert = fleetOption percent "10%"
        "Free space of fleetd's data filesystem under which it raises disk_low (fleetd --disk-alert).";
      # fleetd/auth.md and fleetd/dashboard.md, "NixOS options".
      operators = fleetOption (types.listOf (types.strMatching "[^,[:space:]]+([[:space:]]+ro)?")) [ ]
        "exe.dev user ids that may use the dashboard, with those of ${fleetData}/operators; \"<id>\" is a full operator, \"<id> ro\" a read-only one; both empty: nobody (fleetd --operators). The file keeps real ids out of git.";
      dashboardUrl = mkOption {
        type = url;
        default = "https://${cfg.fleetVm}.exe.xyz:8000";
        defaultText = lib.literalExpression ''"https://''${config.daffy.fleetVm}.exe.xyz:8000"'';
        description = "Port 8000 as the operator's browser reaches it: the only origin a dashboard write may come from (fleetd --dashboard-url).";
      };
      dashboardPageEvents = fleetOption types.ints.positive 200
        "dashboard.page_events: log lines per page (fleetd --dashboard-page-events).";
      dashboardPing = fleetOption positiveDuration "15s"
        "dashboard.ping: the live updates' keep-alive, over 0 (fleetd --dashboard-ping).";
      dashboardFileMax = fleetOption size "256KB"
        "dashboard.file_max: bytes of one file the files page shows (fleetd --dashboard-file-max).";
      dashboardDirMax = fleetOption types.ints.positive 1000
        "dashboard.dir_max: entries of one directory the files page lists (fleetd --dashboard-dir-max).";
      dashboardMaxText = fleetOption size "64KB"
        "The longest message from the dashboard's send box (fleetd --dashboard-max-text).";
      # fleetd/dashboard-design.md, "Settings".
      dashboardClampLines = fleetOption (types.addCheck types.ints.positive (n: n >= 3)) 12
        "dashboard.clamp_lines: lines of a long text before show all, 3 or more; a table cell shows a third (fleetd --dashboard-clamp-lines).";
      dashboardPageRows = fleetOption types.ints.positive 50
        "dashboard.page_rows: rows a page of a table of messages or versions; a smaller dashboardPageEvents caps it (fleetd --dashboard-page-rows).";
      dashboardJsonCollapse = fleetOption size "1KB"
        "dashboard.json_collapse: a JSON value larger than this is closed (fleetd --dashboard-json-collapse).";
      # fleetd/auth.md, "Loopback listener" and "Edge secret" (daffy-435929).
      listenAddress = fleetOption (types.enum [ "0.0.0.0" "127.0.0.1" ]) "0.0.0.0"
        "The address of fleetd --listen (:8000), the operator and dashboard listener. At 127.0.0.1 the firewall opens no port for it: exe.dev's edge reaches fleetd over loopback (exe-init), and proxy mode requires 127.0.0.1 behind the TLS reverse proxy. The public trigger listener (--public-listen :8001) takes publicListenAddress.";
      # fleetd/self-hosted.md, "Listeners": in proxy mode :8000 stays loopback
      # behind the TLS proxy while the public trigger port :8001 can have its
      # own address, so only :8001 is exposed (never the proxy-auth :8000).
      publicListenAddress = fleetOption (types.nullOr types.str) null
        "The address of fleetd --public-listen (:8001), the public POST /proc/<name> trigger listener; null: listenAddress. In proxy mode (listenAddress 127.0.0.1) set it to 0.0.0.0 so only the public trigger port is exposed, never the operator port. The firewall opens 8000 only when listenAddress is not 127.0.0.1, and 8001 only when this address (or listenAddress when null) is not 127.0.0.1.";
      edgeSecret.enforce = fleetOption types.bool false
        "Refuse (401) a request with X-Exedev-Source-Vm and no right edge secret (fleetd --edge-secret-enforce); false logs edge_secret_refused and answers. fleetd.service always loads /etc/daffy/edge-secret and edge-secret.previous with LoadCredential; tmpfiles makes both, empty (no secret).";
      # fleetd/self-hosted.md, "Host configuration" and "Listeners": the
      # self-hosted listener, operator auth and machine skew. The defaults
      # keep exe.dev's behavior: no agent listener, X-Exedev-* operator auth,
      # fleetd's own 300s skew window. In proxy mode :8000 stays loopback
      # behind a TLS-terminating reverse proxy (listenAddress 127.0.0.1);
      # agentListen (:8081) is the private fleet network only (agents, passes
      # and /v1/git), never a public route and never the proxy's upstream.
      agentListen = fleetOption (types.nullOr types.str) null
        "The private agent listener (fleetd --agent-listen <addr>, such as 0.0.0.0:8081): serves /v1/* and POST /v1/enroll only, behind Ed25519 machine auth. It is VPC-private, never a public route and never behind the TLS proxy of :8000. null: no agent listener (exe.dev).";
      operatorAuth = fleetOption (types.enum [ "exe-dev" "proxy" ]) "exe-dev"
        "How :8000 identifies an operator (fleetd --operator-auth): `exe-dev` reads X-Exedev-Userid; `proxy` reads X-Daffy-Proxy-Secret and X-Daffy-Operator-Id from a TLS reverse proxy in front of loopback :8000, and needs a loopback listenAddress and a proxySecretFile.";
      logoutUrl = fleetOption (types.nullOr types.str) null
        "The sign-out URL in `proxy` mode (fleetd --logout-url); an empty string omits the sign-out form. null: the flag is not passed. The exe.dev logout route is not served in `proxy` mode.";
      machineSkewSeconds = fleetOption (types.nullOr types.ints.positive) null
        "The Ed25519 timestamp skew window on agentListen, in seconds (fleetd --machine-skew-seconds); fleetd's default is 300. null: fleetd's default.";
      proxySecretFile = fleetOption (types.nullOr (types.strMatching "/[^[:space:]]+")) null
        "The file with the shared proxy secret (at least 32 bytes), root's, 0600: the LoadCredential source of proxy-secret, which fleetd reads as $CREDENTIALS_DIRECTORY/proxy-secret. Never in the store. Required when operatorAuth = \"proxy\"; null: no credential.";
      proxySecretPreviousFile = fleetOption (types.nullOr (types.strMatching "/[^[:space:]]+")) null
        "The file with the previous proxy secret during a rotation, root's, 0600: the LoadCredential source of proxy-secret.previous, which fleetd reads as $CREDENTIALS_DIRECTORY/proxy-secret.previous. Never in the store. null: none.";
      # fleetd/self-hosted.md, "VmDriver trait" and "AWS driver contract".
      vmDriver = fleetOption (types.enum [ "exe-dev" "aws" ]) "exe-dev"
        "The VmDriver fleetd supervises VMs with (fleetd --vm-driver): `exe-dev` (the default; the flag is omitted) or `aws` (EC2/SSM; the aws.* flags are passed).";
      aws = {
        region = fleetOption (types.nullOr (types.strMatching "[a-z0-9-]+")) null
          "AWS region of the fleet's EC2/SSM resources (fleetd --aws-region); required when vmDriver = \"aws\".";
        fleetTag = fleetOption (types.nullOr (types.strMatching "[a-z0-9-]+")) null
          "The value of the `daffy:fleet` EC2 tag (fleetd --aws-fleet-tag); required when vmDriver = \"aws\".";
        agentRoleArn = fleetOption (types.nullOr (types.strMatching "arn:[^[:space:]]+")) null
          "The IAM role ARN fleetd assumes for durable-agent supervision (DescribeInstances, SSM SendCommand; fleetd --aws-agent-role-arn); required when vmDriver = \"aws\" unless agentPoolUrl is set.";
        agentPoolUrl = fleetOption (types.nullOr url) null
          "Optional HTTP base URL of an agent pool daemon for durable-agent supervision (fleetd --aws-agent-pool-url). When set, agentRoleArn becomes optional; if both are set, fleetd queries the pool first and falls back to EC2/SSM on AgentNotFound. Ephemeral passes remain on EC2. null: EC2/SSM only.";
        agentPoolTokenFile = fleetOption (types.nullOr (types.strMatching "/[^[:space:]]+")) null
          "The file with the agent pool bearer token, root's, 0600: the LoadCredential source of pool-token, which fleetd reads as $CREDENTIALS_DIRECTORY/pool-token. No SetCredential fallback (fail closed). Never in the store. null: no pool token credential.";
        passRoleArn = fleetOption (types.nullOr (types.strMatching "arn:[^[:space:]]+")) null
          "The IAM role ARN fleetd assumes for ephemeral passes (RunInstances, CreateTags, DescribeInstances, TerminateInstances; fleetd --aws-pass-role-arn); required when vmDriver = \"aws\".";
        passAmi = fleetOption (types.nullOr (types.strMatching "ami-[A-Za-z0-9]+")) null
          "The AMI id ephemeral pass VMs launch from (fleetd --aws-pass-ami); required when vmDriver = \"aws\".";
        passSubnet = fleetOption (types.nullOr (types.strMatching "subnet-[A-Za-z0-9]+")) null
          "The VPC subnet id ephemeral pass VMs launch in (fleetd --aws-pass-subnet); required when vmDriver = \"aws\".";
        passSecurityGroups = fleetOption (types.listOf (types.strMatching "sg-[A-Za-z0-9]+")) [ ]
          "The security group id of ephemeral pass VMs (fleetd --aws-pass-sg); exactly one is required when vmDriver = \"aws\".";
        fleetdUrl = fleetOption (types.nullOr url) null
          "The private :8081 base URL pass VMs reach fleetd at (fleetd --aws-fleetd-url); required when vmDriver = \"aws\".";
        passSizeMap = fleetOption (types.attrsOf (types.strMatching "[A-Za-z0-9.-]+")) { }
          "Logical pass size name to EC2 instance type, such as `small = \"t4g.small\"` (fleetd --aws-pass-size-map, comma-separated name=type); a size not here gets the driver's default pass instance type.";
      };
      # fleetd/gateway.md, "NixOS options".
      gatewayCallTimeout = fleetOption positiveDuration "120s"
        "gateway.call_timeout: the wait for a tool backend's answer before a call is unknown (fleetd --gateway-call-timeout).";
      gatewayMaxResult = fleetOption size "256KB"
        "gateway.max_result: the cap of a stored tool call result (fleetd --gateway-max-result).";
      gatewayRefreshEvery = fleetOption positiveDuration "24h"
        "gateway.refresh_every: how often fleetd lists each tool backend's tools again (fleetd --gateway-refresh-every).";
      gatewayBackendHosts = fleetOption (types.nonEmptyListOf hostPattern) [ "*.int.exe.xyz" ]
        "gateway.backend_hosts: the hosts a tool backend URL may have, `*.<suffix>` for any under it; tests add their fake backend (fleetd --gateway-backend-hosts).";
      # fleetd/fleet-tools.md, "Config".
      fleetToolsMaxRows = fleetOption types.ints.positive 200
        "fleet_tools.max_rows: the highest limit of fleet.alerts and fleet.events (fleetd --fleet-tools-max-rows).";
      # fleetd/github-app.md, "NixOS options": the fleet's GitHub App.
      githubApp = {
        appId = mkOption {
          type = types.nullOr types.ints.positive;
          default = null;
          description = "The GitHub App's id; null: no App (fleetd --github-app-id). Set, fleetd.service loads keyFile with LoadCredential; a missing key starts fleetd with alert github_app_no_key.";
        };
        keyFile = fleetOption (types.strMatching "/[^[:space:]]+") "/etc/daffy/github-app.pem"
          "The App's private key, root's, 0600: the LoadCredential source of github-app.pem. Never in the store.";
        apiUrl = fleetOption url "https://api.github.com" "GitHub's REST API; tests set their fake (fleetd --github-api-url).";
        gitUrl = fleetOption url "https://github.com" "GitHub's git host; tests set their fake (fleetd --github-git-url).";
        refreshBefore = fleetOption positiveDuration "10m"
          "github.refresh_before: a token with less left is not used (fleetd --github-refresh-before).";
        gatewayPermissions = fleetOption (types.attrsOf (types.enum [ "read" "write" ])) {
          contents = "write"; pull_requests = "write"; issues = "write"; checks = "read";
          statuses = "read"; actions = "read"; metadata = "read";
        } "github.gateway_permissions: the gateway token's permissions (fleetd --github-gateway-permissions).";
        mcpHosts = fleetOption (types.nonEmptyListOf hostPattern) [ "api.githubcopilot.com" ]
          "github.mcp_hosts: the hosts a github-app tool backend URL may have (fleetd --github-mcp-hosts).";
      };
      # fleetd/procedures.md, "NixOS options": the run VMs.
      proc = {
        enable = fleetOption types.bool false
          "Run procedures: make run VMs through daffy-exe-proc and sweep them (fleetd --proc-enable). Off: no VM is made.";
        exeProcUrl = fleetOption url "https://daffy-exe-proc.int.exe.xyz"
          "The daffy-exe-proc integration, exe.dev's /exec with a token of tag daffy-proc (fleetd --proc-exe-url).";
        image = mkOption {
          type = types.strMatching "[^:[:space:]]+(:[0-9]+)?/[^:[:space:]]+";
          default = "ghcr.io/${lib.toLower (lib.head (lib.splitString "/" cfg.buildsRepo))}/daffy-proc";
          defaultText = lib.literalExpression ''"ghcr.io/<owner of daffy.buildsRepo>/daffy-proc"'';
          description = "The run VMs' image without its tag; fleetd adds :<sha12> of its own build (fleetd --proc-image).";
        };
        registryAuth = fleetOption (types.nullOr (types.strMatching "/[^[:space:]]+")) null
          "The file with <user>:<token> for new --registry-auth, root's, 0600: the LoadCredential source of registry-auth. Never in the store. null: a public image.";
        sizes = fleetOption (types.attrsOf (types.submodule {
          options = {
            cpu = fleetOption (types.nullOr types.ints.positive) null "new --cpu; null: the plan's default.";
            memory = fleetOption (types.nullOr gigabytes) null "new --memory, such as \"8GB\"; null: the plan's default.";
            disk = fleetOption (types.nullOr gigabytes) null "new --disk, such as \"40GB\"; null: the plan's default.";
          };
        }))
          { default = { }; }
          "The values vm.size may take, named [a-z0-9-]+ (fleetd refuses another at start), besides default (always there; set it to give default flags), each the new flags it stands for: exe.dev's new has --cpu, --memory and --disk, no size flag (fleetd --proc-sizes).";
        maxVms = fleetOption types.ints.positive 3
          "Passes in starting or running at once, fleet-wide (fleetd --proc-max-vms).";
        bootTimeout = fleetOption positiveDuration "5m"
          "From new to the runner's first request; past it the pass ends vm_failed (fleetd --proc-boot-timeout).";
        sweepEvery = fleetOption positiveDuration "5m"
          "How often fleetd removes run VMs with no live pass (fleetd --proc-sweep-every).";
        heartbeat = fleetOption positiveDuration "10s"
          "The runner's heartbeat (fleetd --proc-heartbeat).";
        lostAfter = fleetOption positiveDuration "60s"
          "No heartbeat for this long: the pass is lost; more than heartbeat, or fleetd refuses to start (fleetd --proc-lost-after).";
        maxTimeout = fleetOption positiveDuration "6h"
          "The largest limits.timeout a procedure may give; a save over it is refused (fleetd --proc-max-timeout).";
        maxFile = fleetOption size "256KB"
          "The largest procedure file a save takes (fleetd --proc-max-file).";
        maxBody = fleetOption size "256KB"
          "The largest trigger URL body (fleetd --proc-max-body).";
        maxResult = fleetOption size "64KB"
          "The cap of a run's result, a step's value and a journal result (fleetd --proc-max-result).";
        maxTokens = fleetOption types.ints.positive 5
          "Live trigger URL tokens per procedure (fleetd --proc-max-tokens).";
        urlRate = fleetOption types.ints.positive 60
          "Trigger URL requests a minute per procedure (fleetd --proc-url-rate).";
        maxDepth = fleetOption types.ints.positive 3
          "Runs in a chain of triggers (fleetd --proc-max-depth).";
      };
    };
    deploy.releasesApi = mkOption {
      type = url;
      default = "https://api.github.com/repos";
      description = "The GitHub Releases API base, no trailing slash: public GitHub Releases over HTTPS by default (daffy-deploy); set to a proxy or private mirror, such as an integration's /api/v3/repos.";
    };
    deploy.subsessionWait = mkOption {
      type = duration;
      default = "10m";
      description = "deploy.subsession_wait: how long daffy-deploy --reboot waits for running subsessions before the reboot ends them (M7, A20).";
    };
    restartSec = mkOption {
      type = types.str;
      default = "2s";
      description = "agentd.service RestartSec.";
    };
    startLimit = {
      burst = mkOption { type = types.ints.positive; default = 10; description = "StartLimitBurst."; };
      intervalSec = mkOption { type = types.ints.positive; default = 300; description = "StartLimitIntervalSec."; };
    };
    package = mkOption {
      type = types.package;
      description = "The build with agentd, daffy and fleetd.";
    };
    # agentd/git.md, "NixOS options".
    git = {
      enable = mkOption {
        type = types.bool;
        default = cfg.role == "agent";
        defaultText = lib.literalExpression ''config.daffy.role == "agent"'';
        description = "Run daffy-git-relay.service and point the tool user's git at it in /etc/gitconfig (agent role only).";
      };
      port = mkOption {
        type = types.port;
        default = 7418;
        description = "The relay's port on 127.0.0.1.";
      };
      upstream = mkOption {
        type = gitUpstream;
        default = "https://github.int.exe.xyz";
        description = "The relay's upstream: http or https, a host, an optional port and an optional path prefix (such as https://host/v1/git), no query or fragment. The relay's --upstream, and the URL git's insteadOf rewrites.";
      };
      emailDomain = mkOption {
        type = types.strMatching "[A-Za-z0-9.-]+";
        default = "agents.daffy.invalid";
        description = "Domain of the tool user's commit email, <agent>@<emailDomain>, when daffy.git.email is null (daffy-provision).";
      };
      email = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "The tool user's commit email (daffy-provision); null: <agent>@<emailDomain>.";
      };
    };
  };

  config = mkMerge [
    {
      users.groups.daffy-op = { };
      users.users.${cfg.operatorUser} = {
        isNormalUser = true;
        uid = 1000;
        extraGroups = [ "wheel" "daffy-op" ];
      };
      security.sudo.wheelNeedsPassword = false;

      nix.settings = {
        experimental-features = [ "nix-command" "flakes" ];
        # A VM never builds or substitutes (invariant 6): closures arrive by
        # daffy-deploy and must carry the build key's signature.
        substituters = lib.mkForce [ ];
        trusted-public-keys = lib.mkForce [ cfg.buildKey ];
        require-sigs = true;
      };

      environment.systemPackages = [ cfg.package deploy pkgs.git pkgs.curl pkgs.vim ];

      assertions = [{
        assertion = cfg.git.enable -> cfg.role == "agent";
        message = "daffy: daffy.git.enable needs daffy.role = \"agent\" (the relay runs as daffy)";
      }];
    }

    # The agent role and the proc role (a run VM, fleetd/procedures.md, "Run
    # VMs") share the users, the tool user's wrapper and the nftables rule;
    # agentd.service and the provision scripts are the agent role's, and
    # daffy-proc.service the proc role's.
    (mkIf (cfg.role != "fleet") {
      users.groups.daffy.gid = uids.daffy;
      users.users.daffy = {
        isSystemUser = true;
        uid = uids.daffy;
        group = "daffy";
        home = data;
      };
      users.groups.${cfg.toolUser}.gid = uids.agent;
      users.users.${cfg.toolUser} = {
        isSystemUser = true;
        uid = uids.agent;
        group = cfg.toolUser;
        home = "/home/${cfg.toolUser}";
        createHome = true;
        homeMode = "750";
        # No sudo, no daffy groups, no ssh login (exe.dev logs in as the operator).
        shell = pkgs.bashInteractive;
      };

      # agentd makes bg/<step_id>/ and its job file itself (daffy:daffy-op, UMask 0077).
      # systemd opens a job's output and exit code as root, so they live in a
      # directory that only root can write; daffy-bg-start@ makes <step_id>/ there.
      systemd.tmpfiles.rules = [
        "d ${data} 0710 daffy daffy-op -"
        "d ${jobOutput} 0750 root daffy-op -"
      ] ++ lib.optionals (cfg.role == "proc") [
        # agentd proc's ROOT: each agent call's data directory and, in it,
        # its workdir. agentd makes them; the tool user's group lets a tool
        # through to its workdir (crates/agentd/src/proc/call.rs, `share`).
        "d /var/lib/daffy-proc 0710 daffy ${cfg.toolUser} -"
      ];

      # The one program that may drop to the tool user (agentd/vm.md). Only
      # group daffy (agentd's supplementary group) may run it; it takes the
      # user from /etc/daffy/tool-user, not from its caller.
      assertions = [{
        assertion = config.security.wrapperDir == dirOf toolExec;
        message = "daffy: agentd runs ${toolExec}; security.wrapperDir must be ${dirOf toolExec}";
      }];
      security.wrappers.daffy-tool-exec = {
        source = "${cfg.package}/bin/daffy-tool-exec";
        owner = "root";
        group = "daffy";
        permissions = "u+rx,g+x";
        capabilities = "cap_setuid,cap_setgid+ep";
      };
      environment.etc."daffy/tool-user" = {
        text = "${toString uids.agent} ${toString uids.agent}\n";
        mode = "0444";
      };

      environment.systemPackages = mkIf (cfg.role == "agent") [ provision restore ];

      # fleetd/self-hosted.md, "Ephemeral pass user_data schema (v1)": a
      # self-hosted pass VM has no IAM profile; as root, read the one-time
      # user_data from IMDSv2 and enroll with `agentd pass-bootstrap`, which
      # writes the key (0600, owned by daffy after the chown in the script).
      # A key already present (a restart after enrollment) skips the unit; a
      # skipped oneshot still satisfies Requires= and After= of daffy-proc.
      systemd.services.daffy-pass-bootstrap = mkIf (cfg.role == "proc" && cfg.machineKeyFile != null) {
        description = "daffy procedure pass bootstrap (IMDSv2 user-data and enroll)";
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        before = [ "daffy-proc.service" ];
        unitConfig.ConditionPathExists = "!${cfg.machineKeyFile}";
        serviceConfig = {
          Type = "oneshot";
          User = "root";
          UMask = "0077";
          RemainAfterExit = true;
          ExecStart = "${passBootstrap}/bin/daffy-pass-bootstrap";
        };
      };

      # fleetd/procedures.md, "Run VMs": one pass of one run, then the VM is
      # removed. No definition and no token: the runner asks fleetd for its
      # run through the `fleetd` integration (attached to tag:daffy-proc).
      systemd.services.daffy-proc = mkIf (cfg.role == "proc") {
        description = "daffy procedure runner";
        wantedBy = [ "multi-user.target" ];
        after = [ "network-online.target" ]
          ++ lib.optional (cfg.machineKeyFile != null) "daffy-pass-bootstrap.service";
        wants = [ "network-online.target" ];
        requires = lib.optional (cfg.machineKeyFile != null) "daffy-pass-bootstrap.service";
        path = toolPath;
        environment.XDG_CONFIG_HOME = "/home/${cfg.toolUser}/.config";
        serviceConfig = {
          User = "daffy";
          Group = "daffy-op";
          SupplementaryGroups = groups;
          ExecStart = "${cfg.package}/bin/agentd proc --fleetd ${utils.escapeSystemdExecArg cfg.fleetdUrl}"
            + " --tool-user ${cfg.toolUser}"
            + lib.optionalString (cfg.machineKeyFile != null)
              " --machine-key ${utils.escapeSystemdExecArg cfg.machineKeyFile}";
          CapabilityBoundingSet = bounding;
          # A lost pass is fleetd's to retry on a new VM (on_lost), never this unit's.
          Restart = "no";
          KillMode = "mixed";
          UMask = "0077";
        };
      };

      systemd.services.agentd = mkIf (cfg.role == "agent") {
        description = "daffy agent";
        wantedBy = [ "multi-user.target" ];
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        path = toolPath;
        # A tool's HOME is daffy's (/var/lib/daffy), which the tool user
        # cannot enter: its programs read their config from its own home
        # instead (git's ignore and attributes files, which it warns it
        # cannot access otherwise). Tools and background jobs get agentd's
        # environment; agentd reads no XDG path itself.
        environment.XDG_CONFIG_HOME = "/home/${cfg.toolUser}/.config";
        unitConfig = {
          # An unprovisioned VM (a new image) has no definition: nothing to run.
          # A definition without agent.db still starts and exits 3 (O21).
          # With a machine key (self-hosted), the key must exist too: daffy
          # enroll writes it before agentd starts.
          ConditionPathExists = [ "${data}/definition.toml" ]
            ++ lib.optional (cfg.machineKeyFile != null) cfg.machineKeyFile;
          StartLimitIntervalSec = cfg.startLimit.intervalSec;
          StartLimitBurst = cfg.startLimit.burst;
        };
        # Every setting but ExecStart: nix/agentd-unit.nix, which daffy-child@
        # takes too (agentd/vm.md, "Units").
        serviceConfig = agentdUnit.serviceConfig // {
          ExecStart = "${cfg.package}/bin/agentd --data ${data} --tool-user ${cfg.toolUser}"
            + " --operator ${cfg.operatorUser}"
            + " --fleetd ${utils.escapeSystemdExecArg cfg.fleetdUrl}"
            + lib.optionalString (cfg.machineKeyFile != null)
              " --machine-key ${utils.escapeSystemdExecArg cfg.machineKeyFile}";
        };
      };

      # Background jobs (core/step.md; agentd/vm.md, "How a tool runs as
      # agent"). polkit cannot see a transient unit's User=, so daffy may not
      # make one: it may start only the fixed daffy-bg-start@<step_id>,
      # daffy-bg-thaw@<step_id> and daffy-bg-clean@<step_id> (transient units
      # of those names are refused,
      # as the templates are fragments). The first makes the job unit as
      # root, with the tool user of this module. daffy may stop and kill
      # daffy-bg-<step_id>; systemd checks a freeze as a stop and a thaw as a
      # start, so the second thaws. agentd freezes with busctl FreezeUnit, not
      # systemctl freeze, which first calls RefUnit (polkit verb "ref").
      systemd.services."daffy-bg-start@" = {
        description = "daffy background job %i: start its unit as ${cfg.toolUser}";
        # The job gets this PATH, as agentd's own bash does.
        path = toolPath;
        serviceConfig = {
          Type = "oneshot";
          ExecStart = "${cfg.package}/bin/agentd bg-start --data ${data} --tool-user ${cfg.toolUser} %i";
        };
      };
      # Once a job's item is in the log, agentd starts this to remove the
      # job's output directory, which is root's. %i is a step id: polkit lets
      # daffy start only daffy-bg-clean@<digits>. A job unit is not
      # collected when it fails, so that agentd can read its Result=
      # (core/step.md): this resets it too; a unit that is not loaded (it
      # ended well) is no error.
      systemd.services."daffy-bg-clean@" = {
        description = "daffy background job %i: remove its output";
        serviceConfig = {
          Type = "oneshot";
          ExecStart = [
            "-${pkgs.systemd}/bin/systemctl reset-failed daffy-bg-%i.service"
            "${pkgs.coreutils}/bin/rm -rf --one-file-system -- ${jobOutput}/%i"
          ];
        };
      };
      systemd.services."daffy-bg-thaw@" = {
        description = "daffy background job %i: thaw its unit";
        serviceConfig = {
          Type = "oneshot";
          ExecStart = "${pkgs.systemd}/bin/systemctl thaw daffy-bg-%i.service";
        };
      };
      security.polkit.enable = true;
      security.polkit.extraConfig = ''
        polkit.addRule(function(action, subject) {
          if (action.id == "org.freedesktop.systemd1.manage-units" && subject.user == "daffy") {
            var unit = action.lookup("unit") || "";
            var verb = action.lookup("verb") || "";
            if (verb == "start" && /^daffy-bg-(start|thaw|clean)@[0-9]+\.service$/.test(unit)) {
              return polkit.Result.YES;
            }
            if (/^daffy-bg-[0-9]+\.service$/.test(unit) && ["stop", "kill"].indexOf(verb) >= 0) {
              return polkit.Result.YES;
            }
          }
        });
      '';

      # agentd/vm.md, "Network": the tool user cannot reach an integration host.
      # Numeric uids so the ruleset check at build time needs no passwd.
      # The table is inet, so the IPv6 forms are here too: the IPv4-mapped
      # address of the integration host, the EC2 IPv6 metadata address
      # (fd00:ec2::254), and IPv6 link-local (fe80::/10), where a metadata or
      # integration service could answer over IPv6.
      # A self-hosted pass VM (role proc with machineKeyFile) has no IAM
      # profile and its only IMDS read is the pass bootstrap's user_data as
      # root, so only uid 0 may reach the metadata addresses there (daffy and
      # the tool user get reject). On exe.dev (agent, and proc without
      # machineKeyFile) root and daffy (the integration proxy and the git
      # relay) may. The fleet role is not in this table: it keeps full IMDS
      # access for IAM/STS credentials.
      # The IPv6 reject matches only a socket of another uid (`!=`): a packet
      # the kernel sends itself, neighbor discovery to fe80::/10, has no
      # socket uid, so no skuid match, and passes.
      networking.nftables.enable = true;
      networking.nftables.tables.daffy = {
        family = "inet";
        content = ''
          chain output {
            type filter hook output priority 0; policy accept;
            ip daddr 169.254.169.254 udp dport 53 accept
            ip daddr 169.254.169.254 tcp dport 53 accept
            ip daddr 169.254.169.254 meta skuid ${imdsUids} accept
            ip daddr 169.254.169.254 reject with icmpx type admin-prohibited
            ip6 daddr ::ffff:169.254.169.254 udp dport 53 accept
            ip6 daddr ::ffff:169.254.169.254 tcp dport 53 accept
            ip6 daddr { ::ffff:169.254.169.254, fd00:ec2::254, fe80::/10 } meta skuid != ${imdsUids} reject with icmpx type admin-prohibited
          }
        '';
      };
    })

    # agentd/git.md: the tool user's git reaches the `github` integration
    # only through the loopback relay, which runs as daffy (allowed by the
    # rule above) and sets Host itself. Not tied to agentd.service: a
    # restart of agentd does not cut a clone.
    (mkIf (cfg.role == "agent" && cfg.git.enable) {
      systemd.services.daffy-git-relay = {
        description = "daffy git relay to ${cfg.git.upstream}";
        wantedBy = [ "multi-user.target" ];
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        serviceConfig = {
          User = "daffy";
          Group = "daffy";
          ExecStart = "${cfg.package}/bin/agentd git-relay --listen 127.0.0.1:${toString cfg.git.port}"
            + " --upstream ${utils.escapeSystemdExecArg cfg.git.upstream}"
            + lib.optionalString (cfg.machineKeyFile != null)
              " --machine-key ${utils.escapeSystemdExecArg cfg.machineKeyFile}";
          Restart = "always";
          RestartSec = "2s";
          CapabilityBoundingSet = "";
          NoNewPrivileges = true;
          UMask = "0077";
        };
      };
      # So a clone of <upstream>/<owner>/<repo>.git goes through the relay
      # and keeps that URL as its remote. No credential helper: there is no
      # credential to give, and the relay drops WWW-Authenticate.
      programs.git = {
        enable = true;
        config = {
          # A trailing slash on upstream is stripped, so either form rewrites
          # <upstream>/<owner>/<repo>.git to the relay.
          url."http://127.0.0.1:${toString cfg.git.port}/".insteadOf =
            "${lib.removeSuffix "/" cfg.git.upstream}/";
          credential.helper = "";
        };
      };
      # A tool's HOME is daffy's (/var/lib/daffy), which the tool user
      # cannot read: its git reads and writes the global config that
      # daffy-provision makes in the tool user's home instead. Background
      # jobs get agentd's environment, so they too.
      systemd.services.agentd.environment.GIT_CONFIG_GLOBAL = "/home/${cfg.toolUser}/.gitconfig";
    })

    (mkIf (cfg.role == "fleet") {
      users.groups.fleetd.gid = uids.fleetd;
      users.users.fleetd = {
        isSystemUser = true;
        uid = uids.fleetd;
        group = "fleetd";
        home = fleetData;
      };
      # /etc/daffy holds the GitHub App key, root's (fleetd/github-app.md, "The key").
      # The edge secrets: empty files (no secret) until `daffy fleet edge-secret init`,
      # so fleetd.service's LoadCredential finds them (fleetd/auth.md, "Edge secret").
      systemd.tmpfiles.rules = [
        "d ${fleetData} 0710 fleetd daffy-op -"
        "d /etc/daffy 0755 root root -"
        "f /etc/daffy/edge-secret 0600 root root -"
        "f /etc/daffy/edge-secret.previous 0600 root root -"
      ];
      # fleetd's two ports (--listen :8000, --public-listen :8001), for a
      # firewall that is on: exe.dev's proxy and the NixOS VM tests reach them
      # from outside. Each port opens only when its own address is not
      # 127.0.0.1 (fleetd/auth.md, "Loopback listener"): in proxy mode
      # listenAddress 127.0.0.1 keeps the operator port on loopback behind the
      # TLS proxy, while publicListenAddress 0.0.0.0 opens only the public
      # trigger port :8001. agentListen (:8081) is never opened here: a
      # self-hosted deployment opens it on its VPC-private interface only
      # (nix/self-hosted.nix).
      networking.firewall.allowedTCPPorts = lib.optional (fleet.listenAddress != "127.0.0.1") 8000
        ++ lib.optional (publicListen != "127.0.0.1") 8001;
      # fleetd/self-hosted.md, "Listeners", "Operator auth on :8000" and
      # "AWS driver contract": fleetd's own startup checks, caught at build.
      assertions = [
        {
          assertion = fleet.operatorAuth != "proxy" || fleet.listenAddress == "127.0.0.1";
          message = "daffy: daffy.fleet.operatorAuth = \"proxy\" needs a loopback daffy.fleet.listenAddress (127.0.0.1); fleetd refuses a non-loopback --listen in proxy mode";
        }
        {
          assertion = fleet.operatorAuth != "proxy" || fleet.proxySecretFile != null;
          message = "daffy: daffy.fleet.operatorAuth = \"proxy\" needs daffy.fleet.proxySecretFile (the LoadCredential source of proxy-secret)";
        }
        {
          assertion = fleet.operatorAuth != "proxy" || fleet.agentListen != null;
          message = "daffy: daffy.fleet.operatorAuth = \"proxy\" needs daffy.fleet.agentListen (the private :8081 agent/pass listener)";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.agentListen != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.agentListen (the private :8081 agent/pass listener the pass VMs enroll at)";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.aws.region != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.aws.region";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.aws.fleetTag != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.aws.fleetTag";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.aws.agentRoleArn != null || fleet.aws.agentPoolUrl != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.aws.agentRoleArn or daffy.fleet.aws.agentPoolUrl";
        }
        {
          assertion = fleet.aws.agentPoolTokenFile == null || fleet.aws.agentPoolUrl != null;
          message = "daffy: daffy.fleet.aws.agentPoolTokenFile needs daffy.fleet.aws.agentPoolUrl";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.aws.passRoleArn != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.aws.passRoleArn";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.aws.passAmi != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.aws.passAmi";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.aws.passSubnet != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.aws.passSubnet";
        }
        {
          assertion = fleet.vmDriver != "aws" || lib.length fleet.aws.passSecurityGroups == 1;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs exactly one daffy.fleet.aws.passSecurityGroups entry";
        }
        {
          assertion = fleet.vmDriver != "aws" || fleet.aws.fleetdUrl != null;
          message = "daffy: daffy.fleet.vmDriver = \"aws\" needs daffy.fleet.aws.fleetdUrl";
        }
      ];
      # fleetd/supervision.md, "Process and files".
      systemd.services.fleetd = {
        description = "daffy fleet";
        wantedBy = [ "multi-user.target" ];
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        serviceConfig = {
          User = "fleetd";
          # fleetd.sock (0660) takes the process's group: daffy-op, so the
          # operator can connect; fleetd checks the peer uid on top.
          Group = "daffy-op";
          ExecStart = "${cfg.package}/bin/fleetd --data ${fleetData} --listen ${fleet.listenAddress}:8000"
            + " --public-listen ${publicListen}:8001 --operator ${cfg.operatorUser} "
            + utils.escapeSystemdExecArgs ([
              "--operator-auth" fleet.operatorAuth
              "--public-url" fleet.publicUrl
              "--exe-api-url" fleet.exeApiUrl
              "--upstream" fleet.upstream
              "--replica-wait" fleet.replicaWait
              "--vm-poll" fleet.vmPoll
              "--silent-after" fleet.silentAfter
              "--alert-quiet" fleet.alertQuiet
              "--provider-down-after" fleet.providerDownAfter
              "--notify-url" (if fleet.notifyUrl == null then "" else fleet.notifyUrl)
              "--disk-alert" fleet.diskAlert
              "--dashboard-url" fleet.dashboardUrl
              "--dashboard-page-events" (toString fleet.dashboardPageEvents)
              "--dashboard-ping" fleet.dashboardPing
              "--dashboard-file-max" fleet.dashboardFileMax
              "--dashboard-dir-max" (toString fleet.dashboardDirMax)
              "--dashboard-max-text" fleet.dashboardMaxText
              "--dashboard-clamp-lines" (toString fleet.dashboardClampLines)
              "--dashboard-page-rows" (toString fleet.dashboardPageRows)
              "--dashboard-json-collapse" fleet.dashboardJsonCollapse
              "--gateway-call-timeout" fleet.gatewayCallTimeout
              "--gateway-max-result" fleet.gatewayMaxResult
              "--gateway-refresh-every" fleet.gatewayRefreshEvery
              "--gateway-backend-hosts" (lib.concatStringsSep "," fleet.gatewayBackendHosts)
              "--fleet-tools-max-rows" (toString fleet.fleetToolsMaxRows)
              "--fleet-vm" cfg.fleetVm
              "--proc-exe-url" fleet.proc.exeProcUrl
              "--proc-image" fleet.proc.image
              "--proc-sizes" (lib.concatStringsSep "," (lib.mapAttrsToList procSize ({ default = { cpu = null; memory = null; disk = null; }; } // fleet.proc.sizes)))
              "--proc-max-vms" (toString fleet.proc.maxVms)
              "--proc-boot-timeout" fleet.proc.bootTimeout
              "--proc-sweep-every" fleet.proc.sweepEvery
              "--proc-heartbeat" fleet.proc.heartbeat
              "--proc-lost-after" fleet.proc.lostAfter
              "--proc-max-timeout" fleet.proc.maxTimeout
              "--proc-max-file" fleet.proc.maxFile
              "--proc-max-body" fleet.proc.maxBody
              "--proc-max-result" fleet.proc.maxResult
              "--proc-max-tokens" (toString fleet.proc.maxTokens)
              "--proc-url-rate" (toString fleet.proc.urlRate)
              "--proc-max-depth" (toString fleet.proc.maxDepth)
            ] ++ lib.optionals fleet.proc.enable [
              "--proc-enable"
            ] ++ lib.optionals fleet.edgeSecret.enforce [
              "--edge-secret-enforce"
            ] ++ lib.optionals (fleet.operators != [ ]) [
              "--operators" (lib.concatStringsSep "," fleet.operators)
            ] ++ lib.optionals (fleet.githubApp.appId != null) [
              "--github-app-id" (toString fleet.githubApp.appId)
              "--github-api-url" fleet.githubApp.apiUrl
              "--github-git-url" fleet.githubApp.gitUrl
              "--github-refresh-before" fleet.githubApp.refreshBefore
              "--github-gateway-permissions"
              (lib.concatStringsSep "," (lib.mapAttrsToList (k: v: "${k}=${v}") fleet.githubApp.gatewayPermissions))
              "--github-mcp-hosts" (lib.concatStringsSep "," fleet.githubApp.mcpHosts)
            # Self-hosted (fleetd/self-hosted.md, "Host configuration"): :8000
            # stays loopback behind the TLS reverse proxy in proxy mode, while
            # publicListenAddress gives the public trigger port :8001 its own
            # address, and agentListen (:8081) is the VPC-private agent/pass
            # listener and never a public route. vmDriver `exe-dev` omits
            # --vm-driver.
            ] ++ lib.optionals (fleet.agentListen != null) [
              "--agent-listen" fleet.agentListen
            ] ++ lib.optionals (fleet.logoutUrl != null) [
              "--logout-url" fleet.logoutUrl
            ] ++ lib.optionals (fleet.machineSkewSeconds != null) [
              "--machine-skew-seconds" (toString fleet.machineSkewSeconds)
            ] ++ lib.optionals (fleet.vmDriver == "aws") (
              [ "--vm-driver" "aws" ]
              ++ lib.optionals (fleet.aws.region != null) [ "--aws-region" fleet.aws.region ]
              ++ lib.optionals (fleet.aws.fleetTag != null) [ "--aws-fleet-tag" fleet.aws.fleetTag ]
              ++ lib.optionals (fleet.aws.agentRoleArn != null) [ "--aws-agent-role-arn" fleet.aws.agentRoleArn ]
              ++ lib.optionals (fleet.aws.agentPoolUrl != null) [ "--aws-agent-pool-url" fleet.aws.agentPoolUrl ]
              ++ lib.optionals (fleet.aws.passRoleArn != null) [ "--aws-pass-role-arn" fleet.aws.passRoleArn ]
              ++ lib.optionals (fleet.aws.passAmi != null) [ "--aws-pass-ami" fleet.aws.passAmi ]
              ++ lib.optionals (fleet.aws.passSubnet != null) [ "--aws-pass-subnet" fleet.aws.passSubnet ]
              ++ lib.optionals (fleet.aws.passSecurityGroups != [ ])
                [ "--aws-pass-sg" (lib.concatStringsSep "," fleet.aws.passSecurityGroups) ]
              ++ lib.optionals (fleet.aws.fleetdUrl != null)
                [ "--aws-fleetd-url" fleet.aws.fleetdUrl ]
              ++ lib.optionals (fleet.aws.passSizeMap != { })
                [ "--aws-pass-size-map" (lib.concatStringsSep ","
                  (lib.mapAttrsToList (k: v: "${k}=${v}") fleet.aws.passSizeMap)) ]
            ));
          Restart = "always";
          RestartSec = "2s";
          UMask = "0077";
          # fleetd reads the key from $CREDENTIALS_DIRECTORY/github-app.pem only
          # (fleetd/github-app.md, "The key"). A missing key must not stop fleetd
          # (Failures: it starts and raises github_app_no_key): SetCredential gives
          # a blank github-app.pem when LoadCredential cannot read keyFile (systemd.exec).
          # The edge secrets (fleetd/auth.md, "Edge secret"), always. LoadCredential
          # fails the start on a missing file, so tmpfiles makes both (empty: no
          # secret) and `daffy fleet edge-secret retire` empties the previous one.
          # The registry credential of the run VMs' image (fleetd/procedures.md, "Run VMs"):
          # fleetd reads $CREDENTIALS_DIRECTORY/registry-auth at each new; it never reaches a VM.
          # The model provider's key: fleetd reads $CREDENTIALS_DIRECTORY/model-key
          # and injects it as a bearer token to the upstream.
          # The proxy operator-auth secrets (fleetd/self-hosted.md, "Operator auth
          # on :8000"): fleetd reads $CREDENTIALS_DIRECTORY/proxy-secret and
          # proxy-secret.previous. No SetCredential fallback: in proxy mode a
          # missing or empty secret must fail the start (fail closed).
          # The agent pool bearer token (pool-token) is also fail-closed with
          # no SetCredential fallback.
          LoadCredential = lib.optionals (fleet.githubApp.appId != null) [ "github-app.pem:${fleet.githubApp.keyFile}" ]
            ++ lib.optionals (fleet.proc.registryAuth != null) [ "registry-auth:${fleet.proc.registryAuth}" ]
            ++ lib.optionals (fleet.modelKeyFile != null) [ "model-key:${fleet.modelKeyFile}" ]
            ++ lib.optionals (fleet.proxySecretFile != null) [ "proxy-secret:${fleet.proxySecretFile}" ]
            ++ lib.optionals (fleet.proxySecretPreviousFile != null) [ "proxy-secret.previous:${fleet.proxySecretPreviousFile}" ]
            ++ lib.optionals (fleet.vmDriver == "aws" && fleet.aws.agentPoolTokenFile != null)
              [ "pool-token:${fleet.aws.agentPoolTokenFile}" ]
            ++ [ "edge-secret:/etc/daffy/edge-secret" "edge-secret.previous:/etc/daffy/edge-secret.previous" ];
          # The same for registry-auth and model-key: fleetd reads them as a public
          # image and a keyless upstream. The value is one newline (\n, unescaped by
          # systemd), which fleetd reads as empty: systemd refuses an empty value
          # ("Invalid syntax, ignoring") and the start then fails at step CREDENTIALS
          # (daffy-1d1c25).
          SetCredential = mkIf (fleet.githubApp.appId != null || fleet.proc.registryAuth != null
            || fleet.modelKeyFile != null)
            (lib.optionals (fleet.githubApp.appId != null) [ "github-app.pem:\\n" ]
              ++ lib.optionals (fleet.proc.registryAuth != null) [ "registry-auth:\\n" ]
              ++ lib.optionals (fleet.modelKeyFile != null) [ "model-key:\\n" ]);
        };
      };
    })
  ];
}
