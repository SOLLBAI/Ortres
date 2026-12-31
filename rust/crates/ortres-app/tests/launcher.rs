//! The launcher as a program: a new version that ends without a window is taken back.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::process::Command;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn takes_back_a_new_version_that_ends_at_once() {
    let folder = Folder(std::env::temp_dir().join(format!(
        "ortres-native-launcher-{}",
        ortres_client::thread_commands::uuid_v4().unwrap()
    )));
    let built = env!("CARGO_BIN_EXE_ortres-launcher");
    let suffix = std::env::consts::EXE_SUFFIX;
    let launcher = folder.0.join(format!("launcher{suffix}"));
    // Outside an installed copy the launcher ends with an error, so it is the broken app here.
    for version in ["1.0.0", "2.0.0"] {
        let version = folder.0.join("versions").join(version);
        std::fs::create_dir_all(&version).unwrap();
        std::fs::copy(built, version.join(format!("ortres-desktop{suffix}"))).unwrap();
    }
    std::fs::copy(built, &launcher).unwrap();
    std::fs::write(folder.0.join("ortres-native.marker"), "").unwrap();
    std::fs::write(
        folder.0.join("state.json"),
        r#"{"current":"2.0.0","trial":{"previous":"1.0.0","starts":0}}"#,
    )
    .unwrap();

    let status = Command::new(&launcher).status().unwrap();
    assert!(status.success());
    let state = std::fs::read_to_string(folder.0.join("state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&state).unwrap();
    assert_eq!(
        state,
        serde_json::json!({ "current": "1.0.0", "trial": null, "failed": "2.0.0" })
    );

    let refused = Command::new(&launcher)
        .args(["--install", "3.0.0"])
        .status()
        .unwrap();
    assert!(!refused.success());
    assert!(folder.0.join("launcher-error.txt").is_file());
}
