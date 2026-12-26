//! What the checkpoint commands ask a repository, and the settings they share.

use serde_json::Value;

use super::GitCheckpoints;

/// What `resolveCaptureRepository` answers. `None`: this Git could not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CaptureRepository {
    pub git_common_dir: String,
    pub index_path: Option<String>,
    pub top_level: Option<String>,
    /// `cwd` below the top level, with a `/` at its end; empty at the top level.
    pub prefix: String,
    pub head_exists: bool,
    pub head: Option<String>,
}

/// `indexConfig` of a capture. Scratch split-index writes can expire sharedindex files still used
/// by the real index.
pub(super) const INDEX_CONFIG: [&str; 8] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "sparse.expectFilesOutsideOfPatterns=false",
    "-c",
    "core.splitIndex=false",
    "-c",
    "splitIndex.sharedIndexExpire=never",
];

/// `durableWrite`. Git defaults and macOS writeout-only can leave empty refs after crashes; flush
/// before publication. Set fsync first: Git 2.36 ignores unknown batch without resetting the method.
#[cfg(any(target_os = "macos", windows))]
pub(super) const DURABLE_WRITE: &[&str] = &[
    "-c",
    "core.fsync=objects,reference",
    "-c",
    "core.fsyncMethod=fsync",
    "-c",
    "core.fsyncMethod=batch",
];
#[cfg(not(any(target_os = "macos", windows)))]
pub(super) const DURABLE_WRITE: &[&str] = &[
    "-c",
    "core.fsync=objects,reference",
    "-c",
    "core.fsyncMethod=fsync",
];

/// `longPaths`. Checkpoints must handle existing paths beyond Windows MAX_PATH, even when
/// core.longpaths is disabled in the user's Git configuration.
pub(super) const LONG_PATHS: &[&str] = if cfg!(windows) {
    &["-c", "core.longpaths=true"]
} else {
    &[]
};

/// `excludedPathspecs`. Nested checkouts have their own checkpoints; unexcluded, the outer one
/// records them as gitlinks.
pub(super) fn excluded_pathspecs(exclude_paths: &[String]) -> Vec<String> {
    (exclude_paths.iter())
        .map(|path| format!(":(exclude,literal){path}"))
        .collect()
}

impl GitCheckpoints {
    /// `filterIgnoredPaths`: the paths Git does not ignore.
    pub(super) async fn filter_ignored_paths(
        &self,
        cwd: &str,
        paths: &[String],
    ) -> Result<Vec<String>, Value> {
        let _ = (cwd, paths);
        todo!("RESTORE")
    }

    /// `hasHeadCommit`.
    pub(super) async fn has_head_commit(
        &self,
        cwd: &str,
        env: &[(String, String)],
    ) -> Result<bool, Value> {
        let _ = (cwd, env);
        todo!("RESTORE")
    }

    /// `resolveCaptureRepository`.
    pub(super) async fn capture_repository(&self, cwd: &str) -> Result<CaptureRepository, Value> {
        let _ = cwd;
        todo!("RESTORE")
    }

    /// `listSubmodules`: their folders. Submodules outside a nested workspace are left out.
    pub(super) async fn list_submodules(&self, cwd: &str) -> Result<Vec<String>, Value> {
        let _ = cwd;
        todo!("RESTORE")
    }
}
