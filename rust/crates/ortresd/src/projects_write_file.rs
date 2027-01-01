//! `projects.writeFile`, ported from `resolveWriteTarget` and `writeFile` in
//! `apps/server/src/workspace/WorkspaceFileSystem.ts`.
//!
//! An error carries the platform's own text, so a write that would fail is only a
//! [`WriteFailure`] and Node answers it, if there is one. A new file changes the entries of the search index, which Node refreshes on request.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ortres_fs::metadata::{is_within_root, namespaced_path};
use ortres_fs::read_file::{content_hash, is_plain_root, node_realpath, root_length, separator};
use serde_json::{Value, json};

use crate::methods::is_untrimmed;
use crate::node_calls::NodeCalls;
use crate::workspace_paths::{path_relative, path_resolve, resolve_relative_path_within_root};

/// `PROJECT_WRITE_FILE_PATH_MAX_LENGTH` in packages/contracts/src/project.ts.
const PATH_MAX_LENGTH: usize = 512;
const UTF8_BOM: &str = "\u{feff}";
/// Longer than Node's own limit on a request.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(45);

/// `ProjectWriteFileInput`; anything it would reject or trim goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    text("cwd").is_some_and(|cwd| !cwd.is_empty() && is_untrimmed(cwd))
        && text("relativePath")
            .is_some_and(|path| !path.is_empty() && path.encode_utf16().count() <= PATH_MAX_LENGTH)
        && text("contents").is_some()
        && payload.get("expectedHash").is_none_or(Value::is_string)
}

/// NTFS reaches `.git` through trailing dots and spaces, stream suffixes and `GIT~1`.
fn is_git_metadata_name(segment: &str) -> bool {
    let name = segment.split(':').next().unwrap_or_default();
    let name = name.trim_end_matches(['.', ' ']).to_uppercase();
    name == ".GIT" || name == "GIT~1"
}

/// `path.dirname` of a normalized absolute path.
fn dirname(path: &str) -> &str {
    match path.rfind(separator()) {
        Some(index) => &path[..index.max(root_length(path)).min(path.len())],
        None => path,
    }
}

/// `lstat`, with `Some(None)` for a missing entry. `None` leaves the folder unknown.
fn lstat(folder: &str, name: &str) -> Option<Option<Metadata>> {
    let path = format!(
        "{}{}{name}",
        folder.trim_end_matches(separator()),
        separator()
    );
    match std::fs::symlink_metadata(namespaced_path(&path)) {
        Ok(metadata) => Some(Some(metadata)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Some(None)
        }
        Err(_) => None,
    }
}

/// Git folders, renamed bare repositories included: their config and hooks can execute. A linked
/// worktree's `.git` file ends the walk, since worktrees can sit inside bare repositories.
fn is_in_git_folder(absolute_path: &str) -> Option<bool> {
    if absolute_path.split(separator()).any(is_git_metadata_name) {
        return Some(true);
    }
    let mut folder = dirname(absolute_path);
    loop {
        let head = lstat(folder, "HEAD")?.is_some();
        let common_dir = lstat(folder, "commondir")?.is_some();
        let objects = lstat(folder, "objects")?.is_some();
        let refs = lstat(folder, "refs")?.is_some();
        let dot_git = lstat(folder, ".git")?;
        if head && (common_dir || (objects && refs)) {
            return Some(true);
        }
        let parent = dirname(folder);
        if dot_git.is_some_and(|metadata| metadata.is_file()) || parent == folder {
            return Some(false);
        }
        folder = parent;
    }
}

/// Node's `CREATE_ALWAYS` open fails on a hidden or system file.
#[cfg(windows)]
fn node_can_overwrite(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    metadata.file_attributes() & HIDDEN_OR_SYSTEM == 0
}

#[cfg(not(windows))]
fn node_can_overwrite(_metadata: &Metadata) -> bool {
    true
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn create_temp_file(folder: &Path) -> std::io::Result<(PathBuf, File)> {
    loop {
        let name = format!(
            ".ortres-write-{}-{}.tmp",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = folder.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// A failed write or sync removes the temp file before the target is touched, so the old contents
/// remain; the rename replaces the target in one step and keeps its permissions.
fn replace_file(
    file_path: &Path,
    existing: Option<&Metadata>,
    write: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let folder = file_path
        .parent()
        .ok_or_else(|| std::io::Error::other("no parent folder"))?;
    let (temp_path, mut file) = create_temp_file(folder)?;
    let written: std::io::Result<()> = (|| {
        write(&mut file)?;
        if let Some(metadata) = existing {
            #[cfg(unix)]
            let permissions = {
                use std::os::unix::fs::PermissionsExt;
                std::fs::Permissions::from_mode(metadata.permissions().mode() & 0o7777)
            };
            #[cfg(not(unix))]
            let permissions = metadata.permissions();
            file.set_permissions(permissions)?;
        }
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    if existing.is_none() {
        match std::fs::symlink_metadata(file_path) {
            Ok(_) => {
                let _ = std::fs::remove_file(&temp_path);
                return Err(std::io::Error::new(
                    ErrorKind::AlreadyExists,
                    "file appeared while it was being created",
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                let _ = std::fs::remove_file(&temp_path);
                return Err(error);
            }
        }
    }
    if let Err(error) = std::fs::rename(&temp_path, file_path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(())
}

fn starts_with_utf8_bom(path: &std::path::Path) -> bool {
    let mut start = [0; 3];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok()
        && start == *UTF8_BOM.as_bytes()
}

/// The real path of `segments` below `real_root`, through the links of those that exist. An entry
/// that is there but does not resolve is a dangling link, so nothing is created through it.
fn resolve_target(real_root: &str, segments: &[&str]) -> Option<String> {
    for depth in (1..=segments.len()).rev() {
        let (existing, missing) = segments.split_at(depth);
        let candidate = path_resolve(&[&[real_root][..], existing].concat());
        match node_realpath(&candidate) {
            Ok(real) => return Some(path_resolve(&[&[real.as_str()][..], missing].concat())),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if std::fs::symlink_metadata(namespaced_path(&candidate)).is_ok() {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
    Some(path_resolve(&[&[real_root][..], segments].concat()))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Written {
    pub relative_path: String,
    /// The file is new, so the search index has to be refreshed.
    pub created: bool,
}

/// `projectFileFailureContext` in ws.ts, without the paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteFailure {
    OutsideWorkspace,
    ResolvesOutsideWorkspace,
    Stale,
    Operation(&'static str),
}

/// Writes a file of `cwd`, which the caller has found inside a workspace.
pub fn write(payload: &Value) -> Result<Written, WriteFailure> {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    let (cwd, relative_path, contents) = (text("cwd"), text("relativePath"), text("contents"));
    let failed = WriteFailure::Operation;
    let target = resolve_relative_path_within_root(cwd, relative_path)
        .map_err(|_| WriteFailure::OutsideWorkspace)?;
    // An NTFS stream name resolves in ways not ported here.
    if !is_plain_root(cwd) || (cfg!(windows) && relative_path.contains(':')) {
        return Err(failed("realpath-target"));
    }
    let real_root =
        node_realpath(&path_resolve(&[cwd])).map_err(|_| failed("realpath-workspace-root"))?;
    let inside = path_relative(cwd, &target.absolute_path);
    let segments: Vec<&str> = inside.split(separator()).collect();
    let real = resolve_target(&real_root, &segments).ok_or(failed("realpath-target"))?;
    // The path as named is checked too: a `.git/config` link resolves away the `.git`.
    let named = path_resolve(&[&real_root, &inside]);
    if !is_plain_root(&real)
        || !is_within_root(&real, &real_root)
        || is_in_git_folder(&real).ok_or(failed("stat"))?
        || is_in_git_folder(&named).ok_or(failed("stat"))?
    {
        return Err(WriteFailure::ResolvesOutsideWorkspace);
    }
    let file_path = namespaced_path(&real);
    let existing = match std::fs::symlink_metadata(&file_path) {
        Ok(metadata)
            if metadata.is_file()
                && node_can_overwrite(&metadata)
                && !metadata.permissions().readonly() =>
        {
            Some(metadata)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        _ => return Err(failed("write-file")),
    };
    let created = existing.is_none();
    if let Some(expected) = payload.get("expectedHash").and_then(Value::as_str) {
        let current = (!created)
            .then(|| std::fs::read_to_string(&file_path).ok())
            .flatten()
            .map(|text| {
                let text = text.strip_prefix(UTF8_BOM).unwrap_or(&text);
                content_hash(text)
            });
        if current.as_deref() != Some(expected) {
            return Err(WriteFailure::Stale);
        }
    }
    // `readFile` decodes the BOM away, so an editor save would otherwise drop it from the file.
    let keeps_bom = !created && !contents.starts_with(UTF8_BOM) && starts_with_utf8_bom(&file_path);
    let mut bytes = Vec::with_capacity(contents.len() + UTF8_BOM.len());
    if keeps_bom {
        bytes.extend_from_slice(UTF8_BOM.as_bytes());
    }
    bytes.extend_from_slice(contents.as_bytes());

    if created {
        std::fs::create_dir_all(namespaced_path(dirname(&real)))
            .map_err(|_| failed("make-directory"))?;
    }
    replace_file(&file_path, existing.as_ref(), |file| file.write_all(&bytes))
        .map_err(|_| failed("write-file"))?;
    Ok(Written {
        relative_path: target.relative_path,
        created,
    })
}

/// `workspaceEntries.refresh`. ortresd's own index follows the watcher; Node's, which it builds for
/// the requests handed back to it, is refreshed before the write is answered, as in Node.
pub async fn refresh_entries(node: &NodeCalls, cwd: &str) {
    let refreshed = node
        .call(
            "refreshWorkspaceEntries",
            json!({ "cwd": cwd }),
            REFRESH_TIMEOUT,
        )
        .await;
    if let Err(error) = refreshed {
        tracing::warn!(?error, "Failed to refresh workspace search index");
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use crate::node_calls::test_link::FakeLink as _;
    use std::path::{Path, PathBuf};

    use pretty_assertions::assert_eq;

    use super::*;

    fn golden(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/golden/projects.writeFile")
                .join(name),
        )
        .expect("golden file")
    }

    fn workspace(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("dir");
        for (name, text) in files {
            write(dir.path(), name, text);
        }
        let root = node_realpath(&dir.path().to_string_lossy()).expect("root");
        (dir, root)
    }

    fn write(root: &Path, name: &str, text: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, text).expect("write");
        path
    }

    fn save(cwd: &str, relative_path: &str, contents: &str) -> Option<Written> {
        super::write(&json!({ "cwd": cwd, "relativePath": relative_path, "contents": contents }))
            .ok()
    }

    #[test]
    fn saves_like_node_and_hands_back_the_rest() {
        let tree: Value = serde_json::from_str(&golden("tree.json")).expect("tree");
        let (dir, root) = workspace(&[]);
        for folder in tree["dirs"].as_array().expect("dirs") {
            std::fs::create_dir_all(dir.path().join(folder.as_str().expect("dir"))).expect("mkdir");
        }
        for (name, text) in tree["files"].as_object().expect("files") {
            write(dir.path(), name, text.as_str().expect("text"));
        }
        let recorded = golden("node.ndjson");
        assert_eq!(recorded.lines().count(), 18);
        for line in recorded.lines() {
            let case: Value = serde_json::from_str(line).expect("case");
            let name = case["name"].as_str().expect("name");
            let mut payload = case["payload"].clone();
            for key in ["cwd", "relativePath"] {
                let mut text = payload[key].as_str().expect("path").to_owned();
                if !cfg!(windows) {
                    text = text.replace('\\', "/");
                }
                payload[key] = json!(text.replace("<ROOT>", &root));
            }
            assert!(is_valid_input(&payload), "{name}");
            let expected = case["exit"].get("ok").map(|answer| Written {
                relative_path: answer["relativePath"].as_str().expect("path").to_owned(),
                created: name == "new-file",
            });
            let failure = |failure| match failure {
                WriteFailure::OutsideWorkspace => "workspace_path_outside_root",
                WriteFailure::ResolvesOutsideWorkspace => "resolved_path_outside_root",
                WriteFailure::Stale => "stale_file",
                WriteFailure::Operation(_) => "operation_failed",
            };
            let expected = expected.ok_or(case["exit"]["err"]["failure"].as_str().unwrap_or(""));
            assert_eq!(super::write(&payload).map_err(failure), expected, "{name}");
        }
        let files: Value = serde_json::from_str(&golden("files.json")).expect("files");
        for (name, text) in files.as_object().expect("files") {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(name))
                    .ok()
                    .as_deref(),
                text.as_str(),
                "{name}"
            );
        }
    }

    #[test]
    fn refuses_every_spelling_of_a_git_folder() {
        let (dir, root) = workspace(&[
            (".git/config", "[core]\n"),
            (".bare/HEAD", "ref: refs/heads/main\n"),
            (".bare/objects/info/packs", ""),
            (".bare/refs/heads/main", ""),
            (".bare/hooks/pre-push", "old"),
            (".bare/worktrees/main/HEAD", "ref: refs/heads/main\n"),
            (".bare/worktrees/main/commondir", "../..\n"),
        ]);
        // Only a linked worktree's `.git` file ends the upward check, not any `.git` folder.
        std::fs::create_dir(dir.path().join(".bare/hooks/.git")).expect("mkdir");
        let below = |name: &str| format!("{root}{}{name}", separator());
        for (cwd, relative_path) in [
            (root.clone(), ".git/config"),
            (root.clone(), ".git/hooks/pre-commit"),
            (root.clone(), "sub/.git"),
            (root.clone(), ".GIT/config"),
            (root.clone(), ".gıt/config"),
            (root.clone(), "GIT~1/config"),
            (root.clone(), ".bare/config"),
            (below(".bare"), "hooks/post-checkout"),
            (
                below(&format!(".bare{}hooks", separator())),
                "post-checkout",
            ),
            (root.clone(), ".bare/hooks/pre-push"),
            (root.clone(), ".bare/worktrees/main/commondir"),
            (below(".git"), "config"),
            (below(".bare"), "HEAD"),
        ] {
            assert_eq!(save(&cwd, relative_path, "x"), None, "{relative_path}");
        }
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).ok();
        assert_eq!(read(".git/config").as_deref(), Some("[core]\n"));
        assert_eq!(read(".bare/hooks/pre-push").as_deref(), Some("old"));
        assert!(!dir.path().join("sub").exists());
        assert!(!dir.path().join(".bare/config").exists());
        assert!(!dir.path().join(".bare/hooks/post-checkout").exists());
        for (name, git) in [
            (".git", true),
            (".gıt", true),
            (".git. ", true),
            (".git::$INDEX_ALLOCATION", true),
            ("git~1", true),
            (".gitignore", false),
            ("lib.git", false),
        ] {
            assert_eq!(is_git_metadata_name(name), git, "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn follows_links_only_inside_the_workspace() {
        use std::os::unix::fs::symlink;
        let (outside, _) = workspace(&[("existing.md", "outside\n")]);
        let (dir, root) = workspace(&[
            ("docs/README.md", "old\n"),
            ("shared/config", "[core]\n"),
            ("a\\b.md", "old\n"),
        ]);
        let link =
            |target: &Path, name: &str| symlink(target, dir.path().join(name)).expect("link");
        std::fs::create_dir(dir.path().join(".git")).expect("mkdir");
        link(outside.path(), "linked-dir");
        link(&outside.path().join("existing.md"), "linked.md");
        link(&outside.path().join("missing.md"), "dangling.md");
        link(Path::new("docs/README.md"), "README.md");
        link(Path::new("../shared/config"), ".git/config");
        for name in [
            "linked.md",
            "linked-dir/existing.md",
            "linked-dir/new.md",
            "linked-dir/nested/new.md",
            "dangling.md",
            ".git/config",
        ] {
            assert_eq!(save(&root, name, "x"), None, "{name}");
        }
        assert_eq!(
            save(&root, "README.md", "new\n"),
            Some(Written {
                relative_path: "README.md".to_owned(),
                created: false,
            })
        );
        link(&dir.path().join("docs"), "docs-alias");
        assert!(save(&root, "docs-alias/plans/plan.md", "# Plan\n").is_some_and(|w| w.created));
        // `..` after a link in cwd is resolved by name, as for the relative path.
        link(&dir.path().join("docs/plans"), "plans-alias");
        assert!(save(&format!("{root}/plans-alias/.."), "dotdot.md", "dotdot\n").is_some());
        assert!(save(&root, "a\\b.md", "new\n").is_some());
        let read = |path: PathBuf| std::fs::read_to_string(path).ok();
        assert_eq!(
            read(dir.path().join("docs/plans/plan.md")).as_deref(),
            Some("# Plan\n")
        );
        assert_eq!(
            read(dir.path().join("dotdot.md")).as_deref(),
            Some("dotdot\n")
        );
        assert!(!outside.path().join("new.md").exists());
        assert_eq!(
            read(dir.path().join("docs/README.md")).as_deref(),
            Some("new\n")
        );
        assert_eq!(read(dir.path().join("a\\b.md")).as_deref(), Some("new\n"));
        assert_eq!(
            read(dir.path().join("shared/config")).as_deref(),
            Some("[core]\n")
        );
        assert_eq!(
            read(outside.path().join("existing.md")).as_deref(),
            Some("outside\n")
        );
        assert_eq!(
            std::fs::read_link(dir.path().join("README.md")).expect("link"),
            Path::new("docs/README.md")
        );
    }

    #[test]
    fn keeps_the_old_contents_when_a_write_fails() {
        let (dir, _root) = workspace(&[("notes.txt", "old\n")]);
        let path = dir.path().join("notes.txt");
        let existing = std::fs::symlink_metadata(&path).expect("metadata");
        let failed = replace_file(&path, Some(&existing), |file| {
            file.write_all(b"partial")?;
            Err(std::io::Error::other("disk full"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "old\n");
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read_dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("notes.txt")]);
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_mode_of_a_replaced_file() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, root) = workspace(&[("script.sh", "old\n")]);
        let path = dir.path().join("script.sh");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o751)).expect("chmod");
        assert!(save(&root, "script.sh", "new\n").is_some());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "new\n");
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o751);
    }

    #[tokio::test]
    async fn asks_node_to_refresh_its_entries() {
        use futures::StreamExt;
        let node = std::sync::Arc::new(NodeCalls::default());
        // Node away: the write stands, as it does when Node's own refresh fails.
        refresh_entries(&node, "/work").await;
        let mut requests = node.subscribe();
        let answered = async {
            let request = requests.next().await.expect("request").expect("batch")[0].clone();
            assert_eq!(request["tag"], json!("refreshWorkspaceEntries"));
            assert_eq!(request["payload"], json!({ "cwd": "/work" }));
            let id = request["id"].as_u64().expect("id");
            node.answer(id, ortres_protocol::Exit::Success(Value::Null));
        };
        tokio::join!(refresh_entries(&node, "/work"), answered);
    }

    #[test]
    fn refuses_a_write_when_the_file_changed_since_it_was_read() {
        let (_dir, root) = workspace(&[("a.txt", "old\n")]);
        let stale = json!({
            "cwd": root, "relativePath": "a.txt", "contents": "mine\n",
            "expectedHash": "not-the-current-hash"
        });
        assert_eq!(super::write(&stale).unwrap_err(), WriteFailure::Stale);
        let fresh = json!({
            "cwd": root, "relativePath": "a.txt", "contents": "mine\n",
            "expectedHash": content_hash("old\n")
        });
        assert!(super::write(&fresh).is_ok());
    }

    #[test]
    fn validates_like_the_schema() {
        let valid = json!({ "cwd": "/w", "relativePath": " a ", "contents": "" });
        assert!(is_valid_input(&valid));
        for (key, value) in [
            ("cwd", json!("")),
            ("cwd", json!("/w ")),
            ("relativePath", json!("")),
            ("relativePath", json!("a".repeat(513))),
            ("contents", json!(null)),
        ] {
            let mut payload = valid.clone();
            payload[key] = value;
            assert!(!is_valid_input(&payload), "{key}");
        }
    }
}
