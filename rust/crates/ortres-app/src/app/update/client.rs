use std::path::Path;

use sha2::Sha512;

use super::feed::{self, Release};
use super::launch::install;
use super::package::{self, Package};
use super::root::Root;
use super::{During as _, UpdateError};

/// What an update needs from the world outside the installed copy.
pub trait Host {
    fn read_feed(&mut self, url: &str) -> Result<String, UpdateError>;
    /// Fails once there are more than `limit` bytes.
    fn download(&mut self, url: &str, to: &Path, limit: u64) -> Result<(), UpdateError>;
    /// The publisher of a file with a valid signature.
    fn publisher(&mut self, file: &Path) -> Result<String, UpdateError>;
    /// Runs the installer so that it fills the folder of its version and does no more.
    fn unpack(&mut self, installer: &Path, root: &Path) -> Result<(), UpdateError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// This build has no feed.
    Off,
    /// Another window is at it.
    Busy,
    Current,
    /// A newer version the user has not agreed to.
    Available(String),
    /// The version that runs from the next start on.
    Installed(String),
}

/// Looks for a newer version and, if it is the one the user has `agreed` to, makes it the next to
/// start. The running app and its agents go on: the new version only has effect when the app is
/// started again.
pub fn update(
    root: &Root,
    running: &Package,
    host: &mut impl Host,
    agreed: Option<&str>,
) -> Result<Outcome, UpdateError> {
    let Some(source) = &running.updates else {
        return Ok(Outcome::Off);
    };
    let Some(_updater) = root.try_lock_updater()? else {
        return Ok(Outcome::Busy);
    };
    let state = root.read_state()?;
    root.prune(&state)?;
    if state.trial.is_none() && state.current == running.version {
        // The launcher may still be ending; the next check tries again.
        let _ = root.refresh_launcher(&running.version);
    }

    let base = source.feed.trim_end_matches('/');
    let feed = host.read_feed(&format!("{base}/{}", feed::file_name(&running.version)))?;
    let release = feed::parse(&feed, &running.arch)?;
    if !release.is_offered(&state.current, state.failed.as_deref()) {
        return Ok(Outcome::Current);
    }
    if agreed != Some(release.version.as_str()) {
        return Ok(Outcome::Available(release.version));
    }

    let downloads = root.downloads();
    let unpacked = fetch_and_unpack(root, &release, base, &source.publisher, host);
    // A failure leaves nothing to trust later, and a success nothing to need.
    let _ = std::fs::remove_dir_all(&downloads);
    unpacked?;

    let folder = root.version_folder(&release.version);
    let installed = package::read(&folder).and_then(|package| {
        if package.arch == running.arch {
            install(root, &release.version)
        } else {
            Err(UpdateError::Package("it is for another machine".to_owned()))
        }
    });
    if let Err(error) = installed {
        // Nothing names this folder, so the next check may fill it again.
        let _ = std::fs::remove_dir_all(&folder);
        return Err(error);
    }
    Ok(Outcome::Installed(release.version))
}

fn fetch_and_unpack(
    root: &Root,
    release: &Release,
    base: &str,
    publisher: &str,
    host: &mut impl Host,
) -> Result<(), UpdateError> {
    let downloads = root.downloads();
    std::fs::create_dir_all(&downloads).during("make the download folder")?;
    let installer = downloads.join(&release.file);
    host.download(
        &format!("{base}/{}", release.file),
        &installer,
        release.size,
    )?;
    check_download(&installer, release)?;
    let signed_by = host.publisher(&installer)?;
    if signed_by != publisher {
        return Err(UpdateError::Signature(format!(
            "it is from {signed_by}, not {publisher}"
        )));
    }
    host.unpack(&installer, root.folder())
}

fn check_download(installer: &Path, release: &Release) -> Result<(), UpdateError> {
    let size = std::fs::metadata(installer)
        .during("read the download")?
        .len();
    if size != release.size {
        return Err(UpdateError::Download(format!(
            "{size} of {} bytes came",
            release.size
        )));
    }
    let digest = package::digest::<Sha512>(installer).during("read the download")?;
    if base64(&digest) != release.sha512 {
        return Err(UpdateError::Download("the checksum is wrong".to_owned()));
    }
    Ok(())
}

pub fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |index: usize| usize::from(chunk.get(index).copied().unwrap_or(0));
        let group = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for position in 0..4 {
            if position <= chunk.len() {
                text.push(char::from(DIGITS[(group >> (18 - 6 * position)) & 63]));
            } else {
                text.push('=');
            }
        }
    }
    text
}
