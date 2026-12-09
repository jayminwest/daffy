// `DAFFY_COMMIT` for `fleetd --version` and `fleetd_started`: agentd's
// build script, so both binaries print `<semver> (<sha12>)` of one build.
include!("../agentd/build.rs");
