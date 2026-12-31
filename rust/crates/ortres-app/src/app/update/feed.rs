//! The update feed: the file format of the Electron app's feed (`scripts/lib/update-manifest.ts`)
//! under names of its own, so neither app ever takes the other's installer.

use ortres_shared::cli_release::{crosses_release_track, desktop_update_channel_of};

use super::UpdateError;
use super::root::{is_newer, is_version};

/// No installer is near this; it bounds what a bad feed can make the app write.
const MAX_SIZE: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// A file name beside the feed.
    pub file: String,
    /// In base64.
    pub sha512: String,
    pub size: u64,
}

pub fn file_name(version: &str) -> String {
    format!("native-{}.yml", desktop_update_channel_of(version))
}

fn unquoted(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .unwrap_or(value)
}

fn is_file_name(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        && !value.starts_with('.')
}

/// The release the feed offers for `arch`.
pub fn parse(text: &str, arch: &str) -> Result<Release, UpdateError> {
    let mut version = None;
    let mut files: Vec<(&str, Option<&str>, Option<u64>)> = Vec::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("version:") {
            version = Some(unquoted(value));
        } else if let Some(value) = line.strip_prefix("  - url:") {
            files.push((unquoted(value), None, None));
        } else if let (Some(value), Some(file)) =
            (line.strip_prefix("    sha512:"), files.last_mut())
        {
            file.1 = Some(unquoted(value));
        } else if let (Some(value), Some(file)) = (line.strip_prefix("    size:"), files.last_mut())
        {
            file.2 = value.trim().parse().ok();
        }
    }
    let version = version
        .filter(|version| is_version(version))
        .ok_or(UpdateError::Feed("it names no version"))?;
    let suffix = format!("-{arch}.exe");
    let (file, sha512, size) = files
        .into_iter()
        .find(|(file, ..)| file.ends_with(&suffix))
        .ok_or(UpdateError::Feed("it has no installer for this machine"))?;
    let (Some(sha512), Some(size)) = (sha512, size) else {
        return Err(UpdateError::Feed("it lacks a checksum or a size"));
    };
    if !is_file_name(file) {
        return Err(UpdateError::Feed("the installer is not beside it"));
    }
    if size == 0 || size > MAX_SIZE {
        return Err(UpdateError::Feed("the installer's size is not possible"));
    }
    Ok(Release {
        version: version.to_owned(),
        file: file.to_owned(),
        sha512: sha512.to_owned(),
        size,
    })
}

impl Release {
    pub fn is_offered(&self, current: &str, failed: Option<&str>) -> bool {
        is_newer(&self.version, current)
            && !crosses_release_track(current, &self.version)
            && failed != Some(self.version.as_str())
    }
}
