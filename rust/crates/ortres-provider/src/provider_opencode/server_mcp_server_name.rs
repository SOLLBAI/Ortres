#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/mcpServerName.ts`.

use sha2::{Digest, Sha256};

const T3_CODE_PREFIX: &str = "t3-code-";
const MAX_SERVER_NAME_LENGTH: usize = 64;
const HASH_PREFIX_LENGTH: usize = 16;

fn sanitize_thread_id(thread_id: &str) -> String {
    thread_id
        .encode_utf16()
        .map(|unit| match char::from_u32(u32::from(unit)) {
            Some(character)
                if character.is_ascii_alphanumeric() || character == '_' || character == '-' =>
            {
                character
            }
            _ => '_',
        })
        .collect()
}

/// The thread's T3 MCP server name on a shared OpenCode server. OpenCode hides tools for names over
/// 64 chars and rejects names over 100; hash long thread IDs.
pub fn t3_mcp_server_name(thread_id: &str) -> String {
    let name = format!("{T3_CODE_PREFIX}{}", sanitize_thread_id(thread_id));
    if name.encode_utf16().count() <= MAX_SERVER_NAME_LENGTH {
        return name;
    }
    let digest = format!("{:x}", Sha256::digest(thread_id.as_bytes()));
    let short: String = digest.chars().take(HASH_PREFIX_LENGTH).collect();
    format!("{T3_CODE_PREFIX}{short}")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn keeps_a_short_thread_server_name() {
        assert_eq!(t3_mcp_server_name("thread-1"), "t3-code-thread-1");
    }

    #[test]
    fn replaces_disallowed_utf16_code_units_with_underscores() {
        assert_eq!(t3_mcp_server_name("thread:1/x"), "t3-code-thread_1_x");
        assert_eq!(t3_mcp_server_name("a😀b"), "t3-code-a__b");
    }

    #[test]
    fn hashes_names_longer_than_64_utf16_units() {
        let at_limit = "a".repeat(56);
        assert_eq!(t3_mcp_server_name(&at_limit), format!("t3-code-{at_limit}"));
        let over_limit = "a".repeat(57);
        assert_eq!(t3_mcp_server_name(&over_limit), "t3-code-f13b2d724659eb3b");
    }
}
