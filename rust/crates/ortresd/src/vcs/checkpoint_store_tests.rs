use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::project::project_service::test_fixture::{git, native, temp_directory};
use crate::vcs_driver_registry;

const CHECKPOINT_REF: &str = "refs/t3/test/store";

fn store() -> VcsCheckpointStore {
    let git = vcs_driver_registry::vcs_process();
    let registry = vcs_driver_registry::make(git, Arc::new(|_| "auto".to_owned()));
    VcsCheckpointStore::new(Arc::new(registry), "git")
}

fn folder(cwd: String) -> CheckpointFolder {
    CheckpointFolder {
        cwd,
        checkpoint_ref: CHECKPOINT_REF.to_owned(),
        exclude_paths: vec!["own".to_owned()],
    }
}

#[tokio::test]
async fn captures_finds_restores_and_deletes_the_checkpoint_of_a_folder_inside_a_repository() {
    let (_folder, root) = temp_directory("checkpoint-store-");
    git(&root, &["init", "-q", "-b", "main"]);
    let path = |relative: &str| native(format!("{root}/nested/{relative}"));
    std::fs::create_dir_all(path("own")).unwrap();
    let write = |relative: &str, contents: &str| std::fs::write(path(relative), contents).unwrap();
    let read = |relative: &str| std::fs::read_to_string(path(relative)).unwrap();
    write("a.txt", "captured");
    write("own/a.txt", "captured");
    let (store, folder) = (store(), folder(native(format!("{root}/nested"))));
    let has = || store.has_checkpoint_ref(&folder.cwd, CHECKPOINT_REF);

    assert_eq!(has().await, Ok(false));
    assert_eq!(store.restore_checkpoint(&folder).await, Ok(false));
    assert_eq!(store.capture_checkpoint(&folder, None).await, Ok(()));
    assert_eq!(has().await, Ok(true));
    let captured = git(&root, &["ls-tree", "-r", "--name-only", CHECKPOINT_REF]);
    assert_eq!(captured, "nested/a.txt");

    write("a.txt", "later");
    write("own/a.txt", "later");
    assert_eq!(store.restore_checkpoint(&folder).await, Ok(true));
    assert_eq!([read("a.txt"), read("own/a.txt")], ["captured", "later"]);

    let refs = [CHECKPOINT_REF.to_owned()];
    let deleted = store.delete_checkpoint_refs(&folder.cwd, &refs).await;
    assert_eq!(deleted, Ok(()));
    assert_eq!(has().await, Ok(false));
}

#[tokio::test]
async fn refuses_a_folder_without_a_repository() {
    let (_folder, root) = temp_directory("checkpoint-store-plain-");
    let (store, folder) = (store(), folder(root.clone()));
    let refused = json!({
        "_tag": "VcsUnsupportedOperationError",
        "operation": "VcsDriverRegistry.resolve",
        "kind": "unknown",
        "detail": format!("No supported VCS repository was detected at {root}."),
    });
    let has = store.has_checkpoint_ref(&root, CHECKPOINT_REF).await;
    assert_eq!(has, Err(refused.clone()));
    let captured = store.capture_checkpoint(&folder, None).await;
    assert_eq!(captured, Err(refused.clone()));
    let restored = store.restore_checkpoint(&folder).await;
    assert_eq!(restored, Err(refused.clone()));
    let deleted = store.delete_checkpoint_refs(&root, &[]).await;
    assert_eq!(deleted, Err(refused));
}
