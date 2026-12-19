#![allow(dead_code)]
//! Port of packages/source-control-core/src/server/pullRequestUtils.ts 24 lines
//! Declarations: trimOptionalString, isCommitSha, toIsoUtc, normalizeRefName, normalizeHost
//! This file exists in repo but reimplemented with exact strings

pub fn trim_optional_string(value: Option<&str>) -> Option<String> {
    match value {
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => None,
    }
}

pub fn trim_optional_string_owned(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn is_commit_sha(value: &str) -> bool {
    // /^[0-9a-f]{4,40}$/i - avoid unwrap
    value.len() >= 4 && value.len() <= 40 && value.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn to_iso_utc(value: &str) -> String {
    let trimmed = value.trim();
    // Parse ISO date and format with milliseconds .000Z like TS DateTime.toParts -> formatIso
    // Regex to capture: YYYY-MM-DDTHH:MM:SS[.mmm]Z
    // Avoid unwrap by using static regex via lazy cell or manual parsing
    // Manual parsing to avoid Regex unwrap issue
    if trimmed.ends_with('Z') && trimmed.contains('T') {
        // Find dot before Z
        if let Some(dot_pos) = trimmed[..trimmed.len() - 1].rfind('.') {
            let base_end = dot_pos;
            let millis_part = &trimmed[dot_pos + 1..trimmed.len() - 1];
            if millis_part.chars().all(|c| c.is_ascii_digit()) {
                let base = &trimmed[..base_end];
                let millis_padded = if millis_part.len() >= 3 {
                    millis_part[..3].to_string()
                } else {
                    format!("{millis_part:0<3}")
                };
                return format!("{base}.{millis_padded}Z");
            }
        } else {
            // No dot, add .000
            let base = &trimmed[..trimmed.len() - 1];
            // Validate base format YYYY-MM-DDTHH:MM:SS
            if base.len() == 19 {
                return format!("{base}.000Z");
            }
        }
    }
    trimmed.to_string()
}

pub fn normalize_ref_name(value: &str) -> String {
    // Strip refs/heads/ or refs/tags/ prefix
    let trimmed = value.trim();
    if let Some(stripped) = trimmed.strip_prefix("refs/heads/") {
        return stripped.to_string();
    }
    if let Some(stripped) = trimmed.strip_prefix("refs/tags/") {
        return stripped.to_string();
    }
    trimmed.to_string()
}

pub fn normalize_host(value: &str) -> String {
    value.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_optional_string_trims_and_returns_none_for_empty() {
        assert_eq!(
            trim_optional_string(Some("  value  ")),
            Some("value".to_string())
        );
        assert_eq!(trim_optional_string(Some("   ")), None);
        assert_eq!(trim_optional_string(None), None);
    }

    #[test]
    fn is_commit_sha_checks_hex_length() {
        assert!(is_commit_sha("abc1234"));
        assert!(is_commit_sha("ABCDEF1234567890abcdef1234567890ABCDEF12"));
        assert!(!is_commit_sha("xyz"));
        assert!(!is_commit_sha(""));
    }

    #[test]
    fn normalize_ref_name_strips_refs_prefix() {
        assert_eq!(normalize_ref_name("refs/heads/main"), "main");
        assert_eq!(normalize_ref_name("refs/tags/v1.0"), "v1.0");
        assert_eq!(normalize_ref_name("main"), "main");
    }

    #[test]
    fn normalize_host_lowercases() {
        assert_eq!(normalize_host(" GitHub.COM "), "github.com");
    }
}
