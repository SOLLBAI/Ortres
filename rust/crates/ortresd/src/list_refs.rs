//! `vcs.listRefs`, ported from `GitWorkflowService.listRefs` and `listRefs` in
//! `apps/server/src/vcs/GitVcsDriverCore.ts`. Node caches the ref snapshot for
//! minutes; this port reads git on every call, so it answers what Node answers
//! with `refresh: true`. `None` means Node answers, and so does `Some(Err(Unsortable))`,
//! for a ref name Rust may sort unlike Node's collation.

use crate::git::{GitOutput, capture};
use crate::methods::is_untrimmed;
use crate::vcs_driver_registry;
use crate::vcs_project_config::{self, VcsProjectConfigResolveInput};
use ortres_fs::collation::{Unsortable, alone, check_sortable};
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute, root_length};
use serde_json::{Map, Value, json};
use std::time::Duration;

/// `GIT_LIST_BRANCHES_DEFAULT_LIMIT` in GitVcsDriverCore.ts.
const DEFAULT_LIMIT: u64 = 100;
const SHORT: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(30);
const BIG_OUTPUT: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub name: String,
    pub is_remote: bool,
    pub remote_name: Option<String>,
    pub upstream_ref: Option<String>,
    pub current: bool,
    pub is_default: bool,
    pub worktree_path: Option<String>,
}

pub struct Query<'a> {
    pub query: Option<&'a str>,
    pub cursor: u64,
    pub limit: u64,
    pub include_matching_remote_refs: bool,
    pub ref_kind: &'a str,
}

pub fn non_repository() -> Value {
    json!({ "refs": [], "isRepo": false, "hasPrimaryRemote": false, "nextCursor": null, "totalCount": 0 })
}

pub async fn answer(git: &str, payload: &Value) -> Option<Result<Value, Unsortable>> {
    let cwd = payload["cwd"].as_str()?;
    if !is_plain_root(cwd) || has_project_vcs_config(cwd) {
        return None;
    }
    let query = Query {
        query: payload["query"].as_str(),
        cursor: payload["cursor"].as_u64().unwrap_or(0),
        limit: payload["limit"].as_u64().unwrap_or(DEFAULT_LIMIT),
        include_matching_remote_refs: payload["includeMatchingRemoteRefs"] == json!(true),
        ref_kind: payload["refKind"].as_str().unwrap_or("all"),
    };
    let Some(layout) = probe(git, cwd).await? else {
        return Some(Ok(non_repository()));
    };
    let git_common_dir = common_dir(cwd, &layout.common_dir_output);
    let worktree_root = resolve_absolute(&layout.toplevel.replace('/', &sep()));
    let fetch_cwd = parent_if_dot_git(&git_common_dir);
    let snapshot = match snapshot(git, &fetch_cwd, &git_common_dir).await? {
        Ok(snapshot) => snapshot,
        Err(unsortable) => return Some(Err(unsortable)),
    };
    let current_branch = run(
        git,
        cwd,
        &["symbolic-ref", "--quiet", "HEAD"],
        SHORT,
        BIG_OUTPUT,
    )
    .await?
    .and_then(|stdout| branch_name_from_head_ref(&stdout))
    .filter(|name| !name.contains('\u{FFFD}'));
    let unlisted_exists = match &current_branch {
        Some(name) if !snapshot.local.iter().any(|r| &r.name == name) => {
            let full = format!("refs/heads/{name}");
            run(
                git,
                cwd,
                &["show-ref", "--verify", "--quiet", &full],
                SHORT,
                BIG_OUTPUT,
            )
            .await?
            .is_some()
        }
        _ => false,
    };
    let is_at_root = node_realpath(cwd)
        .ok()
        .map(|physical| same_path(&resolve_absolute(&physical), &worktree_root));
    let refs = assemble(
        &snapshot,
        current_branch.as_deref(),
        unlisted_exists,
        &worktree_root,
        &query,
    )?;
    let mut result = Map::new();
    if let Some(is_at_root) = is_at_root {
        result.insert("isAtRepositoryRoot".into(), json!(is_at_root));
    }
    let (page, next_cursor, total) = paginate(refs, query.cursor, query.limit);
    let page = page.iter().map(ref_json).collect::<Option<Vec<_>>>()?;
    result.insert("refs".into(), Value::Array(page));
    result.insert("isRepo".into(), json!(true));
    result.insert(
        "hasPrimaryRemote".into(),
        json!(snapshot.has_primary_remote),
    );
    result.insert("nextCursor".into(), json!(next_cursor));
    result.insert("totalCount".into(), json!(total));
    Some(Ok(Value::Object(result)))
}

/// `VcsProjectConfig.findConfigPath`: a `.t3code/vcs.json` may pick another VCS. Without Node only
/// one that does counts, which no driver answers for (`VcsDriverRegistry.get`).
pub(crate) fn has_project_vcs_config(cwd: &str) -> bool {
    if alone() {
        let kind = vcs_project_config::layer().resolve_kind(&VcsProjectConfigResolveInput {
            cwd: cwd.to_owned(),
            requested_kind: None,
        });
        return !matches!(kind.as_str(), "auto" | "unknown" | "git");
    }
    let mut current = std::path::Path::new(cwd);
    loop {
        if current.join(".t3code").join("vcs.json").exists() {
            return true;
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => return false,
        }
    }
}

pub(crate) fn sep() -> String {
    ortres_fs::read_file::separator().to_string()
}

pub(crate) struct Layout {
    pub(crate) toplevel: String,
    pub(crate) common_dir_output: String,
}

/// `VcsDriverRegistry.detect` whole, for a server without Node: a folder Git refuses, such as one of
/// another owner on a share, is no repository. `None` is a detection that failed.
pub(crate) async fn detect_alone(cwd: &str) -> Option<Option<Layout>> {
    let input = VcsProjectConfigResolveInput {
        cwd: cwd.to_owned(),
        requested_kind: Some("git".to_owned()),
    };
    let detected = vcs_driver_registry::layer().detect(&input).await.ok()?;
    let Some(repository) = detected.map(|detected| detected.repository) else {
        return Some(None);
    };
    Some(Some(Layout {
        toplevel: repository.root_path,
        common_dir_output: repository.metadata_path?,
    }))
}

/// `detectRepository`'s probe. `Some(None)` is no work tree; `None` hands back.
pub(crate) async fn probe(git: &str, cwd: &str) -> Option<Option<Layout>> {
    if alone() {
        return detect_alone(cwd).await;
    }
    if !std::path::Path::new(cwd).is_dir() {
        return None;
    }
    let output = capture(
        git,
        &[
            "rev-parse",
            "--is-inside-work-tree",
            "--show-toplevel",
            "--git-common-dir",
        ],
        cwd,
        &[("LC_ALL", "C")],
        SHORT,
        16_384,
    )
    .await?;
    if !output.success {
        let known = output.stdout.starts_with("false")
            || output.stderr.lines().any(|line| {
                line.starts_with("fatal: not a git repository")
                    || line.starts_with("fatal: cannot use bare repository")
            });
        return known.then_some(None);
    }
    let text = output.stdout.strip_suffix('\n').unwrap_or(&output.stdout);
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.first().map(|line| line.trim()) != Some("true") {
        return Some(None);
    }
    match lines.as_slice() {
        [_, toplevel, common] if !toplevel.is_empty() && !common.is_empty() => Some(Some(Layout {
            toplevel: (*toplevel).to_string(),
            common_dir_output: (*common).to_string(),
        })),
        _ => None,
    }
}

/// `resolveGitCommonDirOutput`.
pub(crate) fn common_dir(cwd: &str, output: &str) -> String {
    let physical_cwd = node_realpath(cwd).unwrap_or_else(|_| cwd.to_string());
    let native = output.replace('/', &sep());
    let resolved = if is_plain_root(&native) || native.starts_with(['\\', '/']) {
        resolve_absolute(&native)
    } else {
        resolve_absolute(&format!("{physical_cwd}{}{native}", sep()))
    };
    node_realpath(&resolved).unwrap_or(resolved)
}

pub(crate) fn parent_if_dot_git(git_common_dir: &str) -> String {
    let sep = sep();
    match git_common_dir.rsplit_once(sep.as_str()) {
        Some((parent, ".git")) => {
            if parent.len() < root_length(git_common_dir) {
                format!("{parent}{sep}")
            } else {
                parent.to_string()
            }
        }
        _ => git_common_dir.to_string(),
    }
}

/// `path.relative(a, b) === ""`: Windows compares case-insensitively.
pub(crate) fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// Stdout of a run that exited 0, `Some(None)` for a non-zero exit, `None` to hand back.
async fn run(
    git: &str,
    cwd: &str,
    args: &[&str],
    timeout: Duration,
    max: usize,
) -> Option<Option<String>> {
    let GitOutput {
        success, stdout, ..
    } = capture(git, args, cwd, &[], timeout, max).await?;
    Some(success.then_some(stdout))
}

pub struct Snapshot {
    pub default_branch: Option<String>,
    pub local: Vec<Ref>,
    pub remote: Vec<Ref>,
    pub has_primary_remote: bool,
}

/// `readGitRefsSnapshot`, with `readWorktreeBranchPaths`.
async fn snapshot(
    git: &str,
    fetch_cwd: &str,
    git_common_dir: &str,
) -> Option<Result<Snapshot, Unsortable>> {
    let worktrees = worktree_paths(git, fetch_cwd, git_common_dir).await?;
    let refs = run(
        git,
        fetch_cwd,
        &[
            "--git-dir",
            git_common_dir,
            "for-each-ref",
            "--format=%(refname)%09%(committerdate:unix)%09%(symref)%09%(upstream)",
            "refs/heads",
            "refs/remotes",
        ],
        LONG,
        BIG_OUTPUT,
    )
    .await??;
    let origin_head = run(
        git,
        fetch_cwd,
        &[
            "--git-dir",
            git_common_dir,
            "rev-parse",
            "--verify",
            "--quiet",
            "--symbolic-full-name",
            "refs/remotes/origin/HEAD",
        ],
        SHORT,
        BIG_OUTPUT,
    )
    .await?;
    let remote_names_in_order = run(
        git,
        fetch_cwd,
        &["--git-dir", git_common_dir, "remote"],
        SHORT,
        BIG_OUTPUT,
    )
    .await?
    .map(|stdout| remote_names(&stdout))
    .unwrap_or_default();
    let origin_default = origin_head
        .as_deref()
        .and_then(|stdout| default_branch_from_head_ref(stdout, "origin"));
    let fallback_remote = match remote_names_in_order.first() {
        Some(first)
            if origin_default.is_none() && !remote_names_in_order.iter().any(|n| n == "origin") =>
        {
            Some(first.clone())
        }
        _ => None,
    };
    let default_branch = match &fallback_remote {
        None => origin_default,
        Some(remote) => {
            let head = format!("refs/remotes/{remote}/HEAD");
            run(
                git,
                fetch_cwd,
                &[
                    "--git-dir",
                    git_common_dir,
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--symbolic-full-name",
                    &head,
                ],
                SHORT,
                BIG_OUTPUT,
            )
            .await?
            .and_then(|stdout| default_branch_from_head_ref(&stdout, remote))
        }
    };
    let default_remote = fallback_remote.unwrap_or_else(|| "origin".to_string());
    let mut by_length = remote_names_in_order.clone();
    by_length.sort_by_key(|name| std::cmp::Reverse(name.encode_utf16().count()));
    parse_snapshot(
        &refs,
        default_branch,
        &default_remote,
        &by_length,
        worktrees.as_ref(),
    )
}

type WorktreePaths = Vec<(String, String)>;

/// `readWorktreeBranchPaths`; `Some(None)` when git cannot list worktrees.
pub(crate) async fn worktree_paths(
    git: &str,
    fetch_cwd: &str,
    git_common_dir: &str,
) -> Option<Option<WorktreePaths>> {
    let base = [
        "--git-dir",
        git_common_dir,
        "worktree",
        "list",
        "--porcelain",
    ];
    let mut with_z = base.to_vec();
    with_z.push("-z");
    let stdout = match run(git, fetch_cwd, &with_z, LONG, BIG_OUTPUT).await? {
        Some(stdout) => stdout,
        None => match run(git, fetch_cwd, &base, LONG, BIG_OUTPUT).await? {
            Some(stdout) => stdout.replace('\n', "\0"),
            None => return Some(None),
        },
    };
    let common = resolve_absolute(git_common_dir);
    let mut paths = Vec::new();
    for (branch, path) in parse_worktree_branch_paths(&stdout) {
        let path = resolve_absolute(&path.replace('/', &sep()));
        if path != common && std::fs::metadata(&path).is_ok() {
            paths.push((branch, path));
        }
    }
    Some(Some(paths))
}

/// `parseWorktreeBranchPaths`: the last record for a branch wins, as a `Map` keeps it.
pub fn parse_worktree_branch_paths(stdout: &str) -> Vec<(String, String)> {
    let mut paths: Vec<(String, String)> = Vec::new();
    let mut path: Option<&str> = None;
    let mut branch: Option<&str> = None;
    let mut prunable = false;
    let mut flush = |path: &mut Option<&str>, branch: &mut Option<&str>, prunable: &mut bool| {
        if let (Some(p), Some(b), false) = (*path, *branch, *prunable) {
            match paths.iter_mut().find(|(name, _)| name == b) {
                Some(entry) => entry.1 = p.to_string(),
                None => paths.push((b.to_string(), p.to_string())),
            }
        }
        *path = None;
        *branch = None;
        *prunable = false;
    };
    for field in stdout.split('\0') {
        if field.is_empty() {
            flush(&mut path, &mut branch, &mut prunable);
        } else if let Some(rest) = field.strip_prefix("worktree ") {
            path = Some(rest);
        } else if let Some(rest) = field.strip_prefix("branch refs/heads/") {
            branch = Some(rest);
        } else if field == "prunable" || field.starts_with("prunable ") {
            prunable = true;
        }
    }
    flush(&mut path, &mut branch, &mut prunable);
    paths
}

/// `trimAsciiWhitespace`: JavaScript's ASCII whitespace, which `str::trim_ascii` matches.
pub(crate) fn trim_ascii(text: &str) -> &str {
    text.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'))
}

/// `parseRemoteNamesInGitOrder`.
pub fn remote_names(stdout: &str) -> Vec<String> {
    stdout
        .split('\n')
        .map(trim_ascii)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// `parseDefaultBranchFromRemoteHeadRef`.
pub fn default_branch_from_head_ref(value: &str, remote: &str) -> Option<String> {
    let name = trim_ascii(value).strip_prefix(&format!("refs/remotes/{remote}/"))?;
    (!name.is_empty() && name != "HEAD").then(|| name.to_string())
}

/// `branchNameFromHeadRef`.
pub fn branch_name_from_head_ref(value: &str) -> Option<String> {
    let name = trim_ascii(value).strip_prefix("refs/heads/")?;
    (!name.is_empty()).then(|| name.to_string())
}

/// `parseRemoteRefWithRemoteNames`: `(remote name, branch name)`.
fn parse_remote_ref<'a>(name: &'a str, remotes: &'a [String]) -> Option<(&'a str, &'a str)> {
    let trimmed = trim_ascii(name);
    if trimmed.is_empty() {
        return None;
    }
    for remote in remotes {
        if let Some(branch) = trimmed
            .strip_prefix(remote.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return (!branch.is_empty()).then_some((remote.as_str(), branch));
        }
    }
    None
}

/// The snapshot from `for-each-ref` output, sorted by recency then name.
pub fn parse_snapshot(
    stdout: &str,
    default_branch: Option<String>,
    default_remote: &str,
    remotes_by_length: &[String],
    worktrees: Option<&WorktreePaths>,
) -> Option<Result<Snapshot, Unsortable>> {
    let mut local = Vec::new();
    let mut remote = Vec::new();
    for line in stdout.split('\n') {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split('\t');
        let full = fields.next().unwrap_or_default();
        let last_commit = parse_int(fields.next().unwrap_or("0"));
        let symref = fields.next().unwrap_or_default();
        let upstream = fields.next().unwrap_or_default();
        if full.is_empty() || !symref.is_empty() {
            continue;
        }
        if let Some(name) = full.strip_prefix("refs/heads/") {
            if name.contains('\u{FFFD}') {
                continue;
            }
            let worktree_path = worktrees
                .and_then(|paths| paths.iter().find(|(branch, _)| branch == name))
                .map(|(_, path)| path.clone());
            local.push((
                Ref {
                    name: name.to_string(),
                    is_remote: false,
                    remote_name: None,
                    upstream_ref: (!upstream.is_empty() && !upstream.contains('\u{FFFD}'))
                        .then(|| upstream.to_string()),
                    current: false,
                    is_default: default_branch.as_deref() == Some(name),
                    worktree_path,
                },
                last_commit,
            ));
            continue;
        }
        let Some(name) = full.strip_prefix("refs/remotes/") else {
            continue;
        };
        if name.contains('\u{FFFD}') {
            continue;
        }
        let parsed = parse_remote_ref(name, remotes_by_length);
        remote.push((
            Ref {
                name: name.to_string(),
                is_remote: true,
                remote_name: parsed.map(|(remote, _)| remote.to_string()),
                upstream_ref: None,
                current: false,
                is_default: default_branch
                    .as_deref()
                    .is_some_and(|default| parsed == Some((default_remote, default))),
                worktree_path: None,
            },
            last_commit,
        ));
    }
    let collator = ortres_fs::browse::COLLATOR.as_ref()?;
    if let Err(unsortable) =
        check_sortable(local.iter().chain(&remote).map(|(r, _)| r.name.as_str()))
    {
        return Some(Err(unsortable));
    }
    let by_recency = |(left, l): &(Ref, i64), (right, r): &(Ref, i64)| {
        r.cmp(l)
            .then_with(|| collator.compare(&left.name, &right.name))
    };
    local.sort_by(by_recency);
    remote.sort_by(by_recency);
    Some(Ok(Snapshot {
        default_branch,
        local: local.into_iter().map(|(r, _)| r).collect(),
        remote: remote.into_iter().map(|(r, _)| r).collect(),
        has_primary_remote: !remotes_by_length.is_empty(),
    }))
}

/// `Number.parseInt(text, 10)`, with `NaN` as 0.
fn parse_int(text: &str) -> i64 {
    let text = text.trim_start();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<i64>().map(|n| sign * n).unwrap_or(0)
}

/// The listing before pagination: current branch, matching, sorting and filtering.
pub fn assemble(
    snapshot: &Snapshot,
    current_branch: Option<&str>,
    unlisted_exists: bool,
    worktree_root: &str,
    query: &Query,
) -> Option<Vec<Ref>> {
    let mut local = Vec::new();
    if let Some(current) = current_branch
        && unlisted_exists
        && !snapshot.local.iter().any(|r| r.name == current)
    {
        local.push(Ref {
            name: current.to_string(),
            is_remote: false,
            remote_name: None,
            upstream_ref: None,
            current: true,
            is_default: snapshot.default_branch.as_deref() == Some(current),
            worktree_path: Some(worktree_root.to_string()),
        });
    }
    for r in &snapshot.local {
        let current = current_branch == Some(r.name.as_str());
        let worktree_path = if current {
            Some(worktree_root.to_string())
        } else if r.worktree_path.as_deref() == Some(worktree_root) {
            None
        } else {
            r.worktree_path.clone()
        };
        local.push(Ref {
            current,
            worktree_path,
            ..r.clone()
        });
    }
    let local_names: Vec<String> = local.iter().map(|r| r.name.clone()).collect();
    let mut all: Vec<Ref> = local;
    all.extend(snapshot.remote.iter().cloned());
    if !query.include_matching_remote_refs {
        all.retain(|r| {
            if !r.is_remote || r.remote_name.as_deref() != Some("origin") {
                return true;
            }
            let local_name = derive_local_branch_name(&r.name);
            local_name.is_empty() || !local_names.iter().any(|n| n == local_name)
        });
    }
    let priority = |r: &Ref| {
        if r.current {
            0
        } else if r.is_default {
            1
        } else {
            2
        }
    };
    all.sort_by_key(priority);
    all.retain(|r| match query.ref_kind {
        "local" => !r.is_remote,
        "remote" => r.is_remote,
        _ => true,
    });
    if let Some(text) = query.query.filter(|text| !text.is_empty()) {
        let needle = text.to_lowercase();
        all.retain(|r| r.name.to_lowercase().contains(&needle));
    }
    Some(all)
}

/// `deriveLocalBranchNameFromRemoteRef` without a remote name.
fn derive_local_branch_name(name: &str) -> &str {
    match name.find('/') {
        Some(index) if index > 0 && index != name.len() - 1 => &name[index + 1..],
        _ => name,
    }
}

/// `paginateBranches`: the page, the next cursor and the total.
pub fn paginate(refs: Vec<Ref>, cursor: u64, limit: u64) -> (Vec<Ref>, Option<u64>, u64) {
    let total = refs.len() as u64;
    let start = usize::try_from(cursor).unwrap_or(usize::MAX);
    let take = usize::try_from(limit).unwrap_or(usize::MAX);
    let page: Vec<Ref> = refs.into_iter().skip(start).take(take).collect();
    let end = cursor.saturating_add(page.len() as u64);
    (page, (end < total).then_some(end), total)
}

/// `VcsRef` in its schema's key order. `GitRefName` and `TrimmedNonEmptyString`
/// would rewrite or reject edge whitespace; those listings go to Node.
fn ref_json(r: &Ref) -> Option<Value> {
    let name_ok = |name: &str| !name.is_empty() && trim_ascii(name) == name;
    if !name_ok(&r.name)
        || r.remote_name.as_deref().is_some_and(|n| !name_ok(n))
        || r.upstream_ref.as_deref().is_some_and(|n| !name_ok(n))
        || r.worktree_path
            .as_deref()
            .is_some_and(|p| p.is_empty() || !is_untrimmed(p))
    {
        return None;
    }
    let mut object = Map::new();
    object.insert("name".into(), json!(r.name));
    object.insert("isRemote".into(), json!(r.is_remote));
    if let Some(remote) = &r.remote_name {
        object.insert("remoteName".into(), json!(remote));
    }
    if let Some(upstream) = &r.upstream_ref {
        object.insert("upstreamRef".into(), json!(upstream));
    }
    object.insert("current".into(), json!(r.current));
    object.insert("isDefault".into(), json!(r.is_default));
    object.insert("worktreePath".into(), json!(r.worktree_path));
    Some(Value::Object(object))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn branch_list_skips_lossy_names_and_keeps_the_rest() {
        let stdout = "refs/heads/main\t3\t\t\t\nrefs/heads/bad-\u{FFFD}\t1\t\t\t\n";
        let snapshot = parse_snapshot(stdout, Some("main".to_owned()), "origin", &[], None)
            .expect("collator")
            .expect("sortable");
        assert_eq!(
            snapshot
                .local
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["main"]
        );
    }
}
