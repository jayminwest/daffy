//! The `--vm-driver` flags and the driver fleetd builds
//! (`fleetd/self-hosted.md`, "Host configuration"): CLI/Settings parsing,
//! AWS startup validation, the size map, and `Driver::Aws` routing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::routing::post;
use clap::Parser as _;
use daffy_core::fleet::{DB, FleetDb};
use daffy_core::{Clock, FakeClock};

use crate::exit;
use crate::features::procedure_vms::{ProcVms, Swept};
use crate::vm_driver::aws_sigv4::{AwsCredentials, uri_encode};
use crate::vm_driver::settings::AwsSettings;
use crate::vm_driver::{Driver, DriverKind};
use crate::{Fleet, Settings};

const HOST: &str = "https://fleet.example.invalid";
const FLEET: &str = "example-fleet";
const REGION: &str = "us-west-2";
const AMI: &str = "ami-00000000000000000";
const SUBNET: &str = "subnet-00000000000000000";
const SECURITY_GROUP: &str = "sg-00000000000000000";
const AGENT_ROLE: &str = "arn:aws:iam::123456789012:role/example-agent";
const PASS_ROLE: &str = "arn:aws:iam::123456789012:role/example-pass";
const FLEETD_URL: &str = "http://fleet.example.invalid:8081";
const ASSUME_ROLE_XML: &str = "<AssumeRoleResponse><AssumeRoleResult><Credentials>\
     <AccessKeyId>ASIAEXAMPLE0000000000</AccessKeyId>\
     <SecretAccessKey>example-assumed-secret-not-real</SecretAccessKey>\
     <SessionToken>example-assumed-token-not-real</SessionToken>\
     <Expiration>2026-01-01T01:00:00Z</Expiration>\
     </Credentials></AssumeRoleResult></AssumeRoleResponse>";

fn credentials() -> AwsCredentials {
    AwsCredentials {
        access_key_id: "AKIAEXAMPLE0000000000".into(),
        secret_access_key: "example-secret-key-not-real".into(),
        session_token: None,
    }
}

/// A complete `--vm-driver aws` command line (program name first).
fn aws_args() -> Vec<&'static str> {
    vec![
        "fleetd",
        "--vm-driver",
        "aws",
        "--aws-region",
        REGION,
        "--aws-fleet-tag",
        FLEET,
        "--aws-agent-role-arn",
        AGENT_ROLE,
        "--aws-pass-role-arn",
        PASS_ROLE,
        "--aws-pass-ami",
        AMI,
        "--aws-pass-subnet",
        SUBNET,
        "--aws-pass-sg",
        SECURITY_GROUP,
        "--aws-pass-size-map",
        "s=t4g.small,m=t4g.medium,l=t4g.large",
        "--aws-fleetd-url",
        FLEETD_URL,
    ]
}

/// `aws_args` without `flag` and its value.
fn without(flag: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut skip = false;
    for item in aws_args() {
        if skip {
            skip = false;
        } else if item == flag {
            skip = true;
        } else {
            out.push(item);
        }
    }
    out
}

fn settings_of(args: &[&str]) -> Result<Settings, String> {
    let cli = crate::Cli::try_parse_from(args).unwrap();
    crate::settings(&cli, || Ok(HOST.to_owned()))
}

#[test]
fn the_vm_driver_defaults_to_exe_dev() {
    let s = settings_of(&["fleetd"]).unwrap();
    assert_eq!(s.vm_driver.kind, DriverKind::ExeDev);
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    assert!(matches!(s.driver(clock).unwrap(), Driver::ExeDev(_)));
    let s = settings_of(&["fleetd", "--vm-driver", "exe-dev"]).unwrap();
    assert_eq!(s.vm_driver.kind, DriverKind::ExeDev);
}

#[test]
fn an_unknown_vm_driver_is_a_usage_error() {
    assert!(crate::Cli::try_parse_from(["fleetd", "--vm-driver", "nope"]).is_err());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = crate::run(["fleetd", "--vm-driver", "nope"], &mut out, &mut err);
    assert_eq!(code, exit::USAGE);
    let text = String::from_utf8(err).unwrap();
    assert!(text.contains("--vm-driver") && text.contains("give exe-dev or aws"), "{text}");
}

#[test]
fn aws_vm_driver_settings_come_from_the_aws_flags() {
    let s = settings_of(&aws_args()).unwrap();
    assert_eq!(s.vm_driver.kind, DriverKind::Aws);
    let aws = &s.vm_driver.aws;
    assert_eq!((aws.region.as_str(), aws.fleet_tag.as_str()), (REGION, FLEET));
    assert_eq!((aws.pass_ami.as_str(), aws.pass_subnet.as_str()), (AMI, SUBNET));
    assert_eq!(aws.pass_security_groups, [SECURITY_GROUP]);
    assert_eq!(aws.fleetd_url, FLEETD_URL);
    let expected = BTreeMap::from([
        ("s".to_owned(), "t4g.small".to_owned()),
        ("m".to_owned(), "t4g.medium".to_owned()),
        ("l".to_owned(), "t4g.large".to_owned()),
    ]);
    assert_eq!(aws.size_map, expected);
    let config = aws.config().unwrap();
    assert_eq!(
        (config.fleet.as_str(), config.region.as_str(), config.pass_security_group.as_str()),
        (FLEET, REGION, SECURITY_GROUP)
    );
    assert_eq!(config.size_map, expected);
    assert_eq!((config.ec2_endpoint, config.ssm_endpoint), (None, None));
    assert_eq!(config.sts_endpoint, None);
    assert_eq!(config.agent_role_arn.as_deref(), Some(AGENT_ROLE));
    assert_eq!(config.pass_role_arn.as_deref(), Some(PASS_ROLE));
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let driver = s.aws_driver(clock, credentials()).unwrap();
    assert_eq!(Driver::Aws(driver).kind(), DriverKind::Aws);
}

#[test]
fn a_missing_aws_flag_stops_the_start_and_names_the_flag() {
    for flag in [
        "--aws-region",
        "--aws-fleet-tag",
        "--aws-agent-role-arn",
        "--aws-pass-role-arn",
        "--aws-pass-ami",
        "--aws-pass-subnet",
        "--aws-pass-sg",
        "--aws-fleetd-url",
    ] {
        let err = settings_of(&without(flag)).unwrap_err();
        assert!(err.contains(&format!("missing {flag}")), "{flag}: {err}");
        assert!(err.starts_with("fleetd: --vm-driver aws: "), "{flag}: {err}");
        assert!(err.contains("\nhint: "), "{flag}: {err}");
    }
    let mut two_groups = without("--aws-pass-sg");
    two_groups.extend(["--aws-pass-sg", "sg-00000000000000001,sg-00000000000000002"]);
    let err = settings_of(&two_groups).unwrap_err();
    assert!(err.contains("exactly one security group id"), "{err}");
}

#[test]
fn a_missing_aws_flag_exits_2_from_run() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    let mut args = vec!["fleetd", "--data", data];
    args.extend(without("--aws-region").into_iter().skip(1));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = crate::run(args, &mut out, &mut err);
    assert_eq!(code, exit::USAGE);
    let text = String::from_utf8(err).unwrap();
    assert!(text.contains("--vm-driver aws") && text.contains("missing --aws-region"), "{text}");
}

#[test]
fn a_bad_size_map_entry_is_refused() {
    for bad in ["s", "s=", "=t4g.small", "s=t4g small"] {
        let mut args = aws_args();
        let at = args.iter().position(|a| *a == "--aws-pass-size-map").unwrap();
        args[at + 1] = bad;
        assert!(crate::Cli::try_parse_from(&args).is_err(), "{bad}");
    }
    let mut dup = aws_args();
    let at = dup.iter().position(|a| *a == "--aws-pass-size-map").unwrap();
    dup[at + 1] = "s=t4g.small,s=t4g.medium";
    let err = settings_of(&dup).unwrap_err();
    assert!(err.contains("names s twice") && err.contains("\nhint: "), "{err}");
}

#[test]
fn an_endpoint_override_must_be_an_http_url() {
    let mut args = aws_args();
    args.extend(["--aws-endpoint-override", "ftp://127.0.0.1:1"]);
    let err = settings_of(&args).unwrap_err();
    assert!(err.contains("--aws-endpoint-override"), "{err}");
    let mut args = aws_args();
    args.extend(["--aws-endpoint-override", "http://127.0.0.1:1"]);
    let config = settings_of(&args).unwrap().vm_driver.aws.config().unwrap();
    assert_eq!(
        (config.ec2_endpoint.as_deref(), config.ssm_endpoint.as_deref()),
        (Some("http://127.0.0.1:1"), Some("http://127.0.0.1:1"))
    );
    assert_eq!(config.sts_endpoint.as_deref(), Some("http://127.0.0.1:1"));
}

#[test]
fn a_fleet_with_the_exe_dev_driver_reports_exe_dev() {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let db = FleetDb::open(&dir.path().join(DB), Arc::clone(&clock)).unwrap();
    let settings = Arc::new(Settings::new(HOST));
    let fleet = Fleet::new(db, clock, dir.path().to_owned(), settings).unwrap();
    assert_eq!(fleet.driver().kind(), DriverKind::ExeDev);
}

async fn fake_ec2(State(seen): State<Arc<Mutex<Vec<String>>>>, body: String) -> String {
    let answer = if body.contains("Action=AssumeRole") {
        ASSUME_ROLE_XML
    } else {
        "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>"
    };
    seen.lock().unwrap().push(body);
    answer.to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fleet_with_the_aws_driver_sweeps_through_the_driver() {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let router = Router::new().route("/", post(fake_ec2)).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&tmp.path().join(DB), Arc::clone(&clock)).unwrap();
    db.migrate(&[daffy_core::procedure::passes::SCHEMA]).unwrap();
    let mut settings = Settings::new(HOST);
    settings.proc.enable = true;
    settings.proc.fleet_vm = FLEET.into();
    settings.vm_driver.kind = DriverKind::Aws;
    settings.vm_driver.aws = AwsSettings {
        region: REGION.into(),
        fleet_tag: FLEET.into(),
        agent_role_arn: AGENT_ROLE.into(),
        pass_role_arn: PASS_ROLE.into(),
        pass_ami: AMI.into(),
        pass_subnet: SUBNET.into(),
        pass_security_groups: vec![SECURITY_GROUP.into()],
        size_map: BTreeMap::from([("s".into(), "t4g.small".into())]),
        fleetd_url: FLEETD_URL.into(),
        endpoint_override: Some(format!("http://{addr}")),
        ..AwsSettings::default()
    };
    let settings = Arc::new(settings);
    let driver = settings.aws_driver(clock.clone(), credentials()).unwrap();
    let fleet =
        Fleet::new_with_driver(db, clock, tmp.path().to_owned(), settings, Driver::Aws(driver));
    assert_eq!(fleet.driver().kind(), DriverKind::Aws);
    let swept = ProcVms::new(&fleet).sweep().await.unwrap();
    assert_eq!(swept, Swept::default());
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2);
    let assume = format!("RoleArn={}", uri_encode(PASS_ROLE, true));
    assert!(bodies[0].contains("Action=AssumeRole"), "{}", bodies[0]);
    assert!(bodies[0].contains("RoleSessionName=daffy-fleetd-pass"), "{}", bodies[0]);
    assert!(bodies[0].contains(&assume), "{}", bodies[0]);
    assert!(bodies[1].contains("Action=DescribeInstances"), "{}", bodies[1]);
    assert!(bodies[1].contains("Filter.2.Value.1=pass"), "{}", bodies[1]);
    assert!(bodies[1].contains("tag%3Adaffy%3Arole"), "{}", bodies[1]);
}

fn pass_xml(id: &str, name: &str, run: u64, pass: u32) -> String {
    format!(
        "<item><instanceId>{id}</instanceId><instanceState><name>running</name></instanceState>\
         <tagSet>\
         <item><key>daffy:fleet</key><value>{FLEET}</value></item>\
         <item><key>daffy:role</key><value>pass</value></item>\
         <item><key>daffy:run</key><value>{run}</value></item>\
         <item><key>daffy:pass</key><value>{pass}</value></item>\
         <item><key>Name</key><value>{name}</value></item>\
         </tagSet></item>"
    )
}

fn describe_passes_xml(items: &[String]) -> String {
    format!(
        "<DescribeInstancesResponse><reservationSet><item><instancesSet>{}</instancesSet>\
         </item></reservationSet></DescribeInstancesResponse>",
        items.join("")
    )
}

async fn fake_ec2_passes(State(seen): State<Arc<Mutex<Vec<String>>>>, body: String) -> String {
    seen.lock().unwrap().push(body.clone());
    if body.contains("Action=AssumeRole") {
        return ASSUME_ROLE_XML.to_owned();
    }
    if body.contains("Action=TerminateInstances") {
        let xml = "<TerminateInstancesResponse><instancesSet/></TerminateInstancesResponse>";
        return xml.to_owned();
    }
    let legacy = pass_xml("i-00000000000000007", "example-fleet-r7-pass1", 7, 1);
    let named = pass_xml("i-00000000000000008", "example-fleet-vm-r8-pass1", 8, 1);
    if body.contains("InstanceId.1=i-00000000000000007") {
        describe_passes_xml(&[legacy])
    } else if body.contains("InstanceId.1=i-00000000000000008") {
        describe_passes_xml(&[named])
    } else {
        describe_passes_xml(&[legacy, named])
    }
}

fn fleet_with_distinct_tag(addr: std::net::SocketAddr, dir: &std::path::Path) -> Fleet {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.join(DB), Arc::clone(&clock)).unwrap();
    db.migrate(&[
        daffy_core::fleet::BASE,
        daffy_core::fleet::machines::SCHEMA,
        daffy_core::fleet::supervision::SCHEMA,
        daffy_core::procedure::passes::SCHEMA,
    ])
    .unwrap();
    let mut settings = Settings::new(HOST);
    settings.proc.enable = true;
    settings.proc.fleet_vm = "example-fleet-vm".into();
    settings.vm_driver.kind = DriverKind::Aws;
    settings.vm_driver.aws = AwsSettings {
        region: REGION.into(),
        fleet_tag: FLEET.into(),
        agent_role_arn: AGENT_ROLE.into(),
        pass_role_arn: PASS_ROLE.into(),
        pass_ami: AMI.into(),
        pass_subnet: SUBNET.into(),
        pass_security_groups: vec![SECURITY_GROUP.into()],
        size_map: BTreeMap::from([("s".into(), "t4g.small".into())]),
        fleetd_url: FLEETD_URL.into(),
        endpoint_override: Some(format!("http://{addr}")),
        ..AwsSettings::default()
    };
    let settings = Arc::new(settings);
    let driver = settings.aws_driver(clock.clone(), credentials()).unwrap();
    Fleet::new_with_driver(db, clock, dir.to_owned(), settings, Driver::Aws(driver))
}

#[tokio::test(flavor = "multi_thread")]
async fn aws_terminates_passes_when_fleet_tag_differs_from_fleet_vm() {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let router = Router::new().route("/", post(fake_ec2_passes)).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let fleet = fleet_with_distinct_tag(addr, tmp.path());
    let proc = ProcVms::new(&fleet);
    let run = daffy_core::procedure::journal::RunId(7);
    let removed = proc.remove_ended(run, 1, "example-fleet-vm-r7-pass1").await.unwrap();
    assert!(removed);
    let swept = proc.sweep().await.unwrap();
    assert_eq!(swept.removed, ["example-fleet-vm-r7-pass1", "example-fleet-vm-r8-pass1"]);
    let terms: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|body| body.contains("Action=TerminateInstances"))
        .cloned()
        .collect();
    assert!(terms.iter().any(|b| b.contains("InstanceId.1=i-00000000000000007")), "{terms:?}");
    assert!(terms.iter().any(|b| b.contains("InstanceId.1=i-00000000000000008")), "{terms:?}");
}

#[test]
fn aws_agent_pool_allows_omitting_role_arn_and_validates_token_and_url() {
    let dir = tempfile::tempdir().unwrap();
    let token_path = dir.path().join("pool-token");
    std::fs::write(&token_path, "  example-pool-token\n").unwrap();
    let mut args = without("--aws-agent-role-arn");
    args.extend(["--aws-agent-pool-url", "http://pool.example.invalid:8082"]);
    args.extend(["--aws-agent-pool-token-file", token_path.to_str().unwrap()]);
    let config = settings_of(&args).unwrap().vm_driver.aws.config().unwrap();
    assert_eq!(config.agent_role_arn, None);
    assert_eq!(config.agent_pool_url.as_deref(), Some("http://pool.example.invalid:8082"));
    let tok = config.agent_pool_token.as_ref().unwrap();
    assert_eq!(tok.expose(), "example-pool-token");
    assert_eq!(format!("{tok:?}"), "PoolToken(<redacted>)");

    let mut orphan = aws_args();
    orphan.extend(["--aws-agent-pool-token-file", token_path.to_str().unwrap()]);
    let err = settings_of(&orphan).unwrap_err();
    assert!(err.contains("--aws-agent-pool-token-file requires --aws-agent-pool-url"), "{err}");

    let mut bad_url = without("--aws-agent-role-arn");
    bad_url.extend(["--aws-agent-pool-url", "ftp://pool.example.invalid:8082"]);
    assert!(settings_of(&bad_url).unwrap_err().contains("--aws-agent-pool-url"));

    std::fs::write(&token_path, "\n").unwrap();
    let err = settings_of(&args).unwrap_err();
    assert!(err.contains("empty") && !err.contains("example-pool-token"), "{err}");
}
