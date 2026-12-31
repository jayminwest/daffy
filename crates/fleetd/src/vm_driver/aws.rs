//! `Driver::Aws`: EC2 for durable agent and ephemeral pass instances, SSM
//! Run Command for durable agents (`fleetd/self-hosted.md`, "AWS driver
//! contract (`Driver::Aws`)"). Pure `SigV4` signing is in [`super::aws_sigv4`],
//! the SSM JSON 1.1 wire protocol in [`super::aws_ssm`], the EC2 XML
//! reader in [`super::aws_xml`], and credential acquisition and STS role
//! assumption in [`super::aws_creds`].

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use daffy_core::Clock;
use daffy_core::fleet::vm_driver::{
    AgentVm, CommandOutput, DEFAULT_PASS_INSTANCE_TYPE, PassSpec, PassUserData, PassVm, ROLE_AGENT,
    ROLE_PASS, TAG_AGENT, TAG_FLEET, TAG_NAME, TAG_ROLE, UnitAction, UnitState,
    is_terminatable_pass, pass_tags,
};

use super::aws_creds::{AwsCredentialsProvider, BaseSource, RoleConfig, RoleScope};
use super::aws_launch::{client_token, validate_launch};
use super::aws_sigv4::{AwsCredentials, SignInput, encode_form, host_header, sign_aws_request};
use super::aws_ssm::{
    CONTENT_TYPE, GET_TARGET, Invocation, SEND_TARGET, invocation_body, json_error,
    parse_command_id, parse_invocation, send_command_body,
};
use super::aws_xml::{AwsInstance, parse_error, parse_instances};
use super::{DriverError, VmDriver, parse_systemctl_show, shell_quote};
use crate::exe_api::{SUDO, SW};

/// EC2 Query API version.
const EC2_VERSION: &str = "2016-11-15";
/// EC2 states of a live durable agent or ephemeral pass VM.
const LIVE_STATES: &[&str] = &["pending", "running", "stopping", "stopped"];
/// The `systemctl show` properties of a unit probe.
const SYSTEMCTL_PROPS: &str = "ActiveState,SubState,Result,NRestarts";
/// The form content type of the Query API.
const FORM_TYPE: &str = "application/x-www-form-urlencoded";
/// How long one AWS request may take to connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one AWS request may take in all.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration of the AWS driver. Every AWS-specific value lives here,
/// never in [`VmDriver`]'s types.
#[derive(Debug, Clone)]
pub struct AwsConfig {
    /// Logical fleet name (`daffy:fleet` tag value).
    pub fleet: String,
    /// AWS region, for example `us-east-1`.
    pub region: String,
    /// AMI id of ephemeral pass VMs.
    pub pass_ami: String,
    /// Subnet id where pass VMs launch.
    pub pass_subnet: String,
    /// Security group id of pass VMs.
    pub pass_security_group: String,
    /// EC2 instance type of passes not in [`AwsConfig::size_map`].
    pub pass_instance_type: String,
    /// Logical pass size name to EC2 instance type.
    pub size_map: BTreeMap<String, String>,
    /// IAM role ARN assumed for durable-agent calls; `None` uses the base
    /// credentials.
    pub agent_role_arn: Option<String>,
    /// IAM role ARN assumed for ephemeral-pass calls; `None` uses the base
    /// credentials.
    pub pass_role_arn: Option<String>,
    /// Override of the EC2 endpoint (tests).
    pub ec2_endpoint: Option<String>,
    /// Override of the SSM endpoint (tests).
    pub ssm_endpoint: Option<String>,
    /// Override of the STS endpoint (tests).
    pub sts_endpoint: Option<String>,
    /// Override of the EC2 `IMDSv2` endpoint (tests).
    pub imds_endpoint: Option<String>,
    /// How often `GetCommandInvocation` is polled.
    pub ssm_poll_interval: Duration,
    /// How long an SSM command may take.
    pub ssm_timeout: Duration,
}

impl Default for AwsConfig {
    fn default() -> Self {
        Self {
            fleet: String::new(),
            region: String::new(),
            pass_ami: String::new(),
            pass_subnet: String::new(),
            pass_security_group: String::new(),
            pass_instance_type: DEFAULT_PASS_INSTANCE_TYPE.to_owned(),
            size_map: BTreeMap::new(),
            agent_role_arn: None,
            pass_role_arn: None,
            ec2_endpoint: None,
            ssm_endpoint: None,
            sts_endpoint: None,
            imds_endpoint: None,
            ssm_poll_interval: Duration::from_millis(200),
            ssm_timeout: Duration::from_secs(30),
        }
    }
}

impl AwsConfig {
    fn validate(&self) -> Result<(), DriverError> {
        let fields = [
            ("fleet", &self.fleet),
            ("region", &self.region),
            ("pass_ami", &self.pass_ami),
            ("pass_subnet", &self.pass_subnet),
            ("pass_security_group", &self.pass_security_group),
        ];
        let zero = self.ssm_poll_interval.is_zero() || self.ssm_timeout.is_zero();
        match fields.into_iter().find(|(_, value)| value.trim().is_empty()) {
            Some((name, _)) => Err(DriverError::Config(format!("{name} is empty"))),
            None if zero => Err(DriverError::Config("SSM durations must be over zero".into())),
            None => Ok(()),
        }
    }
}

/// The AWS driver: EC2 for instances, SSM Run Command for durable agents.
#[derive(Clone)]
pub struct AwsDriver {
    /// Boxed to keep the `Driver` enum small (`clippy::large_enum_variant`).
    config: Box<AwsConfig>,
    credentials: AwsCredentialsProvider,
    http: reqwest::Client,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for AwsDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AwsDriver")
            .field("config", &self.config)
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

impl AwsDriver {
    /// A driver for `config` signed with `credentials`; `clock` supplies
    /// the request dates.
    ///
    /// # Errors
    ///
    /// [`DriverError::Config`] when a required field of `config` is empty
    /// or a duration is zero, or when the HTTP client cannot be built.
    pub fn new(
        config: AwsConfig,
        credentials: AwsCredentials,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, DriverError> {
        Self::with_base_source(config, BaseSource::Static(credentials), clock)
    }

    /// A driver for `config` whose base credentials come from `base_source`
    /// and whose per-scope role ARNs are assumed through STS; `clock`
    /// supplies the request dates and credential expiry.
    ///
    /// # Errors
    ///
    /// [`DriverError::Config`] when a required field of `config` is empty
    /// or a duration is zero, or when the HTTP client cannot be built.
    pub fn with_base_source(
        config: AwsConfig,
        base_source: BaseSource,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, DriverError> {
        config.validate()?;
        let policy = reqwest::redirect::Policy::none();
        let built = reqwest::Client::builder()
            .redirect(policy)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build();
        let http = built.map_err(|e| DriverError::Config(format!("HTTP client error: {e}")))?;
        let roles = RoleConfig {
            region: config.region.clone(),
            agent_role_arn: config.agent_role_arn.clone(),
            pass_role_arn: config.pass_role_arn.clone(),
            sts_endpoint: config.sts_endpoint.clone(),
        };
        let provider =
            AwsCredentialsProvider::new(base_source, roles, http.clone(), Arc::clone(&clock));
        Ok(Self { config: Box::new(config), credentials: provider, http, clock })
    }

    fn endpoint(&self, service: &str) -> String {
        let custom = match service {
            "ec2" => self.config.ec2_endpoint.as_ref(),
            _ => self.config.ssm_endpoint.as_ref(),
        };
        let region = &self.config.region;
        custom.cloned().unwrap_or_else(|| format!("https://{service}.{region}.amazonaws.com"))
    }

    fn instance_type(&self, spec: &PassSpec) -> String {
        let size = spec.size.as_deref().unwrap_or_default();
        let mapped = self.config.size_map.get(size);
        mapped.cloned().unwrap_or_else(|| self.config.pass_instance_type.clone())
    }

    async fn post(
        &self,
        scope: RoleScope,
        service: &str,
        params: &[(String, String)],
    ) -> Result<String, DriverError> {
        let creds = self.credentials.credentials_for(scope).await?;
        let body = encode_form(params);
        let endpoint = self.endpoint(service);
        let url = reqwest::Url::parse(&endpoint)
            .map_err(|e| DriverError::Config(format!("bad {service} endpoint: {e}")))?;
        let host = host_header(&url);
        let path = url.path();
        let region = &self.config.region;
        let unix_secs = self.clock.now().as_millis().div_euclid(1000);
        let input = SignInput::post(&host, path, region, service, body.as_bytes(), unix_secs);
        let headers = sign_aws_request(&input, &creds);
        let mut request = self.http.post(url).header("content-type", FORM_TYPE);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        send_text(request.body(body), service).await
    }

    async fn post_json(
        &self,
        scope: RoleScope,
        service: &str,
        target: &str,
        payload: &serde_json::Value,
    ) -> Result<String, DriverError> {
        let creds = self.credentials.credentials_for(scope).await?;
        let body = serde_json::to_vec(payload)
            .map_err(|e| DriverError::Config(format!("bad {service} payload: {e}")))?;
        let endpoint = self.endpoint(service);
        let url = reqwest::Url::parse(&endpoint)
            .map_err(|e| DriverError::Config(format!("bad {service} endpoint: {e}")))?;
        let host = host_header(&url);
        let region = &self.config.region;
        let unix_secs = self.clock.now().as_millis().div_euclid(1000);
        let extra = [("x-amz-target", target)];
        let input = SignInput::post(&host, url.path(), region, service, &body, unix_secs)
            .with_headers(&extra);
        let headers = sign_aws_request(&input, &creds);
        let mut request = self.http.post(url).header("content-type", CONTENT_TYPE);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        send_text(request.body(body), service).await
    }

    async fn describe_by_tags(
        &self,
        scope: RoleScope,
        role: &str,
        states: &[&str],
    ) -> Result<Vec<AwsInstance>, DriverError> {
        let mut params = vec![
            ("Action".to_owned(), "DescribeInstances".to_owned()),
            ("Version".to_owned(), EC2_VERSION.to_owned()),
            ("Filter.1.Name".to_owned(), format!("tag:{TAG_FLEET}")),
            ("Filter.1.Value.1".to_owned(), self.config.fleet.clone()),
            ("Filter.2.Name".to_owned(), format!("tag:{TAG_ROLE}")),
            ("Filter.2.Value.1".to_owned(), role.to_owned()),
        ];
        if !states.is_empty() {
            params.push(("Filter.3.Name".to_owned(), "instance-state-name".to_owned()));
            for (i, name) in states.iter().enumerate() {
                params.push((format!("Filter.3.Value.{}", i + 1), String::from(*name)));
            }
        }
        let xml = self.post(scope, "ec2", &params).await?;
        parse_instances(&xml).map_err(DriverError::Parse)
    }

    async fn run_command(&self, agent: &str, command: &str) -> Result<CommandOutput, DriverError> {
        let listed = self.list_agents().await?;
        let Some(vm) = listed.into_iter().find(|vm| vm.name == agent) else {
            return Err(DriverError::Api {
                code: "AgentNotFound".to_owned(),
                message: format!("no agent VM named {agent}"),
            });
        };
        let id = self.send_command(&vm.instance_id, command).await?;
        self.wait_invocation(&id, &vm.instance_id).await
    }

    async fn run_ok(&self, agent: &str, command: &str) -> Result<String, DriverError> {
        let output = self.run_command(agent, command).await?;
        if output.code != 0 {
            return Err(DriverError::Command { code: output.code, stderr: output.stderr });
        }
        Ok(output.stdout)
    }

    async fn send_command(&self, instance_id: &str, command: &str) -> Result<String, DriverError> {
        let payload = send_command_body(instance_id, command);
        let text = self.post_json(RoleScope::Agent, "ssm", SEND_TARGET, &payload).await?;
        parse_command_id(&text)
    }

    async fn get_invocation(
        &self,
        command_id: &str,
        instance_id: &str,
    ) -> Result<Invocation, DriverError> {
        let payload = invocation_body(command_id, instance_id);
        let text = self.post_json(RoleScope::Agent, "ssm", GET_TARGET, &payload).await?;
        parse_invocation(&text)
    }

    async fn wait_invocation(
        &self,
        command_id: &str,
        instance_id: &str,
    ) -> Result<CommandOutput, DriverError> {
        let deadline = tokio::time::Instant::now() + self.config.ssm_timeout;
        let poll = async {
            loop {
                match self.get_invocation(command_id, instance_id).await {
                    Ok(invocation) => {
                        if let Some(output) = finished(invocation)? {
                            return Ok(output);
                        }
                    }
                    Err(DriverError::Api { code, .. }) if code == "InvocationDoesNotExist" => {}
                    Err(error) => return Err(error),
                }
                tokio::time::sleep(self.config.ssm_poll_interval).await;
            }
        };
        let timed = tokio::time::timeout_at(deadline, poll).await;
        timed.unwrap_or_else(|_| {
            let message = format!("SSM command {command_id} on {instance_id} timed out");
            Err(DriverError::Timeout(message))
        })
    }
}

impl VmDriver for AwsDriver {
    async fn list_agents(&self) -> Result<Vec<AgentVm>, DriverError> {
        let instances = self.describe_by_tags(RoleScope::Agent, ROLE_AGENT, LIVE_STATES).await?;
        Ok(instances.into_iter().filter_map(agent_vm).collect())
    }

    async fn unit_status(&self, agent: &str, unit: &str) -> Result<UnitState, DriverError> {
        let quoted = shell_quote(unit);
        let command = format!("{SUDO} -n {SW}/systemctl show {quoted} -p {SYSTEMCTL_PROPS}");
        Ok(parse_systemctl_show(&self.run_ok(agent, &command).await?))
    }

    async fn unit_action(
        &self,
        agent: &str,
        unit: &str,
        action: UnitAction,
    ) -> Result<(), DriverError> {
        let verb = action.as_str();
        let quoted = shell_quote(unit);
        let command = format!("{SUDO} -n {SW}/systemctl {verb} {quoted}");
        self.run_ok(agent, &command).await.map(|_| ())
    }

    async fn journal_tail(
        &self,
        agent: &str,
        unit: &str,
        lines: u32,
    ) -> Result<String, DriverError> {
        let quoted = shell_quote(unit);
        let command = format!("{SW}/journalctl -u {quoted} -n {lines} -o cat");
        self.run_ok(agent, &command).await
    }

    async fn files_command(
        &self,
        agent: &str,
        args: &[String],
    ) -> Result<CommandOutput, DriverError> {
        let quoted: Vec<String> = args.iter().map(|arg| shell_quote(arg.as_str())).collect();
        let command = format!("{SUDO} -n -u agent {SW}/daffy files {}", quoted.join(" "));
        self.run_command(agent, &command).await
    }

    async fn launch_pass(
        &self,
        spec: &PassSpec,
        user_data: &PassUserData,
    ) -> Result<PassVm, DriverError> {
        validate_launch(&self.config.fleet, spec, user_data)?;
        let json = user_data
            .to_json()
            .map_err(|e| DriverError::Config(format!("invalid pass user_data: {e}")))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
        let mut params = vec![
            ("Action".to_owned(), "RunInstances".to_owned()),
            ("Version".to_owned(), EC2_VERSION.to_owned()),
            ("ClientToken".to_owned(), client_token(&spec.machine)),
            ("ImageId".to_owned(), self.config.pass_ami.clone()),
            ("InstanceType".to_owned(), self.instance_type(spec)),
            ("MinCount".to_owned(), "1".to_owned()),
            ("MaxCount".to_owned(), "1".to_owned()),
            ("SubnetId".to_owned(), self.config.pass_subnet.clone()),
            ("SecurityGroupId.1".to_owned(), self.config.pass_security_group.clone()),
            ("MetadataOptions.HttpEndpoint".to_owned(), "enabled".to_owned()),
            ("MetadataOptions.HttpTokens".to_owned(), "required".to_owned()),
            ("MetadataOptions.HttpPutResponseHopLimit".to_owned(), "1".to_owned()),
            ("UserData".to_owned(), encoded),
            ("TagSpecification.1.ResourceType".to_owned(), "instance".to_owned()),
        ];
        let mut tags = pass_tags(&self.config.fleet, spec.run_id, spec.pass);
        if let Some((_, name)) = tags.iter_mut().find(|(key, _)| key == TAG_NAME) {
            spec.machine.clone_into(name);
        }
        for (idx, (key, value)) in tags.into_iter().enumerate() {
            let n = idx + 1;
            params.push((format!("TagSpecification.1.Tag.{n}.Key"), key));
            params.push((format!("TagSpecification.1.Tag.{n}.Value"), value));
        }
        let xml = self.post(RoleScope::Pass, "ec2", &params).await?;
        let mut created = parse_instances(&xml).map_err(DriverError::Parse)?;
        let Some(instance) = created.pop() else {
            return Err(DriverError::Parse("RunInstances returned no instance".into()));
        };
        Ok(PassVm {
            machine: spec.machine.clone(),
            instance_id: instance.instance_id,
            state: instance.state,
            tags: instance.tags,
        })
    }

    async fn list_passes(&self) -> Result<Vec<PassVm>, DriverError> {
        let instances = self.describe_by_tags(RoleScope::Pass, ROLE_PASS, LIVE_STATES).await?;
        Ok(instances.into_iter().filter_map(pass_vm).collect())
    }

    async fn terminate_pass(&self, instance_id: &str) -> Result<(), DriverError> {
        if instance_id.trim().is_empty() {
            return Err(DriverError::Refused("instance id is empty".into()));
        }
        let lookup = vec![
            ("Action".to_owned(), "DescribeInstances".to_owned()),
            ("Version".to_owned(), EC2_VERSION.to_owned()),
            ("InstanceId.1".to_owned(), instance_id.to_owned()),
        ];
        let xml = self.post(RoleScope::Pass, "ec2", &lookup).await?;
        let mut found = parse_instances(&xml).map_err(DriverError::Parse)?;
        let Some(target) = found.pop().filter(|_| found.is_empty()) else {
            return Err(DriverError::Refused(format!("no instance {instance_id}")));
        };
        if !is_terminatable_pass(&self.config.fleet, &target.tags) {
            return Err(DriverError::Refused(format!(
                "refusing to terminate {instance_id}: not a pass instance of fleet {}",
                self.config.fleet
            )));
        }
        let params = vec![
            ("Action".to_owned(), "TerminateInstances".to_owned()),
            ("Version".to_owned(), EC2_VERSION.to_owned()),
            ("InstanceId.1".to_owned(), instance_id.to_owned()),
        ];
        self.post(RoleScope::Pass, "ec2", &params).await?;
        Ok(())
    }
}

/// Sends `request` and returns its body text; a non-2xx answer becomes
/// [`DriverError::Api`].
///
/// # Errors
///
/// [`DriverError::Transport`] when the request fails, or [`DriverError::Api`]
/// when the answer is not a success.
pub(super) async fn send_text(
    request: reqwest::RequestBuilder,
    what: &str,
) -> Result<String, DriverError> {
    let response = request.send().await.map_err(|e| transport(what, e))?;
    let status = response.status();
    let text = response.text().await.map_err(|e| transport(what, e))?;
    if status.is_success() { Ok(text) } else { Err(api_error(status.as_u16(), &text)) }
}

fn transport(service: &str, error: reqwest::Error) -> DriverError {
    DriverError::Transport(format!("{service} request failed: {}", error.without_url()))
}

fn api_error(status: u16, text: &str) -> DriverError {
    let (code, message) = json_error(text)
        .or_else(|| parse_error(text))
        .unwrap_or_else(|| (format!("http_{status}"), text.trim().chars().take(300).collect()));
    DriverError::Api { code, message }
}

fn agent_vm(instance: AwsInstance) -> Option<AgentVm> {
    let name = tag_value(&instance.tags, TAG_AGENT)?.to_owned();
    Some(AgentVm { name, state: instance.state, instance_id: instance.instance_id })
}

fn pass_vm(instance: AwsInstance) -> Option<PassVm> {
    let machine = tag_value(&instance.tags, TAG_NAME)?.to_owned();
    let tags = instance.tags;
    Some(PassVm { machine, instance_id: instance.instance_id, state: instance.state, tags })
}

fn tag_value<'a>(tags: &'a [(String, String)], key: &str) -> Option<&'a str> {
    tags.iter().find(|(name, _)| name.as_str() == key).map(|(_, v)| v.as_str())
}

fn finished(invocation: Invocation) -> Result<Option<CommandOutput>, DriverError> {
    let code = match invocation.status.as_str() {
        "Pending" | "InProgress" | "Delayed" | "Cancelling" => return Ok(None),
        "Success" => invocation.response_code.unwrap_or(0),
        "Failed" | "Cancelled" | "TimedOut" => invocation.response_code.unwrap_or(1),
        other => return Err(DriverError::Parse(format!("unknown SSM status {other:?}"))),
    };
    Ok(Some(CommandOutput { code, stdout: invocation.stdout, stderr: invocation.stderr }))
}
