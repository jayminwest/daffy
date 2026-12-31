use super::*;

fn sample_user_data() -> PassUserData {
    PassUserData {
        schema: USER_DATA_SCHEMA,
        fleet: "example-fleet".into(),
        machine: "example-fleet-r42-pass1".into(),
        role: ROLE_PASS.into(),
        run_id: 42,
        pass: 1,
        fleetd_url: "http://fleet.internal:8081".into(),
        join_token: "test-join-token-value".into(),
        join_expires_at: 1_767_226_200,
        release_tag: "build-0123456789ab".into(),
    }
}

#[test]
fn tag_helpers_follow_contract() {
    assert_eq!(agent_instance_name("demo", "alpha"), "demo-alpha");
    assert_eq!(pass_instance_name("demo", 7, 2), "demo-r7-pass2");

    let agent = agent_tags("demo", "alpha");
    assert!(agent.contains(&(TAG_FLEET.into(), "demo".into())));
    assert!(agent.contains(&(TAG_ROLE.into(), ROLE_AGENT.into())));
    assert!(agent.contains(&(TAG_AGENT.into(), "alpha".into())));
    assert!(agent.contains(&(TAG_NAME.into(), "demo-alpha".into())));

    let pass = pass_tags("demo", 7, 2);
    assert!(pass.contains(&(TAG_FLEET.into(), "demo".into())));
    assert!(pass.contains(&(TAG_ROLE.into(), ROLE_PASS.into())));
    assert!(pass.contains(&(TAG_RUN.into(), "7".into())));
    assert!(pass.contains(&(TAG_PASS.into(), "2".into())));
    assert!(pass.contains(&(TAG_NAME.into(), "demo-r7-pass2".into())));
}

#[test]
fn invariant_6_requires_matching_fleet_and_pass_role() {
    let pass = pass_tags("demo", 1, 1);
    assert!(is_terminatable_pass("demo", &pass));
    assert!(!is_terminatable_pass("other-fleet", &pass));

    let agent = agent_tags("demo", "alpha");
    assert!(!is_terminatable_pass("demo", &agent));

    let missing_role = vec![(TAG_FLEET.into(), "demo".into())];
    assert!(!is_terminatable_pass("demo", &missing_role));

    let missing_fleet = vec![(TAG_ROLE.into(), ROLE_PASS.into())];
    assert!(!is_terminatable_pass("demo", &missing_fleet));
}

#[test]
fn user_data_round_trips_and_redacts_debug() {
    let data = sample_user_data();
    let dbg = format!("{data:?}");
    assert!(!dbg.contains("test-join-token-value"));
    assert!(dbg.contains("<redacted>"));

    let json = data.to_json().unwrap();
    let back = PassUserData::from_json(&json).unwrap();
    assert_eq!(back, data);
}

#[test]
fn user_data_rejects_bad_schema_role_url_and_size() {
    let mut bad = sample_user_data();
    bad.schema = 2;
    assert_eq!(bad.validate(), Err(UserDataError::Schema { found: 2 }));

    let mut bad = sample_user_data();
    bad.role = "agent".into();
    assert_eq!(bad.validate(), Err(UserDataError::Role { found: "agent".into() }));

    let mut bad = sample_user_data();
    bad.fleetd_url = "https://user:pass@fleet.internal:8081".into();
    assert!(matches!(bad.validate(), Err(UserDataError::Field { field: "fleetd_url", .. })));

    let mut bad = sample_user_data();
    bad.fleetd_url = "ftp://fleet.internal:8081".into();
    assert!(matches!(bad.validate(), Err(UserDataError::Field { field: "fleetd_url", .. })));

    let mut bad = sample_user_data();
    bad.run_id = 0;
    assert!(matches!(bad.validate(), Err(UserDataError::Field { field: "run_id", .. })));

    let mut bad = sample_user_data();
    bad.join_token = "x".repeat(USER_DATA_MAX_BYTES);
    assert!(matches!(bad.to_json(), Err(UserDataError::TooLarge { .. })));

    let oversized = " ".repeat(USER_DATA_MAX_BYTES + 1);
    assert!(matches!(PassUserData::from_json(&oversized), Err(UserDataError::TooLarge { .. })));
}

#[test]
fn clear_join_token_empties_token() {
    let mut data = sample_user_data();
    data.clear_join_token();
    assert!(data.join_token.is_empty());
}
