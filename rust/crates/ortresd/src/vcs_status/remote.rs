//! Remote git status details: `readStatusDetailsRemote` in
//! apps/server/src/vcs/GitVcsDriverCore.ts without `refreshUpstream`. This never
//! fetches; Node fetches first when its caller asks for fresh upstream refs.
//!
//! Node fails where this hands back (`None`), so its caller sees Node's error.
//!
//! Node runs the start of the read itself (`readStatusRemoteHead`: the branch
//! lookup and the fetch) and passes on what it read as [`Head`], so a read
//! through ortresd spawns no more git than Node's own.

use super::caches::Caches;
use super::local::{self, Read, Runner, Stop};
use crate::list_refs::{branch_name_from_head_ref, same_path, sep, trim_ascii};
use ortres_fs::collation::alone;
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The `timeoutMs` of `resolveRepositoryPaths`' layout read.
const LAYOUT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 1_000_000;

pub fn non_repository() -> Value {
    details(&Details::default())
}

/// What Node's `readStatusRemoteHead` read; each field this reads itself when absent.
#[derive(Default)]
pub struct Head {
    /// The output the branch name comes from (`refs/heads/<name>`, or `HEAD` while detached).
    pub branch_ref: Option<String>,
    /// The upstream's remote as Node's fetch read it; empty means no upstream.
    pub upstream_remote_name: Option<String>,
}

#[derive(Default)]
struct Details {
    is_repo: bool,
    has_primary_remote: bool,
    default_branch: Option<String>,
    is_default_branch: bool,
    branch: Option<String>,
    upstream_ref: Option<String>,
    ahead_count: u64,
    behind_count: u64,
    ahead_of_default_count: u64,
}

/// A `GitRemoteStatusDetails`, keys in Node's order.
fn details(d: &Details) -> Value {
    json!({
        "isRepo": d.is_repo,
        "hasPrimaryRemote": d.has_primary_remote,
        "defaultBranch": d.default_branch,
        "isDefaultBranch": d.is_default_branch,
        "branch": d.branch,
        "upstreamRef": d.upstream_ref,
        "hasUpstream": d.upstream_ref.is_some(),
        "aheadCount": d.ahead_count,
        "behindCount": d.behind_count,
        "aheadOfDefaultCount": d.ahead_of_default_count,
    })
}

/// The `GitRemoteStatusDetails` Node's `statusDetailsRemote(cwd, { refreshUpstream: false })`
/// answers, or `None` to hand the read back.
pub async fn read_remote_details(
    caches: &Caches,
    git: &str,
    cwd: &str,
    include_ahead_of_default: bool,
    head: &Head,
) -> Option<Value> {
    if !is_plain_root(cwd) {
        return None;
    }
    let cwd = resolve_absolute(cwd);
    let path = Path::new(&cwd);
    // Node reads a cwd that is gone as no repository.
    if !path.exists() {
        return path.symlink_metadata().is_err().then(non_repository);
    }
    // Git resolves the physical cwd, which the caches must be keyed by.
    let real = node_realpath(&cwd).ok()?;
    if !path.is_dir() || (!alone() && !same_path(&real, &cwd)) {
        return None;
    }
    let cwd = if alone() {
        resolve_absolute(&real)
    } else {
        cwd
    };
    let runner = Runner { git, caches };
    read(&runner, &cwd, include_ahead_of_default, head)
        .await
        .ok()
}

/// `resolveBaseBranchForNoUpstream` finds a branch to compare a branch without an upstream with.
pub async fn has_comparable_base(caches: &Caches, git: &str, cwd: &str, branch: &str) -> bool {
    let cwd = resolve_absolute(cwd);
    let runner = Runner { git, caches };
    let base = async {
        let common_dir = common_dir(&runner, &cwd).await?;
        let has_remote = local::primary_remote_exists(&runner, &common_dir).await?;
        local::cached_base(&runner, &cwd, &common_dir, branch, has_remote, false).await
    };
    matches!(base.await, Ok(Some(_)))
}

async fn read(
    runner: &Runner<'_>,
    cwd: &str,
    include_ahead_of_default: bool,
    known: &Head,
) -> Read<Value> {
    let branch = match &known.branch_ref {
        Some(branch_ref) => branch_name_from_head_ref(branch_ref),
        None => match read_branch(runner, cwd).await? {
            Some(branch) => branch,
            None => return Ok(non_repository()),
        },
    };
    // `%(upstream:remotename)` is empty exactly when `@{upstream}` does not resolve.
    let upstream_ref = if known.upstream_remote_name.as_deref() == Some("") {
        None
    } else {
        current_upstream_ref(runner, cwd).await?
    };
    // Node re-resolves such a ref against the remote names; not ported.
    if upstream_ref.as_deref().is_some_and(|r| r.starts_with('/')) {
        return Err(Stop::HandBack);
    }
    // Node reads this after the counts; whether a remote exists cannot change between.
    let common_dir = common_dir(runner, cwd).await?;
    let has_primary_remote = local::primary_remote_exists(runner, &common_dir).await?;

    let mut ahead_count = 0;
    let mut behind_count = 0;
    if upstream_ref.is_some() {
        let divergence = runner
            .run(
                cwd,
                &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
            )
            .await?;
        if divergence.success {
            let mut counts = divergence.stdout.split_whitespace();
            ahead_count = parse_count(counts.next().unwrap_or("0"));
            behind_count = parse_count(counts.next().unwrap_or("0"));
        }
    } else if let Some(branch) = &branch {
        ahead_count = ahead_of_base(runner, cwd, &common_dir, branch, has_primary_remote).await?;
    }

    let default_branch = if has_primary_remote {
        local::primary_default_branch(runner, cwd, &[])
            .await
            .map_err(|_| Stop::HandBack)?
    } else {
        None
    };
    let is_default_branch = branch
        .as_deref()
        .is_some_and(|branch| match &default_branch {
            Some(default) => branch == default,
            None => branch == "main" || branch == "master",
        });
    let ahead_of_default_count = match &branch {
        Some(branch) if !is_default_branch && include_ahead_of_default => {
            if upstream_ref.is_none() {
                ahead_count
            } else {
                ahead_of_base(runner, cwd, &common_dir, branch, has_primary_remote).await?
            }
        }
        _ => 0,
    };
    Ok(details(&Details {
        is_repo: true,
        has_primary_remote,
        default_branch,
        is_default_branch,
        branch,
        upstream_ref,
        ahead_count,
        behind_count,
        ahead_of_default_count,
    }))
}

/// The branch lookup of `readStatusRemoteHead`: `None` outside a repository.
async fn read_branch(runner: &Runner<'_>, cwd: &str) -> Read<Option<Option<String>>> {
    let head = runner
        .run(cwd, &["rev-parse", "--symbolic-full-name", "HEAD"])
        .await?;
    if head.success {
        Ok(Some(branch_name_from_head_ref(&head.stdout)))
    } else if local::is_non_repository_stderr(&head.stderr) {
        Ok(None)
    } else if local::is_unborn_head_stderr(&head.stderr) {
        let head_ref = runner
            .stdout(cwd, &["symbolic-ref", "--quiet", "HEAD"])
            .await
            .map_err(|_| Stop::HandBack)?;
        Ok(Some(branch_name_from_head_ref(&head_ref)))
    } else {
        Err(Stop::HandBack)
    }
}

/// `readCurrentUpstreamRef`.
async fn current_upstream_ref(runner: &Runner<'_>, cwd: &str) -> Read<Option<String>> {
    let output = runner
        .run(cwd, &["rev-parse", "--symbolic-full-name", "@{upstream}"])
        .await?;
    let full = trim_ascii(&output.stdout);
    let short = full
        .strip_prefix("refs/remotes/")
        .or_else(|| full.strip_prefix("refs/heads/"))
        .unwrap_or(full);
    Ok((!short.is_empty() && short != "@{upstream}").then(|| short.to_string()))
}

/// The `gitCommonDir` of `resolveRepositoryPaths`, kept as Node keeps it.
pub(super) async fn common_dir(runner: &Runner<'_>, cwd: &str) -> Read<String> {
    if let Some(common_dir) = runner.caches.common_dir(cwd) {
        return Ok(common_dir);
    }
    let args = ["rev-parse", "--git-common-dir", "--show-toplevel"];
    let layout = runner
        .exec(cwd, &args, &[], None, MAX_OUTPUT, LAYOUT_TIMEOUT)
        .await?;
    let fields: Vec<&str> = layout
        .stdout
        .strip_suffix('\n')
        .unwrap_or(&layout.stdout)
        .split('\n')
        .collect();
    // Node falls back to separate reads here; they are not ported.
    let [output, _] = fields.as_slice() else {
        return Err(Stop::HandBack);
    };
    if !layout.success || fields.iter().any(|field| field.is_empty()) {
        return Err(Stop::HandBack);
    }
    let resolved = if local::is_absolute(output) {
        local::native(output)
    } else {
        resolve_absolute(&format!("{cwd}{}{}", sep(), local::native_relative(output)))
    };
    let common_dir = node_realpath(&resolved).unwrap_or(resolved);
    runner.caches.remember_common_dir(cwd, &common_dir);
    Ok(common_dir)
}

/// `computeAheadCountAgainstBase`: failures count 0, as Node's callers read them.
async fn ahead_of_base(
    runner: &Runner<'_>,
    cwd: &str,
    common_dir: &str,
    branch: &str,
    has_remote: bool,
) -> Read<u64> {
    let counted = async {
        let Some(base) =
            local::cached_base(runner, cwd, common_dir, branch, has_remote, false).await?
        else {
            return Ok(0);
        };
        let range = format!("{}..HEAD", base.comparison_ref);
        let output = runner
            .run(cwd, &["rev-list", "--count", "--end-of-options", &range])
            .await?;
        Ok(if output.success {
            parse_count(output.stdout.trim())
        } else {
            0
        })
    };
    match counted.await {
        Err(Stop::Failed) => Ok(0),
        other => other,
    }
}

/// `Math.max(0, Number.parseInt(text, 10))`, with NaN as 0.
fn parse_count(text: &str) -> u64 {
    let text = text.trim_start();
    if text.starts_with('-') {
        return 0;
    }
    let digits: String = text
        .strip_prefix('+')
        .unwrap_or(text)
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    // Past u64, JS still reads a finite count; git never prints one.
    digits
        .parse()
        .unwrap_or(if digits.is_empty() { 0 } else { u64::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_counts_as_node_does() {
        assert_eq!(parse_count("3"), 3);
        assert_eq!(parse_count(" 12abc"), 12);
        assert_eq!(parse_count("-4"), 0);
        assert_eq!(parse_count(""), 0);
        assert_eq!(parse_count("x1"), 0);
    }

    fn git(cwd: &Path, args: &[&str]) -> Result<(), String> {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(cwd)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    #[tokio::test]
    async fn counts_against_the_upstream_or_the_default_branch() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let root = Path::new(&root);
        let (origin, clone) = (root.join("origin"), root.join("clone"));
        std::fs::create_dir(&origin).map_err(|e| e.to_string())?;
        git(&origin, &["init", "-q", "-b", "main"])?;
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "one"])?;
        git(root, &["clone", "-q", "origin", "clone"])?;
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "two"])?;
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "three"])?;
        git(&clone, &["fetch", "-q"])?;
        let caches = Caches::default();
        let cwd = clone.to_string_lossy();
        let unknown = Head::default();
        let read = |include| read_remote_details(&caches, "git", &cwd, include, &unknown);
        let expected = |branch: &str, upstream: Option<&str>, counts: [u64; 3]| {
            details(&Details {
                is_repo: true,
                has_primary_remote: true,
                default_branch: Some("main".into()),
                is_default_branch: branch == "main",
                branch: Some(branch.into()),
                upstream_ref: upstream.map(str::to_string),
                ahead_count: counts[0],
                behind_count: counts[1],
                ahead_of_default_count: counts[2],
            })
        };
        assert_eq!(
            read(true).await,
            Some(expected("main", Some("origin/main"), [1, 1, 0]))
        );

        git(&clone, &["checkout", "-q", "-b", "feature"])?;
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "four"])?;
        // Without an upstream, ahead counts against origin/main.
        assert_eq!(read(true).await, Some(expected("feature", None, [2, 0, 2])));
        git(&clone, &["branch", "-q", "--set-upstream-to=main"])?;
        assert_eq!(
            read(true).await,
            Some(expected("feature", Some("main"), [1, 0, 2]))
        );
        assert_eq!(
            read(false).await,
            Some(expected("feature", Some("main"), [1, 0, 0]))
        );

        git(&clone, &["checkout", "-q", "--detach"])?;
        let detached = read(true).await;
        assert_eq!(
            detached.as_ref().and_then(|d| d.get("branch")),
            Some(&Value::Null)
        );
        let missing = root.join("missing");
        assert_eq!(
            read_remote_details(&caches, "git", &missing.to_string_lossy(), true, &unknown).await,
            Some(non_repository())
        );
        Ok(())
    }

    #[tokio::test]
    async fn continues_from_what_node_read_first() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let root = Path::new(&root);
        let origin = root.join("origin");
        std::fs::create_dir(&origin).map_err(|e| e.to_string())?;
        git(&origin, &["init", "-q", "-b", "main"])?;
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "one"])?;
        git(root, &["clone", "-q", "origin", "clone"])?;
        let cwd = root.join("clone").to_string_lossy().into_owned();
        let (cwd, caches) = (cwd.as_str(), &Caches::default());
        let read = |head| async move {
            let value = read_remote_details(caches, "git", cwd, true, &head).await;
            value.map(|value| (value["branch"].clone(), value["upstreamRef"].clone()))
        };
        let upstream = Some((json!("main"), json!("origin/main")));
        assert_eq!(read(Head::default()).await, upstream);
        let known = |branch: &str, remote: Option<&str>| Head {
            branch_ref: Some(branch.into()),
            upstream_remote_name: remote.map(str::to_string),
        };
        // The branch comes from Node's lookup, and an empty remote name means no upstream.
        assert_eq!(
            read(known("refs/heads/main", Some("origin"))).await,
            upstream
        );
        assert_eq!(
            read(known("HEAD", None)).await.map(|r| r.0),
            Some(Value::Null)
        );
        assert_eq!(
            read(known("refs/heads/main", Some(""))).await,
            Some((json!("main"), Value::Null))
        );
        Ok(())
    }

    /// Prints `read_remote_details` for each directory listed in the file named by
    /// `ORTRES_VCS_REMOTE_CWDS`, one `cwd<TAB>json` line each, for the Node
    /// comparison. Each read sits between `git -c marker.x=<cwd> version` runs, so
    /// a `GIT_TRACE2_EVENT` log counts its spawns; one cache serves every read.
    #[tokio::test]
    #[ignore = "comparison harness"]
    async fn print_remote_details() {
        let Ok(list) = std::env::var("ORTRES_VCS_REMOTE_CWDS") else {
            return;
        };
        let include = std::env::var("ORTRES_VCS_REMOTE_AHEAD_OF_DEFAULT").as_deref() != Ok("0");
        let git = std::env::var("ORTRES_GIT").unwrap_or_else(|_| "git".into());
        let text = std::fs::read_to_string(list).unwrap_or_default();
        let caches = Caches::default();
        let mark = |name: String| {
            let _ = std::process::Command::new(&git)
                .args(["-c", &format!("marker.x={name}"), "version"])
                .output();
        };
        for cwd in text.lines().filter(|line| !line.is_empty()) {
            mark(format!("{cwd}-start"));
            let value = read_remote_details(&caches, &git, cwd, include, &Head::default()).await;
            mark(format!("{cwd}-end"));
            let json = value.map_or_else(|| "null".to_string(), |value| value.to_string());
            println!("VCSREMOTE\t{cwd}\t{json}");
        }
    }
}
