//! What the scanner asks of the file system: which file or folder a path is, and the project that a
//! folder counts toward.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use futures::{StreamExt as _, stream};
use ortres_fs::read_file::node_realpath;
use ortres_paths::{expand_home_path, normalize_project_path_for_comparison};
use ortres_shared::git_config::{is_bare_git_config, parse_origin_url_from_git_config};
use ortres_shared::host_process;
use ortres_shared::js_text::{js_trim, js_trim_start};
use ortres_store::provider_session_runtime::AgentSessionImportSource;
use serde_json::{Value, json};

use crate::forge::source_control_core::server_source_control_provider::repository_path_from_remote_url;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::{self, ProcessRunInput, ProcessRunner};
use crate::workspace_paths::{path_basename, path_is_absolute, path_join, path_resolve};

const GIT_FILE_READ_DEADLINE: &str = "2 seconds";
const MAX_GIT_FILE_BYTES: usize = 1024 * 1024;
/// Each phase waits one deadline per batch of this many blocked files, not one per blocked file.
const GIT_FILE_READ_CONCURRENCY: usize = 16;
/// A blocked path is skipped for a while, then read again in case it was fixed.
const BLOCKED_GIT_FILE_RETRY_MS: i64 = 5 * 60 * 1000;
const MAX_BLOCKED_GIT_FILE_PATHS: usize = 1024;

/// What Node's `stat` tells of a file.
#[derive(Debug, Clone)]
pub struct Stats {
    pub is_directory: bool,
    pub is_file: bool,
    pub size: u64,
    pub mtime_ms: i64,
    birthtime_ms: i64,
    device: u64,
    inode: u64,
}

fn millis(time: io::Result<std::time::SystemTime>) -> i64 {
    let Ok(time) = time else {
        return 0;
    };
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        Err(before) => {
            let before = before.duration().as_nanos().div_ceil(1_000_000);
            i64::try_from(before).map_or(i64::MIN, |before| -before)
        }
    }
}

#[cfg(unix)]
fn file_id(_: &File, metadata: &std::fs::Metadata) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn file_id(file: &File, _: &std::fs::Metadata) -> io::Result<(u64, u64)> {
    let change = ortres_winfd::file_change(file)?;
    Ok((u64::from(change.volume), change.index))
}

fn stats(metadata: &std::fs::Metadata, (device, inode): (u64, u64)) -> Stats {
    Stats {
        is_directory: metadata.is_dir(),
        is_file: metadata.is_file(),
        size: metadata.len(),
        mtime_ms: millis(metadata.modified()),
        birthtime_ms: millis(metadata.created()),
        device,
        inode,
    }
}

pub fn stats_of(file: &File) -> io::Result<Stats> {
    let metadata = file.metadata()?;
    Ok(stats(&metadata, file_id(file, &metadata)?))
}

#[cfg(unix)]
pub fn stat(path: &str) -> Option<Stats> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(path).ok()?;
    Some(stats(&metadata, (metadata.dev(), metadata.ino())))
}

/// Opened without any access, which a folder and a file in use allow too.
#[cfg(windows)]
pub fn stat(path: &str) -> Option<Stats> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let file = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    stats_of(&file).ok()
}

/// `TranscriptIdentity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub file_path: String,
    pub size: u64,
    pub mtime_ms: i64,
    device: u64,
    inode: u64,
    birthtime_ms: i64,
}

impl Identity {
    pub fn of(file_path: &str, stats: &Stats) -> Self {
        Self {
            file_path: file_path.to_owned(),
            size: stats.size,
            mtime_ms: stats.mtime_ms,
            device: stats.device,
            inode: stats.inode,
            birthtime_ms: stats.birthtime_ms,
        }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        self == other
    }

    /// The source to record for this file.
    #[allow(clippy::cast_precision_loss)]
    pub fn source(
        &self,
        provider: &str,
        provider_instance_id: &str,
        provider_session_id: &str,
    ) -> AgentSessionImportSource {
        AgentSessionImportSource {
            provider: provider.to_owned(),
            provider_instance_id: provider_instance_id.to_owned(),
            provider_session_id: provider_session_id.to_owned(),
            file_path: self.file_path.clone(),
            size: self.size,
            mtime_ms: Some(self.mtime_ms as f64),
            device: self.device as f64,
            inode: Some(json!(self.inode.to_string())),
            birthtime_ms: Some(self.birthtime_ms as f64),
        }
    }

    /// `sameTranscriptIdentity`. A number that is not safe may have lost precision already.
    pub fn is_recorded_in(&self, source: &AgentSessionImportSource) -> bool {
        const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
        let mut expected = self.source(
            &source.provider,
            &source.provider_instance_id,
            &source.provider_session_id,
        );
        if source.inode.as_ref().is_some_and(Value::is_number) {
            if self.inode > MAX_SAFE_INTEGER {
                return false;
            }
            expected.inode = Some(json!(self.inode));
        }
        expected == *source
    }
}

/// `fs.readdir`: Node sorts by name outside Windows. A folder that cannot be read is empty.
pub fn list_directory(directory: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
        .collect();
    if cfg!(not(windows)) {
        names.sort_unstable();
    }
    names
}

/// `AgentSessionProjectGit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectGit {
    pub remote_key: Option<String>,
    pub repository: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GitIdentity {
    Repository(ProjectGit),
    Worktree {
        git_dir: String,
        main_checkout: Option<String>,
        git: Option<ProjectGit>,
    },
    NotGit,
}

/// The project a directory counts toward: a linked worktree counts toward its main checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryProject {
    pub key: String,
    pub path: String,
    pub git: Option<ProjectGit>,
    pub worktree_git_dir: Option<String>,
}

/// Every directory's project; `None` when it may not be offered.
pub type DirectoryProjects = HashMap<String, Option<DirectoryProject>>;

#[derive(Debug, Clone)]
struct OrtresDirs {
    base_dir: String,
    worktrees_dir: String,
}

pub struct ScannerFolders {
    pub home: String,
    pub base_dir: String,
    pub worktrees_dir: String,
    /// `os.tmpdir()`.
    pub temporary: String,
}

/// `os.tmpdir()`.
pub fn temporary_directory() -> String {
    let set = |name: &str| {
        let value = std::env::var_os(name)?.to_string_lossy().into_owned();
        (!value.is_empty()).then_some(value)
    };
    let directory = if cfg!(windows) {
        set("TEMP").or_else(|| set("TMP")).unwrap_or_else(|| {
            let root = set("SystemRoot").or_else(|| set("windir"));
            format!("{}\\temp", root.unwrap_or_default())
        })
    } else {
        let named = set("TMPDIR").or_else(|| set("TMP")).or_else(|| set("TEMP"));
        named.unwrap_or_else(|| "/tmp".to_owned())
    };
    let separator = if cfg!(windows) { '\\' } else { '/' };
    match directory.strip_suffix(separator) {
        Some(short) if !short.is_empty() && !short.ends_with(':') => short.to_owned(),
        _ => directory,
    }
}

/// `path.resolve` of what a transcript or a setting names, `None` when that is relative.
pub fn resolve_absolute(path: &str, home: &str) -> Option<String> {
    let expanded = expand_home_path(js_trim(path), home);
    path_is_absolute(&expanded).then(|| path_resolve(&[&expanded]))
}

pub fn real_path_of(path: &str) -> String {
    node_realpath(path).unwrap_or_else(|_| path.to_owned())
}

fn for_worktree_match(path: &str) -> String {
    let normalized = format!("{}/", path.replace('\\', "/"));
    if cfg!(windows) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

fn is_inside(path: &str, directory: &str) -> bool {
    for_worktree_match(path).starts_with(&for_worktree_match(directory))
}

/// `directoryIdentity`.
pub fn directory_identity(target: &str, known: Option<&Stats>) -> String {
    let resolved = path_resolve(&[target]);
    let read = known.cloned().or_else(|| stat(&resolved));
    match read.filter(|stats| stats.inode > 0) {
        Some(stats) => format!("inode:{}:{}", stats.device, stats.inode),
        None => {
            let real = real_path_of(&resolved);
            format!("path:{}", normalize_project_path_for_comparison(&real))
        }
    }
}

/// The lines of `text` as a `^…$` pattern sees them.
fn js_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\n', '\r', '\u{2028}', '\u{2029}'])
}

/// What a `.git` file points at.
fn git_dir_of(pointer: &str) -> Option<&str> {
    let mut rest = pointer;
    loop {
        if let Some(target) = rest.strip_prefix("gitdir:") {
            let target = js_lines(js_trim_start(target)).next().map(js_trim);
            if let Some(target) = target.filter(|target| !target.is_empty()) {
                return Some(target);
            }
        }
        rest = rest.split_once(['\n', '\r', '\u{2028}', '\u{2029}'])?.1;
    }
}

/// Whether the git directory is one of a linked worktree, `…/worktrees/<name>`.
fn is_linked_worktree(git_dir: &str) -> bool {
    let mut parts = git_dir
        .strip_suffix(['/', '\\'])
        .unwrap_or(git_dir)
        .rsplit(['/', '\\']);
    parts.next().is_some_and(|name| !name.is_empty())
        && parts.next() == Some("worktrees")
        && parts.next().is_some()
}

fn branch_of(head: &str) -> Option<String> {
    let branch = js_trim(head).strip_prefix("ref: refs/heads/")?;
    let is_one_line = js_lines(branch).nth(1).is_none();
    (is_one_line && !branch.is_empty()).then(|| branch.to_owned())
}

struct Repository {
    directory: String,
    git_dir: String,
    worktree_git_dir: Option<String>,
}

/// The folders of this host, and what the scanner may offer of them. It blocks: use it on a thread
/// that may.
pub struct Folders {
    pub home: String,
    configured: OrtresDirs,
    /// Resolved candidates are compared with the folders of Ortres as resolved too, so a symlinked
    /// base still matches.
    real: OrtresDirs,
    excluded_roots: HashSet<String>,
    excluded_ancestors: [String; 2],
    definitions: Arc<SourceControlDefinitionRegistry>,
    runner: ProcessRunner,
    /// Paths whose own read outlived the deadline, and when they may be read again, oldest first.
    blocked: Mutex<Vec<(String, i64)>>,
    /// Runs the `cat` children.
    runtime: tokio::runtime::Handle,
    now: ortres_orchestration::sql_client::Clock,
}

impl Folders {
    /// Call it inside a tokio runtime.
    pub fn new(
        folders: ScannerFolders,
        definitions: Arc<SourceControlDefinitionRegistry>,
        now: ortres_orchestration::sql_client::Clock,
    ) -> Self {
        let configured = OrtresDirs {
            base_dir: path_resolve(&[&folders.base_dir]),
            worktrees_dir: path_resolve(&[&folders.worktrees_dir]),
        };
        let real = OrtresDirs {
            base_dir: real_path_of(&configured.base_dir),
            worktrees_dir: real_path_of(&configured.worktrees_dir),
        };
        let home = folders.home;
        // `/private/tmp` is what macOS reports for sessions started in `/tmp`.
        let excluded_roots = [&*home, &*folders.temporary, "/tmp", "/private/tmp"]
            .map(|directory| normalize_project_path_for_comparison(&path_resolve(&[directory])));
        let environment = host_process::environment().into_iter();
        let environment = environment.filter_map(|(name, value)| Some((name, value?)));
        Self {
            configured,
            real,
            excluded_roots: HashSet::from(excluded_roots),
            excluded_ancestors: [
                path_join(&home, "Downloads"),
                path_join(&path_join(&home, "Documents"), "Codex"),
            ],
            definitions,
            runner: process_runner::make(
                Arc::new(NodeChildProcessSpawner::default()),
                host_process::platform(),
                environment.collect(),
                None,
            ),
            blocked: Mutex::default(),
            runtime: tokio::runtime::Handle::current(),
            now,
            home,
        }
    }

    pub fn now(&self) -> i64 {
        (self.now)()
    }

    fn is_scratch(&self, path: &str) -> bool {
        self.excluded_roots
            .contains(&normalize_project_path_for_comparison(path))
            || self
                .excluded_ancestors
                .iter()
                .any(|ancestor| is_inside(path, ancestor))
    }

    fn is_owned_by(path: &str, dirs: &OrtresDirs) -> bool {
        is_inside(path, &dirs.base_dir)
            || is_inside(path, &dirs.worktrees_dir)
            || for_worktree_match(path).contains("/.t3/worktrees/")
    }

    /// Whether the root of a project is one that no transcript may be read for.
    pub fn is_excluded_root(&self, root: &str) -> bool {
        self.is_excluded(root, &real_path_of(root))
    }

    fn is_excluded(&self, path: &str, real_path: &str) -> bool {
        self.is_scratch(path)
            || Self::is_owned_by(path, &self.configured)
            || self.is_scratch(real_path)
            || Self::is_owned_by(real_path, &self.real)
    }

    /// Only chats left in a scratch folder, such as Codex's, take their project's root; those of
    /// Ortres stay excluded.
    pub fn project_cwd(&self, cwd: String, project_roots: &[String]) -> String {
        let Some(root) = project_roots.first() else {
            return cwd;
        };
        let resolved = path_resolve(&[&expand_home_path(js_trim(&cwd), &self.home)]);
        if !self.is_scratch(&resolved)
            || Self::is_owned_by(&resolved, &self.configured)
            || Self::is_owned_by(&real_path_of(&resolved), &self.real)
        {
            return cwd;
        }
        root.clone()
    }

    /// Stats a directory that may be offered as a project, or none when it is missing or excluded.
    fn project_directory_stats(&self, directory: &str) -> Option<Stats> {
        let stats = stat(directory).filter(|stats| stats.is_directory)?;
        // Symlinks can disguise excluded worktree paths, so their targets are checked too.
        (!self.is_excluded(directory, &real_path_of(directory))).then_some(stats)
    }

    /// Reads small files, empty when missing, unreadable or blocked. open() of a file under macOS
    /// privacy protection waits on a consent prompt that a headless server never gets, and a FIFO
    /// waits for a writer, so a `cat` child reads them, which can be killed.
    fn read_git_files(&self, file_paths: impl Iterator<Item = String>) -> HashMap<String, String> {
        let unique: HashSet<String> = file_paths.collect();
        if cfg!(windows) {
            let read = |path: String| {
                let contents = std::fs::read(&path).unwrap_or_default();
                (path, String::from_utf8_lossy(&contents).into_owned())
            };
            return unique.into_iter().map(read).collect();
        }
        let now = self.now();
        let blocked = || self.blocked.lock().unwrap_or_else(PoisonError::into_inner);
        blocked().retain(|(_, until)| *until > now);
        let read = |path: String| async move {
            if blocked().iter().any(|(known, _)| *known == path) {
                return (path, String::new());
            }
            let output = self.runner.run(ProcessRunInput {
                command: "cat".to_owned(),
                args: vec!["--".to_owned(), path.clone()],
                cwd: None,
                spawn_cwd: None,
                timeout: Some(GIT_FILE_READ_DEADLINE.to_owned()),
                env: None,
                stdin: None,
                on_stdout_chunk: None,
                on_spawn: None,
                max_output_bytes: Some(MAX_GIT_FILE_BYTES),
                output_mode: Some("truncate".to_owned()),
                truncated_marker: None,
                timeout_behavior: Some("timedOutResult".to_owned()),
            });
            let Ok(output) = output.await else {
                return (path, String::new());
            };
            if output.timed_out {
                let mut blocked = blocked();
                if blocked.len() >= MAX_BLOCKED_GIT_FILE_PATHS {
                    blocked.remove(0);
                }
                blocked.push((path.clone(), now + BLOCKED_GIT_FILE_RETRY_MS));
            }
            let is_read = output.code == Some(0);
            (
                path,
                if is_read {
                    output.stdout
                } else {
                    String::new()
                },
            )
        };
        let reads = stream::iter(unique)
            .map(read)
            .buffer_unordered(GIT_FILE_READ_CONCURRENCY)
            .collect();
        self.runtime.block_on(reads)
    }

    fn project_git(&self, config: &str) -> ProjectGit {
        let origin = parse_origin_url_from_git_config(config);
        let origin = origin.as_deref();
        ProjectGit {
            remote_key: origin.map(|url| self.definitions.repository_key_from_remote(url)),
            repository: repository_path_from_remote_url(origin),
        }
    }

    /// Reads every directory's git identity in three phases of concurrent reads.
    fn read_git_identities(&self, directories: &[String]) -> HashMap<String, GitIdentity> {
        let mut identities = HashMap::new();
        let mut repositories = Vec::new();
        let mut pointers = Vec::new();
        for directory in directories {
            let git_path = path_join(directory, ".git");
            match stat(&git_path) {
                None => {
                    identities.insert(directory.clone(), GitIdentity::NotGit);
                }
                Some(stats) if stats.is_directory => repositories.push(Repository {
                    directory: directory.clone(),
                    git_dir: git_path,
                    worktree_git_dir: None,
                }),
                Some(_) => pointers.push((directory.clone(), git_path)),
            }
        }

        let texts = self.read_git_files(pointers.iter().map(|(_, path)| path.clone()));
        let mut linked = Vec::new();
        for (directory, git_path) in pointers {
            let target = texts.get(&git_path).and_then(|text| git_dir_of(text));
            let Some(target) = target else {
                identities.insert(directory, GitIdentity::NotGit);
                continue;
            };
            let git_dir = path_resolve(&[&directory, target]);
            if is_linked_worktree(&git_dir) {
                linked.push((directory, git_dir));
            } else {
                repositories.push(Repository {
                    directory,
                    git_dir,
                    worktree_git_dir: None,
                });
            }
        }

        let common = |git_dir: &str| path_join(git_dir, "commondir");
        let texts = self.read_git_files(linked.iter().map(|(_, git_dir)| common(git_dir)));
        for (directory, git_dir) in linked {
            let text = texts.get(&common(&git_dir)).map_or("", String::as_str);
            let common_dir = js_trim(text);
            if common_dir.is_empty() {
                let worktree = GitIdentity::Worktree {
                    git_dir,
                    main_checkout: None,
                    git: None,
                };
                identities.insert(directory, worktree);
            } else {
                repositories.push(Repository {
                    directory,
                    git_dir: path_resolve(&[&git_dir, common_dir]),
                    worktree_git_dir: Some(git_dir),
                });
            }
        }

        let config = |repository: &Repository| path_join(&repository.git_dir, "config");
        let texts = self.read_git_files(repositories.iter().map(config));
        for repository in repositories {
            let text = texts.get(&config(&repository)).map_or("", String::as_str);
            let git = self.project_git(text);
            // Bare repositories have no main checkout, so their linked worktrees are offered
            // independently.
            let worktree = repository
                .worktree_git_dir
                .filter(|_| !is_bare_git_config(text));
            let identity = match worktree {
                None => GitIdentity::Repository(git),
                Some(worktree_git_dir) => GitIdentity::Worktree {
                    git_dir: worktree_git_dir,
                    // Only a common dir named .git sits inside its main checkout, and an unreadable
                    // config can't rule out a bare repository.
                    main_checkout: (!text.is_empty()
                        && path_basename(&repository.git_dir) == ".git")
                        .then(|| path_resolve(&[&repository.git_dir, ".."])),
                    git: Some(git),
                },
            };
            identities.insert(repository.directory, identity);
        }
        identities
    }

    /// `resolveDirectoryProjects`.
    pub fn resolve_directory_projects(
        &self,
        resolved: impl IntoIterator<Item = String>,
    ) -> DirectoryProjects {
        let mut offered = Vec::new();
        let mut projects = DirectoryProjects::new();
        let mut stats = HashMap::new();
        for directory in resolved {
            if projects.contains_key(&directory) {
                continue;
            }
            projects.insert(directory.clone(), None);
            if let Some(read) = self.project_directory_stats(&directory) {
                stats.insert(directory.clone(), read);
                offered.push(directory);
            }
        }
        for (directory, identity) in self.read_git_identities(&offered) {
            let project = match identity {
                GitIdentity::Worktree {
                    git_dir,
                    main_checkout,
                    git,
                } => main_checkout.and_then(|path| {
                    let stats = self.project_directory_stats(&path)?;
                    Some(DirectoryProject {
                        key: directory_identity(&path, Some(&stats)),
                        path,
                        git,
                        worktree_git_dir: Some(git_dir),
                    })
                }),
                GitIdentity::Repository(_) | GitIdentity::NotGit => Some(DirectoryProject {
                    key: directory_identity(&directory, stats.get(&directory)),
                    path: directory.clone(),
                    git: match identity {
                        GitIdentity::Repository(git) => Some(git),
                        _ => None,
                    },
                    worktree_git_dir: None,
                }),
            };
            projects.insert(directory, project);
        }
        projects
    }

    /// The branch that a worktree's git directory has checked out.
    pub fn worktree_branch(&self, git_dir: &str) -> Option<String> {
        let head = self.read_git_files(std::iter::once(path_join(git_dir, "HEAD")));
        head.values().next().and_then(|head| branch_of(head))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_a_git_pointer_a_linked_worktree_and_a_branch_as_node_does() {
        assert_eq!(
            git_dir_of("gitdir: /r/.git/worktrees/a \n"),
            Some("/r/.git/worktrees/a")
        );
        assert_eq!(git_dir_of("# x\r\ngitdir:../r\r\n"), Some("../r"));
        assert_eq!(git_dir_of("gitdir:\n/next/line\n"), Some("/next/line"));
        assert_eq!(git_dir_of(" gitdir: /r"), None);
        assert_eq!(git_dir_of("gitdir:  "), None);

        assert!(is_linked_worktree("/r/.git/worktrees/a"));
        assert!(is_linked_worktree("C:\\r\\.git\\worktrees\\a\\"));
        assert!(!is_linked_worktree("/r/.git/modules/a"));
        assert!(!is_linked_worktree("/r/.git/worktrees"));

        assert_eq!(
            branch_of("ref: refs/heads/feat/a\n"),
            Some("feat/a".to_owned())
        );
        assert_eq!(branch_of("0123456789\n"), None);
        assert_eq!(branch_of("ref: refs/heads/a\nb"), None);
    }
}
