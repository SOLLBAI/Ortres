#![allow(dead_code)]

//! Port of `packages/shared/src/desktopBootstrapToken.ts`.

use sha2::{Digest, Sha256};

/// Accept previous/current windows for token lifetime and the next window for WSL clock lag.
pub const DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS: i64 = 12 * 60 * 60 * 1000;

/// `utf8`.
pub fn utf8(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

/// `windowIndex`: `Math.floor(nowMs / DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS)`.
pub fn window_index(now_ms: i64) -> i64 {
    now_ms.div_euclid(DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS)
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let mut hasher = Sha256::new();
        hasher.update(key);
        let digest = hasher.finalize();
        if let Some(slot) = block.get_mut(..32) {
            slot.copy_from_slice(&digest);
        }
    } else if let Some(slot) = block.get_mut(..key.len()) {
        slot.copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    for byte in &block {
        inner.update([byte ^ 0x36]);
    }
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    for byte in &block {
        outer.update([byte ^ 0x5c]);
    }
    outer.update(inner_digest);
    let outer_digest = outer.finalize();
    let mut result = [0u8; 32];
    result.copy_from_slice(&outer_digest);
    result
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push_str(&format!("{byte:02x}"));
    }
    encoded
}

/// What a server that got `secret` answers to a readiness `challenge` of the app that started it.
pub fn desktop_readiness_proof(secret: &str, challenge: &str) -> String {
    let message = format!("t3-desktop-readiness:{challenge}");
    hex_encode(&hmac_sha256(&utf8(secret), &utf8(&message)))
}

/// `deriveToken`: lowercase hex HMAC-SHA256 of `t3-desktop-bootstrap:{window}`.
pub fn derive_token(secret: &str, window: i64) -> String {
    let message = format!("t3-desktop-bootstrap:{window}");
    hex_encode(&hmac_sha256(&utf8(secret), &utf8(&message)))
}

/// `currentDesktopBootstrapToken`.
pub fn current_desktop_bootstrap_token(secret: &str, now_ms: i64) -> String {
    derive_token(secret, window_index(now_ms))
}

fn timing_safe_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right) {
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

/// `isValidDesktopBootstrapToken`: checks the previous, current and next window.
pub fn is_valid_desktop_bootstrap_token(secret: &str, token: &str, now_ms: i64) -> bool {
    let presented = utf8(token);
    let current = window_index(now_ms);
    for candidate_window in [current - 1, current, current + 1] {
        let expected = utf8(&derive_token(secret, candidate_window));
        if timing_safe_equal(&expected, &presented) {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const SECRET: &str = "desktop-secret";
    const WINDOW: i64 = DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS;

    #[test]
    fn rotates_every_window_and_stays_accepted_for_one_more() {
        let issued_at = 10 * WINDOW + 1;
        let token = current_desktop_bootstrap_token(SECRET, issued_at);
        assert_eq!(
            token,
            "5d78c2ca298011b8e4d1864d152fadd3bc83a0d5432d55cc7e97767a14fa6b02"
        );
        assert_ne!(
            current_desktop_bootstrap_token(SECRET, issued_at + WINDOW),
            token
        );
        assert!(is_valid_desktop_bootstrap_token(SECRET, &token, issued_at));
        assert!(is_valid_desktop_bootstrap_token(
            SECRET,
            &token,
            issued_at + WINDOW
        ));
        assert!(!is_valid_desktop_bootstrap_token(
            SECRET,
            &token,
            issued_at + 2 * WINDOW
        ));
    }

    #[test]
    fn accepts_a_token_from_a_desktop_clock_slightly_ahead_of_the_backend() {
        let desktop_now = 10 * WINDOW + 500;
        let backend_now = 10 * WINDOW - 500;
        let ahead = current_desktop_bootstrap_token(SECRET, desktop_now);
        let too_far_ahead = current_desktop_bootstrap_token(SECRET, desktop_now + WINDOW);
        assert!(is_valid_desktop_bootstrap_token(
            SECRET,
            &ahead,
            backend_now
        ));
        assert!(!is_valid_desktop_bootstrap_token(
            SECRET,
            &too_far_ahead,
            backend_now
        ));
    }

    #[test]
    fn rejects_tokens_derived_from_another_secret() {
        let token = current_desktop_bootstrap_token("other-secret", WINDOW);
        assert!(!is_valid_desktop_bootstrap_token(SECRET, &token, WINDOW));
        assert!(!is_valid_desktop_bootstrap_token(SECRET, "short", WINDOW));

        assert_eq!(DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS, 43_200_000);
        assert_eq!(window_index(WINDOW - 1), 0);
        assert_eq!(window_index(WINDOW), 1);
        assert_eq!(utf8("é"), vec![0xc3, 0xa9]);
        assert_eq!(
            derive_token("other-secret", 100),
            derive_token("other-secret", 100)
        );
    }
}
