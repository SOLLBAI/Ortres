//! Compares `read_file` with Node's answers in
//! `rust/fixtures/golden/projects.readFile/node.ndjson`, recorded on Windows. Where Node
//! answers, Rust must answer the same; where Node fails, Rust must hand the request to Node.
#![cfg(windows)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use ortres_fs::metadata::{MetadataHost, ServerDirs};
use ortres_fs::read_file::{ReadFailure, ReadFile, read_file};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Answered by Node although it succeeds: drive-relative paths are not ported.
const DEFERRED_ON_PURPOSE: &[&str] = &["drive-relative"];

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/projects.readFile")
}

fn build_tree(root: &Path) {
    let tree: Value =
        serde_json::from_str(&fs::read_to_string(golden_dir().join("tree.json")).unwrap()).unwrap();
    for dir in tree["dirs"].as_array().unwrap() {
        fs::create_dir_all(root.join(dir.as_str().unwrap())).unwrap();
    }
    for (rel, spec) in tree["files"].as_object().unwrap() {
        let bytes = if let Some(hex) = spec.get("hex").and_then(Value::as_str) {
            (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect()
        } else if let Some(unit) = spec.get("repeat").and_then(Value::as_str) {
            let count = usize::try_from(spec["count"].as_u64().unwrap()).unwrap();
            format!("{}{}", unit.repeat(count), spec["tail"].as_str().unwrap()).into_bytes()
        } else {
            spec["text"].as_str().unwrap().as_bytes().to_vec()
        };
        fs::write(root.join(rel), bytes).unwrap();
    }
}

fn to_json(answer: &ReadFile, long_as_hash: bool) -> Value {
    match answer {
        ReadFile::Read {
            relative_path,
            contents,
            byte_length,
            truncated,
            ..
        } => {
            let mut value = json!({ "relativePath": relative_path });
            if long_as_hash {
                value["contentsSha256"] =
                    json!(format!("{:x}", Sha256::digest(contents.as_bytes())));
            } else {
                value["contents"] = json!(contents);
            }
            value["byteLength"] = json!(byte_length);
            value["truncated"] = json!(truncated);
            value
        }
        ReadFile::Absent { relative_path } => json!({
            "relativePath": relative_path,
            "contents": "",
            "byteLength": 0,
            "truncated": false,
            "exists": false,
        }),
        ReadFile::Defer(_) => json!("defer"),
    }
}

#[test]
fn matches_node() {
    let root_dir = tempfile::tempdir().unwrap();
    let base_dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(root_dir.path()).unwrap();
    let root = root
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let base = fs::canonicalize(base_dir.path()).unwrap();
    let base = base
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    build_tree(Path::new(&root));
    let state_dir = Path::new(&base).join("userdata");
    fs::create_dir_all(state_dir.join("secrets")).unwrap();
    fs::write(state_dir.join("statev2.sqlite"), b"SQLite format 3\0").unwrap();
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
    let placeholders = [
        ("<ROOT_GITBASH>", git_bash),
        ("<ROOT_BACKSLASH>", root.clone()),
        ("<ROOT>", root.replace('\\', "/")),
        ("<BASE>", base.replace('\\', "/")),
    ];
    let fill = |text: &str| {
        placeholders
            .iter()
            .fold(text.to_string(), |text, (name, value)| {
                text.replace(name, value)
            })
    };

    let recorded = fs::read_to_string(golden_dir().join("node.ndjson")).unwrap();
    let mut answered = 0;
    for line in recorded.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["name"].as_str().unwrap();
        let payload = &case["payload"];
        let answer = read_file(
            &fill(payload["cwd"].as_str().unwrap()),
            &fill(payload["relativePath"].as_str().unwrap()),
            payload["allowMissing"].as_bool().unwrap_or(false),
            &host,
        );
        match case["exit"].get("ok") {
            Some(_) if DEFERRED_ON_PURPOSE.contains(&name) => {
                assert!(matches!(answer, ReadFile::Defer(_)), "{name}");
            }
            Some(expected) => {
                let mut expected = expected.clone();
                if let Some(path) = expected["relativePath"].as_str() {
                    expected["relativePath"] = json!(fill(path));
                }
                let got = to_json(&answer, expected.get("contentsSha256").is_some());
                assert_eq!(got, expected, "{name}");
                answered += 1;
            }
            None => {
                let ReadFile::Defer(failure) = answer else {
                    panic!("{name} fails in Node");
                };
                let kind = match failure {
                    ReadFailure::OutsideWorkspace => "workspace_path_outside_root",
                    ReadFailure::ResolvesOutsideWorkspace => "resolved_path_outside_root",
                    ReadFailure::NotAFile => "path_not_file",
                    ReadFailure::Binary => "binary_file",
                    ReadFailure::WorkspaceUnreadable | ReadFailure::Unreadable => {
                        "operation_failed"
                    }
                };
                assert_eq!(case["exit"]["err"]["failure"], kind, "{name}");
            }
        }
    }
    assert_eq!(answered, 27);
}
