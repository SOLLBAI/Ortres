//! Compares `get_metadata` with Node's answers in
//! `rust/fixtures/golden/filesystem.getMetadata/node.ndjson`, recorded on Windows.
#![cfg(windows)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use ortres_fs::metadata::{EntryMetadata, MetadataHost, ServerDirs, get_metadata};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/filesystem.getMetadata")
}

fn build_tree(root: &Path) {
    let tree: Value = serde_json::from_str(
        &fs::read_to_string(golden_dir().join("tree.json")).expect("tree.json"),
    )
    .expect("tree.json parses");
    for dir in tree["dirs"].as_array().expect("dirs") {
        fs::create_dir_all(root.join(dir.as_str().expect("dir"))).expect("mkdir");
    }
    for (rel, spec) in tree["files"].as_object().expect("files") {
        let bytes = match (spec.get("text"), spec.get("hex")) {
            (Some(text), _) => text.as_str().expect("text").as_bytes().to_vec(),
            (_, Some(hex)) => {
                let hex = hex.as_str().expect("hex");
                (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex byte"))
                    .collect()
            }
            _ => panic!("{rel} has no content"),
        };
        fs::write(root.join(rel), bytes).expect("write");
    }
}

fn to_json(entry: &Option<EntryMetadata>) -> Value {
    match entry {
        None => Value::Null,
        Some(EntryMetadata::Directory) => json!({ "kind": "directory" }),
        Some(EntryMetadata::Other) => json!({ "kind": "other" }),
        Some(EntryMetadata::File {
            byte_length,
            mime_type,
        }) => {
            let mut value = json!({ "kind": "file", "byteLength": byte_length });
            if let Some(mime) = mime_type {
                value["mimeType"] = json!(mime);
            }
            value
        }
    }
}

#[test]
fn matches_node() {
    let root_dir = tempfile::tempdir().expect("root");
    let base_dir = tempfile::tempdir().expect("base");
    let root = fs::canonicalize(root_dir.path()).expect("canonical root");
    let root = root
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let base = base_dir.path().to_string_lossy().to_string();
    build_tree(Path::new(&root));
    let state_dir = Path::new(&base).join("userdata");
    fs::create_dir_all(state_dir.join("secrets")).expect("secrets");
    fs::write(state_dir.join("statev2.sqlite"), b"SQLite format 3\0").expect("db");

    let host = MetadataHost {
        home: base.clone(),
        server: ServerDirs {
            secrets_dir: state_dir.join("secrets"),
            mtls_dir: state_dir.join("mtls"),
            state_dir,
        },
    };
    let git_bash = format!(
        "/{}{}",
        root[..1].to_ascii_lowercase(),
        root[2..].replace('\\', "/")
    );
    let fill = |path: &str| {
        path.replace("<ROOT_GITBASH>", &git_bash)
            .replace("<ROOT_BACKSLASH>", &root)
            .replace("<ROOT>", &root.replace('\\', "/"))
            .replace("<BASE>", &base.replace('\\', "/"))
    };

    let recorded = fs::read_to_string(golden_dir().join("node.ndjson")).expect("node.ndjson");
    for line in recorded.lines() {
        let case: Value = serde_json::from_str(line).expect("case");
        let paths: Vec<String> = case["payload"]["paths"]
            .as_array()
            .expect("paths")
            .iter()
            .map(|path| fill(path.as_str().expect("path")))
            .collect();
        let entries: Vec<Value> = get_metadata(&paths, &host).iter().map(to_json).collect();
        let expected = case["exit"]["ok"]["entries"].as_array().expect("entries");
        for (index, (got, want)) in entries.iter().zip(expected).enumerate() {
            assert_eq!(
                got, want,
                "{} #{index}: {}",
                case["name"], case["payload"]["paths"][index]
            );
        }
        assert_eq!(entries.len(), expected.len());
    }
}
