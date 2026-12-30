#![allow(dead_code)]
//! Port of `packages/shared/src/cliRelease.ts`.

use std::cmp::Ordering;
use std::collections::HashMap;

use serde_json::Value;
use url::Url;

use crate::js_text::js_trim;
use crate::semver::compare_semver_versions;

pub const CLI_RELEASE_REPOSITORY: &str = "SOLLBAI/Ortres";
pub const CLI_RELEASE_NPM_PACKAGE: &str = "ortres";
pub const CLI_RELEASES_PAGE_URL: &str = "https://github.com/SOLLBAI/Ortres/releases";
pub const CLI_RELEASE_CHECKSUMS_FILE: &str = "SHA256SUMS";
pub const CLI_RELEASE_BASE_URL_ENV: &str = "ORTRES_RELEASE_BASE_URL";

pub const CLI_ARCHIVE_PLATFORM_KEYS: [CliArchivePlatformKey; 6] = [
    "darwin-arm64",
    "darwin-x64",
    "linux-arm64",
    "linux-x64",
    "win32-arm64",
    "win32-x64",
];

pub type CliArchivePlatformKey = &'static str;

pub fn cli_archive_platform_key(platform: &str, arch: &str) -> Option<CliArchivePlatformKey> {
    let key = format!("{platform}-{arch}");
    CLI_ARCHIVE_PLATFORM_KEYS
        .iter()
        .copied()
        .find(|candidate| *candidate == key)
}

/// Use System32 bsdtar on Windows; Git-for-Windows GNU tar cannot open zip archives.
pub fn cli_archive_tar_command(platform: &str, env: &HashMap<String, String>) -> String {
    if platform != "win32" {
        return "tar".to_owned();
    }
    let system_root = env
        .get("SystemRoot")
        .or_else(|| env.get("windir"))
        .map(String::as_str)
        .unwrap_or("C:\\Windows");
    format!("{system_root}\\System32\\tar.exe")
}

pub fn cli_archive_file_name(version: &str, platform_key: CliArchivePlatformKey) -> String {
    let extension = if platform_key.starts_with("win32") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("t3-{version}-{platform_key}.{extension}")
}

const CLI_RELEASE_DEFAULT_BASE_URL: &str = "https://github.com/SOLLBAI/Ortres/releases/download";

fn resolve_base_url(base_url: Option<&str>) -> &str {
    match base_url {
        Some(value) => {
            let trimmed = js_trim(value);
            if trimmed.is_empty() {
                CLI_RELEASE_DEFAULT_BASE_URL
            } else {
                trimmed
            }
        }
        None => CLI_RELEASE_DEFAULT_BASE_URL,
    }
}

pub fn cli_release_download_base_url(version: &str, base_url: Option<&str>) -> String {
    let base = resolve_base_url(base_url).trim_end_matches('/');
    format!("{base}/v{version}")
}

fn encode_uri_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// `segments` added to `baseUrl`'s path, keeping its query, such as a signed mirror URL's token.
pub fn release_asset_url(base_url: &str, segments: &[&str]) -> Result<String, url::ParseError> {
    let mut url = Url::parse(base_url)?;
    let path = url.path().trim_end_matches('/').to_owned();
    let encoded: Vec<String> = segments
        .iter()
        .map(|segment| encode_uri_component(segment))
        .collect();
    url.set_path(&format!("{path}/{}", encoded.join("/")));
    Ok(url.to_string())
}

/// A file of release `version`, from `baseUrl` laid out as GitHub's release downloads.
pub fn cli_release_asset_url(
    version: &str,
    file_name: &str,
    base_url: Option<&str>,
) -> Result<String, url::ParseError> {
    let base = resolve_base_url(base_url);
    let version_segment = format!("v{version}");
    release_asset_url(base, &[version_segment.as_str(), file_name])
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

pub fn parse_checksums(text: &str) -> HashMap<String, String> {
    let mut checksums = HashMap::new();
    for raw_line in text.split('\n') {
        let line = js_trim(raw_line);
        let bytes = line.as_bytes();
        if bytes.len() <= 64 || !bytes[..64].iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        let (hash, rest) = line.split_at(64);
        let mut rest_chars = rest.char_indices().peekable();
        let mut had_whitespace = false;
        while let Some(&(_, character)) = rest_chars.peek() {
            if is_js_whitespace(character) {
                rest_chars.next();
                had_whitespace = true;
            } else {
                break;
            }
        }
        if !had_whitespace {
            continue;
        }
        let mut remainder = &rest[rest_chars
            .peek()
            .map_or(rest.len(), |(position, _)| *position)..];
        if let Some(stripped) = remainder.strip_prefix('*') {
            remainder = stripped;
        }
        let mut remainder_chars = remainder.chars();
        let Some(first) = remainder_chars.next() else {
            continue;
        };
        if is_js_whitespace(first) {
            continue;
        }
        if remainder_chars
            .chain(std::iter::once(first))
            .any(is_line_terminator)
        {
            continue;
        }
        checksums.insert(remainder.to_owned(), hash.to_ascii_lowercase());
    }
    checksums
}

pub type CliReleaseChannel = &'static str;
pub const CLI_RELEASE_CHANNELS: [CliReleaseChannel; 3] = ["stable", "nightly", "preview"];

pub fn cli_release_channel_of(version: &str) -> CliReleaseChannel {
    let Some(prefix_end) = version.find(['-', '+']) else {
        return "stable";
    };
    if prefix_end == 0 {
        return "stable";
    }
    let rest = &version[prefix_end + 1..];
    let (channel, suffix) = if let Some(suffix) = rest.strip_prefix("nightly.") {
        ("nightly", suffix)
    } else if let Some(suffix) = rest.strip_prefix("preview.") {
        ("preview", suffix)
    } else {
        return "stable";
    };
    if channel_suffix_matches(suffix) {
        channel
    } else {
        "stable"
    }
}

fn channel_suffix_matches(suffix: &str) -> bool {
    let mut parts = suffix.split('.');
    let (Some(date), Some(build), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    date.len() == 8
        && date.bytes().all(|byte| byte.is_ascii_digit())
        && !build.is_empty()
        && build.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether updating between these versions crosses Stable and Nightly. Preview builds cross nothing.
pub fn crosses_release_track(from_version: &str, to_version: &str) -> bool {
    let from = cli_release_channel_of(from_version);
    let to = cli_release_channel_of(to_version);
    from != to && from != "preview" && to != "preview"
}

/// The desktop update track a build belongs to. Preview builds have no feed and read as Stable.
pub fn desktop_update_channel_of(version: &str) -> &'static str {
    if cli_release_channel_of(version) == "nightly" {
        "nightly"
    } else {
        "latest"
    }
}

pub fn update_feed_file_name(channel: &str, platform: &str, arch: &str) -> String {
    if platform == "darwin" {
        return format!("{channel}-mac.yml");
    }
    if platform == "linux" {
        return if arch == "arm64" {
            format!("{channel}-linux-arm64.yml")
        } else {
            format!("{channel}-linux.yml")
        };
    }
    format!("{channel}.yml")
}

/// Whether a track switch may install `found` after its database check cleared `checked`.
pub fn accepts_track_switch_release(found: &str, channel: &str, checked: &str) -> bool {
    let expected = if channel == "nightly" {
        "nightly"
    } else {
        "stable"
    };
    cli_release_channel_of(found) == expected
        && compare_semver_versions(found, checked) >= Ordering::Equal
}

pub fn cli_release_index_page_url(page: u64) -> String {
    format!(
        "https://api.github.com/repos/{CLI_RELEASE_REPOSITORY}/releases?per_page=100&page={page}"
    )
}

fn version_from_tag(tag_name: &str) -> Option<&str> {
    let version = tag_name.strip_prefix('v')?;
    let (main, prerelease) = match version.split_once('-') {
        Some((main, prerelease)) => (main, Some(prerelease)),
        None => (version, None),
    };
    let mut segments = main.split('.');
    let (Some(major), Some(minor), Some(patch), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    let is_digits =
        |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    if !is_digits(major) || !is_digits(minor) || !is_digits(patch) {
        return None;
    }
    if let Some(prerelease) = prerelease
        && (prerelease.is_empty()
            || !prerelease
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-'))
    {
        return None;
    }
    Some(version)
}

/// Draft assets are not downloadable.
pub fn newest_cli_release_version(
    releases: &[(&str, bool)],
    channel: CliReleaseChannel,
) -> Option<String> {
    for (tag_name, draft) in releases {
        if *draft {
            continue;
        }
        let Some(version) = version_from_tag(tag_name) else {
            continue;
        };
        if cli_release_channel_of(version) == channel {
            return Some(version.to_owned());
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmReleaseMigrationManifest(pub Value);

/// Highest database migration a release's server knows, from its npm `t3` manifest.
pub fn npm_release_database_migration(manifest: &Value) -> Option<i64> {
    manifest.get("t3code")?.get("databaseMigration")?.as_i64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_from_this_projects_releases_never_upstream_or_a_third_party() {
        assert_eq!(CLI_RELEASE_REPOSITORY, "SOLLBAI/Ortres");
        assert_eq!(
            CLI_RELEASES_PAGE_URL,
            "https://github.com/SOLLBAI/Ortres/releases"
        );
        assert_eq!(CLI_RELEASE_NPM_PACKAGE, "ortres");
    }

    #[test]
    fn parses_sha256sum_output_including_binary_mode_markers() {
        let text = [
            format!("{}  t3-1.2.3-linux-x64.tar.gz", "a".repeat(64)),
            format!("{} *t3-1.2.3-win32-x64.zip", "B".repeat(64)),
            "not a checksum line".to_owned(),
            String::new(),
        ]
        .join("\n");
        let checksums = parse_checksums(&text);
        assert_eq!(
            checksums.get("t3-1.2.3-linux-x64.tar.gz"),
            Some(&"a".repeat(64))
        );
        assert_eq!(
            checksums.get("t3-1.2.3-win32-x64.zip"),
            Some(&"b".repeat(64))
        );
        assert_eq!(checksums.len(), 2);
    }

    #[test]
    fn extracts_with_the_system32_bsdtar_on_windows_and_plain_tar_elsewhere() {
        assert_eq!(cli_archive_tar_command("linux", &HashMap::new()), "tar");
        let mut env = HashMap::new();
        env.insert("SystemRoot".to_owned(), "D:\\Win".to_owned());
        assert_eq!(
            cli_archive_tar_command("win32", &env),
            "D:\\Win\\System32\\tar.exe"
        );
        assert_eq!(
            cli_archive_tar_command("win32", &HashMap::new()),
            "C:\\Windows\\System32\\tar.exe"
        );
    }

    #[test]
    fn picks_the_newest_non_draft_release_on_the_requested_channel() {
        let releases = [
            ("v1.2.4-preview.20260912.9", true),
            ("v1.2.4-preview.20260912.8", false),
            ("v1.2.4-nightly.20260912.7", false),
            ("desktop-preview", false),
            ("v1.2.3", false),
            ("v1.2.3-nightly.20260911.2", false),
        ];
        assert_eq!(
            newest_cli_release_version(&releases, "preview"),
            Some("1.2.4-preview.20260912.8".to_owned())
        );
        assert_eq!(
            newest_cli_release_version(&releases, "nightly"),
            Some("1.2.4-nightly.20260912.7".to_owned())
        );
        assert_eq!(
            newest_cli_release_version(&releases, "stable"),
            Some("1.2.3".to_owned())
        );
        assert_eq!(
            newest_cli_release_version(&[("v1.2.3", false)], "preview"),
            None
        );
    }
}
