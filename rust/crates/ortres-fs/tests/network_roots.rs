//! Without Node, a share is read like any other folder. Compares with what Node answered for a
//! folder of this machine under its share name (`rust/fixtures/golden/network_roots/`). In a process
//! of its own, as [`collation::sort_alone`] is for the whole process.
#![cfg(windows)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use ortres_fs::browse::browse;
use ortres_fs::collation;
use ortres_fs::metadata::{MetadataHost, ServerDirs};
use ortres_fs::read_file::{ReadFailure, ReadFile, node_realpath, read_file};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

struct Folder {
    _dir: tempfile::TempDir,
    root: String,
    share: String,
}

impl Folder {
    /// `None` where this machine does not share its drives.
    fn new() -> Option<Self> {
        let dir = tempfile::tempdir().unwrap();
        let root = node_realpath(&dir.path().to_string_lossy()).unwrap();
        let share = format!(r"\\localhost\{}${}", &root[..1], &root[2..]);
        if fs::metadata(&share).is_err() {
            eprintln!("skipped: {share} cannot be opened");
            return None;
        }
        let folder = Self {
            _dir: dir,
            root,
            share,
        };
        Some(folder)
    }

    fn write(&self, name: &str, text: &str) {
        let path = Path::new(&self.root).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn fill(&self, text: &str) -> String {
        text.replace("<SHARE/>", &self.share.replace('\\', "/"))
            .replace("<SHARE>", &self.share)
            .replace("<ROOT>", &self.root)
    }

    fn fill_json(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => json!(self.fill(text)),
            Value::Array(values) => values.iter().map(|value| self.fill_json(value)).collect(),
            Value::Object(fields) => fields
                .iter()
                .map(|(key, value)| (key.clone(), self.fill_json(value)))
                .collect(),
            value => value.clone(),
        }
    }

    fn host(&self) -> MetadataHost {
        let state_dir = PathBuf::from(&self.root).join("userdata");
        fs::create_dir_all(state_dir.join("secrets")).unwrap();
        MetadataHost {
            home: self.root.clone(),
            server: ServerDirs {
                secrets_dir: state_dir.join("secrets"),
                mtls_dir: state_dir.join("mtls"),
                state_dir,
            },
        }
    }
}

fn golden() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/network_roots/node.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn answer(folder: &Folder, host: &MetadataHost, payload: &Value) -> Result<Value, &'static str> {
    let text = |key: &str| payload[key].as_str().unwrap();
    let missing = payload["allowMissing"] == true;
    assert!(folder.share.starts_with(r"\\"));
    match read_file(text("cwd"), text("relativePath"), missing, host) {
        ReadFile::Read {
            relative_path,
            contents,
            byte_length,
            truncated,
            ..
        } => Ok(json!({
            "relativePath": relative_path,
            "contents": contents,
            "byteLength": byte_length,
            "truncated": truncated,
        })),
        ReadFile::Absent { relative_path } => Ok(json!({
            "relativePath": relative_path,
            "contents": "",
            "byteLength": 0,
            "truncated": false,
            "exists": false,
        })),
        ReadFile::Defer(failure) => Err(match failure {
            ReadFailure::OutsideWorkspace => "WorkspacePathOutsideRootError",
            ReadFailure::ResolvesOutsideWorkspace => "WorkspaceFilePathEscapeError",
            ReadFailure::NotAFile => "WorkspacePathNotFileError",
            ReadFailure::Binary => "WorkspaceBinaryFileError",
            ReadFailure::WorkspaceUnreadable | ReadFailure::Unreadable => {
                "WorkspaceFileSystemOperationError"
            }
        }),
    }
}

#[test]
fn reads_and_browses_a_share_as_node_does() {
    collation::sort_alone("en-US");
    let Some(folder) = Folder::new() else {
        return;
    };
    let golden = golden();
    let setup = &golden["setup"];
    for name in setup["dirs"].as_array().unwrap() {
        fs::create_dir_all(Path::new(&folder.root).join(name.as_str().unwrap())).unwrap();
    }
    for name in setup["repositories"].as_object().unwrap().keys() {
        fs::create_dir_all(Path::new(&folder.root).join(name).join(".git")).unwrap();
    }
    for step in ["files", "second", "after"] {
        for (name, text) in setup[step].as_object().unwrap() {
            folder.write(name, text.as_str().unwrap());
        }
    }
    for (link, target) in setup["links"].as_object().unwrap() {
        let target = Path::new(&folder.root).join(target.as_str().unwrap());
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(Path::new(&folder.root).join(link))
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    let mut compared = 0;
    // Its folder would show up in what is browsed.
    let elsewhere = Folder::new().unwrap();
    let host = elsewhere.host();
    for case in golden["cases"].as_array().unwrap() {
        let payload = folder.fill_json(&case["payload"]);
        let expected = match case["exit"].get("ok") {
            Some(answer) => Ok(folder.fill_json(answer)),
            None => Err(case["exit"]["err"]["_tag"].as_str().unwrap()),
        };
        let answered = match case["method"].as_str().unwrap() {
            "projects.readFile" => answer(&folder, &host, &payload),
            "filesystem.browse" => {
                let partial_path = payload["partialPath"].as_str().unwrap();
                let entries = browse(partial_path, payload["cwd"].as_str(), &folder.root);
                Ok(entries.expect("an answer").expect("a sorted answer"))
            }
            _ => continue,
        };
        assert_eq!(answered, expected, "{payload}");
        compared += 1;
    }
    assert_eq!(compared, 27);
}

/// Node serves these, as it does not see that the share is the folder it protects.
#[test]
fn keeps_the_state_of_the_server_from_its_own_share() {
    collation::sort_alone("en-US");
    let Some(folder) = Folder::new() else {
        return;
    };
    let host = folder.host();
    for name in [
        "secrets/key",
        "secrets/deep/key",
        "statev2.sqlite",
        "notes.txt",
    ] {
        folder.write(&format!("userdata/{name}"), "text");
    }
    let refused = |cwd: &str, name: &str| {
        read_file(&format!(r"{}{cwd}", folder.share), name, false, &host)
            == ReadFile::Defer(ReadFailure::OutsideWorkspace)
    };
    assert!(refused("", "userdata/secrets/key"));
    assert!(refused(r"\userdata\secrets", "key"));
    assert!(refused(r"\userdata\secrets", "deep/key"));
    assert!(refused(r"\userdata", "statev2.sqlite"));
    assert!(!refused(r"\userdata", "notes.txt"));
}
