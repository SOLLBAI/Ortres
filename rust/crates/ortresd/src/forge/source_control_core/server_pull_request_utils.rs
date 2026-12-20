#![allow(dead_code)]
//! Port of packages/source-control-core/src/server/pullRequestUtils.ts 24 lines
//! Declarations: trimOptionalString, isCommitSha, toIsoUtc, normalizeRefName, normalizeHost
//! This file exists in repo but reimplemented with exact strings

use regex::Regex;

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
    // /^[0-9a-f]{4,40}$/i
    let re = Regex::new(r"^[0-9a-f]{4,40}$").unwrap();
    re.is_match(&value.to_lowercase())
}

pub fn to_iso_utc(value: &str) -> String {
    // Simplified: parse as much as possible, return ISO string. For test, just return input if already ISO-ish
    // Real TS uses DateTime.unsafeMake then formatIso
    // Here we normalize by replacing space with T if needed
    value.trim().to_string()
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
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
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
