use std::time::{SystemTime, UNIX_EPOCH};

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

/// The takeover of the tables asks the same before its backup.
#[test]
fn asks_the_disk_how_much_is_free() {
    let home = tempfile::tempdir().unwrap();
    ensure_free_space(home.path(), 1).unwrap();
    let error = ensure_free_space(home.path(), u64::MAX).unwrap_err();
    assert!(error.to_string().contains("not enough free space"));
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
fn copies_again_only_after_node_had_the_home() {
    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    std::fs::write(state.join("settings.json"), "{}").unwrap();
    let start = |now| copy_before_start(&state, "1.2.3", now).unwrap();
    let first = start(1).expect("first copy");
    // What the server itself writes while it runs.
    std::fs::write(state.join("settings.json"), "{\"changed\":true}").unwrap();
    let database = rusqlite::Connection::open(state.join(DATABASE)).unwrap();
    database.execute_batch("CREATE TABLE later (id)").unwrap();
    drop(database);
    assert_eq!(start(2), None);
    assert_eq!(backups(&state).len(), 1);

    // As a Node server does.
    std::fs::remove_file(state.join(MARKER_FILE)).unwrap();
    assert_ne!(start(3).expect("second copy"), first);
    assert_eq!(start(4), None);
    assert_eq!(backups(&state).len(), 2);
}

#[test]
fn copies_a_database_of_an_older_version() {
    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    let database = rusqlite::Connection::open(state.join(DATABASE)).unwrap();
    let newest = "DELETE FROM effect_sql_migrations
        WHERE migration_id = (SELECT MAX(migration_id) FROM effect_sql_migrations)";
    assert_eq!(database.execute(newest, []).unwrap(), 1);
    drop(database);
    let copy = copy_before_start(&state, "1.2.3", 1)
        .unwrap()
        .expect("copy");
    assert!(copy.join(DATABASE).is_file());
}

#[cfg(unix)]
#[test]
fn copies_what_links_lead_to() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let home = tempfile::tempdir().unwrap();
    let state = state_with_db(home.path());
    let elsewhere = home.path().join("dotfiles");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("dark.json"), "dark").unwrap();
    std::fs::write(elsewhere.join("settings.json"), "mine").unwrap();
    let private = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(elsewhere.join("settings.json"), private).unwrap();
    symlink(&elsewhere, elsewhere.join("around")).unwrap();
    symlink(&elsewhere, state.join("themes")).unwrap();
    symlink(elsewhere.join("settings.json"), state.join("settings.json")).unwrap();
    symlink(home.path().join("gone"), state.join("keybindings.json")).unwrap();

    let copy = copy_before_start(&state, "1.2.3", 1)
        .unwrap()
        .expect("copy");
    let theme = std::fs::read_to_string(copy.join("themes").join("dark.json")).unwrap();
    assert_eq!(theme, "dark");
    assert!(!copy.join("themes").join("around").exists());
    assert!(!copy.join("keybindings.json").exists());
    let settings = std::fs::symlink_metadata(copy.join("settings.json")).unwrap();
    assert!(settings.is_file());
    assert_eq!(settings.permissions().mode() & 0o777, 0o600);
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
