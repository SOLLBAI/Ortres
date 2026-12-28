#![allow(clippy::unwrap_used)]

use std::sync::Mutex;

use ortres_orchestration::thread_launch_service::CreateWorktreeProgress;

/// Writes down what a creation reports.
#[derive(Default)]
pub struct Reported(Mutex<Vec<String>>);

impl Reported {
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }

    fn add(&self, line: String) {
        self.0.lock().unwrap().push(line);
    }
}

impl CreateWorktreeProgress for Reported {
    fn on_worktree_claimed(&self, path: &str) {
        self.add(format!("claimed {path}"));
    }

    fn on_checkout_progress(&self, percent: i64) {
        self.add(format!("checkout {percent}"));
    }

    fn on_submodules_started(&self) {
        self.add("submodules started".to_owned());
    }

    fn on_submodules_disabled(&self, source: &str) {
        self.add(format!("submodules disabled in {source}"));
    }

    /// Their number depends on the machine.
    fn on_submodule_line(&self, line: &str) {
        if line.starts_with("Submodule path") {
            self.add("submodule checked out".to_owned());
        }
        if line.starts_with("Receiving objects") {
            self.add("submodule received".to_owned());
        }
    }

    fn on_submodules_finished(&self, ok: bool, detail: Option<&str>) {
        self.add(format!("submodules finished {ok} {detail:?}"));
    }

    fn on_task_folder_claimed(&self, root: &str, project_path: &str, branch: &str) {
        self.add(format!("folder {root} {project_path} {branch}"));
    }

    fn on_repository(&self, name: &str, done: usize, total: usize) {
        self.add(format!("{name} {done} of {total}"));
    }
}
