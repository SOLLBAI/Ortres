//! What `scripts/build-native-installer.ts` writes into the folder of each version.

use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use super::{During as _, UpdateError};

const PACKAGE: &str = "ortres-package.json";
const FILES: &str = "ortres-files.json";

#[derive(Clone, Debug, Deserialize)]
pub struct Package {
    pub version: String,
    pub arch: String,
    /// `None` in a build that must not update itself, as every unsigned one.
    pub updates: Option<UpdateSource>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UpdateSource {
    /// The address the feed file and the installers are under.
    pub feed: String,
    /// The common name of the certificate that signs the installers.
    pub publisher: String,
}

#[derive(Deserialize)]
struct PackagedFile {
    path: String,
    size: u64,
    sha256: String,
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, UpdateError> {
    let text = std::fs::read_to_string(path).during("read the package's description")?;
    serde_json::from_str(&text).map_err(|error| UpdateError::Package(error.to_string()))
}

pub fn read(folder: &Path) -> Result<Package, UpdateError> {
    read_json(&folder.join(PACKAGE))
}

/// Whether `folder` holds all of `version`, file by file.
pub fn verify(folder: &Path, version: &str) -> Result<Package, UpdateError> {
    let package = read(folder)?;
    if package.version != version {
        return Err(UpdateError::Package(format!(
            "it holds {}, not {version}",
            package.version
        )));
    }
    let files: Vec<PackagedFile> = read_json(&folder.join(FILES))?;
    if files.is_empty() {
        return Err(UpdateError::Package("it lists no files".to_owned()));
    }
    for file in files {
        let path = Path::new(&file.path);
        let inside = path
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
        if !inside || !matches(&folder.join(path), &file) {
            return Err(UpdateError::Package(file.path));
        }
    }
    Ok(package)
}

fn matches(path: &Path, expected: &PackagedFile) -> bool {
    std::fs::metadata(path).is_ok_and(|found| found.is_file() && found.len() == expected.size)
        && digest::<Sha256>(path).is_ok_and(|found| hex(&found) == expected.sha256)
}

pub fn digest<D: Digest>(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut digest = D::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(digest.finalize().to_vec());
        }
        digest.update(&buffer[..read]);
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
