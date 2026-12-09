//! Slack's request signature (`fleetd/slack.md`, "Event requests", step 3):
//! `v0=` and the hex HMAC-SHA256 of `v0:<timestamp>:<raw body>` with the
//! app's signing secret.

use std::fmt::Write as _;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::Timestamp;

/// The largest distance between a request's timestamp and now.
pub const MAX_SKEW: Duration = Duration::from_mins(5);

const BLOCK: usize = 64;

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| k.map(|b| b ^ byte);
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(msg).finalize();
    Sha256::new().chain_update(pad(0x5c)).chain_update(inner).finalize().into()
}

/// The `X-Slack-Signature` of `body` sent at `ts` (unix seconds, as text).
/// Fakes of Slack sign with it.
#[must_use]
pub fn sign(secret: &str, ts: &str, body: &[u8]) -> String {
    let mut base = format!("v0:{ts}:").into_bytes();
    base.extend_from_slice(body);
    let mac = hmac_sha256(secret.as_bytes(), &base);
    let mut out = String::with_capacity(3 + 64);
    out.push_str("v0=");
    for b in mac {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Whether `sig` is Slack's signature of `body` at `ts`, and `ts` is within
/// [`MAX_SKEW`] of `now`. The compare takes the same time for every wrong
/// signature of the right length.
#[must_use]
pub fn verify_signature(secret: &str, ts: &str, body: &[u8], sig: &str, now: Timestamp) -> bool {
    let Ok(secs) = ts.parse::<i64>() else { return false };
    let skew = now.as_millis().saturating_sub(secs.saturating_mul(1000)).unsigned_abs();
    if u128::from(skew) > MAX_SKEW.as_millis() {
        return false;
    }
    let want = sign(secret, ts, body);
    want.len() == sig.len() && want.bytes().zip(sig.bytes()).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().fold(String::new(), |s, b| s + &format!("{b:02x}"));
        assert_eq!(hex, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        // A key longer than the block is hashed first (RFC 4231 case 6).
        let mac =
            hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First");
        let hex: String = mac.iter().fold(String::new(), |s, b| s + &format!("{b:02x}"));
        assert_eq!(hex, "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    }

    const SECRET: &str = "8f742231b10e8888abcd99yyyzzz85a5";
    const TS: &str = "1531420618";
    const BODY: &str = "token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2CERLKJA&user_name=roadrunner&command=%2Fwebhook-collect&text=&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";
    const SIG: &str = "v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503";

    fn at(secs: i64) -> Timestamp {
        Timestamp(secs * 1000)
    }

    #[test]
    fn slacks_documented_example_verifies() {
        assert_eq!(sign(SECRET, TS, BODY.as_bytes()), SIG);
        assert!(verify_signature(SECRET, TS, BODY.as_bytes(), SIG, at(1_531_420_618)));
    }

    #[test]
    fn a_wrong_signature_body_secret_or_time_does_not_verify() {
        let now = at(1_531_420_618);
        assert!(!verify_signature(SECRET, TS, b"other", SIG, now));
        assert!(!verify_signature("other", TS, BODY.as_bytes(), SIG, now));
        assert!(!verify_signature(SECRET, TS, BODY.as_bytes(), &SIG[..10], now));
        assert!(!verify_signature(SECRET, TS, BODY.as_bytes(), "", now));
        assert!(!verify_signature(SECRET, "soon", BODY.as_bytes(), SIG, now));
        // 5 min either way is fine; 6 min old or ahead is not.
        assert!(verify_signature(SECRET, TS, BODY.as_bytes(), SIG, at(1_531_420_618 + 300)));
        assert!(verify_signature(SECRET, TS, BODY.as_bytes(), SIG, at(1_531_420_618 - 300)));
        assert!(!verify_signature(SECRET, TS, BODY.as_bytes(), SIG, at(1_531_420_618 + 360)));
        assert!(!verify_signature(SECRET, TS, BODY.as_bytes(), SIG, at(1_531_420_618 - 360)));
    }
}
