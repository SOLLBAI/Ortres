#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/project/ManagedProjectFolders.ts`: the folders Ortres makes itself,
//! for threads without a project (Scratch) and for projects started from a name.

use std::io::ErrorKind;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, WeakShared};
use ortres_fs::read_file::node_realpath;
use ortres_orchestration::project_commands::ProjectIconOverride;
use ortres_orchestration::sql_client::Clock;
use ortres_protocol::message::error_defect;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::branch_names::{fold_latin_diacritics, new_project_folder_name};
use ortres_shared::js_text::js_trim;
use ortres_store::payload_scalars::format_iso_millis;
use regex::Regex;
use serde_json::Value;

use super::project_service::{
    ProjectBootstrapInput, ProjectCreateInput, ProjectService, ProjectServiceError,
    ProjectUpdateInput, blocking,
};
use crate::git_execute::{GitResult, GitRun};
use crate::git_workflow_service::GitWorkflow;
use crate::nested_defect::{caused_by, defect, file_system_defect, git_command_error_message};
use crate::workspace_paths::path_resolve;

pub mod rpc;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchUnavailableError {
    pub base_dir: String,
    pub repository_root: Option<String>,
}

impl ScratchUnavailableError {
    pub fn message(&self) -> String {
        let Some(repository_root) = &self.repository_root else {
            return "Threads without a project are not available on this environment.".to_owned();
        };
        format!(
            "Threads without a project are off because the T3 home {} is inside the Git repository {repository_root}. If that repository was created by mistake, move {repository_root}/.git out of the way; otherwise point ORTRES_HOME (or --base-dir) at a folder outside it. Then restart Ortres.",
            self.base_dir
        )
    }
}

#[derive(Debug)]
pub struct ScratchFolderError {
    pub folder: String,
    /// The `PlatformError`, as `Schema.Defect` sends it.
    pub cause: Value,
}

impl ScratchFolderError {
    pub fn message(&self) -> String {
        "Failed to create the folder for threads without a project.".to_owned()
    }
}

#[derive(Debug)]
pub struct ScratchProjectError {
    pub workspace_root: String,
    pub cause: ProjectServiceError,
}

#[derive(Debug)]
pub enum ScratchError {
    Unavailable(ScratchUnavailableError),
    Folder(ScratchFolderError),
    Project(ScratchProjectError),
}

impl ScratchError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "ScratchUnavailableError",
            Self::Folder(_) => "ScratchFolderError",
            Self::Project(_) => "ScratchProjectError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unavailable(error) => error.message(),
            Self::Folder(error) => error.message(),
            Self::Project(_) => {
                "Failed to create the project for threads without a project.".to_owned()
            }
        }
    }

    /// As `Schema.Defect` sends it.
    pub fn to_defect(&self) -> Value {
        let cause = match self {
            Self::Unavailable(_) => return error_defect(self.tag(), &self.message()),
            Self::Folder(error) => error.cause.clone(),
            Self::Project(error) => error.cause.to_defect(),
        };
        caused_by(self.tag(), &self.message(), cause)
    }
}

impl From<ScratchFolderError> for ScratchError {
    fn from(error: ScratchFolderError) -> Self {
        Self::Folder(error)
    }
}

/// Where No project threads keep their folders, whether or not this T3 home allows them.
pub fn scratch_folder_root(base_dir: &str) -> String {
    path_resolve(&[base_dir, "scratch"])
}

fn is_missing_executable(cause: &Value) -> bool {
    cause["_tag"] == "PlatformError" && cause["reason"]["_tag"] == "NotFound"
}

#[derive(Debug)]
pub struct NamedProjectFolderError {
    pub folder: String,
    /// A `GitCommandError` as JSON, a `PlatformError` as `Schema.Defect` sends it, or a text.
    pub cause: Value,
}

#[derive(Debug)]
pub struct NamedProjectCreateError {
    pub workspace_root: String,
    pub cause: ProjectServiceError,
}

#[derive(Debug)]
pub enum NamedProjectError {
    Folder(NamedProjectFolderError),
    Create(NamedProjectCreateError),
}

impl NamedProjectError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Folder(_) => "NamedProjectFolderError",
            Self::Create(_) => "NamedProjectCreateError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            // The spawner checks cwd before spawning, so NotFound from spawn itself means a
            // missing executable.
            Self::Folder(NamedProjectFolderError { cause, .. })
                if cause["_tag"] == "GitCommandError"
                    && is_missing_executable(&cause["cause"])
                    && cause["cause"]["reason"]["method"] == "spawn" =>
            {
                "Git isn't installed on this machine. Install Git to create a project.".to_owned()
            }
            Self::Folder(_) => "Failed to create the project folder.".to_owned(),
            Self::Create(NamedProjectCreateError {
                workspace_root,
                cause: ProjectServiceError::Node(refusal),
            }) if refusal.outcome_unknown => format!(
                "Failed to create the project. {} Folder: {workspace_root}",
                refusal.message
            ),
            Self::Create(_) => "Failed to create the project.".to_owned(),
        }
    }

    /// As `Schema.Defect` sends it.
    pub fn to_defect(&self) -> Value {
        let cause = match self {
            Self::Folder(error) if error.cause.is_string() => error.cause.clone(),
            Self::Folder(error) => defect(&error.cause),
            Self::Create(error) => error.cause.to_defect(),
        };
        caused_by(self.tag(), &self.message(), cause)
    }
}

impl From<NamedProjectFolderError> for NamedProjectError {
    fn from(error: NamedProjectFolderError) -> Self {
        Self::Folder(error)
    }
}

/// The `GitVcsDriver` methods a named project's repository is made with. An error is a
/// `GitCommandError` as JSON; `cause` holds the `PlatformError` of a git that did not start.
pub trait ProjectRepositoryGit: Send + Sync {
    fn read_config_value<'a>(
        &'a self,
        cwd: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>>;

    /// Dropping the future must end the git it started: the folder it writes goes next.
    fn execute<'a>(&'a self, run: GitRun<'a>) -> BoxFuture<'a, Result<GitResult, Value>>;
}

fn folder_words(text: &str) -> String {
    let lower = fold_latin_diacritics(text).to_lowercase();
    let words: Vec<&str> = lower
        .split(|letter| !matches!(letter, 'a'..='z' | '0'..='9'))
        .filter(|word| !word.is_empty())
        .take(5)
        .collect();
    let words: String = words.join("-").chars().take(48).collect();
    words.trim_end_matches('-').to_owned()
}

const ICON_BACKGROUNDS: [&str; 15] = [
    "#dc2626", "#ea580c", "#d97706", "#16a34a", "#059669", "#0d9488", "#0891b2", "#0284c7",
    "#2563eb", "#4f46e5", "#7c3aed", "#9333ea", "#c026d3", "#db2777", "#e11d48",
];

const MAX_NAMED_FOLDER_ATTEMPTS: u32 = 100;

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

static WORDS: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").ok());

/// `ProjectFaviconResolver` finds assets/icon.svg on every clone.
fn named_project_icon_svg(name: &str) -> String {
    let mut initials = String::new();
    if let Some(words) = WORDS.as_ref() {
        let firsts = words.find_iter(name).take(2);
        initials.extend(firsts.filter_map(|word| word.as_str().chars().next()));
    }
    let mut initials = initials.to_uppercase();
    if initials.is_empty() {
        initials.push(js_trim(name).chars().next().unwrap_or('?'));
    }
    let mut hash = 0_u32;
    for letter in name.chars() {
        hash = hash.wrapping_mul(31).wrapping_add(u32::from(letter));
    }
    let background = ICON_BACKGROUNDS[hash as usize % ICON_BACKGROUNDS.len()];
    let font_size = if initials.encode_utf16().count() > 1 {
        26
    } else {
        32
    };
    [
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">"#.to_owned(),
        format!(r#"  <rect width="64" height="64" rx="14" fill="{background}"/>"#),
        format!(
            r##"  <text x="32" y="32" dy="0.35em" text-anchor="middle" font-family="ui-sans-serif, system-ui, -apple-system, sans-serif" font-size="{font_size}" font-weight="600" fill="#ffffff">{}</text>"##,
            escape_xml(&initials)
        ),
        "</svg>".to_owned(),
        String::new(),
    ]
    .join("\n")
}

fn named_project_readme(name: &str) -> String {
    [
        r#"<img src="assets/icon.svg" width="64" height="64" alt="">"#,
        "",
        &format!("# {name}"),
        "",
        "Created in [Ortres](https://github.com/SOLLBAI/Ortres).",
        "",
    ]
    .join("\n")
}

fn describe_commit_failure(stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    let no_identity = [
        "identity unknown",
        "tell me who you are",
        "no name was given",
        "no email was given",
    ];
    if no_identity.iter().any(|told| lower.contains(told)) {
        return "Git has no name or email on this machine. Set user.name and user.email, then commit."
            .to_owned();
    }
    (stderr.split('\n').map(js_trim))
        .rfind(|line| !line.is_empty())
        .unwrap_or("Git could not make the first commit.")
        .to_owned()
}

fn is_git_missing(error: &Value) -> bool {
    error["_tag"] == "GitManagerError"
        && error["cause"]["_tag"] == "VcsProcessSpawnError"
        && is_missing_executable(&error["cause"]["cause"])
}

const REMOVE_ATTEMPTS: usize = 3;

/// `fileSystem.remove(folder, { recursive: true })`, its failure ignored. A git that was just
/// ended can still finish one write into the folder being emptied, so that one is emptied again.
fn remove_folder(folder: &str) {
    for _ in 0..REMOVE_ATTEMPTS {
        match std::fs::remove_dir_all(folder) {
            Err(error) if error.kind() != ErrorKind::NotFound => {}
            _ => return,
        }
    }
}

/// A folder this service just made. Dropping it, as a cancelled request does, removes it again.
struct ClaimedFolder {
    path: String,
    kept: bool,
}

impl ClaimedFolder {
    fn keep(mut self) -> String {
        self.kept = true;
        std::mem::take(&mut self.path)
    }
}

impl Drop for ClaimedFolder {
    fn drop(&mut self) {
        if !self.kept {
            remove_folder(&self.path);
        }
    }
}

/// `claimFreeFolder`. A non-recursive mkdir claims a name atomically; racers move on after
/// `AlreadyExists`. `None` once `folder_for` has no more names.
async fn claim_free_folder<E>(
    folder_for: impl Fn(u32) -> Option<String>,
    on_error: impl Fn(String, std::io::Error) -> E,
) -> Result<Option<ClaimedFolder>, E> {
    for attempt in 1.. {
        let Some(folder) = folder_for(attempt) else {
            return Ok(None);
        };
        let path = folder.clone();
        let claimed = blocking(move || {
            std::fs::create_dir(&path).map(|()| ClaimedFolder { path, kept: false })
        });
        match claimed.await {
            Ok(claimed) => return Ok(Some(claimed)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(on_error(folder, error)),
        }
    }
    Ok(None)
}

async fn make_directory(folder: &str) -> std::io::Result<()> {
    let folder = folder.to_owned();
    blocking(move || std::fs::create_dir_all(folder)).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchProject {
    pub project_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderForThreadInput {
    pub project_id: String,
    pub thread_id: String,
    pub text: String,
}

/// What `createNamedProject` answers. `commit_error` is left out of the JSON when there is none.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedProject {
    pub project_id: String,
    pub workspace_root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_error: Option<String>,
}

/// What this service asks of `ProjectService`, which runs in Node while ortresd serves.
pub trait Projects: Send + Sync {
    /// `bootstrap`: the project of the folder, and whether this call made it.
    fn bootstrap_project(
        &self,
        input: ProjectBootstrapInput,
    ) -> BoxFuture<'_, Result<(String, bool), ProjectServiceError>>;

    /// `create`: the new project's id.
    fn create_project(
        &self,
        input: ProjectCreateInput,
    ) -> BoxFuture<'_, Result<String, ProjectServiceError>>;

    fn update_project(
        &self,
        input: ProjectUpdateInput,
    ) -> BoxFuture<'_, Result<(), ProjectServiceError>>;

    /// The folder of the project with this id, unless it is deleted.
    fn root_of<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectServiceError>>;

    /// The id of the active project that owns the folder.
    fn owner_of<'a>(
        &'a self,
        root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectServiceError>>;
}

impl Projects for ProjectService {
    fn bootstrap_project(
        &self,
        input: ProjectBootstrapInput,
    ) -> BoxFuture<'_, Result<(String, bool), ProjectServiceError>> {
        Box::pin(async move {
            let bootstrapped = ProjectService::bootstrap(self, input).await?;
            Ok((bootstrapped.project.id, bootstrapped.created))
        })
    }

    fn create_project(
        &self,
        input: ProjectCreateInput,
    ) -> BoxFuture<'_, Result<String, ProjectServiceError>> {
        Box::pin(async move { Ok(ProjectService::create(self, input).await?.id) })
    }

    fn update_project(
        &self,
        input: ProjectUpdateInput,
    ) -> BoxFuture<'_, Result<(), ProjectServiceError>> {
        Box::pin(async move { ProjectService::update(self, input).await.map(drop) })
    }

    fn root_of<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectServiceError>> {
        Box::pin(async move {
            let project = ProjectService::get_by_id(self, project_id, false).await?;
            Ok(project.map(|project| project.workspace_root))
        })
    }

    fn owner_of<'a>(
        &'a self,
        root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectServiceError>> {
        Box::pin(async move {
            let project = ProjectService::get_by_workspace_root(self, root, false).await?;
            Ok(project.map(|project| project.id))
        })
    }
}

/// The waits before each look for a project whose creation was not confirmed.
const OWNER_LOOKS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// `GitWorkflowService.repositoryRoot`.
pub trait RepositoryRoot: Send + Sync {
    fn repository_root_of<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>>;
}

impl<T: GitWorkflow> RepositoryRoot for T {
    fn repository_root_of<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        GitWorkflow::repository_root(self, cwd)
    }
}

/// What `make` takes from its context.
pub struct ManagedProjectFoldersDeps {
    /// `ServerConfig.baseDir`.
    pub base_dir: String,
    pub git_workflow: Arc<dyn RepositoryRoot>,
    pub git: Arc<dyn ProjectRepositoryGit>,
    pub projects: Arc<dyn Projects>,
    /// `Clock.currentTimeMillis`.
    pub now: Clock,
}

type Probed = Result<String, ScratchUnavailableError>;
/// `None` is a check that failed, which is no answer.
type Probing = BoxFuture<'static, Option<Probed>>;

pub struct ManagedProjectFolders {
    deps: ManagedProjectFoldersDeps,
    named_projects_root: String,
    probed: OnceLock<Probed>,
    probing: Mutex<Option<WeakShared<Probing>>>,
}

pub fn make(deps: ManagedProjectFoldersDeps) -> ManagedProjectFolders {
    ManagedProjectFolders {
        named_projects_root: path_resolve(&[&deps.base_dir, "projects"]),
        deps,
        probed: OnceLock::new(),
        probing: Mutex::default(),
    }
}

/// Scratch inside a checkout would inherit its git status and checkpoints; require a data dir
/// outside work trees.
async fn probe(git_workflow: Arc<dyn RepositoryRoot>, base_dir: String) -> Option<Probed> {
    let repository_root = match git_workflow.repository_root_of(&base_dir).await {
        Ok(repository_root) => repository_root,
        Err(error) if is_git_missing(&error) => None,
        // A failed git check (say, a timeout on a busy machine) is not an answer.
        Err(_) => return None,
    };
    if repository_root.is_none() {
        return Some(Ok(scratch_folder_root(&base_dir)));
    }
    let unavailable = ScratchUnavailableError {
        base_dir,
        repository_root,
    };
    tracing::warn!("{}", unavailable.message());
    Some(Err(unavailable))
}

impl ManagedProjectFolders {
    pub fn named_projects_root(&self) -> &str {
        &self.named_projects_root
    }

    /// `scratchProbe`. Asked once: callers that come together share one check, and a check that
    /// failed, or that every caller left, is made anew by the next one.
    async fn scratch_probe(&self) -> Probed {
        if let Some(probed) = self.probed.get() {
            return probed.clone();
        }
        let probing = {
            let mut slot = self.probing.lock().unwrap_or_else(PoisonError::into_inner);
            let running = slot.as_ref().and_then(WeakShared::upgrade);
            running
                .filter(|running| running.peek().is_none())
                .unwrap_or_else(|| {
                    let git_workflow = Arc::clone(&self.deps.git_workflow);
                    let probing = probe(git_workflow, self.deps.base_dir.clone());
                    let probing = probing.boxed().shared();
                    *slot = probing.downgrade();
                    probing
                })
        };
        match probing.await {
            Some(probed) => self.probed.get_or_init(|| probed).clone(),
            None => Err(ScratchUnavailableError {
                base_dir: self.deps.base_dir.clone(),
                repository_root: None,
            }),
        }
    }

    /// `scratchProjectRoot`. A symlinked scratch folder lets the No project live at either the
    /// link or its target.
    async fn scratch_project_root(&self, root: String) -> String {
        let link = root.clone();
        let Ok(target) = blocking(move || node_realpath(&link)).await else {
            return root;
        };
        if target == root {
            return root;
        }
        match self.deps.projects.owner_of(&target).await {
            Ok(Some(_)) => target,
            _ => root,
        }
    }

    pub async fn scratch_root(&self) -> Option<String> {
        let root = self.scratch_probe().await.ok()?;
        Some(self.scratch_project_root(root).await)
    }

    async fn make_scratch_folder(&self, folder: &str) -> Result<(), ScratchFolderError> {
        make_directory(folder)
            .await
            .map_err(|cause| ScratchFolderError {
                folder: folder.to_owned(),
                cause: file_system_defect("makeDirectory", folder, &cause),
            })
    }

    pub async fn ensure_scratch_project(&self) -> Result<ScratchProject, ScratchError> {
        let projects = &self.deps.projects;
        let probed_root = self
            .scratch_probe()
            .await
            .map_err(ScratchError::Unavailable)?;
        self.make_scratch_folder(&probed_root).await?;
        let workspace_root = self.scratch_project_root(probed_root).await;
        let failed = |cause| {
            ScratchError::Project(ScratchProjectError {
                workspace_root: workspace_root.clone(),
                cause,
            })
        };
        let id = random_uuid_v4();
        let bootstrapped = projects.bootstrap_project(ProjectBootstrapInput {
            command_id: format!("scratch-project:{id}"),
            project_id: id.clone(),
            title: "No project".to_owned(),
            workspace_root: workspace_root.clone(),
            ..Default::default()
        });
        let project_id = match bootstrapped.await {
            Ok((project_id, true)) => project_id,
            Ok((project_id, false)) => return Ok(ScratchProject { project_id }),
            // bootstrap reads before locking; racing creates return the winner in a conflict.
            Err(ProjectServiceError::Conflict(conflict)) => {
                return Ok(ScratchProject {
                    project_id: conflict.conflicting_project_id,
                });
            }
            Err(cause) => return Err(failed(cause)),
        };
        // Set once at create, so a user's own icon choice is never overwritten.
        let icon = ProjectIconOverride::Lucide {
            name: "message-square-dashed".to_owned(),
            color: "gray".to_owned(),
        };
        projects
            .update_project(ProjectUpdateInput {
                command_id: format!("scratch-project-icon:{id}"),
                project_id: project_id.clone(),
                project_icon: Some(Some(icon)),
                ..Default::default()
            })
            .await
            .map_err(failed)?;
        Ok(ScratchProject { project_id })
    }

    async fn is_scratch_root(&self, project_id: &str, root: &str) -> bool {
        let found = self.deps.projects.root_of(project_id).await;
        let found = found.ok().flatten();
        found.is_some_and(|found| path_resolve(&[&found]) == path_resolve(&[root]))
    }

    pub async fn is_scratch_project(&self, project_id: &str) -> bool {
        match self.scratch_root().await {
            None => false,
            Some(root) => self.is_scratch_root(project_id, &root).await,
        }
    }

    pub async fn folder_for_thread(
        &self,
        input: FolderForThreadInput,
    ) -> Result<Option<String>, ScratchFolderError> {
        let Some(root) = self.scratch_root().await else {
            return Ok(None);
        };
        if !self.is_scratch_root(&input.project_id, &root).await {
            return Ok(None);
        }
        let now = format_iso_millis((self.deps.now)());
        let date = now.get(..10).unwrap_or(&now);
        let words = folder_words(&input.text);
        let mut id = input.thread_id.to_lowercase();
        id.retain(|letter| matches!(letter, 'a'..='z' | '0'..='9'));
        let folder_for = |id_part: &str| {
            let parts = [date, &words, id_part];
            let parts: Vec<_> = parts.into_iter().filter(|part| !part.is_empty()).collect();
            path_resolve(&[&root, &parts.join("-")])
        };
        self.make_scratch_folder(&root).await?;
        let full_folder = folder_for(&id);
        let claimed = claim_free_folder(
            |attempt| {
                Some(match attempt {
                    1 => folder_for(&id[id.len().saturating_sub(8)..]),
                    2 => full_folder.clone(),
                    _ => format!("{full_folder}-{}", &random_uuid_v4()[..8]),
                })
            },
            |folder, cause| ScratchFolderError {
                cause: file_system_defect("makeDirectory", &folder, &cause),
                folder,
            },
        );
        Ok(claimed.await?.map(ClaimedFolder::keep))
    }

    async fn claim_named_folder(
        &self,
        name: &str,
    ) -> Result<ClaimedFolder, NamedProjectFolderError> {
        let root = &self.named_projects_root;
        let failed = |folder: String, cause: std::io::Error| NamedProjectFolderError {
            cause: file_system_defect("makeDirectory", &folder, &cause),
            folder,
        };
        make_directory(root)
            .await
            .map_err(|cause| failed(root.clone(), cause))?;
        let folder_name = new_project_folder_name(name);
        let folder_for = |attempt| match attempt {
            1 => Some(path_resolve(&[root, &folder_name])),
            2..=MAX_NAMED_FOLDER_ATTEMPTS => {
                Some(path_resolve(&[root, &format!("{folder_name}-{attempt}")]))
            }
            _ => None,
        };
        claim_free_folder(folder_for, failed)
            .await?
            .ok_or_else(|| NamedProjectFolderError {
                folder: path_resolve(&[root, &folder_name]),
                cause: format!("Every folder name for \"{folder_name}\" is taken.").into(),
            })
    }

    /// `scaffoldRepository`: why the first commit was not made, or `None` when it was.
    async fn scaffold_repository(&self, cwd: &str, name: &str) -> Result<Option<String>, Value> {
        let git = &self.deps.git;
        let run = |operation, args: &[&str], timeout| GitRun {
            timeout: Some(Duration::from_secs(timeout)),
            ..GitRun::new(
                operation,
                cwd,
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            )
        };
        let branch = git.read_config_value(cwd, "init.defaultBranch").await;
        let branch = branch.ok().flatten().unwrap_or_else(|| "main".to_owned());
        let initial_branch = format!("--initial-branch={branch}");
        let init = ["init", initial_branch.as_str()];
        git.execute(run("ManagedProjectFolders.init", &init, 10))
            .await?;
        let readme = named_project_readme(name);
        let icon = named_project_icon_svg(name);
        let folder = cwd.to_owned();
        blocking(move || {
            std::fs::write(path_resolve(&[&folder, "README.md"]), readme)?;
            std::fs::create_dir(path_resolve(&[&folder, "assets"]))?;
            std::fs::write(path_resolve(&[&folder, "assets", "icon.svg"]), icon)
        })
        .await
        .map_err(|cause| Value::String(cause.to_string()))?;
        // Force explicit filenames so global ignore rules cannot drop them, and keep
        // core.safecrlf=true from refusing the LF files under CRLF conversion.
        let add = [
            "-c",
            "core.safecrlf=false",
            "add",
            "--force",
            "--",
            "README.md",
            "assets/icon.svg",
        ];
        git.execute(run("ManagedProjectFolders.add", &add, 10))
            .await?;
        let commit = ["commit", "--message", "Initial commit"];
        let committed = git.execute(GitRun {
            allow_non_zero_exit: true,
            ..run("ManagedProjectFolders.commit", &commit, 30)
        });
        Ok(match committed.await {
            Ok(result) if result.exit_code == Some(0) => None,
            Ok(result) => Some(describe_commit_failure(&result.stderr)),
            Err(error) => Some(git_command_error_message(&error)),
        })
    }

    /// Removes failed/cancelled creations' folders only while no project owns them.
    pub async fn create_named_project(
        &self,
        name: String,
    ) -> Result<NamedProject, NamedProjectError> {
        let projects = &self.deps.projects;
        let folder = self.claim_named_folder(&name).await?;
        let commit_error = match self.scaffold_repository(&folder.path, &name).await {
            Ok(commit_error) => commit_error,
            Err(cause) => {
                let workspace_root = folder.path.clone();
                blocking(move || drop(folder)).await;
                return Err(NamedProjectError::Folder(NamedProjectFolderError {
                    folder: workspace_root,
                    cause,
                }));
            }
        };
        let id = random_uuid_v4();
        // From here on a cancelled request can leave a project that owns the folder.
        let workspace_root = folder.keep();
        let created = projects.create_project(ProjectCreateInput {
            command_id: format!("named-project:{id}"),
            project_id: id,
            title: name,
            workspace_root: workspace_root.clone(),
            ..Default::default()
        });
        let cause = match created.await {
            Ok(project_id) => {
                return Ok(NamedProject {
                    project_id,
                    workspace_root,
                    commit_error,
                });
            }
            Err(cause) => cause,
        };
        // A create Node never confirmed may still happen: its folder stays, and a project that
        // turns up for it is the answer, so trying again does not make a second one.
        if matches!(&cause, ProjectServiceError::Node(refusal) if refusal.outcome_unknown) {
            for wait in OWNER_LOOKS {
                tokio::time::sleep(wait).await;
                if let Ok(Some(project_id)) = projects.owner_of(&workspace_root).await {
                    return Ok(NamedProject {
                        project_id,
                        workspace_root,
                        commit_error,
                    });
                }
            }
        // Re-check ownership before deleting rejected creations; conflicts leave an owner.
        } else if !matches!(cause, ProjectServiceError::Conflict(_))
            && matches!(projects.owner_of(&workspace_root).await, Ok(None))
        {
            let folder = workspace_root.clone();
            blocking(move || remove_folder(&folder)).await;
        }
        Err(NamedProjectError::Create(NamedProjectCreateError {
            workspace_root,
            cause,
        }))
    }
}
