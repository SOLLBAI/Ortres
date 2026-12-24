#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/randomUuid.ts` (13 lines).
//!
//! Declaration: `randomUuidV4`.

/// A random RFC 4122 version-4 UUID, from the system's secure random source.
pub fn random_uuid_v4() -> String {
    uuid::Uuid::new_v4().to_string()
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
