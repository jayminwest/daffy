//! The `--vm-driver` flag and its AWS settings (`fleetd/self-hosted.md`,
//! "Host configuration"): the flattened CLI flags, [`VmDriverSettings`],
//! startup validation, and construction of the configured [`Driver`].

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::env::VarError;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use daffy_core::Clock;

use super::agent_pool::{self, PoolToken};
use super::aws::{AwsConfig, AwsDriver};
use super::aws_creds::{BaseSource, DEFAULT_IMDS_ENDPOINT};
use super::aws_sigv4::AwsCredentials;
use super::exe_dev::ExeDevDriver;
use super::{Driver, DriverKind};
use crate::Settings;
use crate::exe_api::ExeApi;

/// The flags flattened into fleetd's command line.
#[derive(Args, Debug, Clone)]
pub(crate) struct VmDriverArgs {
    /// Which VM driver: `exe-dev` (default) or `aws`
    #[arg(long, value_name = "DRIVER", default_value = "exe-dev", value_parser = driver_kind)]
    vm_driver: DriverKind,
    /// The AWS region of the fleet's EC2 and SSM resources (`--vm-driver aws`)
    #[arg(long, value_name = "REGION")]
    aws_region: Option<String>,
    /// The fleet name in each instance's `daffy:fleet` tag (`--vm-driver aws`)
    #[arg(long, value_name = "TAG")]
    aws_fleet_tag: Option<String>,
    /// The IAM role ARN for durable-agent supervision (`--vm-driver aws`)
    #[arg(long, value_name = "ARN")]
    aws_agent_role_arn: Option<String>,
    /// Optional HTTP agent-pool base URL for durable agents (`--vm-driver aws`)
    #[arg(long, value_name = "URL")]
    aws_agent_pool_url: Option<String>,
    /// File holding the agent-pool bearer token; default: `$CREDENTIALS_DIRECTORY/pool-token`
    #[arg(long, value_name = "FILE")]
    aws_agent_pool_token_file: Option<PathBuf>,
    /// The IAM role ARN for ephemeral pass launch (`--vm-driver aws`)
    #[arg(long, value_name = "ARN")]
    aws_pass_role_arn: Option<String>,
    /// The AMI id of ephemeral pass VMs (`--vm-driver aws`)
    #[arg(long, value_name = "AMI")]
    aws_pass_ami: Option<String>,
    /// The subnet id of ephemeral pass VMs (`--vm-driver aws`)
    #[arg(long, value_name = "SUBNET")]
    aws_pass_subnet: Option<String>,
    /// The security group id of ephemeral pass VMs (`--vm-driver aws`)
    #[arg(long, value_name = "SG", value_delimiter = ',')]
    aws_pass_sg: Vec<String>,
    /// Logical size to EC2 instance type map: `s=t4g.small,m=t4g.medium,l=t4g.large`
    #[arg(long, value_name = "SIZE=TYPE,...", value_delimiter = ',', value_parser = size_entry)]
    aws_pass_size_map: Vec<(String, String)>,
    /// The private `:8081` base URL pass VMs reach fleetd at (`--vm-driver aws`)
    #[arg(long, value_name = "URL")]
    aws_fleetd_url: Option<String>,
    /// Override the EC2 and SSM endpoints (tests and local fakes)
    #[arg(long, value_name = "URL")]
    aws_endpoint_override: Option<String>,
}

/// The VM driver settings held on [`crate::Settings`].
#[derive(Debug, Clone)]
pub struct VmDriverSettings {
    /// Which driver fleetd uses; `exe-dev` by default.
    pub kind: DriverKind,
    /// The AWS driver's settings; used only when [`VmDriverSettings::kind`]
    /// is [`DriverKind::Aws`].
    pub aws: AwsSettings,
}

impl Default for VmDriverSettings {
    fn default() -> Self {
        Self { kind: DriverKind::ExeDev, aws: AwsSettings::default() }
    }
}

/// The AWS driver settings (`fleetd/self-hosted.md`, "AWS driver contract
/// (`Driver::Aws`)").
#[derive(Debug, Clone, Default)]
pub struct AwsSettings {
    /// AWS region, for example `us-west-2`.
    pub region: String,
    /// The logical fleet name in every managed instance's `daffy:fleet` tag.
    pub fleet_tag: String,
    /// IAM role ARN of the durable-agent supervision role.
    pub agent_role_arn: String,
    /// Optional HTTP agent-pool base URL for durable-agent supervision.
    pub agent_pool_url: Option<String>,
    /// Optional bearer token for the agent pool. Its `Debug` is redacted.
    pub agent_pool_token: Option<PoolToken>,
    /// IAM role ARN of the ephemeral-pass launcher role.
    pub pass_role_arn: String,
    /// AMI id of ephemeral pass VMs.
    pub pass_ami: String,
    /// Subnet id where pass VMs launch.
    pub pass_subnet: String,
    /// Security group id of pass VMs (exactly one).
    pub pass_security_groups: Vec<String>,
    /// Logical pass size name to EC2 instance type.
    pub size_map: BTreeMap<String, String>,
    /// The private `:8081` base URL pass VMs reach fleetd at.
    pub fleetd_url: String,
    /// Override of the EC2 and SSM endpoints (tests and local fakes).
    pub endpoint_override: Option<String>,
}

impl AwsSettings {
    /// Validates these settings and builds the AWS driver configuration.
    ///
    /// # Errors
    ///
    /// A required field is empty, `--aws-pass-sg` is not exactly one id, or
    /// `--aws-endpoint-override` is not an `http` or `https` URL. The text
    /// names the flag and never a secret value.
    pub fn config(&self) -> Result<AwsConfig, String> {
        let mut required = vec![
            ("--aws-region", self.region.as_str()),
            ("--aws-fleet-tag", self.fleet_tag.as_str()),
            ("--aws-pass-role-arn", self.pass_role_arn.as_str()),
            ("--aws-pass-ami", self.pass_ami.as_str()),
            ("--aws-pass-subnet", self.pass_subnet.as_str()),
            ("--aws-fleetd-url", self.fleetd_url.as_str()),
        ];
        if self.agent_pool_url.is_none() {
            required.insert(2, ("--aws-agent-role-arn", self.agent_role_arn.as_str()));
        }
        let missing: Vec<&str> = required
            .into_iter()
            .filter(|(_, value)| value.trim().is_empty())
            .map(|(flag, _)| flag)
            .collect();
        if !missing.is_empty() {
            return Err(format!("missing {}", missing.join(", ")));
        }
        let groups: Vec<&str> = self
            .pass_security_groups
            .iter()
            .map(|item| item.trim())
            .filter(|item| !item.is_empty())
            .collect();
        let security_group = match groups.as_slice() {
            [] => return Err("missing --aws-pass-sg".to_owned()),
            [one] => (*one).to_owned(),
            many => {
                return Err(format!(
                    "--aws-pass-sg takes exactly one security group id (got {})",
                    many.len()
                ));
            }
        };
        let agent_pool_url = match self.agent_pool_url.as_deref() {
            Some(url) => {
                agent_pool::check_url(url, "--aws-agent-pool-url")?;
                Some(url.to_owned())
            }
            None => None,
        };
        let agent_role_arn =
            (!self.agent_role_arn.trim().is_empty()).then(|| self.agent_role_arn.clone());
        let mut config = AwsConfig {
            fleet: self.fleet_tag.clone(),
            region: self.region.clone(),
            pass_ami: self.pass_ami.clone(),
            pass_subnet: self.pass_subnet.clone(),
            pass_security_group: security_group,
            size_map: self.size_map.clone(),
            agent_role_arn,
            agent_pool_url,
            agent_pool_token: self.agent_pool_token.clone(),
            pass_role_arn: Some(self.pass_role_arn.clone()),
            ..AwsConfig::default()
        };
        if let Some(endpoint) = &self.endpoint_override {
            check_endpoint(endpoint)?;
            config.ec2_endpoint = Some(endpoint.clone());
            config.ssm_endpoint = Some(endpoint.clone());
            config.sts_endpoint = Some(endpoint.clone());
        }
        Ok(config)
    }
}

/// Whether `endpoint` is an `http` or `https` URL.
fn check_endpoint(endpoint: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|_| "--aws-endpoint-override is not a valid URL".to_owned())?;
    if matches!(url.scheme(), "http" | "https") {
        Ok(())
    } else {
        Err("--aws-endpoint-override must use http or https".to_owned())
    }
}

impl VmDriverArgs {
    /// Validates the flags and builds the settings of the configured driver.
    ///
    /// # Errors
    ///
    /// A missing or invalid `--aws-*` flag when `--vm-driver aws` is
    /// selected, a malformed or duplicate `--aws-pass-size-map` entry, a bad
    /// `--aws-endpoint-override` or `--aws-agent-pool-url`, or an unreadable
    /// or empty pool token file. The text names the flags and never a secret
    /// value.
    pub(crate) fn settings(
        &self,
        credentials: Option<&Path>,
    ) -> Result<VmDriverSettings, String> {
        let agent_pool_url = non_empty(self.aws_agent_pool_url.as_deref());
        let agent_pool_token = self.pool_token(agent_pool_url.is_some(), credentials)?;
        let aws = AwsSettings {
            region: trimmed(self.aws_region.as_deref()),
            fleet_tag: trimmed(self.aws_fleet_tag.as_deref()),
            agent_role_arn: trimmed(self.aws_agent_role_arn.as_deref()),
            agent_pool_url,
            agent_pool_token,
            pass_role_arn: trimmed(self.aws_pass_role_arn.as_deref()),
            pass_ami: trimmed(self.aws_pass_ami.as_deref()),
            pass_subnet: trimmed(self.aws_pass_subnet.as_deref()),
            pass_security_groups: self
                .aws_pass_sg
                .iter()
                .map(|group| group.trim().to_owned())
                .filter(|group| !group.is_empty())
                .collect(),
            size_map: size_map_of(&self.aws_pass_size_map)?,
            fleetd_url: trimmed(self.aws_fleetd_url.as_deref()),
            endpoint_override: endpoint_of(self.aws_endpoint_override.as_deref())?,
        };
        let settings = VmDriverSettings { kind: self.vm_driver, aws };
        if settings.kind == DriverKind::Aws
            && let Err(e) = settings.aws.config()
        {
            return Err(format!(
                "fleetd: --vm-driver aws: {e}\nhint: give --aws-region, --aws-fleet-tag, \
                 --aws-agent-role-arn (or --aws-agent-pool-url), --aws-pass-role-arn, \
                 --aws-pass-ami, --aws-pass-subnet, --aws-pass-sg and --aws-fleetd-url (the AWS \
                 driver attaches one pass security group)"
            ));
        }
        Ok(settings)
    }

    fn pool_token(
        &self,
        has_pool_url: bool,
        credentials: Option<&Path>,
    ) -> Result<Option<PoolToken>, String> {
        if self.vm_driver != DriverKind::Aws {
            return Ok(None);
        }
        if !has_pool_url {
            if self.aws_agent_pool_token_file.is_some() {
                return Err(
                    "fleetd: --vm-driver aws: --aws-agent-pool-token-file requires \
                     --aws-agent-pool-url\nhint: set --aws-agent-pool-url or omit \
                     --aws-agent-pool-token-file"
                        .to_owned(),
                );
            }
            return Ok(None);
        }
        agent_pool::load_token(self.aws_agent_pool_token_file.as_deref(), credentials)
    }
}

impl Settings {
    /// The configured VM driver: [`Driver::ExeDev`] for `--vm-driver exe-dev`,
    /// or [`Driver::Aws`] for `--vm-driver aws`. The AWS base credentials
    /// come from `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and optional
    /// `AWS_SESSION_TOKEN` when both are set, else from EC2 `IMDSv2`; the
    /// agent and pass role ARNs are then assumed through STS. Secrets are
    /// never logged.
    ///
    /// # Errors
    ///
    /// A required `--aws-*` setting is missing or invalid, one AWS credential
    /// variable is set without the other or is empty or not UTF-8, or the
    /// AWS driver refuses the configuration. The message names the flag or
    /// variable and never a value.
    pub fn driver(&self, clock: Arc<dyn Clock>) -> Result<Driver, String> {
        match self.vm_driver.kind {
            DriverKind::ExeDev => Ok(self.exe_dev_driver()),
            DriverKind::Aws => {
                let config = self.vm_driver.aws.config()?;
                let credentials = optional_env_credentials()?;
                let source = base_source(credentials, config.imds_endpoint.as_deref());
                AwsDriver::with_base_source(config, source, clock)
                    .map(Driver::Aws)
                    .map_err(|e| format!("AWS driver configuration: {e}"))
            }
        }
    }

    /// The AWS driver of these settings, signed with `credentials`.
    ///
    /// # Errors
    ///
    /// A required `--aws-*` setting is missing or invalid, or
    /// [`AwsDriver::new`] refuses the configuration. The message holds no
    /// secret value.
    pub fn aws_driver(
        &self,
        clock: Arc<dyn Clock>,
        credentials: AwsCredentials,
    ) -> Result<AwsDriver, String> {
        let config = self.vm_driver.aws.config()?;
        AwsDriver::new(config, credentials, clock)
            .map_err(|e| format!("AWS driver configuration: {e}"))
    }

    fn exe_dev_driver(&self) -> Driver {
        let exe = ExeApi::new(&self.exe_api_url);
        let proc = ExeApi::named(&self.proc.exe_proc_url, "daffy-exe-proc");
        Driver::ExeDev(ExeDevDriver::new(exe, self.proc.fleet_vm.clone()).with_proc(proc))
    }
}

/// The base credential source: the environment's static credentials when
/// both `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` are set, else
/// EC2 `IMDSv2` at `imds_endpoint` (or [`DEFAULT_IMDS_ENDPOINT`]).
fn base_source(credentials: Option<AwsCredentials>, imds_endpoint: Option<&str>) -> BaseSource {
    if let Some(fixed) = credentials {
        return BaseSource::Static(fixed);
    }
    let endpoint = imds_endpoint.unwrap_or(DEFAULT_IMDS_ENDPOINT).to_owned();
    BaseSource::Imds { endpoint }
}

/// The AWS credentials of fleetd's environment: `Some` when both
/// `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` are set, `None` when
/// neither is. One set without the other is an error. Errors name the
/// variable and never its value.
fn optional_env_credentials() -> Result<Option<AwsCredentials>, String> {
    let access = std::env::var("AWS_ACCESS_KEY_ID");
    let secret = std::env::var("AWS_SECRET_ACCESS_KEY");
    if matches!((&access, &secret), (Err(VarError::NotPresent), Err(VarError::NotPresent))) {
        return Ok(None);
    }
    let session_token = match std::env::var("AWS_SESSION_TOKEN") {
        Ok(token) if !token.trim().is_empty() => Some(token.trim().to_owned()),
        _ => None,
    };
    Ok(Some(AwsCredentials {
        access_key_id: env_value("AWS_ACCESS_KEY_ID", access)?,
        secret_access_key: env_value("AWS_SECRET_ACCESS_KEY", secret)?,
        session_token,
    }))
}

fn env_value(name: &str, value: Result<String, VarError>) -> Result<String, String> {
    match value {
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_owned()),
        Ok(_) => Err(format!("AWS credentials: {name} is empty")),
        Err(VarError::NotPresent) => Err(format!("AWS credentials: {name} is not set")),
        Err(VarError::NotUnicode(_)) => Err(format!("AWS credentials: {name} is not valid UTF-8")),
    }
}

fn driver_kind(s: &str) -> Result<DriverKind, String> {
    match s.trim() {
        "exe-dev" => Ok(DriverKind::ExeDev),
        "aws" => Ok(DriverKind::Aws),
        other => Err(format!("{other}: give exe-dev or aws")),
    }
}

fn size_entry(s: &str) -> Result<(String, String), String> {
    let bad = || format!("{s}: give <size>=<instance type>, for example s=t4g.small");
    let Some((size, instance)) = s.split_once('=') else {
        return Err(bad());
    };
    let (size, instance) = (size.trim(), instance.trim());
    if size.is_empty() || instance.is_empty() {
        return Err(bad());
    }
    if size.contains(char::is_whitespace) || instance.contains(char::is_whitespace) {
        return Err(format!("{s}: no spaces in <size>=<instance type>"));
    }
    Ok((size.to_owned(), instance.to_owned()))
}

fn size_map_of(entries: &[(String, String)]) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (size, instance) in entries {
        let (size, instance) = (size.trim(), instance.trim());
        match map.entry(size.to_owned()) {
            Entry::Occupied(_) => {
                return Err(format!(
                    "fleetd: --aws-pass-size-map names {size} twice\nhint: give each size once, \
                     for example s=t4g.small,m=t4g.medium"
                ));
            }
            Entry::Vacant(slot) => {
                slot.insert(instance.to_owned());
            }
        }
    }
    Ok(map)
}

fn endpoint_of(value: Option<&str>) -> Result<Option<String>, String> {
    let endpoint = trimmed(value);
    if endpoint.is_empty() {
        return Ok(None);
    }
    check_endpoint(&endpoint)?;
    Ok(Some(endpoint))
}

fn non_empty(value: Option<&str>) -> Option<String> {
    let text = trimmed(value);
    if text.is_empty() { None } else { Some(text) }
}

fn trimmed(value: Option<&str>) -> String {
    value.map_or("", str::trim).to_owned()
}
