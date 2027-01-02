#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::checkpoint_restore_safety::{
    CheckpointContext, ProviderSession, ShellSnapshot, ThreadRecords, ThreadRecordsFilter,
    ThreadShell,
};

struct TempFolder(PathBuf);

impl TempFolder {
    fn new(name: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "t3-v2-rollback-{name}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

struct Steps {
    context: RollbackContext,
    threads: Vec<ThreadShell>,
    archived_threads: Vec<ThreadShell>,
    managed_worktree: bool,
    sessions: Vec<ProviderSession>,
    workspace_root: String,
    other_file: PathBuf,
    calls: Mutex<Vec<&'static str>>,
}

impl RestoreSafetyStores for Steps {
    type Error = io::Error;

    async fn get_shell_snapshot(&self) -> io::Result<ShellSnapshot> {
        Ok(ShellSnapshot {
            threads: self.threads.clone(),
            archived_threads: self.archived_threads.clone(),
        })
    }

    async fn get_thread_records(
        &self,
        _: &str,
        _: &[&str],
        _: ThreadRecordsFilter<'_>,
    ) -> io::Result<ThreadRecords> {
        panic!("unexpected getThreadRecords")
    }

    async fn get_checkpoint_context(&self, _: &str) -> io::Result<CheckpointContext> {
        Ok(CheckpointContext::default())
    }

    async fn get_provider_sessions(&self, _: &str) -> io::Result<Vec<ProviderSession>> {
        Ok(self.sessions.clone())
    }

    async fn get_project_workspace_root(&self, _: &str) -> io::Result<Option<String>> {
        Ok(Some(self.workspace_root.clone()))
    }
}

impl RollbackSteps for Steps {
    type Target = ();
    type Session = ();
    type Snapshot = ();

    async fn get_checkpoint_rollback_context(
        &self,
        _: &RollbackInput,
    ) -> io::Result<RollbackContext> {
        Ok(self.context.clone())
    }

    async fn find_task_folder(&self, _: &str) -> io::Result<Option<RollbackTaskFolder>> {
        Ok(None)
    }

    async fn is_managed_restore_worktree(
        &self,
        _: &str,
        _: Option<&RollbackTaskFolder>,
    ) -> io::Result<bool> {
        Ok(self.managed_worktree)
    }

    async fn rollback_target(
        &self,
        _: &RollbackInput,
        _: &RollbackContext,
    ) -> Result<(), StepError<io::Error>> {
        Ok(())
    }

    async fn recreate_worktree(
        &self,
        _: &RollbackInput,
        _: &RollbackContext,
        _: Option<&RollbackTaskFolder>,
    ) -> Result<(), StepError<io::Error>> {
        Ok(())
    }

    async fn repository_restore(
        &self,
        _: &RollbackInput,
        _: &RollbackContext,
    ) -> io::Result<RepositoryRestore> {
        panic!("the thread has no task folder")
    }

    async fn open_session(&self, _: &RollbackInput, _: &RollbackContext) -> io::Result<()> {
        Ok(())
    }

    async fn rollback_thread(&self, (): &(), _: &RollbackContext, (): &()) -> io::Result<()> {
        self.calls.lock().unwrap().push("provider");
        Ok(())
    }

    async fn restore(&self, _: &[RestoreTarget], _: &[RollbackScope]) -> io::Result<()> {
        self.calls.lock().unwrap().push("files");
        std::fs::remove_file(&self.other_file)
    }

    async fn record_rollback(
        &self,
        _: &RollbackInput,
        _: &RollbackContext,
        _: Option<()>,
        _: &[RollbackScope],
    ) -> io::Result<()> {
        Ok(())
    }
}

async fn preserves_overlapping_workspace_files(owner: &str) {
    let parent = TempFolder::new(owner);
    let cwd = parent.0.join("worktree");
    let nested = cwd.join("nested");
    let sibling = parent.0.join("worktree2");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir(&sibling).unwrap();
    let other_file = nested.join("other-thread.txt");
    std::fs::write(&other_file, "other thread's uncommitted work").unwrap();
    let shared_provider = owner == "shared-provider";
    let managed = owner == "managed-archived";
    let steps = Steps {
        context: RollbackContext {
            thread: RollbackThread {
                deleted_at: None,
                worktree_path: Some(text(&cwd)),
                active_provider_thread_id: Some("restore-provider".to_owned()),
                model_instance_id: "restore-instance".to_owned(),
            },
            provider_thread: Some(RollbackProviderThread {
                id: "restore-provider".to_owned(),
                provider_session_id: Some("restore-session".to_owned()),
                provider_instance_id: "restore-instance".to_owned(),
            }),
            checkpoint: Some(RollbackCheckpoint {
                id: "restore-checkpoint".to_owned(),
                scope_id: "restore-scope".to_owned(),
                status: "ready".to_owned(),
                ..RollbackCheckpoint::default()
            }),
            scope: Some(RollbackScope {
                id: "restore-scope".to_owned(),
                cwd: text(&cwd),
                repository_path: None,
                ..RollbackScope::default()
            }),
            runs_to_rollback: vec!["later-run".to_owned()],
            ..RollbackContext::default()
        },
        threads: if managed {
            Vec::new()
        } else {
            vec![ThreadShell {
                id: "restore-other".to_owned(),
                project_id: "restore-project".to_owned(),
                worktree_path: Some(text(match owner {
                    "ancestor" | "conversation" => &parent.0,
                    "nested" => &nested,
                    _ => &sibling,
                })),
                ..ThreadShell::default()
            }]
        },
        archived_threads: if managed {
            vec![ThreadShell {
                id: "archived-home".to_owned(),
                project_id: "restore-project".to_owned(),
                worktree_path: None,
                ..ThreadShell::default()
            }]
        } else {
            Vec::new()
        },
        managed_worktree: managed,
        sessions: if owner == "provider" || shared_provider {
            vec![ProviderSession {
                cwd: text(if shared_provider { &cwd } else { &nested }),
                status: "running".to_owned(),
                supports_multiple_provider_threads_per_session: shared_provider,
            }]
        } else {
            Vec::new()
        },
        workspace_root: text(&parent.0),
        other_file: other_file.clone(),
        calls: Mutex::default(),
    };
    let restore_files = owner != "conversation";
    let input = RollbackInput {
        thread_id: "restore-current".to_owned(),
        provider_thread_id: "restore-provider".to_owned(),
        checkpoint_id: "restore-checkpoint".to_owned(),
        scope_id: "restore-scope".to_owned(),
        restore_files: Some(restore_files),
        request_id: None,
    };
    let result = execute(&input, &steps).await;
    let calls = steps.calls.lock().unwrap().clone();
    if [
        "sibling",
        "shared-provider",
        "conversation",
        "managed-archived",
    ]
    .contains(&owner)
    {
        result.unwrap();
        let expected: &[&str] = if restore_files {
            &["provider", "files"]
        } else {
            &["provider"]
        };
        assert_eq!(calls, expected);
        assert_eq!(other_file.exists(), !restore_files);
    } else {
        let error = result.unwrap_err();
        assert_eq!(error.reason, RollbackFailureReason::SharedWorkspace);
        assert_eq!(error.message(), SHARED_WORKSPACE_RESTORE_MESSAGE);
        assert_eq!(calls, Vec::<&str>::new());
        assert_eq!(
            std::fs::read_to_string(&other_file).unwrap(),
            "other thread's uncommitted work"
        );
    }
}

#[tokio::test]
async fn preserves_overlapping_workspace_files_owner_nested() {
    preserves_overlapping_workspace_files("nested").await;
}

#[tokio::test]
async fn preserves_overlapping_workspace_files_owner_ancestor() {
    preserves_overlapping_workspace_files("ancestor").await;
}

#[tokio::test]
async fn preserves_overlapping_workspace_files_owner_provider() {
    preserves_overlapping_workspace_files("provider").await;
}

#[tokio::test]
async fn preserves_overlapping_workspace_files_owner_sibling() {
    preserves_overlapping_workspace_files("sibling").await;
}

#[tokio::test]
async fn preserves_overlapping_workspace_files_owner_shared_provider() {
    preserves_overlapping_workspace_files("shared-provider").await;
}

#[tokio::test]
async fn preserves_overlapping_workspace_files_owner_conversation() {
    preserves_overlapping_workspace_files("conversation").await;
}

#[tokio::test]
async fn preserves_overlapping_workspace_files_owner_managed_archived() {
    preserves_overlapping_workspace_files("managed-archived").await;
}

#[test]
fn a_task_folders_project_checkout_uses_its_root() {
    let folder = json!({
        "root": "/worktrees/feature",
        "projectPath": "/worktrees/feature/ctx",
    });
    let project_path = "/worktrees/feature/ctx";
    assert_eq!(
        managed_restore_root(project_path, Some(&folder)),
        "/worktrees/feature"
    );
    assert_eq!(
        managed_restore_root("/worktrees/other", Some(&folder)),
        "/worktrees/other"
    );
    assert_eq!(
        managed_restore_root("/worktrees/other", None),
        "/worktrees/other"
    );
}
