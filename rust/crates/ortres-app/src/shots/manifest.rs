//! `manifest.json` for one OS run: every picture's name, pixel size, byte size and hash.

use std::path::Path;

use serde_json::{Value, json};

/// One recorded picture in the manifest. Later issues add their screens by pushing more entries
/// through `manifest_value`; the key names are stable for the workflow summary and review tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShotRecord {
    pub screen: String,
    pub theme: String,
    pub size: String,
    pub file: String,
    pub width: u64,
    pub height: u64,
    pub bytes: u64,
    pub sha256: String,
}

/// `<screen-id>-<light|dark>-<wide|narrow>.png`, the names the issue fixes.
pub fn screenshot_file_name(screen_id: &str, theme: &str, size: &str) -> String {
    format!("{screen_id}-{theme}-{size}.png")
}

pub fn record(
    screen_id: &str,
    theme: &str,
    size: &str,
    file: &str,
    path: &Path,
    width: u64,
    height: u64,
) -> Result<ShotRecord, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    Ok(ShotRecord {
        screen: screen_id.to_owned(),
        theme: theme.to_owned(),
        size: size.to_owned(),
        file: file.to_owned(),
        width,
        height,
        bytes: bytes.len() as u64,
        sha256: super::sha256::sha256_hex(&bytes),
    })
}

pub fn manifest_value(os: &str, records: &[ShotRecord]) -> Value {
    json!({
        "os": os,
        "shots": records
            .iter()
            .map(|record| json!({
                "screen": record.screen,
                "theme": record.theme,
                "size": record.size,
                "file": record.file,
                "width": record.width,
                "height": record.height,
                "bytes": record.bytes,
                "sha256": record.sha256,
            }))
            .collect::<Vec<_>>(),
    })
}

pub fn write_manifest(out_dir: &Path, os: &str, records: &[ShotRecord]) -> Result<(), String> {
    let path = out_dir.join("manifest.json");
    let text = serde_json::to_string_pretty(&manifest_value(os, records))
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    std::fs::write(&path, format!("{text}\n"))
        .map_err(|error| format!("write {}: {error}", path.display()))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ortres-shots-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn names_and_records_the_screenshots_with_a_hash_and_size() {
        let dir = scratch("manifest");
        let file = screenshot_file_name("placeholder", "light", "wide");
        assert_eq!(file, "placeholder-light-wide.png");
        let path = dir.join(&file);
        std::fs::write(&path, b"png bytes").expect("write picture");
        let record =
            record("placeholder", "light", "wide", &file, &path, 1280, 800).expect("record");
        assert_eq!(record.bytes, 9);
        assert_eq!(record.sha256.len(), 64);
        write_manifest(&dir, "linux", std::slice::from_ref(&record)).expect("manifest");
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("manifest.json")).expect("read"),
        )
        .expect("json");
        assert_eq!(manifest["os"], "linux");
        assert_eq!(manifest["shots"][0]["file"], "placeholder-light-wide.png");
        assert_eq!(manifest["shots"][0]["width"], 1280);
        assert_eq!(manifest["shots"][0]["bytes"], 9);
        assert_eq!(manifest["shots"][0]["sha256"], record.sha256);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
