#![allow(clippy::expect_used, clippy::unwrap_used)]

//! [`ServerGitWorkflow`] over the machine's Git, and a stand-in for Node's side of its writes.

use crate::node_calls::test_link::FakeLink as _;
use std::sync::Mutex;

use futures::StreamExt;
use ortres_protocol::{CauseReason, Exit};

use super::*;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::project::project_service::test_fixture::Fixture;
use crate::vcs_driver_registry as registry;
use crate::vcs_write::{SHARE_BRANCH_BASE, WRITE_LEASE, WRITE_RELEASE};

pub fn vcs_state() -> Arc<VcsState> {
    let vcs = Arc::new(VcsState::default());
    vcs.set_git(Some("git".to_owned()));
    vcs.set_collation_ported(true);
    vcs
}

pub fn server_git(
    vcs: &Arc<VcsState>,
    sql: &SqlClient,
    server_settings: Arc<dyn ServerSettingsService>,
    worktrees_dir: &str,
) -> ServerGitWorkflow {
    let definitions = built_in_source_control_definitions().unwrap();
    let registry = registry::make(registry::vcs_process(), Arc::new(|_| "auto".to_owned()));
    ServerGitWorkflow {
        vcs: Arc::clone(vcs),
        registry: Arc::new(registry),
        git: "git".to_owned(),
        host: Arc::new(HostGit::new("git".to_owned(), Arc::new(definitions))),
        sql: sql.clone(),
        server_settings,
        worktrees_dir: worktrees_dir.to_owned(),
        home_directory: "/nonexistent".to_owned(),
    }
}

pub fn a_server_git(vcs: &Arc<VcsState>, worktrees_dir: &str) -> ServerGitWorkflow {
    let fixture = Fixture::new();
    let settings = Arc::clone(&fixture.settings) as _;
    server_git(vcs, &fixture.deps.sql, settings, worktrees_dir)
}

/// Gives every lock it is asked for, or none, and keeps what it was asked.
pub struct NodeLocks {
    asked: Arc<Mutex<Vec<String>>>,
    serving: tokio::task::JoinHandle<()>,
}

impl NodeLocks {
    pub fn serve(vcs: &Arc<VcsState>, gives: bool) -> Self {
        let mut requests = vcs.node().subscribe();
        let node = Arc::clone(vcs.node());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let serving = tokio::spawn(async move {
            while let Some(Ok(batch)) = requests.next().await {
                for request in batch {
                    let payload = &request["payload"];
                    let tag = request["tag"].as_str().unwrap();
                    let text = |key: &str| payload[key].as_str().unwrap().to_owned();
                    let mut exit = Exit::Success(Value::Null);
                    match tag {
                        WRITE_LEASE => {
                            seen.lock().unwrap().push(text("lock"));
                            if !gives {
                                exit = Exit::Failure(vec![CauseReason::Die(json!("refused"))]);
                            }
                        }
                        WRITE_RELEASE if gives => {
                            seen.lock().unwrap().push("given back".to_owned());
                        }
                        SHARE_BRANCH_BASE => {
                            seen.lock()
                                .unwrap()
                                .push(format!("share {}", text("branch")));
                        }
                        _ => {}
                    }
                    node.answer(request["id"].as_u64().unwrap(), exit);
                }
            }
        });
        Self { asked, serving }
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

impl Drop for NodeLocks {
    fn drop(&mut self) {
        self.serving.abort();
    }
}
