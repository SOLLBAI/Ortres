#![allow(dead_code)]

//! Port of `apps/server/src/provider/acp/AntigravitySessionFiles.ts` (201 lines).
//!
//! Declarations: `isNativeSessionId`, `decodeSessionMetadata`,
//! `TRAJECTORY_WORKSPACES`, `WORKSPACE_URI`, `TRAJECTORY_SESSION_ID`,
//! `TRAJECTORY_WORKSPACE_URIS`, `MAX_METADATA_BLOB_BYTES`, `utf8Decoder`,
//! `decodeTrajectoryOwnership`, `readDatabaseWorkspacePaths`, `pathKey`,
//! `removeAntigravitySessionFiles`, `warnRuntimeTempLeftovers`,
//! `retireAntigravityRuntimeTempDirs`. Depends on the `AntigravityChildWork`
//! (#2052/#2892/#2893) and `AntigravityProfilePaths` (#1842) ports; SQLite
//! reads are injected. Effects become futures over explicit filesystem helpers.

use std::fs;
use std::future::{Future, ready};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _};
use serde::{Deserialize, Serialize};

use crate::antigravity_child_work::proto_fields;
use crate::antigravity_profile_paths::{antigravity_managed_path, antigravity_profile_root};

pub fn is_native_session_id(value: &str) -> bool {
    // Schema.is(String.check(isUUID(4))): hyphenated UUID with version 4.
    let bytes = value.as_bytes();
    if bytes.len() != 36 || bytes[14] != b'4' {
        return false;
    }
    matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `decodeSessionMetadata` (`decodeEffect(fromJsonString({cwd}))`).
pub fn decode_session_metadata(raw: &str) -> Result<SessionMetadata, String> {
    serde_json::from_str(raw).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub cwd: String,
}

/// Field numbers from the runtime's TrajectoryMetadata proto in trajectory_metadata_blob.
pub const TRAJECTORY_WORKSPACES: u64 = 1;
pub const WORKSPACE_URI: u64 = 1;
pub const TRAJECTORY_SESSION_ID: u64 = 6;
pub const TRAJECTORY_WORKSPACE_URIS: u64 = 7;
pub const MAX_METADATA_BLOB_BYTES: usize = 1024 * 1024;

/// Trajectory ownership decoded from a metadata blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrajectoryOwnership {
    pub session_id: Option<String>,
    pub workspace_uris: Vec<String>,
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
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
    })
}

pub fn decode_trajectory_ownership(blob: &[u8]) -> Option<TrajectoryOwnership> {
    let mut ownership = TrajectoryOwnership {
        session_id: None,
        workspace_uris: Vec::new(),
    };
    let fields = proto_fields(blob).ok()?;
    for (field, value) in &fields {
        if *field == TRAJECTORY_SESSION_ID && ownership.session_id.is_none() {
            let decoded = std::str::from_utf8(value).ok()?;
            let trimmed = js_trim(decoded);
            if !trimmed.is_empty() {
                ownership.session_id = Some(trimmed.to_string());
            }
        } else if *field == TRAJECTORY_WORKSPACES {
            for (nested_field, nested_value) in proto_fields(value).ok()? {
                if nested_field != WORKSPACE_URI {
                    continue;
                }
                let uri = std::str::from_utf8(&nested_value).ok()?;
                let trimmed = js_trim(uri);
                if !trimmed.is_empty() {
                    ownership.workspace_uris.push(trimmed.to_string());
                }
            }
        } else if *field == TRAJECTORY_WORKSPACE_URIS {
            let uri = std::str::from_utf8(value).ok()?;
            let trimmed = js_trim(uri);
            if !trimmed.is_empty() {
                ownership.workspace_uris.push(trimmed.to_string());
            }
        }
    }
    Some(ownership)
}

/// SQLite metadata-row reader injected (`DatabaseSync` equivalent).
pub type ReadMetadataRowsFn = Arc<
    dyn Fn(String, usize) -> Pin<Box<dyn Future<Output = Option<Vec<Vec<u8>>>> + Send>>
        + Send
        + Sync,
>;

/// `readDatabaseWorkspacePaths` (lines 57–103): DB-resident workspace paths.
pub async fn read_database_workspace_paths(
    profile_directory: &str,
    session_id: &str,
    read_rows: &ReadMetadataRowsFn,
) -> Option<Vec<String>> {
    let profile_root = antigravity_profile_root(profile_directory).await?;
    let segments: Vec<String> = [
        "antigravity-acp".to_string(),
        "conversations".to_string(),
        format!("{session_id}.db"),
    ]
    .to_vec();
    let (database_path, _) = antigravity_managed_path(&profile_root, &segments, "file").await?;
    let rows = read_rows(database_path, MAX_METADATA_BLOB_BYTES).await?;
    if rows.len() != 1 {
        return None;
    }
    let metadata = decode_trajectory_ownership(&rows[0])?;
    if metadata.workspace_uris.is_empty()
        || metadata
            .session_id
            .as_ref()
            .is_some_and(|id| id != session_id)
    {
        return None;
    }
    let mut paths = Vec::new();
    for uri in &metadata.workspace_uris {
        paths.push(file_url_to_path(uri)?);
    }
    Some(paths)
}

/// `NodeURL.fileURLToPath`: file URI to path (percent-decoded).
pub fn file_url_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let without_authority = if let Some(stripped) = rest.strip_prefix("localhost/") {
        format!("/{stripped}")
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        // file://host/path — host must be empty or localhost for local paths.
        let (host, path) = rest.split_once('/')?;
        if !host.is_empty() && host != "localhost" {
            return None;
        }
        format!("/{path}")
    };
    let decoded = percent_decode(&without_authority)?;
    #[cfg(windows)]
    let decoded = {
        let mut decoded = decoded;
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            decoded.remove(0);
        }
        decoded
    };
    Some(decoded)
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `pathKey` (lines 106–115): realpath with resolve fallback; lowercased on Windows.
pub fn path_key(target: &str) -> String {
    let resolved = fs::canonicalize(target)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| resolve_path(target));
    if cfg!(windows) {
        resolved.to_lowercase()
    } else {
        resolved
    }
}

fn resolve_path(target: &str) -> String {
    let path = Path::new(target);
    if path.is_absolute() {
        normalize_components(path).to_string_lossy().into_owned()
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(path))
            .to_string_lossy()
            .into_owned()
    }
}

fn normalize_components(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// `removeAntigravitySessionFiles` input.
pub struct RemoveSessionFilesInput<'a> {
    pub profile_directory: &'a str,
    pub session_id: Option<&'a str>,
    pub cwd: &'a str,
}

/// Call after the process closes. The unique temporary cwd proves which session we own.
/// Any failure is logged as a warning and swallowed (TS `Effect.catch`).
pub async fn remove_antigravity_session_files(
    input: &RemoveSessionFilesInput<'_>,
    read_rows: &ReadMetadataRowsFn,
) {
    if let Err(error) = remove_inner(input, read_rows).await {
        eprintln!("Could not remove temporary Antigravity session files: {error}");
    }
}

async fn remove_inner(
    input: &RemoveSessionFilesInput<'_>,
    read_rows: &ReadMetadataRowsFn,
) -> Result<(), String> {
    let Some(session_id) = input.session_id else {
        return Ok(());
    };
    if !is_native_session_id(session_id) {
        return Ok(());
    }
    let acp_directory = Path::new(input.profile_directory).join("antigravity-acp");
    let base = acp_directory
        .join("conversations")
        .join(session_id)
        .to_string_lossy()
        .into_owned();
    let meta_path = format!("{base}.meta");
    if Path::new(&meta_path).exists() {
        let raw = fs::read_to_string(&meta_path).map_err(|error| error.to_string())?;
        let metadata = decode_session_metadata(&raw)?;
        if metadata.cwd != input.cwd {
            return Ok(());
        }
    } else {
        // Antigravity CLI 1.5+ writes no `.meta` sidecar; workspace URIs live in the session DB.
        let workspace_paths =
            read_database_workspace_paths(input.profile_directory, session_id, read_rows).await;
        let Some(workspace_paths) = workspace_paths.filter(|paths| !paths.is_empty()) else {
            return Ok(());
        };
        let cwd_key = path_key(input.cwd);
        for workspace_path in &workspace_paths {
            if path_key(workspace_path) != cwd_key {
                return Ok(());
            }
        }
    }
    for suffix in [".db", ".db-wal", ".db-shm", ".db-journal", ".meta"] {
        let _ = fs::remove_file(format!("{base}{suffix}"));
    }
    let _ = fs::remove_dir_all(acp_directory.join("brain").join(session_id));
    let _ = fs::remove_file(
        acp_directory
            .join("annotations")
            .join(format!("{session_id}.pbtxt")),
    );
    Ok(())
}

fn warn_runtime_temp_leftovers(error: &str) {
    tracing::warn!(
        error,
        "Could not remove leftover Antigravity runtime temp files."
    );
}

/// Sweep only private runtimes before launch; Windows does not protect live extracted data files
/// from deletion. Moves leftovers aside and returns their slow deletion (seconds on Windows) to
/// run off the startup path. Dropping the deletion ends it after the leftover it is at.
pub async fn retire_antigravity_runtime_temp_dirs(temp_directory: &str) -> BoxFuture<'static, ()> {
    let temp_directory = Path::new(temp_directory);
    let parent = temp_directory
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let prefix = format!(
        "{}.old-",
        temp_directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    if temp_directory.exists() {
        let moved = make_temp_directory(&parent, &prefix).and_then(|retired| {
            fs::rename(temp_directory, retired.join("runtime")).map_err(|e| e.to_string())
        });
        if moved.is_err()
            && let Err(error) = remove_path(temp_directory)
        {
            warn_runtime_temp_leftovers(&error);
            return ready(()).boxed();
        }
    }
    let retired: Vec<PathBuf> = fs::read_dir(&parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
        .collect();
    async move {
        for path in retired {
            let removed = tokio::task::spawn_blocking(move || remove_path(&path)).await;
            if let Err(error) = removed.unwrap_or_else(|error| Err(error.to_string())) {
                warn_runtime_temp_leftovers(&error);
            }
        }
    }
    .boxed()
}

fn make_temp_directory(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    for attempt in 0..100 {
        let candidate = parent.join(format!("{}{}-{}", prefix, std::process::id(), attempt));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("could not create temporary directory".to_string())
}

fn remove_path(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        fs::remove_file(path).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    const SESSION_ID: &str = "047c62f6-607b-44db-bfbe-f83b67e9e8b1";
    const OTHER_SESSION_ID: &str = "9b2b7a98-28db-4422-9f46-70e106319548";

    fn varint(mut value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value >= 0x80 {
            bytes.push(((value & 0x7f) | 0x80) as u8);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    fn proto_field(number: u64, value: &[u8]) -> Vec<u8> {
        let mut out = varint(number * 8 + 2);
        out.extend(varint(value.len() as u64));
        out.extend_from_slice(value);
        out
    }

    fn encode_trajectory_metadata(session_id: Option<&str>, workspace_uris: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for uri in workspace_uris {
            let nested = proto_field(1, uri.as_bytes());
            out.extend(proto_field(1, &nested));
        }
        if let Some(session_id) = session_id {
            out.extend(proto_field(6, session_id.as_bytes()));
        }
        for uri in workspace_uris {
            out.extend(proto_field(7, uri.as_bytes()));
        }
        out
    }

    fn file_url(path: &str) -> String {
        let cleaned = path.strip_prefix(r"\\?\").unwrap_or(path);
        let normalized = cleaned.replace('\\', "/");
        if normalized.starts_with('/') {
            format!("file://{normalized}")
        } else {
            format!("file:///{normalized}")
        }
    }

    fn no_rows() -> ReadMetadataRowsFn {
        Arc::new(|_, _| Box::pin(async { Some(Vec::new()) }))
    }

    fn rows_with(blob: Vec<u8>) -> ReadMetadataRowsFn {
        Arc::new(move |_, _| {
            let blob = blob.clone();
            Box::pin(async move { Some(vec![blob]) })
        })
    }

    fn fixture(dir: &str, session_id: &str) {
        let conversations = Path::new(dir).join("antigravity-acp/conversations");
        let annotations = Path::new(dir).join("antigravity-acp/annotations");
        let brain = Path::new(dir).join(format!("antigravity-acp/brain/{session_id}"));
        fs::create_dir_all(&conversations).expect("mkdir");
        fs::create_dir_all(&annotations).expect("mkdir");
        fs::create_dir_all(&brain).expect("mkdir");
        fs::write(conversations.join(format!("{session_id}.db")), "db").expect("db");
        fs::write(conversations.join(format!("{session_id}.db-wal")), "wal").expect("wal");
        fs::write(brain.join("output.txt"), "artifact").expect("brain");
        fs::write(
            annotations.join(format!("{session_id}.pbtxt")),
            "annotation",
        )
        .expect("annotation");
    }

    fn db_exists(dir: &str, session_id: &str) -> bool {
        Path::new(dir)
            .join(format!("antigravity-acp/conversations/{session_id}.db"))
            .exists()
    }

    // TS: "removes Antigravity 1.5+ session files without a .meta sidecar when the DB matches cwd"
    #[tokio::test]
    async fn removes_session_files_when_db_matches_cwd() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cwd_dir = tempfile::tempdir().expect("cwd");
        let profile = directory.path().join("profile");
        let profile_str = profile.to_string_lossy().into_owned();
        fixture(&profile_str, SESSION_ID);
        let cwd = cwd_dir.path().to_string_lossy().into_owned();
        let real_cwd = fs::canonicalize(&cwd)
            .expect("realpath")
            .to_string_lossy()
            .into_owned();
        let blob =
            encode_trajectory_metadata(Some(SESSION_ID), &[&file_url(&real_cwd), &file_url(&cwd)]);
        remove_antigravity_session_files(
            &RemoveSessionFilesInput {
                profile_directory: &profile_str,
                session_id: Some(SESSION_ID),
                cwd: &cwd,
            },
            &rows_with(blob),
        )
        .await;
        assert!(!db_exists(&profile_str, SESSION_ID));
        assert!(
            !Path::new(&profile_str)
                .join(format!("antigravity-acp/conversations/{SESSION_ID}.db-wal"))
                .exists()
        );
        assert!(
            !Path::new(&profile_str)
                .join(format!("antigravity-acp/brain/{SESSION_ID}"))
                .exists()
        );
        assert!(
            Path::new(&profile_str)
                .join("antigravity-acp/conversations")
                .exists()
        );
    }

    // TS: "keeps a 1.5+ session DB whose metadata belongs to a different workspace"
    #[tokio::test]
    async fn keeps_db_for_a_different_workspace() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cwd_dir = tempfile::tempdir().expect("cwd");
        let profile = directory.path().join("profile");
        let profile_str = profile.to_string_lossy().into_owned();
        fixture(&profile_str, SESSION_ID);
        let helper = cwd_dir.path().to_string_lossy().into_owned();
        let blob = encode_trajectory_metadata(Some(SESSION_ID), &[&file_url(&helper)]);
        // The DB lists a different workspace than the removal cwd.
        let other = tempfile::tempdir().expect("other");
        let other_str = other.path().to_string_lossy().into_owned();
        let _ = &other_str;
        remove_antigravity_session_files(
            &RemoveSessionFilesInput {
                profile_directory: &profile_str,
                session_id: Some(SESSION_ID),
                cwd: &other_str,
            },
            &rows_with(blob),
        )
        .await;
        assert!(db_exists(&profile_str, SESSION_ID));
    }

    // TS: "keeps a 1.5+ session DB that also includes an additional workspace"
    #[tokio::test]
    async fn keeps_db_with_an_additional_workspace() {
        let directory = tempfile::tempdir().expect("tempdir");
        let helper_dir = tempfile::tempdir().expect("helper");
        let attachments_dir = tempfile::tempdir().expect("attachments");
        let profile = directory.path().join("profile");
        let profile_str = profile.to_string_lossy().into_owned();
        fixture(&profile_str, SESSION_ID);
        let helper = helper_dir.path().to_string_lossy().into_owned();
        let attachments = attachments_dir.path().to_string_lossy().into_owned();
        let blob = encode_trajectory_metadata(
            Some(SESSION_ID),
            &[&file_url(&helper), &file_url(&attachments)],
        );
        remove_antigravity_session_files(
            &RemoveSessionFilesInput {
                profile_directory: &profile_str,
                session_id: Some(SESSION_ID),
                cwd: &helper,
            },
            &rows_with(blob),
        )
        .await;
        assert!(db_exists(&profile_str, SESSION_ID));
    }

    // TS: "keeps a 1.5+ session DB when its embedded session id mismatches or metadata is corrupt"
    #[tokio::test]
    async fn keeps_db_on_mismatched_or_corrupt_metadata() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cwd_dir = tempfile::tempdir().expect("cwd");
        let profile = directory.path().join("profile");
        let profile_str = profile.to_string_lossy().into_owned();
        fixture(&profile_str, SESSION_ID);
        let cwd = cwd_dir.path().to_string_lossy().into_owned();
        let wrong = encode_trajectory_metadata(Some(OTHER_SESSION_ID), &[&file_url(&cwd)]);
        remove_antigravity_session_files(
            &RemoveSessionFilesInput {
                profile_directory: &profile_str,
                session_id: Some(SESSION_ID),
                cwd: &cwd,
            },
            &rows_with(wrong),
        )
        .await;
        assert!(db_exists(&profile_str, SESSION_ID));

        let corrupt = vec![0xff; 10];
        remove_antigravity_session_files(
            &RemoveSessionFilesInput {
                profile_directory: &profile_str,
                session_id: Some(SESSION_ID),
                cwd: &cwd,
            },
            &rows_with(corrupt),
        )
        .await;
        assert!(db_exists(&profile_str, SESSION_ID));
    }

    fn entries_of(directory: &Path) -> Vec<String> {
        let mut entries: Vec<String> = fs::read_dir(directory)
            .expect("readdir")
            .map(|entry| entry.expect("entry").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        entries.sort();
        entries
    }

    // AntigravitySessionFiles.test.ts:226
    #[tokio::test]
    async fn moves_leftovers_aside_at_once_and_deletes_them_plus_older_retirees_later() {
        let parent = tempfile::tempdir().expect("parent");
        let runtime_temp = parent.path().join("abc123");
        let orphan = runtime_temp.join("run-orphan/_MEI123");
        fs::create_dir_all(&orphan).expect("mkdir");
        fs::write(orphan.join("payload.bin"), "stale").expect("payload");
        fs::create_dir_all(parent.path().join("abc123.old-unfinished/runtime")).expect("old");
        fs::create_dir_all(parent.path().join("other-instance")).expect("other");

        let remove_retired =
            retire_antigravity_runtime_temp_dirs(&runtime_temp.to_string_lossy()).await;
        assert!(!runtime_temp.exists());
        let mut retired = entries_of(parent.path());
        retired.retain(|entry| entry.starts_with("abc123.old-"));
        assert_eq!(retired.len(), 2, "{retired:?}");

        remove_retired.await;
        assert_eq!(entries_of(parent.path()), ["other-instance"]);
    }

    // AntigravitySessionFiles.test.ts:252. Taking every name for the folder it would move to
    // stands in for the full disk.
    #[tokio::test]
    async fn deletes_leftovers_inline_when_they_cannot_be_moved_aside() {
        let parent = tempfile::tempdir().expect("parent");
        let runtime_temp = parent.path().join("abc123");
        fs::create_dir_all(runtime_temp.join("run-orphan")).expect("mkdir");
        while make_temp_directory(parent.path(), "abc123.old-").is_ok() {}

        let remove_retired =
            retire_antigravity_runtime_temp_dirs(&runtime_temp.to_string_lossy()).await;
        assert!(!runtime_temp.exists());
        for entry in entries_of(parent.path()) {
            let retired = entries_of(&parent.path().join(&entry));
            assert!(retired.is_empty(), "{entry}: {retired:?}");
        }
        remove_retired.await;
        assert!(entries_of(parent.path()).is_empty());
    }

    #[test]
    fn session_id_and_trajectory_decoding() {
        assert!(is_native_session_id(SESSION_ID));
        assert!(!is_native_session_id("not-a-uuid"));
        assert!(
            !is_native_session_id("047c62f6-607b-11db-bfbe-f83b67e9e8b1"),
            "version 1 rejected"
        );
        assert!(
            !is_native_session_id("047c62f6-607b-44db-0fbe-f83b67e9e8b1"),
            "variant rejected"
        );

        let blob = encode_trajectory_metadata(Some(SESSION_ID), &["file:///ws/a", "file:///ws/b"]);
        let ownership = decode_trajectory_ownership(&blob).expect("ownership");
        assert_eq!(ownership.session_id.as_deref(), Some(SESSION_ID));
        assert_eq!(ownership.workspace_uris.len(), 4, "nested + flat URIs");
        assert_eq!(
            decode_session_metadata(r#"{"cwd":"/ws"}"#)
                .expect("meta")
                .cwd,
            "/ws"
        );
        assert!(decode_trajectory_ownership(&[0xff; 10]).is_none());
        let _ = no_rows();
    }
}
