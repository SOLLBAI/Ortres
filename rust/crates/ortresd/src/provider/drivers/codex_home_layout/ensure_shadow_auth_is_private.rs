#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/provider/Drivers/CodexHomeLayout.ts` lines 341-468.

use std::fs;

use super::{
    CodexHomeLayout, CodexHomeMode, CodexShadowHomeError, CodexShadowHomePathConflictError,
    CodexShadowHomePrivateEntrySymlinkError, KNOWN_SHARED_DIRECTORIES, LinkState,
    PRIVATE_ENTRY_NAMES, SHADOW_LOCAL_ENTRY_NAMES, ShadowInput, ensure_symlink, filesystem_error,
    join_path, read_link_state, remove_private_symlink,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderContinuationIdentity {
    pub driver_kind: String,
    pub continuation_key: String,
}

fn ensure_shadow_auth_is_private(input: &ShadowInput<'_>) -> Result<(), CodexShadowHomeError> {
    let entry_name = "auth.json";
    let auth_path = join_path(&[input.effective_home_path, entry_name]);
    match read_link_state(input, entry_name, &auth_path)? {
        LinkState::Symlink { .. } => Err(CodexShadowHomeError::PrivateEntrySymlink(
            CodexShadowHomePrivateEntrySymlinkError {
                shared_home_path: input.shared_home_path.to_owned(),
                effective_home_path: input.effective_home_path.to_owned(),
                entry_name: entry_name.to_owned(),
                path: auth_path,
            },
        )),
        _ => Ok(()),
    }
}

pub fn materialize_codex_shadow_home(layout: &CodexHomeLayout) -> Result<(), CodexShadowHomeError> {
    if layout.mode != CodexHomeMode::AuthOverlay {
        return Ok(());
    }
    let Some(effective_home_path) = layout.effective_home_path.as_deref() else {
        return Ok(());
    };
    if layout.shared_home_path == effective_home_path {
        return Err(CodexShadowHomeError::PathConflict(
            CodexShadowHomePathConflictError {
                shared_home_path: layout.shared_home_path.clone(),
                effective_home_path: effective_home_path.to_owned(),
            },
        ));
    }
    let input = ShadowInput {
        shared_home_path: &layout.shared_home_path,
        effective_home_path,
    };

    let make_directory = |directory_path: &str| -> Result<(), CodexShadowHomeError> {
        fs::create_dir_all(directory_path).map_err(|error| {
            filesystem_error(&input, "makeDirectory", directory_path, None, None, &error)
        })
    };

    make_directory(&layout.shared_home_path)?;
    make_directory(effective_home_path)?;
    for directory in KNOWN_SHARED_DIRECTORIES {
        make_directory(&join_path(&[layout.shared_home_path.as_str(), directory]))?;
    }

    let mut shared_entry_names = Vec::new();
    let read_dir = fs::read_dir(&layout.shared_home_path).map_err(|error| {
        filesystem_error(
            &input,
            "readDirectory",
            &layout.shared_home_path,
            None,
            None,
            &error,
        )
    })?;
    for entry in read_dir {
        let entry = entry.map_err(|error| {
            filesystem_error(
                &input,
                "readDirectory",
                &layout.shared_home_path,
                None,
                None,
                &error,
            )
        })?;
        shared_entry_names.push(entry.file_name().to_string_lossy().into_owned());
    }

    let mut entries: Vec<String> = KNOWN_SHARED_DIRECTORIES
        .iter()
        .map(|directory| (*directory).to_owned())
        .collect();
    for entry_name in shared_entry_names {
        if !PRIVATE_ENTRY_NAMES.contains(&entry_name.as_str())
            && !SHADOW_LOCAL_ENTRY_NAMES.contains(&entry_name.as_str())
            && !entries.contains(&entry_name)
        {
            entries.push(entry_name);
        }
    }

    for entry_name in PRIVATE_ENTRY_NAMES {
        if entry_name != "auth.json" {
            remove_private_symlink(&input, entry_name)?;
        }
    }

    for entry_name in &entries {
        if PRIVATE_ENTRY_NAMES.contains(&entry_name.as_str()) {
            continue;
        }
        ensure_symlink(&input, entry_name)?;
    }

    ensure_shadow_auth_is_private(&input)?;
    Ok(())
}

pub fn codex_continuation_identity(layout: &CodexHomeLayout) -> ProviderContinuationIdentity {
    ProviderContinuationIdentity {
        driver_kind: "codex".to_owned(),
        continuation_key: layout.continuation_key.clone(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::provider::drivers::codex_home_layout::{
        CodexHomeLayout, CodexSettings, create_symlink, resolve_codex_home_layout,
    };

    fn temp_dir(prefix: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "{prefix}{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn path_string(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn write_text_file(file_path: &Path, contents: &str) {
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        fs::write(file_path, contents).expect("write text file");
    }

    fn resolve_layout(shared_home_path: &Path, shadow_home_path: &Path) -> CodexHomeLayout {
        let shared_home = path_string(shared_home_path);
        resolve_codex_home_layout(
            &CodexSettings {
                home_path: shared_home.clone(),
                shadow_home_path: path_string(shadow_home_path),
            },
            &shared_home,
        )
    }

    fn symlinks_supported() -> bool {
        let directory = temp_dir("t3code-symlink-probe-");
        let target = directory.join("target");
        let link = directory.join("link");
        if fs::write(&target, "").is_err() {
            return false;
        }
        create_symlink(&target, &link).is_ok()
    }

    #[test]
    fn resolve_codex_home_layout_uses_shared_home_continuation_and_shadow_runtime() {
        let root = temp_dir("t3code-codex-layout-");
        let shared_home = root.join("shared");
        let shadow_home = root.join("shadow");
        let layout = resolve_layout(&shared_home, &shadow_home);

        assert_eq!(layout.mode, CodexHomeMode::AuthOverlay);
        assert_eq!(layout.shared_home_path, path_string(&shared_home));
        assert_eq!(layout.effective_home_path, Some(path_string(&shadow_home)));
        assert_eq!(
            layout.continuation_key,
            format!("codex:home:{}", path_string(&shared_home))
        );
    }

    #[test]
    fn materialize_codex_shadow_home_keeps_finder_metadata_local_across_repeated_setup() {
        if !symlinks_supported() {
            return;
        }
        let shared_home = temp_dir("t3code-codex-shared-");
        let shadow_home = temp_dir("t3code-codex-shadow-");
        write_text_file(&shared_home.join(".DS_Store"), "shared Finder metadata");
        write_text_file(&shadow_home.join(".DS_Store"), "shadow Finder metadata");
        write_text_file(&shadow_home.join("auth.json"), "{\"token\":\"shadow\"}");

        let layout = resolve_layout(&shared_home, &shadow_home);
        materialize_codex_shadow_home(&layout).expect("materialize shadow home");
        assert_eq!(
            fs::read_to_string(shadow_home.join(".DS_Store")).expect("read shadow metadata"),
            "shadow Finder metadata"
        );

        fs::remove_file(shadow_home.join(".DS_Store")).expect("remove shadow metadata");
        materialize_codex_shadow_home(&layout).expect("materialize shadow home again");
        assert!(!shadow_home.join(".DS_Store").exists());
        write_text_file(&shadow_home.join(".DS_Store"), "shadow Finder metadata");
        materialize_codex_shadow_home(&layout).expect("materialize shadow home a third time");

        assert_eq!(
            fs::read_to_string(shared_home.join(".DS_Store")).expect("read shared metadata"),
            "shared Finder metadata"
        );
        assert_eq!(
            fs::read_to_string(shadow_home.join(".DS_Store")).expect("read shadow metadata"),
            "shadow Finder metadata"
        );
        assert_eq!(
            fs::read_to_string(shadow_home.join("auth.json")).expect("read shadow auth"),
            "{\"token\":\"shadow\"}"
        );
        assert_eq!(
            fs::read_link(shadow_home.join("sessions")).expect("sessions link"),
            shared_home.join("sessions")
        );
    }

    #[test]
    fn materialize_codex_shadow_home_links_shared_state_and_keeps_auth_private() {
        if !symlinks_supported() {
            return;
        }
        let shared_home = temp_dir("t3code-codex-shared-");
        let shadow_home = temp_dir("t3code-codex-shadow-");
        fs::create_dir_all(shared_home.join("sessions")).expect("create shared sessions");
        write_text_file(&shared_home.join("config.toml"), "model = \"gpt-5\"\n");
        write_text_file(&shared_home.join("models_cache.json"), "{\"models\":[]}");
        write_text_file(&shared_home.join("auth.json"), "{\"token\":\"shared\"}");
        write_text_file(&shared_home.join("auth.lock"), "shared lock");
        write_text_file(&shadow_home.join("auth.json"), "{\"token\":\"shadow\"}");
        write_text_file(&shadow_home.join("auth.lock"), "shadow lock");
        create_symlink(
            &shared_home.join("models_cache.json"),
            &shadow_home.join("models_cache.json"),
        )
        .expect("create existing private symlink");

        let layout = resolve_layout(&shared_home, &shadow_home);
        materialize_codex_shadow_home(&layout).expect("materialize shadow home");

        assert_eq!(
            fs::read_link(shadow_home.join("sessions")).expect("sessions link"),
            shared_home.join("sessions")
        );
        assert_eq!(
            fs::read_link(shadow_home.join("config.toml")).expect("config link"),
            shared_home.join("config.toml")
        );
        assert_eq!(
            fs::read_link(shadow_home.join("mcp-oauth-locks")).expect("oauth locks link"),
            shared_home.join("mcp-oauth-locks")
        );
        assert!(!shadow_home.join("models_cache.json").exists());
        assert!(fs::read_link(shadow_home.join("auth.json")).is_err());
        assert_eq!(
            fs::read_to_string(shadow_home.join("auth.json")).expect("read shadow auth"),
            "{\"token\":\"shadow\"}"
        );
        assert!(fs::read_link(shadow_home.join("auth.lock")).is_err());
        assert_eq!(
            fs::read_to_string(shadow_home.join("auth.lock")).expect("read shadow auth lock"),
            "shadow lock"
        );
    }

    #[test]
    fn materialize_codex_shadow_home_replaces_sqlite_maintenance_lock_with_a_shared_link() {
        if !symlinks_supported() {
            return;
        }
        let shared_home = temp_dir("t3code-codex-shared-");
        let shadow_home = temp_dir("t3code-codex-shadow-");
        let shared_lock = shared_home.join(".sqlite-maintenance.lock");
        let shadow_lock = shadow_home.join(".sqlite-maintenance.lock");
        write_text_file(&shared_lock, "");
        write_text_file(&shadow_lock, "");
        write_text_file(&shadow_home.join("auth.json"), "{\"token\":\"shadow\"}");

        let layout = resolve_layout(&shared_home, &shadow_home);
        materialize_codex_shadow_home(&layout).expect("materialize shadow home");

        assert_eq!(
            fs::read_link(&shadow_lock).expect("sqlite maintenance lock link"),
            shared_lock
        );
    }

    #[test]
    fn materialize_codex_shadow_home_replaces_mcp_oauth_locks_with_a_shared_link() {
        if !symlinks_supported() {
            return;
        }
        let shared_home = temp_dir("t3code-codex-shared-");
        let shadow_home = temp_dir("t3code-codex-shadow-");
        write_text_file(
            &shared_home.join("mcp-oauth-locks/file-store.lock"),
            "shared lock",
        );
        write_text_file(
            &shadow_home.join("mcp-oauth-locks/file-store.lock"),
            "shadow lock",
        );
        write_text_file(&shadow_home.join("auth.json"), "{\"token\":\"shadow\"}");

        let layout = resolve_layout(&shared_home, &shadow_home);
        materialize_codex_shadow_home(&layout).expect("materialize shadow home");

        assert_eq!(
            fs::read_link(shadow_home.join("mcp-oauth-locks")).expect("oauth locks link"),
            shared_home.join("mcp-oauth-locks")
        );
        assert!(shared_home.join("mcp-oauth-locks/file-store.lock").exists());
    }

    #[test]
    fn materialize_codex_shadow_home_shares_local_thread_writer_locks_once_no_writer_holds_one() {
        if !symlinks_supported() {
            return;
        }
        let shared_home = temp_dir("t3code-codex-shared-");
        let shadow_home = temp_dir("t3code-codex-shadow-");
        let shadow_locks = shadow_home.join("thread-writer-locks");
        write_text_file(
            &shared_home.join("thread-writer-locks/session-a.lock"),
            "shared lock",
        );
        write_text_file(&shadow_locks.join(".coordination.lock"), "coordination");
        write_text_file(&shadow_locks.join(".DS_Store"), "Finder metadata");
        write_text_file(&shadow_locks.join("thread-a.lock"), "writer lock");
        write_text_file(&shadow_home.join("auth.json"), "{\"token\":\"shadow\"}");

        let layout = resolve_layout(&shared_home, &shadow_home);
        materialize_codex_shadow_home(&layout).expect("materialize shadow home with local lock");
        assert!(shadow_locks.join("thread-a.lock").exists());

        fs::remove_file(shadow_locks.join("thread-a.lock")).expect("release writer lock");
        materialize_codex_shadow_home(&layout).expect("materialize shadow home after release");
        assert_eq!(
            fs::read_link(&shadow_locks).expect("thread writer lock link"),
            shared_home.join("thread-writer-locks")
        );
    }

    #[test]
    fn materialize_codex_shadow_home_accepts_shadow_local_runtime_directories() {
        if !symlinks_supported() {
            return;
        }
        let shared_home = temp_dir("t3code-codex-shared-");
        let shadow_home = temp_dir("t3code-codex-shadow-");
        fs::create_dir_all(shared_home.join("log")).expect("create shared log");
        fs::create_dir_all(shared_home.join("memories")).expect("create shared memories");
        fs::create_dir_all(shared_home.join("tmp")).expect("create shared tmp");
        write_text_file(&shared_home.join("config.toml"), "model = \"gpt-5\"\n");
        fs::create_dir_all(shadow_home.join("log")).expect("create shadow log");
        fs::create_dir_all(shadow_home.join("memories")).expect("create shadow memories");
        fs::create_dir_all(shadow_home.join("tmp")).expect("create shadow tmp");
        write_text_file(&shadow_home.join("auth.json"), "{\"token\":\"shadow\"}");

        let layout = resolve_layout(&shared_home, &shadow_home);
        materialize_codex_shadow_home(&layout).expect("materialize shadow home");

        assert_eq!(
            fs::read_link(shadow_home.join("config.toml")).expect("config link"),
            shared_home.join("config.toml")
        );
        assert!(fs::read_link(shadow_home.join("log")).is_err());
        assert!(fs::read_link(shadow_home.join("memories")).is_err());
        assert!(fs::read_link(shadow_home.join("tmp")).is_err());
    }

    #[test]
    fn materialize_codex_shadow_home_rejects_shared_home_conflict() {
        let shared_home = temp_dir("t3code-codex-shared-");
        let layout = resolve_layout(&shared_home, &shared_home);

        let error = materialize_codex_shadow_home(&layout).expect_err("expected path conflict");
        let CodexShadowHomeError::PathConflict(error) = error else {
            panic!("expected path conflict error");
        };
        let shared = path_string(&shared_home);
        assert_eq!(error.shared_home_path, shared);
        assert_eq!(error.effective_home_path, shared);
        assert_eq!(
            error.message(),
            format!(
                "Codex shadow home path '{shared}' must be different from the shared home path '{shared}'."
            )
        );
    }

    #[test]
    fn materialize_codex_shadow_home_rejects_shared_entries_existing_as_real_files() {
        if !symlinks_supported() {
            return;
        }
        let shared_home = temp_dir("t3code-codex-shared-");
        let shadow_home = temp_dir("t3code-codex-shadow-");
        write_text_file(&shared_home.join("config.toml"), "shared config");
        write_text_file(&shadow_home.join("config.toml"), "shadow config");
        write_text_file(&shadow_home.join("auth.json"), "{\"token\":\"shadow\"}");

        let layout = resolve_layout(&shared_home, &shadow_home);
        let error = materialize_codex_shadow_home(&layout).expect_err("expected entry conflict");
        let CodexShadowHomeError::EntryConflict(error) = error else {
            panic!("expected entry conflict error");
        };
        assert_eq!(error.entry_name, "config.toml");
        assert_eq!(
            error.link_path,
            path_string(&shadow_home.join("config.toml"))
        );
        assert_eq!(
            error.target_path,
            path_string(&shared_home.join("config.toml"))
        );
        assert_eq!(error.shared_home_path, path_string(&shared_home));
        assert_eq!(error.effective_home_path, path_string(&shadow_home));
        assert_eq!(
            error.message(),
            format!(
                "Cannot create Codex shadow home entry 'config.toml' because '{}' already exists and is not a symlink.",
                path_string(&shadow_home.join("config.toml"))
            )
        );
    }
}
