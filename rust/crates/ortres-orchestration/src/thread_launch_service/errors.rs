//! The error classes of `ThreadLaunchService.ts`.

use std::error::Error;
use std::fmt;

use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorError;
use crate::thread_management_service::ThreadManagementFailure;

/// `ThreadLaunchError["operation"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadLaunchOperation {
    ResolveProject,
    ReadReceipt,
    GenerateMetadata,
    ProvisionWorktree,
    RunSetupScript,
    CreateThread,
    UpdateThread,
    DispatchMessage,
    ReleaseRun,
    FailRun,
}

impl ThreadLaunchOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ResolveProject => "resolve-project",
            Self::ReadReceipt => "read-receipt",
            Self::GenerateMetadata => "generate-metadata",
            Self::ProvisionWorktree => "provision-worktree",
            Self::RunSetupScript => "run-setup-script",
            Self::CreateThread => "create-thread",
            Self::UpdateThread => "update-thread",
            Self::DispatchMessage => "dispatch-message",
            Self::ReleaseRun => "release-run",
            Self::FailRun => "fail-run",
        }
    }
}

/// `ThreadLaunchError`.
#[derive(Debug)]
pub struct ThreadLaunchError {
    pub operation: ThreadLaunchOperation,
    pub command_id: String,
    pub project_id: String,
    pub thread_id: Option<String>,
    pub cause: WriteCause,
}

impl fmt::Display for ThreadLaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Thread launch {} failed during {}.",
            self.command_id,
            self.operation.as_str()
        )
    }
}

impl Error for ThreadLaunchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

/// What `launch` and a preparation fail with.
#[derive(Debug)]
pub enum ThreadLaunchFailure {
    Launch(ThreadLaunchError),
    /// `ThreadManagementProviderInstanceDisabledError`, an error that nothing mapped, or a defect.
    Management(ThreadManagementFailure),
}

impl From<ThreadLaunchError> for ThreadLaunchFailure {
    fn from(error: ThreadLaunchError) -> Self {
        Self::Launch(error)
    }
}

impl From<ThreadManagementFailure> for ThreadLaunchFailure {
    fn from(error: ThreadManagementFailure) -> Self {
        Self::Management(error)
    }
}

impl From<OrchestratorError> for ThreadLaunchFailure {
    fn from(error: OrchestratorError) -> Self {
        Self::Management(error.into())
    }
}

impl fmt::Display for ThreadLaunchFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Launch(error) => error.fmt(f),
            Self::Management(error) => error.fmt(f),
        }
    }
}

impl Error for ThreadLaunchFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Launch(error) => error.source(),
            Self::Management(error) => error.source(),
        }
    }
}

/// `mapError`: what a launch or preparation says of an error in one of its steps.
#[derive(Debug, Clone, Copy)]
pub(super) struct Failing<'a> {
    pub command_id: &'a str,
    pub project_id: &'a str,
    pub thread_id: Option<&'a str>,
}

impl<'a> Failing<'a> {
    pub fn in_thread(self, thread_id: &'a str) -> Self {
        Self {
            thread_id: Some(thread_id),
            ..self
        }
    }

    pub fn during(
        self,
        operation: ThreadLaunchOperation,
        cause: impl Into<WriteCause>,
    ) -> ThreadLaunchFailure {
        ThreadLaunchFailure::Launch(ThreadLaunchError {
            operation,
            command_id: self.command_id.to_owned(),
            project_id: self.project_id.to_owned(),
            thread_id: self.thread_id.map(str::to_owned),
            cause: cause.into(),
        })
    }

    /// [`Self::during`] for an error of the threads. `Effect.mapError` leaves a defect alone.
    pub fn rejected(
        self,
        operation: ThreadLaunchOperation,
        error: impl Into<ThreadManagementFailure>,
    ) -> ThreadLaunchFailure {
        let error = error.into();
        if error.is_defect() {
            ThreadLaunchFailure::Management(error)
        } else {
            self.during(operation, error)
        }
    }
}

/// `failureDetail`.
pub(super) fn failure_detail(error: &ThreadLaunchFailure) -> String {
    match error {
        ThreadLaunchFailure::Launch(error) => format!(
            "Workspace preparation failed during {}: {}",
            error.operation.as_str().replace('-', " "),
            error.cause
        ),
        ThreadLaunchFailure::Management(error) => {
            format!("Workspace preparation failed: {error}")
        }
    }
}

/// What `checkWorktreeBase` fails with: one variant per error class, named without `ThreadLaunch`.
#[derive(Debug)]
pub enum WorktreeBaseError {
    BaseRef {
        project_id: String,
        project_title: String,
        workspace_root: String,
        base_ref: String,
        cause: Option<WriteCause>,
    },
    BranchExists {
        project_id: String,
        project_title: String,
        branch: String,
    },
    BranchConflict {
        project_id: String,
        project_title: String,
        branch: String,
        conflicting_branch: String,
    },
    NotRepository {
        project_id: String,
        project_title: String,
        workspace_root: String,
    },
    /// `TaskFolderError`.
    TaskFolder(WriteCause),
}

impl WorktreeBaseError {
    /// The `_tag` of the TypeScript class.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::BaseRef { .. } => "ThreadLaunchBaseRefError",
            Self::BranchExists { .. } => "ThreadLaunchBranchExistsError",
            Self::BranchConflict { .. } => "ThreadLaunchBranchConflictError",
            Self::NotRepository { .. } => "ThreadLaunchNotRepositoryError",
            Self::TaskFolder(_) => "TaskFolderError",
        }
    }
}

impl fmt::Display for WorktreeBaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BaseRef {
                project_title,
                workspace_root,
                base_ref,
                ..
            } => write!(
                f,
                "Base ref \"{base_ref}\" does not resolve to a commit in project \"{project_title}\" ({workspace_root})."
            ),
            Self::BranchExists {
                project_title,
                branch,
                ..
            } => write!(
                f,
                "Branch \"{branch}\" already exists in project \"{project_title}\"."
            ),
            Self::BranchConflict {
                project_title,
                branch,
                conflicting_branch,
                ..
            } => write!(
                f,
                "Branch \"{branch}\" cannot be created in project \"{project_title}\": branch \"{conflicting_branch}\" exists."
            ),
            Self::NotRepository {
                project_title,
                workspace_root,
                ..
            } => write!(
                f,
                "Project \"{project_title}\" ({workspace_root}) is not a Git repository."
            ),
            Self::TaskFolder(error) => error.fmt(f),
        }
    }
}

impl Error for WorktreeBaseError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::BaseRef {
                cause: Some(cause), ..
            }
            | Self::TaskFolder(cause) => Some(cause.as_ref()),
            _ => None,
        }
    }
}
