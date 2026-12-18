#![allow(dead_code)]

//! Rotating desktop bootstrap tokens, ported from `packages/shared/src/desktopBootstrapToken.ts`
//! (#1137). `PairingGrantStore` accepts these as `desktop-bootstrap` credentials when the
//! desktop app hands the server a `desktopBootstrapSecret`.
//!
//! A token is `hex(HMAC-SHA256(secret, "t3-desktop-bootstrap:<window>"))`, where `window` is
//! the 12-hour window the time falls in. The previous, current and next windows are accepted.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

/// `DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS`.
pub const DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS: i64 = 12 * 60 * 60 * 1000;

fn window_index(now_ms: i64) -> i64 {
    now_ms.div_euclid(DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS)
}

/// `deriveToken`. `None` for an empty secret, where Node's `Mac.key` dies; no token is valid
/// then.
fn derive_token(secret: &str, window: i64) -> Option<String> {
    if secret.is_empty() {
        return None;
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(format!("t3-desktop-bootstrap:{window}").as_bytes());
    Some(hex::encode(mac.finalize().into_bytes()))
}

/// `currentDesktopBootstrapToken`.
pub fn current_desktop_bootstrap_token(secret: &str, now_ms: i64) -> Option<String> {
    derive_token(secret, window_index(now_ms))
}

/// `isValidDesktopBootstrapToken`: the token of the previous, current or next window, compared
/// in constant time as UTF-8 bytes.
pub fn is_valid_desktop_bootstrap_token(secret: &str, token: &str, now_ms: i64) -> bool {
    let presented = token.as_bytes();
    let current = window_index(now_ms);
    let mut valid = false;
    for window in [current - 1, current, current + 1] {
        let Some(expected) = derive_token(secret, window) else {
            return false;
        };
        // Lengths differ only for a malformed token; `ct_eq` is false then.
        valid |= bool::from(expected.as_bytes().ct_eq(presented));
    }
    valid
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn matches_node_for_every_recorded_token() {
        let raw = include_str!("../../../../fixtures/auth/environment-auth.json");
        let fixture: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
        assert_eq!(
            fixture["windowMs"].as_i64(),
            Some(DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS)
        );
        let cases = fixture["desktopBootstrap"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(cases.len() > 25, "fixture has {} cases", cases.len());
        let mut checked = 0;
        for case in &cases {
            let secret = case["secret"].as_str().unwrap_or("");
            let Some(now) = case["nowMs"].as_i64() else {
                panic!("bad nowMs in {case}");
            };
            if case["dies"] == true {
                assert_eq!(current_desktop_bootstrap_token(secret, now), None);
                assert!(!is_valid_desktop_bootstrap_token(secret, "abc", now));
                continue;
            }
            assert_eq!(
                current_desktop_bootstrap_token(secret, now).as_deref(),
                case["current"].as_str(),
                "{case}"
            );
            for check in case["checks"].as_array().cloned().unwrap_or_default() {
                let token = check["token"].as_str().unwrap_or("");
                if let Some(offset) = check["offsetWindows"].as_i64() {
                    let at = now + offset * DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS;
                    assert_eq!(
                        current_desktop_bootstrap_token(secret, at).as_deref(),
                        Some(token),
                        "{check}"
                    );
                }
                assert_eq!(
                    is_valid_desktop_bootstrap_token(secret, token, now),
                    check["valid"] == true,
                    "{case} {check}"
                );
                checked += 1;
            }
        }
        assert!(checked > 200, "checked {checked}");
    }

    #[test]
    fn refuses_another_secrets_token() {
        let now = 10 * DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS + 1;
        let Some(token) = current_desktop_bootstrap_token("secret-a", now) else {
            panic!("token");
        };
        assert!(is_valid_desktop_bootstrap_token("secret-a", &token, now));
        assert!(!is_valid_desktop_bootstrap_token("secret-b", &token, now));
    }
}
