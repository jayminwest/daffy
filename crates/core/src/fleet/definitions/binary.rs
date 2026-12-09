//! The binary check of `daffy def push` (`fleetd/definitions.md`,
//! "Failures"): a field that an agent's binary does not know makes the
//! definition not valid there. Ship fields with O13: the agent binary
//! first, then the definition.

/// The version of a binary string such as `agentd 0.1.0 (a1b2c3d4e5f6)` or
/// `fleetd 0.2.0`: the first word that is three numbers with dots, and
/// whether it is a release. A pre-release (`0.2.0-rc.1`) sorts before its
/// release; two pre-releases of one version are equal. Build metadata
/// (`+meta`) is ignored.
#[must_use]
pub fn semver(binary: &str) -> Option<(u64, u64, u64, bool)> {
    binary.split_whitespace().find_map(|word| {
        let word = word.split('+').next()?;
        let (core, release) = match word.split_once('-') {
            Some((core, _)) => (core, false),
            None => (word, true),
        };
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let v = (parts.next()??, parts.next()??, parts.next()??, release);
        parts.next().is_none().then_some(v)
    })
}

/// The warning for a push to `agent` when the binary it last started with
/// (`running`, from `agentd_started` in its replica) is older than
/// `fleetd`'s. `None` when it is not older, or either version is unknown.
#[must_use]
pub fn older_binary(agent: &str, running: &str, fleetd: &str) -> Option<String> {
    (semver(running)? < semver(fleetd)?).then(|| {
        format!(
            "{agent} runs {running}, older than {fleetd}: a field that binary does not know \
             makes it raise definition_invalid and keep its last definition. Deploy the new \
             build to {agent} first (daffy-deploy), then push."
        )
    })
}
