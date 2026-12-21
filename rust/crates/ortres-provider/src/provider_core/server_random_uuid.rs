#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/randomUuid.ts` (13 lines).
//!
//! Declaration: `randomUuidV4`.

/// A random RFC 4122 version-4 UUID from 16 random bytes.
pub fn random_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[cfg(unix)]
fn fill_random(bytes: &mut [u8]) {
    use std::io::Read;
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        let _ = file.read_exact(bytes);
    }
}

#[cfg(not(unix))]
fn fill_random(bytes: &mut [u8]) {
    // Fallback mixing time, pid and a counter; only used where /dev/urandom is unavailable.
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut state = STATE
        .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::SeqCst)
        .wrapping_add(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
        )
        .wrapping_add((std::process::id() as u64) << 32);
    for byte in bytes {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes()[7];
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn generates_rfc4122_v4_uuids() {
        let uuid = random_uuid_v4();
        assert_eq!(uuid.len(), 36);
        let bytes: Vec<&str> = uuid.split('-').collect();
        assert_eq!(bytes.len(), 5);
        assert_eq!(bytes[0].len(), 8);
        assert!(bytes[2].starts_with('4'), "{uuid}");
        assert!(matches!(
            bytes[3].chars().next(),
            Some('8' | '9' | 'a' | 'b')
        ));
        assert!(uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert_ne!(random_uuid_v4(), random_uuid_v4());
    }
}
