#![allow(dead_code)]

//! `apps/server/src/project/RepositoryIdentityResolver.ts`.

use ortres_shared::host_process::repaired_environment;
use std::ffi::OsString;
use std::future::Future;
use std::hash::Hash;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::clone_url::without_remote_url_credentials;
use ortres_shared::git_remote::{canonical_repository_path, normalize_git_remote_url};
use ortres_shared::js_text::locale_compare;
use regex::Regex;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::OnceCell;

use crate::forge::source_control_core::shared_definition::http_url::{
    SourceControlDefinitionRegistry, parse_git_remote_host,
};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::project::project_enrichment_service;
use crate::server_source_control_provider::{
    RepositoryIdentity, RepositoryIdentityLocator, RepositoryOrigin, SourceControlProviderError,
    repository_path_from_remote_url,
};
use crate::vcs_status::local::userless_scp_host;

const DEFAULT_REPOSITORY_IDENTITY_CACHE_CAPACITY: usize = 512;
// Minute-by-minute sweeps need cached hits; clone, publish and PR discovery force refresh.
const DEFAULT_POSITIVE_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const DEFAULT_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);

/// `ProcessRunner`'s default time and output limits.
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const GIT_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const SSH_TIMEOUT: Duration = Duration::from_secs(5);
const SSH_MAX_OUTPUT_BYTES: usize = 64_000;

pub(crate) const REPOSITORY_SELECTORS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

static CONFIGURED_URL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^remote\.(\S+)\.url ([^\r\n\x{2028}\x{2029}]+)$").ok());
static REMOTE_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^(\S+)\t([^\r\n\x{2028}\x{2029}]+) \((fetch|push)\)(?:\s+\[[^\]]+\])?$").ok()
});
static GH_RESOLVED: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^remote\.([^\r\n\x{2028}\x{2029}]+)\.gh-resolved\s+(\S+)$").ok());
static URL_SCHEME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").ok());
static DRIVE_PATH: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?i)^[a-z]:[\\/]").ok());
static SCP_SSH_REMOTE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+@([^:/]+):").ok());
// A leading `-` on the user or host would be read by ssh as an option.
static SSH_REMOTE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?s)^((?:ssh://)?)((?:[^-@/:][^@/:]*@)?)([A-Za-z0-9][A-Za-z0-9._-]*)([:/].*)$")
        .ok()
});
static SSH_HOST_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9.-]*$").ok());
static IPV4: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[0-9.]+$").ok());

fn is_match(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern.as_ref().is_some_and(|regex| regex.is_match(text))
}

/// Git or ssh, as `ProcessRunner.run` starts them.
#[derive(Clone)]
pub struct ProcessInput {
    pub command: &'static str,
    pub args: Vec<String>,
    /// The whole environment of the child, or `None` to inherit this process's.
    pub env: Option<Arc<Vec<(OsString, OsString)>>>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    /// `outputMode: "truncate"`; otherwise too much output is an error.
    pub truncate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    pub stdout: String,
    pub code: Option<i32>,
    pub timed_out: bool,
}

/// `ProcessRunner`. `None` is every error it can fail with.
pub type Run = Arc<dyn Fn(ProcessInput) -> BoxFuture<'static, Option<ProcessOutput>> + Send + Sync>;

async fn read_limited(
    stream: Option<impl AsyncRead + Unpin>,
    max: usize,
    truncate: bool,
) -> Option<Vec<u8>> {
    let mut stream = stream?;
    let mut output = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return Some(output);
        }
        let room = max - output.len();
        if read > room && !truncate {
            return None;
        }
        output.extend_from_slice(&chunk[..read.min(room)]);
    }
}

pub fn process_runner() -> Run {
    Arc::new(|input| {
        async move {
            let mut command = Command::new(input.command);
            command
                .args(&input.args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if let Some(env) = &input.env {
                command
                    .env_clear()
                    .envs(env.iter().map(|(name, value)| (name, value)));
            }
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = command.spawn().ok()?;
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            let finished = tokio::time::timeout(input.timeout, async {
                let (stdout, _, status) = tokio::join!(
                    read_limited(stdout, input.max_output_bytes, input.truncate),
                    read_limited(stderr, input.max_output_bytes, true),
                    child.wait(),
                );
                Some(ProcessOutput {
                    stdout: String::from_utf8_lossy(&stdout?).into_owned(),
                    code: status.ok()?.code(),
                    timed_out: false,
                })
            })
            .await;
            match finished {
                Ok(output) => output,
                Err(_) => Some(ProcessOutput {
                    stdout: String::new(),
                    code: None,
                    timed_out: true,
                }),
            }
        }
        .boxed()
    })
}

/// `gitConfigEnv`: the variables that add one config entry after the inherited ones.
pub(crate) fn git_config_env(
    env: &[(OsString, OsString)],
    key: &str,
    value: &str,
    platform: &str,
) -> Vec<(OsString, OsString)> {
    let count_keys: Vec<&OsString> = env
        .iter()
        .map(|(name, _)| name)
        .filter(|name| {
            if platform == "win32" {
                name.to_string_lossy().to_uppercase() == "GIT_CONFIG_COUNT"
            } else {
                name.as_os_str() == "GIT_CONFIG_COUNT"
            }
        })
        .collect();
    let count_key = count_keys
        .last()
        .map_or_else(|| OsString::from("GIT_CONFIG_COUNT"), |key| (*key).clone());
    let inherited = env
        .iter()
        .find(|(name, _)| *name == count_key)
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty());
    let count = match inherited {
        None => 0,
        Some(inherited) => {
            // Git's strtoul count syntax; leave an invalid count so Git reports it.
            let digits = inherited.trim_start_matches([' ', '\t', '\r', '\n', '\u{b}', '\u{c}']);
            let valid = match digits.strip_prefix('-') {
                Some(zeros) => !zeros.is_empty() && zeros.bytes().all(|byte| byte == b'0'),
                None => {
                    let digits = digits.strip_prefix('+').unwrap_or(digits);
                    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
                }
            };
            if !valid {
                return Vec::new();
            }
            digits.parse::<i64>().unwrap_or(i64::MAX - 1)
        }
    };
    let next = OsString::from((count + 1).to_string());
    let mut added: Vec<(OsString, OsString)> = count_keys
        .into_iter()
        .map(|name| (name.clone(), next.clone()))
        .collect();
    added.push((count_key, next));
    added.push((format!("GIT_CONFIG_KEY_{count}").into(), key.into()));
    added.push((format!("GIT_CONFIG_VALUE_{count}").into(), value.into()));
    added
}

/// The server's environment without inherited repository selectors, plus
/// `explicitBareRepositoryEnv`.
pub(crate) fn git_env(env: &[(OsString, OsString)], platform: &str) -> Vec<(OsString, OsString)> {
    let added = git_config_env(env, "safe.bareRepository", "explicit", platform);
    let mut result: Vec<(OsString, OsString)> = env
        .iter()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            let name = if platform == "win32" {
                name.to_uppercase()
            } else {
                name.into_owned()
            };
            !REPOSITORY_SELECTORS.contains(&name.as_str())
        })
        .filter(|(name, _)| !added.iter().any(|(other, _)| other == name))
        .cloned()
        .collect();
    result.extend(added);
    result
}

// Local paths such as GitButler's gb-local=. would give unrelated repos the same identity.
fn is_local_remote_url(url: &str) -> bool {
    if url
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        return true;
    }
    if is_match(&URL_SCHEME, url) {
        return false;
    }
    if is_match(&DRIVE_PATH, url) {
        return true;
    }
    // Git treats `host:path` as scp-style only when the colon precedes any slash.
    match (url.find(':'), url.find(['\\', '/'])) {
        (None, _) => true,
        (Some(colon), Some(slash)) => slash < colon,
        (Some(_), None) => false,
    }
}

// `git remote -v` applies url.*.insteadOf, which can point a GitHub remote at a proxy or mirror.
// A configured URL that names a forge wins; a shorthand like `gh:` is known only once rewritten.
fn parse_configured_remote_urls(config: &str) -> IndexMap<String, String> {
    let mut urls = IndexMap::new();
    for line in config.split('\n') {
        let captures = CONFIGURED_URL
            .as_ref()
            .and_then(|regex| regex.captures(line));
        if let Some(captures) = captures {
            // Git fetches from the first of several configured URLs.
            urls.entry(captures[1].to_string())
                .or_insert_with(|| captures[2].to_string());
        }
    }
    urls
}

fn parse_remote_fetch_urls(
    stdout: &str,
    configured_urls: &IndexMap<String, String>,
    definitions: &SourceControlDefinitionRegistry,
) -> IndexMap<String, String> {
    let mut remotes = IndexMap::new();
    for line in stdout.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        // Git uses a tab before the URL and one space before the direction; both can occur in URLs.
        // Partial clones append the promisor filter, e.g. `(fetch) [blob:none]`.
        let Some(captures) = REMOTE_LINE.as_ref().and_then(|regex| regex.captures(line)) else {
            continue;
        };
        let remote_name = &captures[1];
        let remote_url = configured_urls
            .get(remote_name)
            .filter(|url| {
                definitions
                    .recognize_remote(url)
                    .is_some_and(|provider| provider.kind != "unknown")
            })
            .map_or(&captures[2], String::as_str);
        if &captures[3] != "fetch" || is_local_remote_url(remote_url) {
            continue;
        }
        // The identity names the remote, not the login used to reach it.
        remotes.insert(
            remote_name.to_string(),
            without_remote_url_credentials(remote_url),
        );
    }
    remotes
}

#[derive(Debug, PartialEq, Eq)]
struct Remote {
    remote_name: String,
    remote_url: String,
}

fn host_of(url: &str) -> Option<String> {
    parse_git_remote_host(url).map(|remote| remote.host)
}

// `gh repo set-default` marks one remote with `base`, or with OWNER/REPO when it picked a
// parent repository. gh reads PRs from that repository, so the identity follows the mark when
// a remote fetches it. The locator must name a real remote: review checkouts fetch through it.
fn pick_marked_remote(remotes: &IndexMap<String, String>, resolved: &str) -> Option<Remote> {
    let mut marks = resolved.split('\n').filter_map(|line| {
        let captures = GH_RESOLVED.as_ref()?.captures(js_trim(line))?;
        let remote_url = remotes.get(&captures[1])?;
        Some((
            captures[1].to_string(),
            remote_url.clone(),
            captures[2].to_string(),
        ))
    });
    // gh's choice is ambiguous with several marks; GitHubSourceControlProvider ignores them too.
    let (remote_name, remote_url, value) = marks.next()?;
    if marks.next().is_some() {
        return None;
    }
    if value == "base" {
        return Some(Remote {
            remote_name,
            remote_url,
        });
    }
    // Compare hosts with HTTP ports kept: one hostname can serve separate forges on two ports.
    let host = host_of(&remote_url);
    let marked_path = value.to_lowercase();
    remotes
        .iter()
        .find(|(_, url)| {
            host_of(url) == host && path_of(&normalize_git_remote_url(url)) == marked_path
        })
        .map(|(name, url)| Remote {
            remote_name: name.clone(),
            remote_url: url.clone(),
        })
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// Everything after the host of a repository key.
fn path_of(canonical_key: &str) -> &str {
    canonical_key.split_once('/').map_or("", |(_, path)| path)
}

fn pick_primary_remote(remotes: &IndexMap<String, String>, resolved: &str) -> Option<Remote> {
    if let Some(marked) = pick_marked_remote(remotes, resolved) {
        return Some(marked);
    }
    let preferred = ["upstream", "origin"]
        .into_iter()
        .find_map(|name| remotes.get_key_value(name));
    preferred
        .or_else(|| {
            remotes
                .iter()
                .min_by(|(left, _), (right, _)| locale_compare(left, right))
        })
        .map(|(name, url)| Remote {
            remote_name: name.clone(),
            remote_url: url.clone(),
        })
}

fn repository_path_of(canonical_key: &str, remote_url: &str) -> String {
    let canonical_path = path_of(canonical_key);
    let Some(display_path) = repository_path_from_remote_url(Some(remote_url)) else {
        return canonical_path.to_string();
    };
    // A host that names repositories literally keeps the `.git` the display path drops.
    let with_suffix = format!("{display_path}.git");
    [display_path, with_suffix]
        .into_iter()
        .find(|path| canonical_repository_path(path) == canonical_repository_path(canonical_path))
        .unwrap_or_else(|| canonical_path.to_string())
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RepositoryIdentityCacheKey {
    root_path: String,
    is_bare: bool,
}

type Refine = Arc<
    dyn Fn(
            RepositoryIdentity,
        ) -> BoxFuture<'static, Result<RepositoryIdentity, SourceControlProviderError>>
        + Send
        + Sync,
>;

/// `RepositoryIdentityResolverOptions`, and what the TS `make` takes from its context.
#[derive(Default)]
pub struct RepositoryIdentityResolverOptions {
    pub cache_capacity: Option<usize>,
    pub refine: Option<Refine>,
    pub process_runner: Option<Run>,
    /// The server's environment; tests inject an inherited `GIT_DIR` here.
    pub env: Option<Vec<(OsString, OsString)>>,
}

/// One cached lookup: what it found and when.
type Slot<V> = Arc<OnceCell<(Option<V>, Instant)>>;

/// `Cache.makeWith` for a lookup that cannot fail: concurrent reads share one lookup, a `None`
/// is kept for a shorter time, and the least recently read entry leaves first.
struct Cache<K, V> {
    capacity: usize,
    entries: Mutex<IndexMap<K, Slot<V>>>,
}

impl<K: Clone + Eq + Hash, V: Clone> Cache<K, V> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Mutex::new(IndexMap::new()),
        }
    }

    async fn get<F: Future<Output = Option<V>>>(&self, key: &K, lookup: F) -> Option<V> {
        let cell = {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let held = entries.shift_remove(key).filter(|cell| {
                cell.get().is_none_or(|(value, at)| {
                    let ttl = if value.is_some() {
                        DEFAULT_POSITIVE_CACHE_TTL
                    } else {
                        DEFAULT_NEGATIVE_CACHE_TTL
                    };
                    at.elapsed() < ttl
                })
            });
            let cell = held.unwrap_or_default();
            entries.insert(key.clone(), Arc::clone(&cell));
            while entries.len() > self.capacity {
                entries.shift_remove_index(0);
            }
            cell
        };
        cell.get_or_init(|| async { (lookup.await, Instant::now()) })
            .await
            .0
            .clone()
    }

    fn invalidate(&self, key: &K) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shift_remove(key);
    }
}

/// `RepositoryIdentityResolver`.
pub struct RepositoryIdentityResolver {
    run: Run,
    env: Arc<Vec<(OsString, OsString)>>,
    platform: &'static str,
    refine: Option<Refine>,
    definitions: SourceControlDefinitionRegistry,
    repository_root_cache: Cache<String, RepositoryIdentityCacheKey>,
    repository_identity_cache: Cache<RepositoryIdentityCacheKey, RepositoryIdentity>,
}

/// `make`. Fails only when the built-in host definitions do.
pub fn make(
    options: RepositoryIdentityResolverOptions,
) -> Result<RepositoryIdentityResolver, String> {
    let capacity = options
        .cache_capacity
        .unwrap_or(DEFAULT_REPOSITORY_IDENTITY_CACHE_CAPACITY);
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    Ok(RepositoryIdentityResolver {
        run: options.process_runner.unwrap_or_else(process_runner),
        env: Arc::new(options.env.unwrap_or_else(|| std::env::vars_os().collect())),
        platform,
        refine: options.refine,
        definitions: built_in_source_control_definitions()?,
        repository_root_cache: Cache::new(capacity),
        repository_identity_cache: Cache::new(capacity),
    })
}

impl RepositoryIdentityResolver {
    pub async fn resolve(&self, cwd: &str, refresh: bool) -> Option<RepositoryIdentity> {
        let cwd = cwd.to_string();
        if refresh {
            self.repository_root_cache.invalidate(&cwd);
        }
        let cache_key = self
            .repository_root_cache
            .get(&cwd, self.resolve_repository_identity_cache_key(&cwd))
            .await?;
        if refresh {
            self.repository_identity_cache.invalidate(&cache_key);
        }
        self.repository_identity_cache
            .get(&cache_key, async {
                let identity = self
                    .resolve_repository_identity_from_cache_key(&cache_key)
                    .await?;
                match &self.refine {
                    Some(refine) => Some(refine(identity.clone()).await.unwrap_or(identity)),
                    None => Some(identity),
                }
            })
            .await
    }

    async fn run_git(&self, args: Vec<String>) -> Option<ProcessOutput> {
        (self.run)(ProcessInput {
            command: "git",
            args,
            env: Some(Arc::new(git_env(
                &repaired_environment().merged(self.env.to_vec()),
                self.platform,
            ))),
            timeout: GIT_TIMEOUT,
            max_output_bytes: GIT_MAX_OUTPUT_BYTES,
            truncate: false,
        })
        .await
    }

    async fn resolve_repository_identity_cache_key(
        &self,
        cwd: &str,
    ) -> Option<RepositoryIdentityCacheKey> {
        // `git -C` cannot enter a missing folder or a file, so every probe below would fail.
        match tokio::fs::metadata(cwd).await {
            Ok(info) if !info.is_dir() => return None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            _ => {}
        }
        let args = |rest: &[&str]| {
            ["-C", cwd]
                .iter()
                .chain(rest)
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>()
        };

        let top_level = self
            .run_git(args(&["rev-parse", "--show-toplevel"]))
            .await
            .filter(|result| !result.timed_out)?;
        if top_level.code == Some(0) {
            // Git appends LF on every platform; a preceding CR belongs to the path.
            let root_path = top_level
                .stdout
                .strip_suffix('\n')
                .unwrap_or(&top_level.stdout);
            return non_empty(root_path).map(|root_path| RepositoryIdentityCacheKey {
                root_path,
                is_bare: false,
            });
        }

        // Explicit Git directories preserve safe.bareRepository=explicit for both layouts.
        for (git_dir, entry) in [(".", "HEAD"), (".git", ".git")] {
            // An explicit --git-dir fails unless the folder has this entry; a symlink counts even
            // when its target is missing, as git reads a symlinked HEAD's target text.
            let target = Path::new(cwd).join(entry);
            let has_entry = match tokio::fs::metadata(&target).await {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tokio::fs::read_link(&target).await.is_ok()
                }
                _ => true,
            };
            if !has_entry {
                continue;
            }
            let git_dir = format!("--git-dir={git_dir}");
            let bare = self
                .run_git(args(&[
                    &git_dir,
                    "rev-parse",
                    "--is-bare-repository",
                    "--absolute-git-dir",
                ]))
                .await
                .filter(|result| !result.timed_out)?;
            if bare.code != Some(0) {
                continue;
            }
            let (is_bare, rest) = bare.stdout.split_once('\n').unwrap_or((&bare.stdout, ""));
            let root_path = rest.strip_suffix('\n').unwrap_or(rest);
            // A checkout's .git directory contains remotes but is not a project root.
            return non_empty(root_path)
                .filter(|_| is_bare == "true")
                .map(|root_path| RepositoryIdentityCacheKey {
                    root_path,
                    is_bare: true,
                });
        }
        None
    }

    async fn resolve_repository_identity_from_cache_key(
        &self,
        cache_key: &RepositoryIdentityCacheKey,
    ) -> Option<RepositoryIdentity> {
        let args = |rest: &[&str]| {
            let bare: &[&str] = if cache_key.is_bare {
                &["--git-dir=."]
            } else {
                &[]
            };
            ["-C", cache_key.root_path.as_str()]
                .iter()
                .chain(bare)
                .chain(rest)
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>()
        };
        let (remote_result, config_result) = tokio::join!(
            self.run_git(args(&["remote", "-v"])),
            self.run_git(args(&[
                "config",
                "--get-regexp",
                r"^remote\..*\.(url|gh-resolved)$",
            ])),
        );
        let remote_result = remote_result.filter(|result| result.code == Some(0))?;
        // Exits 1 when no key matches.
        let resolved = config_result
            .filter(|result| result.code == Some(0))
            .map(|result| result.stdout)
            .unwrap_or_default();
        let remotes = parse_remote_fetch_urls(
            &remote_result.stdout,
            &parse_configured_remote_urls(&resolved),
            &self.definitions,
        );
        let remote = pick_primary_remote(&remotes, &resolved)?;
        let origin_url = remotes.get("origin").map(String::as_str);
        let key_url = self.ssh_resolved_remote_url(&remote.remote_url).await;
        let origin_key_url = match origin_url {
            Some(url) if url != remote.remote_url => Some(self.ssh_resolved_remote_url(url).await),
            _ => Some(key_url.clone()),
        };
        Some(self.build_repository_identity(
            remote,
            &key_url,
            origin_url,
            origin_key_url.as_deref(),
            &cache_key.root_path,
        ))
    }

    // Keys an SSH remote by the host its ssh config alias (`Host github.com-personal`) points at.
    // A dotted host may be a forge whose SSH endpoint has another name, so only a public forge
    // replaces it. `ssh -G` prints the configuration it would use and opens no connection.
    async fn ssh_resolved_remote_url(&self, remote_url: &str) -> String {
        let trimmed = js_trim(remote_url);
        let is_ssh = is_match(&SCP_SSH_REMOTE, trimmed)
            || trimmed.to_lowercase().starts_with("ssh://")
            || userless_scp_host(trimmed).is_some();
        let captures = SSH_REMOTE
            .as_ref()
            .filter(|_| is_ssh)
            .and_then(|regex| regex.captures(trimmed));
        let Some(captures) = captures else {
            return remote_url.to_string();
        };
        let (scheme, user, host, rest) = (&captures[1], &captures[2], &captures[3], &captures[4]);
        if self.definitions.find_by_public_host(host).is_some() {
            return remote_url.to_string();
        }
        let result = (self.run)(ProcessInput {
            command: "ssh",
            args: vec!["-G".to_string(), format!("{user}{host}")],
            env: None,
            timeout: SSH_TIMEOUT,
            max_output_bytes: SSH_MAX_OUTPUT_BYTES,
            truncate: true,
        })
        .await;
        let Some(result) = result.filter(|result| result.code == Some(0)) else {
            return remote_url.to_string();
        };
        let host_name = result
            .stdout
            .split('\n')
            .find_map(|line| line.strip_prefix("hostname "))
            .map(|name| js_trim(name).to_lowercase());
        match host_name {
            Some(host_name)
                if is_match(&SSH_HOST_NAME, &host_name)
                    && !is_match(&IPV4, &host_name)
                    && host_name != host.to_lowercase()
                    && (!host.contains('.')
                        || self.definitions.find_by_public_host(&host_name).is_some()) =>
            {
                format!("{scheme}{user}{host_name}{rest}")
            }
            _ => remote_url.to_string(),
        }
    }

    fn build_repository_origin(
        &self,
        origin_url: Option<&str>,
        origin_key_url: Option<&str>,
        canonical_key: &str,
    ) -> Option<RepositoryOrigin> {
        let origin_url = origin_url.filter(|url| !url.is_empty())?;
        let origin_key = self
            .definitions
            .repository_key_from_remote(origin_key_url.unwrap_or(origin_url));
        if origin_key == canonical_key {
            return None;
        }
        let display_name = non_empty(&repository_path_of(&origin_key, origin_url));
        Some(RepositoryOrigin {
            canonical_key: origin_key,
            remote_url: Some(origin_url.to_string()),
            display_name,
        })
    }

    fn build_repository_identity(
        &self,
        remote: Remote,
        key_url: &str,
        origin_url: Option<&str>,
        origin_key_url: Option<&str>,
        root_path: &str,
    ) -> RepositoryIdentity {
        let canonical_key = self.definitions.repository_key_from_remote(key_url);
        let provider = self
            .definitions
            .recognize_remote(&remote.remote_url)
            .map(|provider| provider.kind);
        let repository_path = repository_path_of(&canonical_key, &remote.remote_url);
        let segments: Vec<&str> = repository_path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        let owner = segments.first().map(|segment| (*segment).to_string());
        let name = segments.last().map(|segment| (*segment).to_string());
        let origin = self.build_repository_origin(origin_url, origin_key_url, &canonical_key);
        RepositoryIdentity {
            canonical_key,
            locator: RepositoryIdentityLocator {
                source: "git-remote".to_string(),
                remote_name: remote.remote_name,
                remote_url: remote.remote_url,
            },
            root_path: Some(root_path.to_string()),
            display_name: non_empty(&repository_path),
            provider,
            owner,
            name,
            origin,
            ..RepositoryIdentity::default()
        }
    }
}

impl project_enrichment_service::RepositoryIdentityResolver for RepositoryIdentityResolver {
    fn resolve<'a>(
        &'a self,
        workspace_root: &'a str,
        refresh: bool,
    ) -> BoxFuture<'a, Result<Option<serde_json::Value>, String>> {
        async move {
            RepositoryIdentityResolver::resolve(self, workspace_root, refresh)
                .await
                .map(|identity| serde_json::to_value(identity).map_err(|error| error.to_string()))
                .transpose()
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::forge::source_control_core::shared_definition::RepositorySelectorIdentity;

    /// The test machine's own git config must not rewrite the remotes under test.
    fn isolated_env() -> Vec<(OsString, OsString)> {
        let null = "/dev/null";
        std::env::vars_os()
            .filter(|(name, _)| !name.to_string_lossy().to_uppercase().starts_with("GIT_"))
            .chain([
                ("GIT_CONFIG_GLOBAL".into(), null.into()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ])
            .collect()
    }

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env_clear()
            .envs(isolated_env())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn repo(remotes: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init"]);
        for (name, url) in remotes {
            git(dir.path(), &["remote", "add", name, url]);
        }
        dir
    }

    fn resolver() -> RepositoryIdentityResolver {
        make(RepositoryIdentityResolverOptions {
            env: Some(isolated_env()),
            ..Default::default()
        })
        .unwrap()
    }

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    fn same_path(identity: &RepositoryIdentity, expected: &Path) {
        let root = PathBuf::from(identity.root_path.as_deref().unwrap());
        assert_eq!(
            root.canonicalize().unwrap(),
            expected.canonicalize().unwrap()
        );
    }

    async fn identity(resolver: &RepositoryIdentityResolver, cwd: &Path) -> RepositoryIdentity {
        resolver.resolve(text(cwd), false).await.expect("identity")
    }

    #[tokio::test]
    async fn normalizes_equivalent_git_hub_remotes_into_a_stable_repository_identity() {
        let dir = repo(&[("origin", "git@github.com:T3Tools/t3code.git")]);
        let resolver = resolver();
        let found = identity(&resolver, dir.path()).await;
        assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
        same_path(&found, dir.path());
        assert_eq!(found.display_name.as_deref(), Some("T3Tools/t3code"));
        assert_eq!(found.provider.as_deref(), Some("github"));
        assert_eq!(found.owner.as_deref(), Some("T3Tools"));
        assert_eq!(found.name.as_deref(), Some("t3code"));
        let git_dir = dir.path().join(".git");
        assert_eq!(resolver.resolve(text(&git_dir), false).await, None);
    }

    #[tokio::test]
    async fn identifies_the_host_of_an_ssh_remote_that_leaves_its_user_to_ssh_config() {
        let dir = repo(&[("origin", "github.com:T3Tools/t3code.git")]);
        let found = identity(&resolver(), dir.path()).await;
        assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
        assert_eq!(found.provider.as_deref(), Some("github"));
        assert_eq!(found.display_name.as_deref(), Some("T3Tools/t3code"));
    }

    #[tokio::test]
    async fn keys_a_remote_behind_an_ssh_host_alias_by_the_host_ssh_config_resolves_it_to() {
        let alias = repo(&[("origin", "git@github.com-personal:owner/repo.git")]);
        let plain = repo(&[("origin", "git@github.com:owner/repo.git")]);
        let real = process_runner();
        // Stands in for `Host github.com-personal` / `HostName github.com` in ~/.ssh/config.
        let run: Run = Arc::new(move |input| {
            if input.command == "ssh" && input.args.contains(&"-G".to_string()) {
                let stdout = if input.args.iter().any(|a| a.contains("github.com-personal")) {
                    "user git\nhostname github.com\nport 22\n".to_string()
                } else {
                    format!("hostname {}\nport 22\n", input.args.last().unwrap())
                };
                return async move {
                    Some(ProcessOutput {
                        stdout,
                        code: Some(0),
                        timed_out: false,
                    })
                }
                .boxed();
            }
            real(input)
        });
        let resolver = make(RepositoryIdentityResolverOptions {
            process_runner: Some(run),
            env: Some(isolated_env()),
            ..Default::default()
        })
        .unwrap();
        let alias_identity = identity(&resolver, alias.path()).await;
        let plain_identity = identity(&resolver, plain.path()).await;
        assert_eq!(plain_identity.canonical_key, "github.com/owner/repo");
        assert_eq!(alias_identity.canonical_key, plain_identity.canonical_key);
        assert_eq!(
            alias_identity.locator.remote_url,
            "git@github.com-personal:owner/repo.git"
        );
    }

    #[tokio::test]
    async fn keys_a_remote_by_its_configured_url_when_instead_of_rewrites_it() {
        let dir = repo(&[("origin", "https://github.com/T3Tools/t3code.git")]);
        git(
            dir.path(),
            &[
                "config",
                "url.https://proxy.example/.insteadOf",
                "https://github.com/",
            ],
        );
        git(dir.path(), &["config", "remote.origin.gh-resolved", "base"]);
        assert!(
            git(dir.path(), &["remote", "-v"])
                .contains("https://proxy.example/T3Tools/t3code.git (fetch)")
        );
        let resolver = resolver();
        let found = identity(&resolver, dir.path()).await;
        assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
        assert_eq!(found.provider.as_deref(), Some("github"));
        assert_eq!(found.display_name.as_deref(), Some("T3Tools/t3code"));
        assert_eq!(
            found.locator,
            RepositoryIdentityLocator {
                source: "git-remote".to_string(),
                remote_name: "origin".to_string(),
                remote_url: "https://github.com/T3Tools/t3code.git".to_string(),
            }
        );

        let shorthand = repo(&[("origin", "gh:T3Tools/t3code.git")]);
        git(
            shorthand.path(),
            &["config", "url.https://github.com/.insteadOf", "gh:"],
        );
        let found = identity(&resolver, shorthand.path()).await;
        assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
        assert_eq!(found.provider.as_deref(), Some("github"));
        assert_eq!(
            found.locator.remote_url,
            "https://github.com/T3Tools/t3code.git"
        );
    }

    #[tokio::test]
    async fn keeps_a_literal_git_in_an_azure_dev_ops_repository_name() {
        let dir = repo(&[(
            "origin",
            "https://dev.azure.com/Acme/Platform/_git/Tool.git",
        )]);
        let resolver = resolver();
        let found = identity(&resolver, dir.path()).await;
        assert_eq!(
            found.display_name.as_deref(),
            Some("Acme/Platform/_git/Tool.git")
        );
        assert_eq!(found.name.as_deref(), Some("Tool.git"));
        let selector =
            resolver
                .definitions
                .repository_selector(Some(&RepositorySelectorIdentity {
                    provider: found.provider.clone(),
                    display_name: found.display_name.clone(),
                    owner: found.owner.clone(),
                    name: found.name.clone(),
                }));
        assert_eq!(selector.as_deref(), Some("Tool.git"));
    }

    #[tokio::test]
    async fn resolves_the_fetch_remote_of_a_partial_clone() {
        let dir = repo(&[("origin", "git@github.com:T3Tools/t3code.git")]);
        let at = dir.path();
        git(
            at,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "git@github.com:T3Tools/push.git",
            ],
        );
        git(at, &["config", "remote.origin.promisor", "true"]);
        git(
            at,
            &["config", "remote.origin.partialclonefilter", "blob:none"],
        );
        assert!(git(at, &["remote", "-v"]).contains("(fetch) [blob:none]"));
        let found = identity(&resolver(), at).await;
        assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
        assert_eq!(
            found.locator.remote_url,
            "git@github.com:T3Tools/t3code.git"
        );
        assert_eq!(found.locator.remote_name, "origin");
    }

    #[tokio::test]
    async fn resolves_a_remote_whose_url_contains_a_space() {
        let dir = repo(&[("origin", "ssh://git@git.example.test/team repos/app.git")]);
        // Answers `ssh -G` so no test depends on this machine's ssh config.
        let real = process_runner();
        let run: Run = Arc::new(move |input| {
            if input.command == "ssh" {
                return async { None }.boxed();
            }
            real(input)
        });
        let resolver = make(RepositoryIdentityResolverOptions {
            process_runner: Some(run),
            env: Some(isolated_env()),
            ..Default::default()
        })
        .unwrap();
        let found = identity(&resolver, dir.path()).await;
        assert_eq!(
            found.locator.remote_url,
            "ssh://git@git.example.test/team repos/app.git"
        );
        assert_eq!(found.locator.remote_name, "origin");
    }

    #[tokio::test]
    async fn keeps_a_login_embedded_in_a_remote_url_out_of_the_identity() {
        let dir = repo(&[
            (
                "origin",
                "https://me:origin-secret@github.com/me/t3code.git",
            ),
            (
                "upstream",
                "https://x-access-token:upstream-secret@github.com/T3Tools/t3code.git?token=query-secret",
            ),
        ]);
        let found = identity(&resolver(), dir.path()).await;
        assert_eq!(
            found.locator.remote_url,
            "https://github.com/T3Tools/t3code.git"
        );
        assert_eq!(
            found.origin.as_ref().unwrap().remote_url.as_deref(),
            Some("https://github.com/me/t3code.git")
        );
        assert!(!serde_json::to_string(&found).unwrap().contains("secret"));
    }

    #[tokio::test]
    async fn returns_the_git_top_level_root_path_from_a_nested_workspace() {
        // Git for Windows cannot open a folder whose name ends in a space, and Windows allows no
        // CR or LF in one.
        let mut names = vec!["repo"];
        if !cfg!(windows) {
            names.extend(["repo ", "repo\r", "repo\n"]);
        }
        for name in names {
            let temp = TempDir::new().unwrap();
            let root = temp.path().join(name);
            let nested = root.join("packages").join("web");
            std::fs::create_dir_all(&nested).unwrap();
            git(&root, &["init"]);
            git(
                &root,
                &[
                    "remote",
                    "add",
                    "origin",
                    "git@github.com:T3Tools/t3code.git",
                ],
            );
            let found = identity(&resolver(), &nested).await;
            assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
            same_path(&found, &root);
        }
    }

    #[tokio::test]
    async fn resolves_a_bare_layout_to_its_git_directory_and_the_same_identity_as_a_checkout() {
        let mut layouts = vec!["bare clone", "dot-bare"];
        if !cfg!(windows) {
            layouts.extend(["bare clone\r", "bare clone\n"]);
        }
        for layout in layouts {
            let checkout = repo(&[("origin", "git@github.com:T3Tools/t3code.git")]);
            let parent = TempDir::new().unwrap();
            let root = parent.path().join(layout);
            std::fs::create_dir(&root).unwrap();
            let bare = if layout == "dot-bare" {
                root.join(".bare")
            } else {
                root.clone()
            };
            git(&root, &["init", "--bare", text(&bare)]);
            if layout == "dot-bare" {
                std::fs::write(root.join(".git"), "gitdir: ./.bare\n").unwrap();
            }
            git(
                &root,
                &[
                    "--git-dir",
                    text(&bare),
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/T3Tools/t3code.git",
                ],
            );
            let resolver = resolver();
            let checkout_identity = identity(&resolver, checkout.path()).await;
            assert_eq!(checkout_identity.canonical_key, "github.com/t3tools/t3code");
            let project_roots = if layout == "dot-bare" {
                vec![root.clone(), bare.clone()]
            } else {
                vec![root.clone()]
            };
            for project_root in &project_roots {
                let found = identity(&resolver, project_root).await;
                assert_eq!(found.canonical_key, checkout_identity.canonical_key);
                same_path(&found, &bare);
            }
            git(
                &root,
                &["--git-dir", text(&bare), "remote", "remove", "origin"],
            );
            for project_root in &project_roots {
                assert_eq!(resolver.resolve(text(project_root), true).await, None);
            }
        }
    }

    #[tokio::test]
    async fn returns_null_for_non_git_missing_and_no_remote_folders_probing_only_what_can_exist() {
        let non_git = TempDir::new().unwrap();
        let git_dir = repo(&[]);
        let runs: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let real = process_runner();
        let seen = Arc::clone(&runs);
        let run: Run = Arc::new(move |input| {
            seen.lock().unwrap().push(input.args.clone());
            real(input)
        });
        let resolver = make(RepositoryIdentityResolverOptions {
            process_runner: Some(run),
            env: Some(isolated_env()),
            ..Default::default()
        })
        .unwrap();
        let deleted = non_git.path().join("deleted");
        assert_eq!(resolver.resolve(text(&deleted), false).await, None);
        assert!(runs.lock().unwrap().is_empty());

        assert_eq!(resolver.resolve(text(non_git.path()), false).await, None);
        assert!(
            !runs
                .lock()
                .unwrap()
                .iter()
                .any(|args| args.iter().any(|a| a.starts_with("--git-dir=")))
        );

        assert_eq!(resolver.resolve(text(git_dir.path()), false).await, None);
    }

    #[tokio::test]
    async fn ignores_local_path_remotes_such_as_git_butlers_gb_local() {
        let local_only = repo(&[
            ("gb-local", "."),
            ("backup", "/srv/git/repo.git"),
            ("archive", "file:///srv/git/repo.git"),
        ]);
        let mixed = repo(&[
            ("gb-local", "."),
            ("mirror", "git@github.com:T3Tools/t3code.git"),
        ]);
        let resolver = resolver();
        assert_eq!(resolver.resolve(text(local_only.path()), false).await, None);
        let found = identity(&resolver, mixed.path()).await;
        assert_eq!(found.locator.remote_name, "mirror");
        assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
    }

    #[tokio::test]
    async fn refreshes_the_primary_upstream_before_cache_expiry() {
        for change in ["add", "replace"] {
            let dir = repo(&[("origin", "git@github.com:julius/t3code.git")]);
            let at = dir.path();
            if change == "replace" {
                git(
                    at,
                    &[
                        "remote",
                        "add",
                        "upstream",
                        "git@github.com:T3Tools/previous.git",
                    ],
                );
            }
            let resolver = resolver();
            let initial = identity(&resolver, at).await;
            assert_eq!(
                initial.canonical_key,
                if change == "add" {
                    "github.com/julius/t3code"
                } else {
                    "github.com/t3tools/previous"
                }
            );
            git(
                at,
                &[
                    "remote",
                    if change == "add" { "add" } else { "set-url" },
                    "upstream",
                    "git@github.com:T3Tools/t3code.git",
                ],
            );
            assert_eq!(identity(&resolver, at).await, initial);
            let found = resolver.resolve(text(at), true).await.unwrap();
            assert_eq!(found.locator.remote_name, "upstream");
            assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
            assert_eq!(found.display_name.as_deref(), Some("T3Tools/t3code"));
            assert_eq!(identity(&resolver, at).await, found);
        }
    }

    #[tokio::test]
    async fn reports_a_forks_own_remote_as_origin_next_to_the_upstream_identity() {
        let dir = repo(&[
            ("origin", "git@github.com:julius/t3code-fork.git"),
            ("upstream", "git@github.com:T3Tools/t3code.git"),
        ]);
        let found = identity(&resolver(), dir.path()).await;
        assert_eq!(found.canonical_key, "github.com/t3tools/t3code");
        assert_eq!(found.display_name.as_deref(), Some("T3Tools/t3code"));
        assert_eq!(
            found.origin,
            Some(RepositoryOrigin {
                canonical_key: "github.com/julius/t3code-fork".to_string(),
                remote_url: Some("git@github.com:julius/t3code-fork.git".to_string()),
                display_name: Some("julius/t3code-fork".to_string()),
            })
        );
    }

    #[tokio::test]
    async fn uses_the_fork_as_the_identity_when_gh_repo_set_default_points_at_it() {
        let dir = repo(&[
            ("origin", "git@github.com:julius/t3code-fork.git"),
            ("upstream", "git@github.com:T3Tools/t3code.git"),
        ]);
        git(dir.path(), &["config", "remote.origin.gh-resolved", "base"]);
        let found = identity(&resolver(), dir.path()).await;
        assert_eq!(found.canonical_key, "github.com/julius/t3code-fork");
        assert_eq!(found.locator.remote_name, "origin");
    }

    #[tokio::test]
    async fn follows_an_owner_repo_mark_only_to_a_remote_that_fetches_that_repository() {
        let dir = repo(&[]);
        let at = dir.path();
        let resolver = resolver();
        let fresh = || resolver.resolve(text(at), true);
        let add = |name: &str, url: &str| {
            git(at, &["remote", "add", name, url]);
        };
        let mark = |name: &str, value: &str| {
            git(
                at,
                &["config", &format!("remote.{name}.gh-resolved"), value],
            );
        };
        add("fork", "https://github.com/julius/t3code-fork.git");
        add("main", "https://github.com/T3Tools/t3code.git");
        add("upstream", "https://github.com/other/t3code.git");
        mark("fork", "t3tools/t3code");
        let parent = fresh().await.unwrap();
        assert_eq!(parent.canonical_key, "github.com/t3tools/t3code");
        assert_eq!(parent.locator.remote_name, "main");
        assert_eq!(parent.locator.source, "git-remote");
        assert_eq!(
            parent.locator.remote_url,
            "https://github.com/T3Tools/t3code.git"
        );

        // No remote fetches the marked repository, and several marks leave gh's choice unknown.
        mark("fork", "someone/else");
        assert_eq!(fresh().await.unwrap().locator.remote_name, "upstream");
        mark("fork", "base");
        mark("main", "base");
        assert_eq!(fresh().await.unwrap().locator.remote_name, "upstream");

        // The same path on another HTTPS port is a different server.
        git(at, &["config", "--unset", "remote.fork.gh-resolved"]);
        git(at, &["config", "--unset", "remote.main.gh-resolved"]);
        add("backup", "https://ghe.example.com:9443/acme/web.git");
        add("ghe-fork", "https://ghe.example.com:8443/me/web.git");
        add("ghe-parent", "https://ghe.example.com:8443/acme/web.git");
        mark("ghe-fork", "acme/web");
        assert_eq!(fresh().await.unwrap().locator.remote_name, "ghe-parent");
    }

    #[tokio::test]
    async fn reads_the_projects_gh_default_when_the_server_inherited_git_dir() {
        let remotes = [
            ("origin", "git@github.com:julius/t3code-fork.git"),
            ("upstream", "git@github.com:T3Tools/t3code.git"),
        ];
        let dir = repo(&remotes);
        git(dir.path(), &["config", "remote.origin.gh-resolved", "base"]);
        let other = repo(&[]);
        git(
            other.path(),
            &["config", "remote.upstream.gh-resolved", "base"],
        );
        let mut env = isolated_env();
        env.push(("GIT_DIR".into(), other.path().join(".git").into()));
        let resolver = make(RepositoryIdentityResolverOptions {
            env: Some(env),
            ..Default::default()
        })
        .unwrap();
        let found = identity(&resolver, dir.path()).await;
        assert_eq!(found.canonical_key, "github.com/julius/t3code-fork");
        assert_eq!(found.locator.remote_name, "origin");
    }

    #[tokio::test]
    async fn uses_the_last_remote_path_segment_as_the_repository_name_for_nested_groups() {
        let dir = repo(&[("origin", "git@gitlab.com:T3Tools/platform/t3code.git")]);
        let found = identity(&resolver(), dir.path()).await;
        assert_eq!(found.canonical_key, "gitlab.com/t3tools/platform/t3code");
        assert_eq!(
            found.display_name.as_deref(),
            Some("T3Tools/platform/t3code")
        );
        assert_eq!(found.owner.as_deref(), Some("T3Tools"));
        assert_eq!(found.name.as_deref(), Some("t3code"));
    }
}
