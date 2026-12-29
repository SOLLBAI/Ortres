use std::time::SystemTime;

use pretty_assertions::assert_eq;

use super::*;

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn state_with_db(home: &Path) -> PathBuf {
    let state = home.join("userdata");
    std::fs::create_dir_all(&state).unwrap();
    let database = state.join("statev2.sqlite");
    crate::without_node::new_database::ensure(&database, &mut |_| {}).unwrap();
    state
}

fn backups(state: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(state.join(BACKUP_FOLDER)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn makes_one_complete_copy_with_manifest_and_marker() {
    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    let cases = [
        ("settings.json", "{\"theme\":\"dark\"}"),
        ("keybindings.json", "[]"),
        ("environment-id", "env-1"),
    ];
    for (name, content) in cases {
        std::fs::write(state.join(name), content).unwrap();
    }
    for (folder, files) in [
        ("secrets", &[("signing", "secret")][..]),
        ("mtls", &[("cert.pem", "cert")][..]),
        ("themes", &[("dark.json", "{}")][..]),
        ("agent-profiles", &[("one.md", "profile")][..]),
    ] {
        std::fs::create_dir_all(state.join(folder)).unwrap();
        for (name, content) in files {
            std::fs::write(state.join(folder).join(name), content).unwrap();
        }
    }
    std::fs::create_dir_all(state.join("attachments")).unwrap();
    std::fs::write(state.join("attachments").join("a"), "a").unwrap();
    std::fs::create_dir_all(state.join("logs")).unwrap();
    std::fs::write(state.join("logs").join("l"), "l").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            state.join("secrets"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        std::fs::set_permissions(
            state.join("secrets").join("signing"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }

    let copy = copy_before_start(&state, "1.2.3", now_ms() + 1000)
        .unwrap()
        .expect("copy");
    assert!(copy.join("statev2.sqlite").is_file());
    for (name, content) in cases {
        assert_eq!(
            std::fs::read_to_string(copy.join(name)).unwrap(),
            content,
            "{name}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(copy.join("secrets").join("signing")).unwrap(),
        "secret"
    );
    assert!(!copy.join("attachments").exists());
    assert!(!copy.join("logs").exists());
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(copy.join(MANIFEST_FILE)).unwrap()).unwrap();
    assert_eq!(manifest.version, "1.2.3");
    assert_eq!(manifest.not_copied, ["attachments", "caches", "logs"]);
    assert!(manifest.copied.contains(&"themes".to_owned()));
    assert!(manifest.copied.contains(&"secrets".to_owned()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&copy.join("secrets")), 0o700);
        assert_eq!(mode(&copy.join("secrets").join("signing")), 0o600);
    }
    let marker: OwnerMarker =
        serde_json::from_slice(&std::fs::read(state.join(MARKER_FILE)).unwrap()).unwrap();
    assert_eq!(marker.owner, "rust");
    assert_eq!(marker.version, "1.2.3");
}

#[test]
fn refuses_when_the_disk_has_too_little_space_and_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    std::fs::write(state.join("settings.json"), "{\"keep\":true}").unwrap();
    let error = copy_with_free(&state, "1.2.3", now_ms() + 1000, Some(0))
        .unwrap_err()
        .to_string();
    assert!(error.contains("not enough free space"), "{error}");
    assert!(!state.join(BACKUP_FOLDER).exists());
    assert!(!state.join(MARKER_FILE).exists());
    assert_eq!(
        std::fs::read_to_string(state.join("settings.json")).unwrap(),
        "{\"keep\":true}"
    );
}

#[test]
fn removes_an_unfinished_copy_and_starts_again() {
    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    std::fs::write(state.join("settings.json"), "{}").unwrap();
    let parent = state.join(BACKUP_FOLDER);
    std::fs::create_dir_all(parent.join(".unfinished-1")).unwrap();
    std::fs::write(parent.join(".unfinished-1").join("partial"), "x").unwrap();

    let copy = copy_before_start(&state, "1.2.3", now_ms() + 1000)
        .unwrap()
        .expect("copy");
    assert!(copy.is_dir());
    assert_eq!(backups(&state).len(), 1);
    assert!(
        backups(&state)
            .iter()
            .all(|name| !name.starts_with(UNFINISHED_PREFIX))
    );
}

#[test]
fn does_not_copy_again_while_rust_owns_the_home() {
    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    std::fs::write(state.join("settings.json"), "{}").unwrap();
    let future = now_ms() + 10_000;
    let first = copy_before_start(&state, "1.2.3", future)
        .unwrap()
        .expect("first copy");
    let second = copy_before_start(&state, "1.2.3", future + 1).unwrap();
    assert!(second.is_none());
    assert_eq!(backups(&state).len(), 1);

    // A newer state file means Node (or the user) wrote after Rust recorded its marker.
    let mut marker: OwnerMarker =
        serde_json::from_slice(&std::fs::read(state.join(MARKER_FILE)).unwrap()).unwrap();
    marker.recorded_at = 0;
    std::fs::write(
        state.join(MARKER_FILE),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let third = copy_before_start(&state, "1.2.3", future + 2)
        .unwrap()
        .expect("second copy");
    assert_ne!(third, first);
    assert_eq!(backups(&state).len(), 2);
}

#[test]
fn copies_without_a_missing_optional_folder() {
    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    std::fs::write(state.join("settings.json"), "{}").unwrap();
    let copy = copy_before_start(&state, "1.2.3", now_ms() + 1000)
        .unwrap()
        .expect("copy");
    assert!(!copy.join("themes").exists());
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(copy.join(MANIFEST_FILE)).unwrap()).unwrap();
    assert_eq!(manifest.copied, ["statev2.sqlite", "settings.json"]);
}
