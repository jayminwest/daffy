//! `OPENROUTER_API_KEY` is read once and removed from the environment. This
//! binary holds one test, so no other thread touches the environment.

use daffy_core::provider::{ApiKey, KEY_VAR};

#[test]
#[expect(
    unsafe_code,
    reason = "set_var and take_from_env need a single-threaded process; this binary has one test"
)]
fn the_key_is_taken_and_no_child_process_sees_it() {
    let secret = "sk-or-test-0123456789";
    // SAFETY: this test is the only thread of this binary that runs.
    unsafe { std::env::set_var(KEY_VAR, secret) };
    // SAFETY: as above.
    let key = unsafe { ApiKey::take_from_env() }.unwrap();
    assert!(!format!("{key:?}").contains(secret));
    assert!(std::env::var_os(KEY_VAR).is_none());
    let env = std::process::Command::new("env").output().unwrap();
    assert!(!String::from_utf8_lossy(&env.stdout).contains(secret));

    // SAFETY: as above.
    let err = unsafe { ApiKey::take_from_env() }.unwrap_err();
    assert_eq!(err.code(), "not_found");
    assert!(err.hint().unwrap().contains(KEY_VAR));
}
