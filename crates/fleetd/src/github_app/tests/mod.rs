//! The App's key, JWT, token cache and records, and `fleetd github-app
//! check`, against [`fake`]. The test key is RFC 9500's `testRSA2048`
//! (section 2.2), a published test key: it signs nothing real.

pub(crate) mod fake;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use base64::Engine as _;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::gateway::backends::Auth;
use daffy_core::{Clock, FakeClock, Timestamp};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use serde_json::Value;

use super::check::{self, first_ref};
use super::tokens::FAIL_TTL;
use super::{
    Config, Key, KeyError, MINT_FAILED, Mint, MintError, REFETCH_AFTER, Scope, Token, Tokens, Use,
    jwt, perms,
};
use crate::feature::BoxFuture;
use crate::features::gateway::auth;
use crate::{Feature, features};

/// RFC 9500, 2.2: `testRSA2048`, PKCS#1 PEM. A test key, never a real one.
pub(crate) const TEST_KEY: &str = include_str!("../testdata/test-key-rfc9500-testRSA2048.pem");

fn key() -> Key {
    Key::from_pem(TEST_KEY).unwrap()
}

fn b64url(part: &str) -> Value {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(part).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn the_jwt_verifies_with_the_test_key_and_lives_nine_minutes() {
    let key = key();
    let now = 1_800_000_000;
    let token = jwt(6_003_610, &key, now).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3, "{token}");
    assert_eq!(b64url(parts[0]), serde_json::json!({"alg": "RS256", "typ": "JWT"}));
    let claims = b64url(parts[1]);
    assert_eq!(claims["iss"], 6_003_610);
    assert_eq!(claims["iat"], now - 60);
    assert_eq!(claims["exp"], now + 540);
    let life = claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap();
    assert!(life <= 600, "GitHub's cap is 10 min: {life}");
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
    let public = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_der());
    let input = format!("{}.{}", parts[0], parts[1]);
    public.verify(input.as_bytes(), &sig).expect("RS256 over header.claims");
    assert!(public.verify(b"other", &sig).is_err(), "a signature of another input fails");
}

/// `der` (PKCS#1 `RSAPrivateKey`) wrapped as PKCS#8 `PrivateKeyInfo`.
fn pkcs8(der: &[u8]) -> Vec<u8> {
    let len = |n: usize| {
        let n = u16::try_from(n).unwrap().to_be_bytes();
        vec![0x82, n[0], n[1]]
    };
    let algorithm: &[u8] =
        &[0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
    let mut octets = vec![0x04];
    octets.extend(len(der.len()));
    octets.extend(der);
    let version: &[u8] = &[0x02, 0x01, 0x00];
    let body: Vec<u8> = [version, algorithm, octets.as_slice()].concat();
    let mut out = vec![0x30];
    out.extend(len(body.len()));
    out.extend(body);
    out
}

#[test]
fn a_key_loads_from_pkcs1_and_pkcs8_and_never_shows_its_bytes() {
    let body: String = TEST_KEY.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(&body).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(pkcs8(&der));
    let pem = format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n");
    let eight = Key::from_pem(&pem).unwrap();
    assert_eq!(eight.public_der(), key().public_der());
    assert!(jwt(1, &eight, 100).is_ok(), "a PKCS#8 key signs");
    let shown = format!("{:?}", key());
    assert_eq!(shown, "Key(<redacted>)");
    let bad = TEST_KEY.replace("MIIEow", "AAAAow");
    for (text, want) in [
        ("not a key", KeyError::NotPem),
        ("-----BEGIN EC PRIVATE KEY-----\nAAAA\n-----END EC PRIVATE KEY-----\n", KeyError::NotPem),
        ("-----BEGIN RSA PRIVATE KEY-----\n!!\n-----END RSA PRIVATE KEY-----\n", KeyError::NotPem),
    ] {
        assert_eq!(Key::from_pem(text).unwrap_err(), want, "{text}");
    }
    let rejected = Key::from_pem(&bad).unwrap_err();
    assert!(matches!(rejected, KeyError::Rejected(_)), "{rejected:?}");
    let shown = format!("{rejected} {rejected:?}");
    assert!(!shown.contains(&body[10..40]), "no key byte in an error: {shown}");
}

#[test]
fn a_missing_key_says_where_it_looked() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(Key::credential(None).unwrap_err(), KeyError::NoCredentials);
    let e = Key::credential(Some(dir.path())).unwrap_err();
    assert!(e.to_string().contains("github-app.pem"), "{e}");
    std::fs::write(dir.path().join("github-app.pem"), TEST_KEY).unwrap();
    assert!(Key::credential(Some(dir.path())).is_ok(), "the key in the credentials directory");
    for e in [KeyError::NoCredentials, KeyError::NotPem, KeyError::Sign] {
        assert!(!e.to_string().is_empty(), "{e:?}");
    }
}

#[test]
fn tokens_and_errors_show_no_secret() {
    let token = Token::new("ghs_secret".into(), Timestamp(5));
    let shown = format!("{token:?}");
    assert!(!shown.contains("ghs_secret") && shown.contains("<redacted>"), "{shown}");
    assert_eq!(token.secret(), "ghs_secret");
    let e = MintError { status: Some(401), message: "'exp' is too far in the future".into() };
    assert!(e.clock_skew(), "{e}");
    assert_eq!(e.to_string(), "GitHub answered 401: 'exp' is too far in the future");
    assert!(super::down_text(&e).ends_with("Check the fleet VM's clock."), "{e}");
    let e = MintError { status: None, message: "cannot reach GitHub".into() };
    assert!(!e.clock_skew(), "no answer is no skew");
    assert_eq!(e.to_string(), "cannot reach GitHub");
    assert_eq!(super::redact("a ghs_x b", &["ghs_x", ""]), "a <redacted> b");
}

#[test]
fn a_git_scope_is_one_repo_with_contents_and_metadata() {
    let read = Scope::git("o/r", false).unwrap();
    assert_eq!((read.owner.as_str(), read.repositories.as_slice()), ("o", &["r".to_owned()][..]));
    assert_eq!(read.permissions, perms(&[("contents", "read"), ("metadata", "read")]));
    assert_eq!(Scope::git("o/r", true).unwrap().permissions["contents"], "write");
    assert_eq!(read.full_names(), ["o/r"]);
    for bad in ["o", "/r", "o/", "o/r/x"] {
        assert_eq!(Scope::git(bad, false), None, "{bad}");
    }
    let gateway = Scope::gateway("o", &perms(&[("issues", "write")]));
    assert!(gateway.repositories.is_empty() && gateway.full_names().is_empty(), "{gateway:?}");
}

/// A mint that counts its calls; each takes 50 ms and lives 1 h.
struct Counting {
    calls: Arc<AtomicU32>,
    fail: Arc<AtomicBool>,
    clock: Arc<FakeClock>,
}

impl Mint for Counting {
    fn mint(&self, _: Use, _: &Scope) -> BoxFuture<Result<Token, MintError>> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let expires_at = Timestamp(self.clock.now().as_millis() + 3_600_000);
        let fail = self.fail.load(Ordering::SeqCst);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if fail {
                return Err(MintError { status: Some(500), message: "boom".into() });
            }
            Ok(Token::new(format!("ghs_{n}"), expires_at))
        })
    }
}

#[tokio::test]
async fn ten_requests_make_one_mint_and_a_stale_token_is_not_used() {
    let clock = Arc::new(FakeClock::new(Timestamp(1_000_000)));
    let (calls, fail) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
    let mint = Counting { calls: calls.clone(), fail: fail.clone(), clock: clock.clone() };
    let tokens = Arc::new(Tokens::new(mint, clock.clone(), Duration::from_mins(10)));
    let scope = Scope::git("o/r", false).unwrap();
    let all: Vec<_> = (0..10)
        .map(|_| {
            let (tokens, scope) = (tokens.clone(), scope.clone());
            tokio::spawn(async move { tokens.get(Use::Git, &scope).await })
        })
        .collect();
    for one in all {
        assert_eq!(one.await.unwrap().unwrap().secret(), "ghs_1");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "single-flight");
    assert_eq!(tokens.cached(), [(scope.clone(), Timestamp(1_000_000 + 3_600_000))]);
    // 49 min later 11 min are left: still used. 51 min: 9 left, a new one.
    clock.advance(Duration::from_mins(49));
    assert_eq!(tokens.get(Use::Git, &scope).await.unwrap().secret(), "ghs_1");
    clock.advance(Duration::from_mins(2));
    assert_eq!(tokens.get(Use::Git, &scope).await.unwrap().secret(), "ghs_2");
    // Another scope has its own token.
    let write = Scope::git("o/r", true).unwrap();
    assert_eq!(tokens.get(Use::Git, &write).await.unwrap().secret(), "ghs_3");
    // A failed mint is remembered for its scope: the next request is the
    // same error, with no second call; after FAIL_TTL the mint runs again.
    clock.advance(Duration::from_mins(51));
    fail.store(true, Ordering::SeqCst);
    let error = tokens.get(Use::Git, &scope).await.unwrap_err();
    assert_eq!(error.status, Some(500));
    assert_eq!(tokens.get(Use::Git, &scope).await.unwrap_err(), error, "cached");
    assert_eq!(tokens.source().calls.load(Ordering::SeqCst), 4, "one mint for the failure");
    fail.store(false, Ordering::SeqCst);
    clock.advance(FAIL_TTL);
    assert_eq!(tokens.get(Use::Git, &scope).await.unwrap().secret(), "ghs_5");
    assert_eq!(tokens.source().calls.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn a_failed_mint_is_remembered_per_scope_until_the_ttl() {
    let clock = Arc::new(FakeClock::new(Timestamp(1_000_000)));
    let (calls, fail) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(true)));
    let mint = Counting { calls: calls.clone(), fail: fail.clone(), clock: clock.clone() };
    let tokens = Tokens::new(mint, clock.clone(), Duration::from_mins(10));
    let scope = Scope::git("o/r", false).unwrap();
    let error = tokens.get(Use::Git, &scope).await.unwrap_err();
    assert_eq!(error.status, Some(500));
    for _ in 0..3 {
        assert_eq!(tokens.get(Use::Git, &scope).await.unwrap_err(), error, "the cached failure");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one mint for the scope");
    // Another scope has its own failure.
    assert!(tokens.get(Use::Git, &Scope::git("o/s", false).unwrap()).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // The TTL elapses on the clock: the mint runs again, and its success
    // replaces the failure.
    clock.advance(FAIL_TTL);
    fail.store(false, Ordering::SeqCst);
    assert_eq!(tokens.get(Use::Git, &scope).await.unwrap().secret(), "ghs_3");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(tokens.get(Use::Git, &scope).await.unwrap().secret(), "ghs_3", "the token");
}

#[test]
fn first_ref_reads_the_first_object_id_of_info_refs() {
    assert_eq!(first_ref(fake::REFS).as_deref(), Some("0123456789abcdef0123456789abcdef01234567"));
    assert_eq!(first_ref(b"001e# service=git-upload-pack\n0000"), None);
    assert_eq!(first_ref(b"zzzz"), None);
    assert_eq!(first_ref(b"0002"), None);
    assert_eq!(first_ref(b"0030"), None);
    assert_eq!(first_ref(b"0009nothex"), None);
}

pub(crate) fn fake_github() -> Arc<fake::Fake> {
    Arc::new(fake::Fake { public: key().public_der().to_vec(), ..fake::Fake::default() })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_check_prints_codes_only_and_revokes_every_token() {
    let fake = fake_github();
    let url = fake::serve(fake.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key.pem");
    std::fs::write(&key, TEST_KEY).unwrap();
    let args = check::Args {
        repo: "o/r".into(),
        app_id: 6_003_610,
        key: None,
        api_url: url.clone(),
        git_url: url.clone(),
        mcp_url: format!("{url}/mcp/"),
    };
    let mut out = Vec::new();
    check::check(&args, &key, &mut out).await.unwrap();
    let out = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[..2], ["key: loaded", "installation: 42"], "{out}");
    assert!(lines[2].starts_with("mint 1: http 201, prefix ghs_: yes, expires in "), "{out}");
    assert_eq!(lines[3], "Q-A mcp initialize: http 200", "{out}");
    assert_eq!(lines[4], "Q-D1 mints 2-5: http 201, http 201, http 201, http 201", "{out}");
    assert_eq!(
        lines[5],
        "Q-D1 rate_limit: http 200, x-ratelimit-limit 5000, x-ratelimit-remaining 4999"
    );
    assert_eq!(lines[6], format!("Q-D2 info/refs: http 200, {} bytes", fake::REFS.len()));
    assert!(
        lines[7].starts_with("Q-D2 fetch: http 200, ") && lines[7].ends_with("revoke: http 204"),
        "{out}"
    );
    assert!(lines[8].starts_with("Q-D2 in-flight fetch completed: yes"), "{out}");
    assert_eq!(lines[9], "Q-D2 revoked token: git info/refs http 401, api http 401 (401 expected)");
    assert_eq!(lines[10], "revoke of mints 2-5: http 204, http 204, http 204, http 204");
    assert_eq!(lines.len(), 11, "{out}");
    assert!(!out.contains("ghs_fake") && !out.contains("eyJ"), "no token or JWT: {out}");
    assert_eq!(fake.revoked.lock().unwrap().len(), 5, "every minted token is revoked");
    assert_eq!(fake.mints.lock().unwrap()[0]["repositories"], serde_json::json!(["r"]));
}

#[tokio::test]
async fn the_check_stops_without_a_key_or_an_installation() {
    let fake = fake_github();
    let url = fake::serve(fake).await;
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key.pem");
    let mut args = check::Args {
        repo: "nobody/r".into(),
        app_id: 1,
        key: None,
        api_url: url.clone(),
        git_url: url.clone(),
        mcp_url: url,
    };
    let mut out = Vec::new();
    let e = check::check(&args, &key, &mut out).await.unwrap_err();
    assert!(e.starts_with("cannot read ") && out.is_empty(), "{e}");
    std::fs::write(&key, TEST_KEY).unwrap();
    let e = check::check(&args, &key, &mut out).await.unwrap_err();
    assert_eq!(e, "installation: http 404");
    args.repo = "o".into();
    let e = check::check(&args, &key, &mut Vec::new()).await.unwrap_err();
    assert_eq!(e, "--repo o: give <owner>/<repo>");
}

#[test]
fn the_subcommand_parses_its_arguments() {
    let run = |args: &[&str]| {
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = crate::run(args, &mut out, &mut err);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    let (code, out, _) = run(&["fleetd", "github-app", "--help"]);
    assert_eq!(code, crate::exit::OK, "{out}");
    assert!(out.contains("check"), "{out}");
    let (code, _, err) = run(&["fleetd", "github-app", "check", "--bogus"]);
    assert_eq!(code, crate::exit::USAGE, "{err}");
    let (code, _, err) = run(&["fleetd", "github-app", "check", "--key", "/nonexistent/key.pem"]);
    assert_eq!(code, crate::exit::ERROR);
    assert!(err.contains("cannot read /nonexistent/key.pem"), "{err}");
}

const FEATURES: &[Feature] = &[features::base::FEATURE, features::github::FEATURE];

fn config(api_url: &str, credentials: Option<&std::path::Path>) -> Config {
    Config {
        app_id: 6_003_610,
        api_url: api_url.to_owned(),
        git_url: api_url.to_owned(),
        refresh_before: Duration::from_mins(10),
        gateway_permissions: perms(&[("issues", "write"), ("metadata", "read")]),
        mcp_hosts: vec!["api.githubcopilot.com".into()],
        credentials: credentials.map(std::path::Path::to_path_buf),
    }
}

const FIRST_MINTED: &str =
    "SELECT payload FROM fleet_events WHERE kind = 'github_token_minted' ORDER BY seq LIMIT 1";

fn count(db: &FleetDb, sql: &str) -> i64 {
    db.db().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The App of `fleet`, once fleetd has loaded its key, for up to 2 s.
async fn wait_app(fleet: &crate::Fleet) -> Option<Arc<super::App>> {
    for _ in 0..200 {
        if let Some(app) = features::github::app(fleet) {
            return Some(app);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    None
}

#[tokio::test(flavor = "multi_thread")]
async fn each_mint_is_a_row_and_an_outage_one_alert() {
    let fake = fake_github();
    let url = fake::serve(fake.clone()).await;
    let (data, creds) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(creds.path().join("github-app.pem"), TEST_KEY).unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut o = crate::tests::options(data.path(), &clock, FEATURES);
    o.settings.github = Some(config(&url, Some(creds.path())));
    let fleetd = crate::start(o).await.unwrap();
    let app = wait_app(fleetd.fleet()).await.expect("the App loads its key at start");
    assert_eq!(app.config().app_id, 6_003_610);
    let token = app.gateway("o").await.unwrap();
    assert_eq!(app.gateway("o").await.unwrap(), token, "cached");
    assert_eq!(fake.mints.lock().unwrap()[0]["permissions"]["issues"], "write");
    let found = app.tokens().source().inner().installations();
    assert_eq!(found, [("o".to_owned(), 42), ("someone-else".to_owned(), 7)]);
    fake.fail.store(true, Ordering::SeqCst);
    let scope = Scope::git("o/r", true).unwrap();
    assert_eq!(app.mint(Use::Git, &scope).await.unwrap_err().status, Some(500));
    let cached = app.mint(Use::Git, &scope).await.unwrap_err();
    assert_eq!(cached.status, Some(500), "the failure is remembered, with no new row");
    clock.advance(FAIL_TTL);
    fake.fail.store(false, Ordering::SeqCst);
    assert!(app.mint(Use::Git, &scope).await.is_ok(), "the outage ends");
    fake.fail.store(true, Ordering::SeqCst);
    let other = Scope::git("o/s", false).unwrap();
    assert!(app.mint(Use::Git, &other).await.is_err(), "a new outage");
    let db = fleetd.fleet().reader().unwrap();
    let kind =
        |k: &str| count(&db, &format!("SELECT COUNT(*) FROM fleet_events WHERE kind = '{k}'"));
    assert_eq!((kind("github_token_minted"), kind("github_mint_failed")), (2, 2));
    let alerts = "SELECT COUNT(*) FROM fleet_events WHERE kind = 'alert' \
                  AND json_extract(payload, '$.code') = 'github_app_down'";
    assert_eq!(count(&db, alerts), 2, "one alert per outage");
    let minted: String = db.db().query_row(FIRST_MINTED, [], |r| r.get(0)).unwrap();
    let minted: Value = serde_json::from_str(&minted).unwrap();
    assert_eq!((minted["use"].as_str(), minted["owner"].as_str()), (Some("gateway"), Some("o")));
    assert_eq!(count(&db, "SELECT COUNT(*) FROM fleet_events WHERE payload LIKE '%ghs_%'"), 0);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_key_fleetd_starts_and_raises_github_app_no_key() {
    let data = tempfile::tempdir().unwrap();
    let mut o = crate::tests::options(data.path(), &Arc::default(), FEATURES);
    o.settings.github = Some(config("http://127.0.0.1:9", None));
    let fleetd = crate::start(o).await.unwrap();
    let sql = "SELECT COUNT(*) FROM fleet_events WHERE kind = 'alert' \
               AND json_extract(payload, '$.code') = 'github_app_no_key'";
    let mut raised = 0;
    for _ in 0..200 {
        raised = count(&fleetd.fleet().reader().unwrap(), sql);
        if raised > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(raised, 1);
    assert!(features::github::app(fleetd.fleet()).is_none(), "no App without a key");
    fleetd.stop().await;
}

#[test]
fn the_github_flags_make_the_config() {
    use clap::Parser;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();
    let parse = |extra: &[&str]| {
        let base = ["fleetd", "--data", data, "--public-url", "https://p.test"];
        let args: Vec<&str> = base.iter().chain(extra).copied().collect();
        crate::Cli::try_parse_from(args)
    };
    let host = || Ok::<_, String>("https://fleet.exe.xyz".to_owned());
    let settings = |extra: &[&str]| crate::settings(&parse(extra).unwrap(), host).unwrap();
    assert_eq!(settings(&[]).github, None, "no App id, no App");
    let config = settings(&[
        "--github-app-id",
        "6003610",
        "--github-api-url",
        "http://gh.test/",
        "--github-mcp-hosts",
        "a.test, ,b.test",
    ])
    .github
    .unwrap();
    assert_eq!((config.app_id, config.api_url.as_str()), (6_003_610, "http://gh.test"));
    assert_eq!(
        (config.git_url.as_str(), config.refresh_before),
        ("https://github.com", Duration::from_mins(10))
    );
    assert_eq!(config.gateway_permissions.len(), 7, "{:?}", config.gateway_permissions);
    assert_eq!(config.gateway_permissions["contents"], "write");
    assert_eq!(config.mcp_hosts, ["a.test", "b.test"]);
    let flags =
        ["--github-app-id", "1", "--github-gateway-permissions", "issues=write, metadata=read"];
    let config = settings(&flags).github.unwrap();
    assert_eq!(config.gateway_permissions, perms(&[("issues", "write"), ("metadata", "read")]));
    for bad in [
        ["--github-gateway-permissions", "issues=admin"],
        ["--github-gateway-permissions", "=read"],
        ["--github-refresh-before", "0s"],
        ["--github-app-id", "x"],
    ] {
        assert!(parse(&bad).is_err(), "{bad:?}");
    }
}

/// Given the App's installations, then the gateway's token is for its one
/// installation, and more than one is refused by name, once a minute.
#[tokio::test]
async fn the_gateway_token_needs_exactly_one_installation() {
    assert_eq!(super::sole(&["o".to_owned()]).unwrap(), "o");
    assert_eq!(super::sole(&[]).unwrap_err().status, Some(404));
    let fake = fake_github();
    let url = fake::serve(fake.clone()).await;
    let github = super::GitHub::new(&url, 6_003_610, key(), Arc::new(FakeClock::default()));
    let two = github.sole_owner().await.unwrap_err();
    assert!(two.message.starts_with("the App has 2 installations (o, someone-else)"), "{two}");
    assert_eq!(github.installation("O").await.unwrap(), fake::INSTALLATION);
    assert_eq!(github.sole_owner().await.unwrap_err(), two, "from memory, within the minute");
    assert_eq!(fake.fetches.load(Ordering::SeqCst), 1, "one ask");
}

/// Given the App has two installations, then `sole_owner` fails and asks
/// GitHub again only after [`REFETCH_AFTER`]: once the operator removes the
/// second installation, the next ask finds one, so the failure clears
/// without a restart.
#[tokio::test]
async fn a_removed_installation_is_noticed_after_the_bound() {
    let fake = fake_github();
    let url = fake::serve(fake.clone()).await;
    let clock = Arc::new(FakeClock::default());
    let github = super::GitHub::new(&url, 6_003_610, key(), clock.clone());
    assert!(github.sole_owner().await.is_err(), "two installations");
    fake.installs.lock().unwrap().retain(|(login, _)| login.as_str() == "O");
    assert!(github.sole_owner().await.is_err(), "the minute keeps the list");
    assert_eq!(fake.fetches.load(Ordering::SeqCst), 1, "one ask a minute");
    clock.advance(REFETCH_AFTER);
    assert_eq!(github.sole_owner().await.unwrap(), "o", "the removal is noticed");
    assert_eq!(fake.fetches.load(Ordering::SeqCst), 2);
}

/// Given GitHub refuses the installation list, then `sole_owner` fails with
/// that answer and keeps it for the bound without asking again; the ask
/// after the bound recovers.
#[tokio::test]
async fn a_refused_installation_list_is_kept_for_the_bound() {
    let fake = fake_github();
    let url = fake::serve(fake.clone()).await;
    let clock = Arc::new(FakeClock::default());
    let github = super::GitHub::new(&url, 6_003_610, key(), clock.clone());
    fake.installs_fail.store(true, Ordering::SeqCst);
    let e = github.sole_owner().await.unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (Some(500), "boom"));
    assert_eq!(github.sole_owner().await.unwrap_err(), e, "the same answer, no ask");
    assert_eq!(fake.fetches.load(Ordering::SeqCst), 1);
    fake.installs_fail.store(false, Ordering::SeqCst);
    fake.installs.lock().unwrap().retain(|(login, _)| login.as_str() == "O");
    clock.advance(REFETCH_AFTER);
    assert_eq!(github.sole_owner().await.unwrap(), "o", "the outage ends");
    assert_eq!(fake.fetches.load(Ordering::SeqCst), 2);
}

/// Given the App has two installations, then the gateway's token fails: a
/// `github_mint_failed` row and one `github_app_down` alert name both logins
/// for the operator, and the text an agent gets names neither.
#[tokio::test(flavor = "multi_thread")]
async fn a_sole_owner_failure_alerts_with_the_logins_and_tells_an_agent_none() {
    let fake = fake_github();
    let url = fake::serve(fake.clone()).await;
    let (data, creds) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(creds.path().join("github-app.pem"), TEST_KEY).unwrap();
    let mut o = crate::tests::options(data.path(), &Arc::new(FakeClock::default()), FEATURES);
    o.settings.github = Some(config(&url, Some(creds.path())));
    let fleetd = crate::start(o).await.unwrap();
    let app = wait_app(fleetd.fleet()).await.expect("the App loads its key at start");
    let e = app.gateway_token().await.unwrap_err();
    assert!(e.message.contains("someone-else"), "the operator's error names both: {e}");
    assert!(app.gateway_token().await.is_err(), "the same failure again");
    assert_eq!(fake.fetches.load(Ordering::SeqCst), 1, "one ask a minute");
    let db = fleetd.fleet().reader().unwrap();
    let count_kind =
        |k: &str| count(&db, &format!("SELECT COUNT(*) FROM fleet_events WHERE kind = '{k}'"));
    assert_eq!(count_kind("github_mint_failed"), 2, "a row a failure");
    let down = "SELECT COUNT(*) FROM fleet_events WHERE kind = 'alert' \
                AND json_extract(payload, '$.code') = 'github_app_down'";
    assert_eq!(count(&db, down), 1, "one alert an outage");
    let payload = |sql: &str| -> String { db.db().query_row(sql, [], |r| r.get(0)).unwrap() };
    let row: Value = serde_json::from_str(&payload(
        "SELECT payload FROM fleet_events WHERE kind = 'github_mint_failed' LIMIT 1",
    ))
    .unwrap();
    assert_eq!(row["use"], "gateway");
    assert!(row["message"].as_str().unwrap().contains("someone-else"), "{row}");
    let alert: Value = serde_json::from_str(&payload(
        "SELECT payload FROM fleet_events WHERE kind = 'alert' \
         AND json_extract(payload, '$.code') = 'github_app_down'",
    ))
    .unwrap();
    let text = alert["text"].as_str().unwrap();
    assert!(text.contains("someone-else") && text.contains("uninstall the others"), "{text}");
    let url = "https://api.githubcopilot.com/mcp/";
    let e = auth::endpoint(fleetd.fleet(), url, Auth::GithubApp).await.unwrap_err();
    assert_eq!(e, MINT_FAILED);
    assert!(!e.contains("someone-else") && !e.contains("installations"), "{e}");
    fleetd.stop().await;
}
