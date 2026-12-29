use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::server_ownership::hold_server_ownership_lock;

/// A user with an old home.
struct User {
    folder: TempDir,
}

impl User {
    fn new() -> Self {
        let user = Self {
            folder: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(user.legacy().join("userdata")).unwrap();
        std::fs::write(user.legacy().join("userdata/statev2.sqlite"), "keep me").unwrap();
        user
    }

    fn legacy(&self) -> PathBuf {
        self.folder.path().join(".t3")
    }

    fn new_home(&self) -> PathBuf {
        self.folder.path().join(".ortres")
    }

    async fn usual(&self) -> anyhow::Result<PathBuf> {
        usual_home(self.folder.path().to_str().unwrap(), None).await
    }

    fn assert_not_moved(&self) {
        assert!(std::fs::symlink_metadata(self.new_home()).is_err());
        assert_eq!(database(&self.legacy()), "keep me");
    }
}

fn database(home: &Path) -> String {
    std::fs::read_to_string(home.join("userdata/statev2.sqlite")).unwrap()
}

#[tokio::test]
async fn moves_the_old_home_once_and_leaves_a_pointer() {
    let user = User::new();
    for _ in 0..2 {
        assert_eq!(user.usual().await.unwrap(), user.new_home());
        assert_eq!(database(&user.new_home()), "keep me");
        let left = std::fs::symlink_metadata(user.legacy()).unwrap();
        if left.file_type().is_symlink() {
            assert_eq!(database(&user.legacy()), "keep me");
        } else {
            assert!(user.legacy().join(MOVED_NOTE).is_file());
        }
    }
}

#[tokio::test]
async fn leaves_the_old_home_where_there_is_a_new_one() {
    let user = User::new();
    std::fs::create_dir(user.new_home()).unwrap();
    assert_eq!(user.usual().await.unwrap(), user.new_home());
    assert_eq!(database(&user.legacy()), "keep me");
    assert_eq!(std::fs::read_dir(user.new_home()).unwrap().count(), 0);
}

#[tokio::test]
async fn never_moves_a_home_that_a_server_has() {
    for state_dir in STATE_DIRS {
        let user = User::new();
        let state = user.legacy().join(state_dir).join("server-runtime.json");
        let held = hold_server_ownership_lock(&state).unwrap();
        assert_eq!(user.usual().await.unwrap(), user.legacy(), "{state_dir}");
        user.assert_not_moved();
        drop(held);
        assert_eq!(user.usual().await.unwrap(), user.new_home(), "{state_dir}");
    }
}

#[tokio::test]
async fn never_moves_the_home_of_a_server_from_before_the_lock() {
    let user = User::new();
    let state = json!({
        "version": 1,
        "pid": std::process::id(),
        "port": 1,
        "origin": "http://127.0.0.1:1",
        // Later than this process began, or its id would count as used again.
        "startedAt": "2099-01-01T00:00:00.000Z",
    });
    let path = user.legacy().join("userdata/server-runtime.json");
    std::fs::write(path, state.to_string()).unwrap();
    assert_eq!(user.usual().await.unwrap(), user.legacy());
    user.assert_not_moved();
}

#[tokio::test]
async fn does_not_hide_what_a_link_leads_to() {
    let user = User::new();
    let elsewhere = user.folder.path().join("elsewhere");
    std::fs::rename(user.legacy(), &elsewhere).unwrap();
    let (link, target) = (user.legacy(), elsewhere);
    let (link, target) = (link.to_str().unwrap(), target.to_str().unwrap());
    create_link(link, target, LinkType::Junction).unwrap();
    let refused = user.usual().await.unwrap_err().to_string();
    assert!(refused.contains("is a link"), "{refused}");
    user.assert_not_moved();
}

/// A folder cannot take the place of a link.
#[cfg(unix)]
#[tokio::test]
async fn keeps_the_old_home_when_it_cannot_be_moved() {
    let user = User::new();
    std::os::unix::fs::symlink("nowhere", user.new_home()).unwrap();
    assert_eq!(user.usual().await.unwrap(), user.legacy());
    assert_eq!(database(&user.legacy()), "keep me");
}

#[tokio::test]
async fn makes_nothing_without_an_old_home() {
    let folder = tempfile::tempdir().unwrap();
    let user = folder.path().to_str().unwrap();
    let usual = usual_home(user, Some(" ")).await.unwrap();
    assert_eq!(usual, folder.path().join(".ortres"));
    let kept = folder.path().join("kept");
    let usual = usual_home(user, kept.to_str()).await.unwrap();
    assert_eq!(usual, kept);
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn needs_to_know_the_folder_of_the_user() {
    for unknown in ["", "home"] {
        assert!(usual_home(unknown, None).await.is_err(), "{unknown:?}");
    }
}
