//! `review.getDiffPreview`, ported from `ReviewService.getDiffPreview` and
//! `getReviewDiffPreview` in apps/server/src/vcs/GitVcsDriverCore.ts. The caller
//! has already checked the workspace. `None` hands the request to Node: every
//! case where Node fails, so that its own error reaches the client.

use super::caches::Caches;
use super::local::{self, Runner, Stop};
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::list_refs::{branch_name_from_head_ref, common_dir, has_project_vcs_config, probe, sep};
use indexmap::IndexMap;
use ortres_fs::read_file::{is_plain_root, resolve_absolute};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// `REVIEW_DIFF_PATCH_MAX_OUTPUT_BYTES` and `REVIEW_DIFF_FILE_MAX_OUTPUT_BYTES`.
const PATCH_MAX_BYTES: usize = 120_000;
const FILE_PATCH_MAX_BYTES: usize = 1024 * 1024;
/// `REVIEW_METADATA_MAX_OUTPUT_BYTES`.
const METADATA_MAX_BYTES: usize = 16 * 1024 * 1024;
/// `REVIEW_UNTRACKED_MAX_FILES` and `REVIEW_UNTRACKED_MAX_BYTES`.
const UNTRACKED_MAX_FILES: usize = 5_000;
const UNTRACKED_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// `REVIEW_TRACKED_PREVIEW_CAPACITY` and `REVIEW_TRACKED_PREVIEW_TTL_MS`.
const TRACKED_CAPACITY: usize = 16;
const TRACKED_TTL: Duration = Duration::from_secs(30);
const COMMIT_MESSAGE_MAX_BYTES: usize = 8_192;
const SUBJECT_LIMIT: usize = 300;
/// The `timeoutMs` of `readCurrentBranch` and `branchExists`.
const SHORT: Duration = Duration::from_secs(5);

/// `REVIEW_DIFF_ARGS`.
const DIFF_ARGS: [&str; 10] = [
    "-c",
    "diff.suppressBlankEmpty=false",
    "diff",
    "--find-renames",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--submodule=short",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];
const TEMP_INDEX_CONFIG: [&str; 4] = [
    "-c",
    "core.splitIndex=false",
    "-c",
    "splitIndex.sharedIndexExpire=never",
];
const CHANGE_TYPES: [&str; 5] = ["change", "rename-pure", "rename-changed", "new", "deleted"];

/// `ReviewDiffPreviewInput`; anything its schema would reject or rewrite goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    let optional = |key: &str, check: &dyn Fn(&Value) -> bool| payload.get(key).is_none_or(check);
    let trimmed = |value: &Value| {
        value
            .as_str()
            .is_some_and(|text| !text.is_empty() && crate::methods::is_untrimmed(text))
    };
    let filled = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    let one_of = |value: &Value, allowed: &[&str]| {
        value.as_str().is_some_and(|value| allowed.contains(&value))
    };
    payload.get("cwd").is_some_and(trimmed)
        && optional("baseRef", &|value| {
            value.as_str().is_some_and(|base_ref| {
                !base_ref.is_empty() && crate::list_refs::trim_ascii(base_ref) == base_ref
            })
        })
        && optional("mergeBase", &|value| {
            value.as_str().is_some_and(|text| {
                text == "HEAD"
                    || (is_object_id(text) && !text.bytes().any(|b| b.is_ascii_uppercase()))
            })
        })
        && optional("commitSha", &trimmed)
        && optional("completionToken", &Value::is_string)
        && ["ignoreWhitespace", "trackedOnly", "metadataOnly"]
            .iter()
            .all(|key| optional(key, &Value::is_boolean))
        && optional("sourceKind", &|value| {
            one_of(value, &["working-tree", "branch-range"])
        })
        && optional("file", &|file| {
            file.get("path").is_some_and(filled)
                && file
                    .get("previousPath")
                    .is_some_and(|path| path.is_null() || filled(path))
                && file
                    .get("sourceKind")
                    .is_some_and(|kind| one_of(kind, &["working-tree", "branch-range", "commit"]))
                && file
                    .get("changeType")
                    .is_none_or(|kind| one_of(kind, &CHANGE_TYPES))
        })
}

struct FileInput<'a> {
    path: &'a str,
    previous_path: Option<&'a str>,
    source_kind: &'a str,
    change_type: Option<&'a str>,
}

struct Input<'a> {
    cwd: &'a str,
    base_ref: Option<&'a str>,
    merge_base: Option<&'a str>,
    commit_sha: Option<&'a str>,
    ignore_whitespace: bool,
    source_kind: Option<&'a str>,
    tracked_only: bool,
    completion_token: Option<&'a str>,
    metadata_only: bool,
    file: Option<FileInput<'a>>,
}

impl<'a> Input<'a> {
    fn parse(payload: &'a Value) -> Option<Self> {
        let text = |key: &str| payload.get(key).and_then(Value::as_str);
        let flag = |key: &str| payload.get(key).and_then(Value::as_bool) == Some(true);
        let file = match payload.get("file") {
            None => None,
            Some(file) => {
                let text = |key: &str| file.get(key).and_then(Value::as_str);
                Some(FileInput {
                    path: text("path")?,
                    previous_path: text("previousPath"),
                    source_kind: text("sourceKind")?,
                    change_type: text("changeType"),
                })
            }
        };
        Some(Input {
            cwd: text("cwd")?,
            base_ref: text("baseRef"),
            merge_base: text("mergeBase"),
            commit_sha: text("commitSha"),
            ignore_whitespace: flag("ignoreWhitespace"),
            source_kind: text("sourceKind"),
            tracked_only: flag("trackedOnly"),
            completion_token: text("completionToken"),
            metadata_only: flag("metadataOnly"),
            file,
        })
    }

    /// `trackedReviewPreviewKey`.
    fn key(&self) -> Key {
        Key {
            cwd: self.cwd.to_string(),
            base_ref: self.base_ref.map(str::to_string),
            source_kind: self.source_kind.map(str::to_string),
            ignore_whitespace: self.ignore_whitespace,
            metadata_only: self.metadata_only,
        }
    }
}

#[derive(PartialEq, Eq)]
struct Key {
    cwd: String,
    base_ref: Option<String>,
    source_kind: Option<String>,
    ignore_whitespace: bool,
    metadata_only: bool,
}

/// `ReviewDiffFileStat`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStat {
    path: String,
    previous_path: Option<String>,
    change_type: Option<&'static str>,
    additions: u64,
    deletions: u64,
}

impl FileStat {
    /// Keys in the order Node writes them, which the diff hash covers.
    fn to_json(&self) -> Value {
        let mut file = Map::new();
        file.insert("path".into(), json!(self.path));
        file.insert("previousPath".into(), json!(self.previous_path));
        if let Some(change_type) = self.change_type {
            file.insert("changeType".into(), json!(change_type));
        }
        file.insert("additions".into(), json!(self.additions));
        file.insert("deletions".into(), json!(self.deletions));
        Value::Object(file)
    }
}

/// `ReviewTrackedDiff`; `files` is absent when untracked files had to be left out.
#[derive(Clone, Default)]
struct Diff {
    patch: String,
    truncated: bool,
    files: Option<Vec<FileStat>>,
}

#[derive(Clone)]
struct Review {
    base_ref: Option<String>,
    merge_base: Option<String>,
}

#[derive(Clone)]
struct Repository {
    root: String,
    current_branch: Option<String>,
}

struct Tracked {
    key: Key,
    expires_at: Instant,
    repository: Repository,
    review: Review,
    dirty: Diff,
    base: Diff,
}

/// `trackedReviewPreviews`: a trackedOnly read, kept by its completionToken so the
/// complete read that follows adds only the untracked files. Taken once.
#[derive(Default)]
pub struct TrackedPreviews {
    entries: Mutex<IndexMap<String, Tracked>>,
}

impl TrackedPreviews {
    fn take(&self, input: &Input<'_>) -> Option<Tracked> {
        if input.tracked_only {
            return None;
        }
        let entry = self
            .entries
            .lock()
            .ok()?
            .shift_remove(input.completion_token?)?;
        (entry.key == input.key() && Instant::now() <= entry.expires_at).then_some(entry)
    }

    fn keep(&self, tracked: Tracked) -> Option<String> {
        let token = uuid::Uuid::new_v4().to_string();
        let mut entries = self.entries.lock().ok()?;
        entries.insert(token.clone(), tracked);
        if entries.len() > TRACKED_CAPACITY {
            entries.shift_remove_index(0);
        }
        Some(token)
    }
}

/// The answer for a cwd the workspace check already allowed.
pub async fn answer(
    git: &str,
    caches: &Caches,
    previews: &TrackedPreviews,
    payload: &Value,
) -> Option<Value> {
    let input = Input::parse(payload)?;
    if !is_plain_root(input.cwd) || has_project_vcs_config(input.cwd) {
        return None;
    }
    let file = input.file.as_ref();
    let file_kind = file.map(|file| file.source_kind);
    if let (Some(kind), Some(file_kind)) = (input.source_kind, file_kind)
        && kind != file_kind
    {
        return None;
    }
    let Some(layout) = probe(git, input.cwd).await? else {
        return Some(preview(&input, Vec::new()));
    };
    let source_kind = file_kind.or(input.source_kind);
    let preview_merge_base = input
        .merge_base
        .filter(|_| file_kind == Some("branch-range"));
    let is_commit = input.commit_sha.is_some() || file_kind == Some("commit");
    let needs_current_branch =
        !is_commit && source_kind != Some("working-tree") && preview_merge_base.is_none();
    let reuses_tracked = file.is_none() && input.commit_sha.is_none();
    let tracked = if reuses_tracked {
        previews.take(&input)
    } else {
        None
    };
    let repository = match &tracked {
        Some(tracked) => tracked.repository.clone(),
        None => Repository {
            root: resolve_absolute(&layout.toplevel.replace('/', &sep())),
            current_branch: if needs_current_branch {
                current_branch(git, input.cwd).await?
            } else {
                None
            },
        },
    };
    let path_args = file.map_or_else(Vec::new, |file| {
        std::iter::once(file.path)
            .chain(file.previous_path)
            .map(|path| format!(":(top,literal){path}"))
            .collect()
    });
    let mut diff_args = strings(&DIFF_ARGS);
    if input.ignore_whitespace {
        diff_args.push("--ignore-all-space".to_string());
    }
    let reader = Reader {
        git,
        root: &repository.root,
        diff_args,
        path_args,
        patch_limit: if file.is_some() {
            FILE_PATCH_MAX_BYTES
        } else {
            PATCH_MAX_BYTES
        },
    };
    if is_commit {
        return reader.commit_preview(&input).await;
    }

    let dirty_ref = (source_kind != Some("branch-range")).then_some("HEAD");
    let review = match (&tracked, source_kind, preview_merge_base) {
        (Some(tracked), _, _) => tracked.review.clone(),
        (None, Some("working-tree"), _) => Review {
            base_ref: input.base_ref.map(str::to_string),
            merge_base: None,
        },
        (None, _, Some(merge_base)) => Review {
            base_ref: input.base_ref.map(str::to_string),
            merge_base: Some(merge_base.to_string()),
        },
        (None, _, None) => {
            let git_common_dir = common_dir(input.cwd, &layout.common_dir_output);
            reader
                .merge_base(
                    caches,
                    &git_common_dir,
                    repository.current_branch.as_deref(),
                    input.base_ref,
                )
                .await?
        }
    };

    let (dirty, base) = reader
        .working_tree_diffs(&input, dirty_ref, &review, tracked.as_ref())
        .await?;
    let completion_token =
        if input.tracked_only && reuses_tracked && dirty.files.is_some() && base.files.is_some() {
            Some(previews.keep(Tracked {
                key: input.key(),
                expires_at: Instant::now() + TRACKED_TTL,
                repository: repository.clone(),
                review: review.clone(),
                dirty: dirty.clone(),
                base: base.clone(),
            })?)
        } else {
            None
        };

    let metadata_only = input.metadata_only && file.is_none();
    let mut sources = Vec::new();
    if input.source_kind != Some("branch-range") {
        let mut source = Map::new();
        source.insert("id".into(), json!("working-tree"));
        source.insert("kind".into(), json!("working-tree"));
        source.insert("title".into(), json!("Uncommitted"));
        source.insert("baseRef".into(), json!("HEAD"));
        source.insert("headRef".into(), Value::Null);
        add_diff(&mut source, dirty, metadata_only)?;
        sources.push(Value::Object(source));
    }
    if input.source_kind != Some("working-tree") {
        let title = match &review.base_ref {
            Some(base_ref) => format!("Changes vs {base_ref}"),
            None => "Changes".to_string(),
        };
        // The schema trims titles, a ref name's own Unicode whitespace included.
        if js_trim(&title) != title {
            return None;
        }
        let mut source = Map::new();
        source.insert("id".into(), json!("branch-range"));
        source.insert("kind".into(), json!("branch-range"));
        source.insert("title".into(), json!(title));
        source.insert("baseRef".into(), json!(review.base_ref));
        source.insert(
            "headRef".into(),
            json!(repository.current_branch.as_deref().unwrap_or("HEAD")),
        );
        if let Some(merge_base) = &review.merge_base {
            source.insert("mergeBase".into(), json!(merge_base));
        }
        add_diff(&mut source, base, metadata_only)?;
        sources.push(Value::Object(source));
    }
    let mut result = preview(&input, sources);
    if input.tracked_only {
        result["incomplete"] = json!(true);
    }
    if let Some(token) = completion_token {
        result["completionToken"] = json!(token);
    }
    Some(result)
}

fn preview(input: &Input<'_>, sources: Vec<Value>) -> Value {
    json!({
        "cwd": input.cwd,
        "generatedAt": crate::owned_tables::now_iso(),
        "sources": sources,
    })
}

fn add_diff(source: &mut Map<String, Value>, diff: Diff, metadata_only: bool) -> Option<()> {
    let files: Option<Vec<Value>> = diff
        .files
        .as_ref()
        .map(|files| files.iter().map(FileStat::to_json).collect());
    let hash = hash_diff(&diff.patch, files.as_deref().unwrap_or_default())?;
    source.insert("diff".into(), json!(diff.patch));
    source.insert("diffHash".into(), json!(hash));
    source.insert("truncated".into(), json!(diff.truncated));
    if let Some(files) = files {
        if metadata_only {
            source.insert("patchesDeferred".into(), json!(true));
        }
        source.insert("files".into(), Value::Array(files));
    }
    Some(())
}

/// `hashDiff`: SHA-256 of `JSON.stringify([diff, files])`.
fn hash_diff(diff: &str, files: &[Value]) -> Option<String> {
    let text = serde_json::to_string(&(diff, files)).ok()?;
    Some(hex::encode(Sha256::digest(text.as_bytes())))
}

async fn current_branch(git: &str, cwd: &str) -> Option<Option<String>> {
    let mut run = GitRun::new(
        "GitVcsDriver.review.currentBranch",
        cwd,
        strings(&["symbolic-ref", "--quiet", "HEAD"]),
    );
    run.timeout = Some(SHORT);
    run.allow_non_zero_exit = true;
    let output = execute_git(git, &run).await.ok()?;
    Some(if output.exit_code == Some(0) {
        branch_name_from_head_ref(&output.stdout)
    } else {
        None
    })
}

/// An index holding the untracked files as intent-to-add; its folder goes when dropped.
struct TempIndex {
    _folder: tempfile::TempDir,
    path: String,
}

enum Untracked {
    /// They could not be listed, or are too many.
    Unavailable,
    Ready {
        index: Option<TempIndex>,
        omitted: bool,
    },
}

/// Reads one request's diffs in the repository root.
struct Reader<'a> {
    git: &'a str,
    root: &'a str,
    diff_args: Vec<String>,
    path_args: Vec<String>,
    patch_limit: usize,
}

struct Stats {
    /// The ref diffed: the empty tree stands in for an unborn HEAD.
    git_ref: String,
    files: Vec<FileStat>,
}

impl Reader<'_> {
    fn run(&self, operation: &'static str, args: Vec<String>) -> GitRun<'_> {
        GitRun::new(operation, self.root, args)
    }

    async fn exec(&self, run: GitRun<'_>) -> Result<GitResult, GitFailure> {
        execute_git(self.git, &run).await
    }

    async fn succeeds(&self, mut run: GitRun<'_>) -> Option<bool> {
        run.allow_non_zero_exit = true;
        Some(self.exec(run).await.ok()?.exit_code == Some(0))
    }

    /// `[...diffArgs, ...mode, ...refs, "--", ...pathArgs]`.
    fn diff(&self, mode: &[&str], refs: &[&str]) -> Vec<String> {
        let mut args = self.diff_args.clone();
        args.extend(strings(mode));
        args.extend(strings(refs));
        args.push("--".to_string());
        args.extend(self.path_args.iter().cloned());
        args
    }

    /// `readEmptyTreeHash`.
    async fn empty_tree(&self) -> Option<String> {
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let args = strings(&["hash-object", "-t", "tree", null]);
        let output = self
            .exec(self.run("GitVcsDriver.review.emptyTree", args))
            .await
            .ok()?;
        Some(output.stdout.trim().to_string())
    }

    async fn ref_exists(&self, full: &str) -> Option<bool> {
        let args = strings(&["show-ref", "--verify", "--quiet", full]);
        self.succeeds(self.run("GitVcsDriver.resolveComparisonBaseRef", args))
            .await
    }

    /// The comparison ref `resolveReviewMergeBase` picks for an explicit base.
    async fn explicit_comparison(&self, base_ref: &str) -> Option<String> {
        let full = if base_ref.starts_with("refs/heads/") || base_ref.starts_with("refs/remotes/") {
            Some(base_ref.to_string())
        } else if base_ref.contains('/') && !base_ref.starts_with("refs/") {
            Some(format!("refs/remotes/{base_ref}"))
        } else {
            None
        };
        if let Some(full) = full
            && self.ref_exists(&full).await?
        {
            return Some(full);
        }
        let branch = format!("refs/heads/{base_ref}");
        Some(
            if !base_ref.starts_with("refs/") && self.ref_exists(&branch).await? {
                branch
            } else {
                base_ref.to_string()
            },
        )
    }

    /// `resolveReviewMergeBase`.
    async fn merge_base(
        &self,
        caches: &Caches,
        git_common_dir: &str,
        branch: Option<&str>,
        explicit: Option<&str>,
    ) -> Option<Review> {
        let head = || Review {
            base_ref: None,
            merge_base: Some("HEAD".to_string()),
        };
        let (base_ref, comparison) = match (explicit, branch) {
            (Some(explicit), _) => (
                explicit.to_string(),
                self.explicit_comparison(explicit).await?,
            ),
            (None, None) => return Some(head()),
            (None, Some(branch)) => {
                let runner = Runner {
                    git: self.git,
                    caches,
                };
                let has_remote = local::primary_remote_exists(&runner, git_common_dir)
                    .await
                    .ok()?;
                match local::cached_base(
                    &runner,
                    self.root,
                    git_common_dir,
                    branch,
                    has_remote,
                    true,
                )
                .await
                {
                    Ok(Some(base)) => (base.base_ref, base.comparison_ref),
                    Ok(None) | Err(Stop::Failed) => return Some(head()),
                    Err(Stop::Deferred) => return None,
                }
            }
        };
        let args = strings(&["merge-base", "--end-of-options", &comparison, "HEAD"]);
        let mut run = self.run("GitVcsDriver.resolveReviewMergeBase", args);
        run.allow_non_zero_exit = true;
        let output = self.exec(run).await.ok()?;
        let merge_base = output.stdout.trim();
        if output.exit_code != Some(0) || merge_base.is_empty() {
            let args = strings(&["rev-parse", "--verify", "--quiet", "HEAD"]);
            let has_head = self
                .succeeds(self.run("GitVcsDriver.resolveReviewMergeBase.head", args))
                .await?;
            return (explicit.is_none() && !has_head).then(head);
        }
        Some(Review {
            base_ref: Some(base_ref),
            merge_base: Some(merge_base.to_string()),
        })
    }

    /// `readStats`.
    async fn stats(&self, git_ref: &str, index: Option<&TempIndex>) -> Option<Stats> {
        let mode = ["--raw", "--numstat", "-z"];
        let read = |git_ref: &str| {
            let mut run = self.run(
                "GitVcsDriver.getReviewDiffPreview.stat",
                self.diff(&mode, &[git_ref]),
            );
            run.allow_non_zero_exit = true;
            run.max_output = METADATA_MAX_BYTES;
            run.env = index_env(index);
            self.exec(run)
        };
        let output = read(git_ref).await.ok()?;
        if output.exit_code == Some(0) {
            return Some(Stats {
                git_ref: git_ref.to_string(),
                files: parse_numstat(&output.stdout)?,
            });
        }
        if git_ref != "HEAD" || !local::is_unborn_head_stderr(&output.stderr) {
            return None;
        }
        let empty_tree = self.empty_tree().await?;
        let output = read(&empty_tree).await.ok()?;
        (output.exit_code == Some(0)).then_some(())?;
        Some(Stats {
            files: parse_numstat(&output.stdout)?,
            git_ref: empty_tree,
        })
    }

    async fn patch(&self, refs: &[&str], index: Option<&TempIndex>) -> Option<(String, bool)> {
        let mut run = self.run(
            "GitVcsDriver.getReviewDiffPreview.patch",
            self.diff(&["--patch"], refs),
        );
        run.max_output = self.patch_limit;
        run.append_truncation_marker = true;
        run.env = index_env(index);
        let output = self.exec(run).await.ok()?;
        Some((output.stdout, output.stdout_truncated))
    }

    /// `readTrackedDiff`. `known` is a read of the same ref against the real index.
    async fn tracked_diff(
        &self,
        git_ref: Option<&str>,
        index: Option<&TempIndex>,
        metadata_only: bool,
        known: Option<&Stats>,
    ) -> Option<Diff> {
        let Some(git_ref) = git_ref else {
            return Some(Diff {
                files: Some(Vec::new()),
                ..Diff::default()
            });
        };
        let read;
        let stats = match known {
            Some(known) if index.is_none() => known,
            _ => {
                read = self.stats(git_ref, index).await?;
                &read
            }
        };
        let (patch, truncated) = if metadata_only || stats.files.is_empty() {
            (String::new(), false)
        } else {
            self.patch(&[&stats.git_ref], index).await?
        };
        Some(Diff {
            patch,
            truncated,
            files: Some(stats.files.clone()),
        })
    }

    /// The uncommitted and the branch diff, untracked files included unless `trackedOnly`.
    async fn working_tree_diffs(
        &self,
        input: &Input<'_>,
        dirty_ref: Option<&str>,
        review: &Review,
        tracked: Option<&Tracked>,
    ) -> Option<(Diff, Diff)> {
        let merge_base = review.merge_base.as_deref();
        // A file the preview did not list as new is stat-ed against the real index first.
        // `git diff` lists an indexed path as anything but deleted, and `ls-files --others`
        // never lists one.
        let hinted = input
            .file
            .as_ref()
            .filter(|file| !input.tracked_only && file.change_type.is_some_and(|t| t != "new"));
        let indexed_ref = hinted.and_then(|_| dirty_ref.or(merge_base));
        let indexed_stats = match indexed_ref {
            Some(indexed_ref) => Some(self.stats(indexed_ref, None).await?),
            None => None,
        };
        let indexed = hinted
            .zip(indexed_stats.as_ref())
            .is_some_and(|(file, stats)| {
                stats.files.iter().any(|stat| {
                    stat.path == file.path && stat.change_type.is_some_and(|t| t != "deleted")
                })
            });
        let untracked = if input.tracked_only || indexed {
            Untracked::Ready {
                index: None,
                omitted: false,
            }
        } else {
            self.untracked_index(input.file.as_ref().map(|file| file.path))
                .await?
        };
        // Untracked files left out make the file list partial, so the bounded patch is sent instead.
        let (index, complete) = match &untracked {
            Untracked::Unavailable => (None, false),
            Untracked::Ready { index, omitted } => (index.as_ref(), !omitted),
        };
        // With no untracked files to add, the tracked read already is the complete diff.
        if let Some(tracked) = tracked.filter(|_| complete && index.is_none()) {
            return Some((tracked.dirty.clone(), tracked.base.clone()));
        }
        let metadata_only = input.metadata_only && input.file.is_none() && complete;
        let known =
            |git_ref: Option<&str>| indexed_stats.as_ref().filter(|_| git_ref == indexed_ref);
        let (mut dirty, mut base) = if merge_base == dirty_ref {
            let diff = self
                .tracked_diff(dirty_ref, index, metadata_only, known(dirty_ref))
                .await?;
            (diff.clone(), diff)
        } else {
            let (dirty, base) = tokio::join!(
                self.tracked_diff(dirty_ref, index, metadata_only, known(dirty_ref)),
                self.tracked_diff(merge_base, index, metadata_only, known(merge_base)),
            );
            (dirty?, base?)
        };
        if !complete {
            for (git_ref, diff) in [(dirty_ref, &mut dirty), (merge_base, &mut base)] {
                if git_ref.is_some() {
                    diff.files = None;
                    diff.truncated = true;
                }
            }
        }
        Some((dirty, base))
    }

    async fn list_untracked(&self, with_tree: bool) -> Result<GitResult, GitFailure> {
        let mut args = strings(&["ls-files", "--others", "--exclude-standard"]);
        if with_tree {
            args.push("--with-tree=HEAD".to_string());
        }
        args.extend(strings(&["-z", "--"]));
        args.extend(self.path_args.iter().cloned());
        let mut run = self.run("GitVcsDriver.review.listUntracked", args);
        run.max_output = METADATA_MAX_BYTES;
        run.allow_non_zero_exit = with_tree;
        self.exec(run).await
    }

    /// `prepareUntrackedReviewIndex` with `prepareReviewIndex`, partial results allowed.
    async fn untracked_index(&self, only_path: Option<&str>) -> Option<Untracked> {
        // Only the untracked path itself in the pathspec: a rename's tracked previous path
        // needs its real index entry.
        let isolated = only_path.is_some() && self.path_args.len() == 1;
        // An isolated index skips the staged-deletion read, so --with-tree drops them here. It
        // fails only without a HEAD, where nothing can be a staged deletion.
        let mut listed = self.list_untracked(isolated).await;
        if isolated && matches!(&listed, Ok(listed) if listed.exit_code != Some(0)) {
            listed = self.list_untracked(false).await;
        }
        let listed = match listed {
            Ok(listed) => listed,
            Err(GitFailure::Error(_)) => return Some(Untracked::Unavailable),
            Err(GitFailure::Deferred) => return None,
        };
        // ls-files lists a nested repository with a trailing slash; its diff path has none.
        let paths: Vec<&str> = listed
            .stdout
            .split('\0')
            .filter(|path| !path.is_empty())
            .filter(|path| {
                only_path.is_none_or(|only| *path == only || path.strip_suffix('/') == Some(only))
            })
            .collect();
        if paths.is_empty() {
            return Some(Untracked::Ready {
                index: None,
                omitted: false,
            });
        }
        if paths.len() > UNTRACKED_MAX_FILES {
            return Some(Untracked::Unavailable);
        }

        let (staged_deletions, index_path) = if isolated {
            (String::new(), None)
        } else {
            let (deletions, index_path) = tokio::join!(self.staged_deletions(), self.index_path());
            (deletions?, Some(index_path?))
        };
        let staged_deletions: HashSet<&str> = staged_deletions.split('\0').collect();
        // Staged deletions never enter the index, so their worktree copies must not spend the
        // budget. A nested repository with no commits cannot be indexed: Git before 2.53 fails
        // the add, and later versions accept it and then fail every diff.
        let mut candidates = Vec::new();
        for path in paths {
            if staged_deletions.contains(path) {
                continue;
            }
            if path.ends_with('/') && self.is_unborn_repository(path).await? {
                continue;
            }
            candidates.push(path.to_string());
        }
        let candidate_count = candidates.len();
        let root = self.root.to_string();
        let to_add = tokio::task::spawn_blocking(move || within_budget(&root, candidates))
            .await
            .ok()?;
        let omitted = to_add.len() < candidate_count;
        if to_add.is_empty() {
            return Some(Untracked::Ready {
                index: None,
                omitted,
            });
        }
        let Some(index) = self.temp_index(index_path, &to_add).await else {
            return Some(Untracked::Unavailable);
        };
        Some(Untracked::Ready {
            index: Some(index),
            omitted,
        })
    }

    async fn staged_deletions(&self) -> Option<String> {
        let args = strings(&[
            "diff",
            "--cached",
            "--no-renames",
            "--name-only",
            "--diff-filter=D",
            "-z",
            "HEAD",
            "--",
        ]);
        let mut run = self.run(
            "GitVcsDriver.readUnifiedWorkingTreeReviewDiff.stagedDeletions",
            args,
        );
        run.allow_non_zero_exit = true;
        run.max_output = METADATA_MAX_BYTES;
        Some(self.exec(run).await.ok()?.stdout)
    }

    async fn index_path(&self) -> Option<String> {
        let args = strings(&["rev-parse", "--git-path", "index"]);
        let output = self
            .exec(self.run(
                "GitVcsDriver.readUnifiedWorkingTreeReviewDiff.indexPath",
                args,
            ))
            .await
            .ok()?;
        let path = output.stdout.strip_suffix('\n').unwrap_or(&output.stdout);
        Some(if local::is_absolute(path) {
            local::native(path)
        } else {
            in_root(self.root, path)
        })
    }

    async fn is_unborn_repository(&self, path: &str) -> Option<bool> {
        let folder = in_root(self.root, path);
        let mut run = GitRun::new(
            "GitVcsDriver.readUnifiedWorkingTreeReviewDiff.nestedRepositoryHead",
            &folder,
            strings(&["rev-parse", "--verify", "--quiet", "HEAD"]),
        );
        run.allow_non_zero_exit = true;
        Some(self.exec(run).await.ok()?.exit_code == Some(1))
    }

    /// `real_index` is `None` for an isolated index: the pathspec excludes every other entry,
    /// so an index holding only the added paths diffs the same as a copy of the real one.
    async fn temp_index(&self, real_index: Option<String>, to_add: &[String]) -> Option<TempIndex> {
        let copied = real_index.is_some();
        let (index, exists) = tokio::task::spawn_blocking(move || {
            let folder = tempfile::Builder::new()
                .prefix(&format!("ortres-review-index-{}-", std::process::id()))
                .tempdir()
                .ok()?;
            let path = folder.path().join("index").to_str()?.to_string();
            let exists = match &real_index {
                Some(real_index) => copy_index(Path::new(real_index), Path::new(&path))?,
                None => false,
            };
            let index = TempIndex {
                _folder: folder,
                path,
            };
            Some((index, exists))
        })
        .await
        .ok()??;
        if copied {
            if !exists {
                let args = strings(&["read-tree", "--empty"]);
                let mut run = self.run("GitVcsDriver.review.emptyIndex", args);
                run.env = index_env(Some(&index));
                self.exec(run).await.ok()?;
            }
            let mut args = strings(&TEMP_INDEX_CONFIG);
            args.extend(strings(&["update-index", "--no-split-index"]));
            let mut run = self.run(
                "GitVcsDriver.readUnifiedWorkingTreeReviewDiff.expandSplitIndex",
                args,
            );
            run.env = index_env(Some(&index));
            self.exec(run).await.ok()?;
        }
        if !self.add_to_index(&index, to_add).await {
            let root = self.root.to_string();
            let paths = to_add.to_vec();
            let existing: Vec<String> = tokio::task::spawn_blocking(move || {
                let root = Path::new(&root);
                paths
                    .into_iter()
                    .filter(|path| root.join(path).symlink_metadata().is_ok())
                    .collect()
            })
            .await
            .ok()?;
            if existing.is_empty() {
                return Some(index);
            }
            if existing.len() == to_add.len() || !self.add_to_index(&index, &existing).await {
                return None;
            }
        }
        Some(index)
    }

    async fn add_to_index(&self, index: &TempIndex, to_add: &[String]) -> bool {
        let mut args = strings(&TEMP_INDEX_CONFIG);
        args.extend(strings(&[
            // Avoid redundant tracked-entry pathspec matching in this disposable index.
            "-c",
            "core.preloadIndex=false",
            // Sparse checkout refuses to add untracked files outside the cone.
            "-c",
            "core.sparseCheckout=false",
            "--literal-pathspecs",
            "add",
            "--intent-to-add",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ]));
        let mut run = self.run(
            "GitVcsDriver.readUnifiedWorkingTreeReviewDiff.addUntracked",
            args,
        );
        run.env = index_env(Some(index));
        run.stdin = Some(format!("{}\0", to_add.join("\0")));
        self.exec(run).await.is_ok()
    }

    /// `resolveReviewCommit`: the lowercase sha and its first parent, or the empty tree.
    async fn commit(&self, sha: &str) -> Option<(String, String)> {
        if !is_object_id(sha) || !self.has_commit(sha).await? {
            return None;
        }
        // The raw object keeps the parents a shallow clone grafts away, so a boundary is not a root.
        let args = strings(&["cat-file", "commit", sha]);
        let object = self
            .exec(self.run("GitVcsDriver.reviewCommit.parents", args))
            .await
            .ok()?
            .stdout;
        let first_parent = object
            .split('\n')
            .nth(1)
            .and_then(|line| line.strip_prefix("parent "));
        let parent = match first_parent {
            Some(parent) => {
                if !self.has_commit(parent).await? {
                    return None;
                }
                parent.to_string()
            }
            None => self.empty_tree().await?,
        };
        Some((sha.to_ascii_lowercase(), parent))
    }

    async fn has_commit(&self, sha: &str) -> Option<bool> {
        let object = format!("{sha}^{{commit}}");
        let mut run = self.run(
            "GitVcsDriver.reviewCommit.present",
            strings(&["cat-file", "-e", &object]),
        );
        run.env = vec![("GIT_NO_LAZY_FETCH".to_string(), "1".to_string())];
        self.succeeds(run).await
    }

    async fn commit_preview(&self, input: &Input<'_>) -> Option<Value> {
        let file = input.file.as_ref();
        if file.is_some_and(|file| file.source_kind != "commit") {
            return None;
        }
        let (sha, parent) = self.commit(input.commit_sha?).await?;
        let mut run = self.run(
            "GitVcsDriver.readReviewCommitMessage",
            strings(&[
                "show",
                "-s",
                "--no-notes",
                "--no-show-signature",
                "--format=%B",
                &sha,
            ]),
        );
        run.max_output = COMMIT_MESSAGE_MAX_BYTES;
        run.append_truncation_marker = true;
        let message = self.exec(run).await.ok()?.stdout;
        let subject = js_trim(utf16_prefix(
            message.split('\n').next().unwrap_or_default(),
            SUBJECT_LIMIT,
        )?);

        let refs = [parent.as_str(), sha.as_str()];
        let mut run = self.run(
            "GitVcsDriver.getReviewDiffPreview.commitStat",
            self.diff(&["--raw", "--numstat", "-z"], &refs),
        );
        run.max_output = METADATA_MAX_BYTES;
        let files = parse_numstat(&self.exec(run).await.ok()?.stdout)?;
        let metadata_only = input.metadata_only && file.is_none();
        let (patch, truncated) = if metadata_only {
            (String::new(), false)
        } else {
            self.patch(&refs, None).await?
        };

        let mut source = Map::new();
        source.insert("id".into(), json!(sha));
        source.insert("kind".into(), json!("commit"));
        source.insert(
            "title".into(),
            json!(format!("Commit {}", sha.get(..7).unwrap_or(&sha))),
        );
        if !subject.is_empty() {
            source.insert("commitSubject".into(), json!(subject));
        }
        source.insert("baseRef".into(), json!(parent));
        source.insert("headRef".into(), json!(sha));
        let diff = Diff {
            patch,
            truncated,
            files: Some(files),
        };
        add_diff(&mut source, diff, metadata_only)?;
        Some(preview(input, vec![Value::Object(source)]))
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn index_env(index: Option<&TempIndex>) -> Vec<(String, String)> {
    index
        .map(|index| ("GIT_INDEX_FILE".to_string(), index.path.clone()))
        .into_iter()
        .collect()
}

/// `path.resolve(root, relative)`.
fn in_root(root: &str, relative: &str) -> String {
    local::native(&format!("{root}{}{relative}", sep()))
}

/// The files that fit the byte budget, smallest first, so which fit does not depend on
/// how their names sort.
fn within_budget(root: &str, candidates: Vec<String>) -> Vec<String> {
    let mut sized: Vec<(u64, String)> = candidates
        .into_iter()
        .map(|path| {
            let size = std::fs::symlink_metadata(in_root(root, &path))
                .ok()
                .filter(std::fs::Metadata::is_file)
                .map_or(0, |metadata| metadata.len());
            (size, path)
        })
        .collect();
    sized.sort_by_key(|(size, _)| *size);
    let mut bytes = 0u64;
    sized
        .into_iter()
        .take_while(|(size, _)| {
            bytes = bytes.saturating_add(*size);
            bytes <= UNTRACKED_MAX_BYTES
        })
        .map(|(_, path)| path)
        .collect()
}

/// Copies the index and floors its mtime to seconds, as Node does, so files of the
/// preceding second do not turn racy. `Some(false)` when there is no index.
fn copy_index(from: &Path, to: &Path) -> Option<bool> {
    let Ok(metadata) = std::fs::metadata(from) else {
        return Some(false);
    };
    std::fs::copy(from, to).ok()?;
    let seconds = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let time = UNIX_EPOCH + Duration::from_secs(seconds);
    std::fs::OpenOptions::new()
        .write(true)
        .open(to)
        .ok()?
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(time)
                .set_modified(time),
        )
        .ok()?;
    Some(true)
}

/// `rawChangeType`.
fn raw_change_type(status: &str) -> &'static str {
    match status.as_bytes().first() {
        Some(b'A') => "new",
        Some(b'D') => "deleted",
        Some(b'R') if status == "R100" => "rename-pure",
        Some(b'R') => "rename-changed",
        _ => "change",
    }
}

/// `parseReviewNumstat`: `--numstat -z` after the `--raw` records that carry each
/// file's change type. `None` for output git never writes.
fn parse_numstat(stdout: &str) -> Option<Vec<FileStat>> {
    let mut fields = stdout.split('\0');
    let mut change_types: HashMap<&str, &'static str> = HashMap::new();
    let mut files = Vec::new();
    while let Some(field) = fields.next() {
        if field.starts_with(':') {
            let status = field.rsplit(' ').next().unwrap_or_default();
            if status.starts_with(['R', 'C']) {
                fields.next()?;
            }
            change_types.insert(fields.next()?, raw_change_type(status));
            continue;
        }
        let mut parts = field.splitn(3, '\t');
        let (Some(additions), Some(deletions), Some(path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let is_count = |text: &str| {
            text == "-" || (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        };
        if !is_count(additions) || !is_count(deletions) {
            continue;
        }
        let count = |text: &str| {
            if text == "-" {
                Some(0)
            } else {
                text.parse().ok()
            }
        };
        let (previous_path, path) = if path.is_empty() {
            (Some(fields.next()?), fields.next()?)
        } else {
            (None, path)
        };
        files.push(FileStat {
            path: path.to_string(),
            previous_path: previous_path.map(str::to_string),
            change_type: change_types.get(path).copied(),
            additions: count(additions)?,
            deletions: count(deletions)?,
        });
    }
    Some(files)
}

/// `/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i`.
fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `text.slice(0, limit)` in UTF-16 units; `None` when the cut splits a surrogate pair.
fn utf16_prefix(text: &str, limit: usize) -> Option<&str> {
    let mut units = 0;
    for (offset, c) in text.char_indices() {
        if units == limit {
            return text.get(..offset);
        }
        units += c.len_utf16();
        if units > limit {
            return None;
        }
    }
    Some(text)
}

/// JavaScript's `trim`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

#[cfg(test)]
#[path = "review_diff_preview_tests.rs"]
mod tests;
