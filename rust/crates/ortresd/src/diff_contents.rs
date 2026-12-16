//! `review.getDiffFileContents`, ported from `ReviewService.getDiffFileContents` and
//! `getReviewDiffFileContents` in apps/server/src/vcs/GitVcsDriverCore.ts. Every
//! case where Node fails, and anything this port is unsure of, hands back to Node.
//! `None` means Node answers.

use crate::git::capture;
use crate::list_refs::{has_project_vcs_config, probe, same_path};
use ortres_fs::metadata::{ServerDirs, is_server_internal_path};
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute, separator};
use serde_json::{Value, json};
use std::time::Duration;

/// `REVIEW_DIFF_FILE_MAX_OUTPUT_BYTES` in GitVcsDriverCore.ts.
const FILE_MAX_BYTES: usize = 1024 * 1024;
/// `DEFAULT_MAX_OUTPUT_BYTES` in GitVcsDriverCore.ts.
const DEFAULT_MAX_BYTES: usize = 1_000_000;
const SHORT: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(30);
const LOCKS: (&str, &str) = ("GIT_OPTIONAL_LOCKS", "0");

pub async fn answer(git: &str, payload: &Value, server: &ServerDirs) -> Option<Value> {
    let cwd = payload["cwd"].as_str()?;
    let change_type = payload["changeType"].as_str()?;
    let base_ref = payload["baseRef"].as_str();
    let head_ref = payload["headRef"].as_str();
    let old_path = payload["oldPath"].as_str()?;
    let new_path = payload["newPath"].as_str()?;
    if !is_plain_root(cwd) || has_project_vcs_config(cwd) {
        return None;
    }
    let layout = probe(git, cwd).await??;
    let (old_revision, new_revision) = match payload["sourceKind"].as_str()? {
        "commit" => {
            let (sha, parent) = resolve_commit(git, cwd, head_ref?).await?;
            if base_ref != Some(parent.as_str()) {
                return None;
            }
            (parent, Some(sha))
        }
        "working-tree" => (base_ref.unwrap_or("HEAD").to_string(), None),
        "branch-range" => match base_ref {
            None => ("HEAD".to_string(), None),
            Some(base_ref) => (merge_base(git, cwd, base_ref).await?, None),
        },
        _ => return None,
    };
    let old_contents = if change_type == "new" {
        String::new()
    } else {
        show(git, cwd, &old_revision, old_path).await?
    };
    let new_contents = if change_type == "deleted" {
        String::new()
    } else if let Some(sha) = new_revision {
        show(git, cwd, &sha, new_path).await?
    } else {
        let root = layout.toplevel;
        let new_path = new_path.to_string();
        let server = server.clone();
        tokio::task::spawn_blocking(move || working_tree_file(&root, &new_path, &server))
            .await
            .ok()??
    };
    Some(json!({ "oldContents": old_contents, "newContents": new_contents }))
}

/// Stdout of a run that exited 0; `None` for any failure, which Node reports as an error.
async fn stdout(git: &str, cwd: &str, args: &[&str], env: &[(&str, &str)]) -> Option<String> {
    let output = capture(git, args, cwd, env, LONG, DEFAULT_MAX_BYTES).await?;
    output.success.then_some(output.stdout)
}

/// Whether a run exited 0; `None` when git could not run as Node's would.
async fn succeeds(git: &str, cwd: &str, args: &[&str], env: &[(&str, &str)]) -> Option<bool> {
    let output = capture(git, args, cwd, env, SHORT, DEFAULT_MAX_BYTES).await?;
    Some(output.success)
}

/// `readReviewFileAtRevision`: a NUL byte is a binary file, which Node refuses.
async fn show(git: &str, cwd: &str, revision: &str, path: &str) -> Option<String> {
    let spec = format!("{revision}:{path}");
    let output = capture(
        git,
        &["show", "--end-of-options", &spec],
        cwd,
        &[LOCKS],
        LONG,
        FILE_MAX_BYTES,
    )
    .await?;
    (output.success && !output.stdout.contains('\0')).then_some(output.stdout)
}

/// `resolveReviewCommit`: the lowercase sha and its first parent, or the empty tree.
async fn resolve_commit(git: &str, cwd: &str, sha: &str) -> Option<(String, String)> {
    if !is_object_id(sha) {
        return None;
    }
    let no_fetch = [LOCKS, ("GIT_NO_LAZY_FETCH", "1")];
    let present = format!("{sha}^{{commit}}");
    if !succeeds(git, cwd, &["cat-file", "-e", &present], &no_fetch).await? {
        return None;
    }
    let object = stdout(git, cwd, &["cat-file", "commit", sha], &[LOCKS]).await?;
    let first_parent = object
        .split('\n')
        .nth(1)
        .and_then(|line| line.strip_prefix("parent "));
    let parent = match first_parent {
        Some(parent) => {
            let present = format!("{parent}^{{commit}}");
            if !succeeds(git, cwd, &["cat-file", "-e", &present], &no_fetch).await? {
                return None;
            }
            parent.to_string()
        }
        None => {
            let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
            let tree = stdout(git, cwd, &["hash-object", "-t", "tree", null], &[LOCKS]).await?;
            plain_object_id(&tree)?
        }
    };
    Some((sha.to_ascii_lowercase(), parent))
}

/// `resolveReviewMergeBase` with an explicit base, where every failure is an error.
async fn merge_base(git: &str, cwd: &str, base_ref: &str) -> Option<String> {
    let candidate = if base_ref.starts_with("refs/heads/") || base_ref.starts_with("refs/remotes/")
    {
        Some(base_ref.to_string())
    } else if base_ref.contains('/') && !base_ref.starts_with("refs/") {
        Some(format!("refs/remotes/{base_ref}"))
    } else {
        None
    };
    let verified = match candidate {
        Some(candidate) => {
            let args = ["show-ref", "--verify", "--quiet", candidate.as_str()];
            succeeds(git, cwd, &args, &[LOCKS])
                .await?
                .then_some(candidate)
        }
        None => None,
    };
    let comparison = match verified {
        Some(verified) => verified,
        None if !base_ref.starts_with("refs/") => {
            let branch = format!("refs/heads/{base_ref}");
            let args = ["show-ref", "--verify", "--quiet", branch.as_str()];
            if succeeds(git, cwd, &args, &[LOCKS]).await? {
                branch
            } else {
                base_ref.to_string()
            }
        }
        None => base_ref.to_string(),
    };
    let args = [
        "merge-base",
        "--end-of-options",
        comparison.as_str(),
        "HEAD",
    ];
    plain_object_id(&stdout(git, cwd, &args, &[LOCKS]).await?)
}

fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Git's printed object id; anything else is output this port does not trim like Node.
fn plain_object_id(output: &str) -> Option<String> {
    let id = output.strip_suffix('\n').unwrap_or(output);
    (is_object_id(id) && id.bytes().all(|byte| !byte.is_ascii_uppercase())).then(|| id.to_string())
}

/// `readWorkingTreeReviewFile` for plain relative paths with no symlink below the
/// repository root, small text files and no `$Id:` keyword to collapse.
fn working_tree_file(toplevel: &str, new_path: &str, server: &ServerDirs) -> Option<String> {
    if !is_plain_relative(new_path) {
        return None;
    }
    let sep = separator().to_string();
    let root = resolve_absolute(&toplevel.replace('/', &sep));
    if !is_plain_root(&root) {
        return None;
    }
    let relative = new_path.replace('/', &sep);
    let join = |base: &str| {
        if base.ends_with(separator()) {
            format!("{base}{relative}")
        } else {
            format!("{base}{sep}{relative}")
        }
    };
    let real_root = node_realpath(&root).ok()?;
    let real_target = node_realpath(&join(&root)).ok()?;
    if !same_path(&real_target, &join(&real_root))
        || is_server_internal_path(std::path::Path::new(&real_target), server)
    {
        return None;
    }
    let metadata = std::fs::metadata(&real_target).ok()?;
    if !metadata.is_file() || metadata.len() > FILE_MAX_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(&real_target).ok()?;
    if bytes.len() > FILE_MAX_BYTES || bytes.contains(&0) {
        return None;
    }
    let contents = String::from_utf8(bytes).ok()?;
    (!has_ident_keyword(&contents)).then_some(contents)
}

/// Slash-separated names that resolve the same on every platform: no `.`, `..`,
/// empty segment, absolute form, or name Windows treats specially.
fn is_plain_relative(path: &str) -> bool {
    path.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment.ends_with(['.', ' '])
            && !segment.chars().any(|c| {
                c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            })
            && !is_windows_device_name(segment)
    })
}

fn is_windows_device_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() > 3
        && !stem[3..].chars().all(|c| c.is_ascii_alphabetic()))
}

/// `GIT_IDENT_KEYWORD` (`/\$Id:[^$\n]*\$/`) matches somewhere in `text`.
fn has_ident_keyword(text: &str) -> bool {
    text.match_indices("$Id:").any(|(index, keyword)| {
        text[index + keyword.len()..]
            .chars()
            .find(|&c| c == '$' || c == '\n')
            == Some('$')
    })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_ident_keyword_like_node() {
        assert!(has_ident_keyword("a $Id$ b $Id: abc $"));
        assert!(has_ident_keyword("$Id:$"));
        assert!(!has_ident_keyword("$Id$"));
        assert!(!has_ident_keyword("$Id: abc\n$"));
        assert!(!has_ident_keyword("$Id: unterminated"));
        assert!(has_ident_keyword("$Id: x\n $Id: y $"));
    }

    #[test]
    fn takes_only_plain_relative_paths() {
        assert!(is_plain_relative("src/main.rs"));
        assert!(is_plain_relative("d\u{00e9}j\u{00e0}/caf\u{00e9}.txt"));
        assert!(is_plain_relative(".github/x"));
        assert!(is_plain_relative("COMMON/x"));
        assert!(!is_plain_relative("/abs"));
        assert!(!is_plain_relative("a//b"));
        assert!(!is_plain_relative("a/../b"));
        assert!(!is_plain_relative("./a"));
        assert!(!is_plain_relative("a/"));
        assert!(!is_plain_relative("a\\b"));
        assert!(!is_plain_relative("C:x"));
        assert!(!is_plain_relative("a."));
        assert!(!is_plain_relative("a "));
        assert!(!is_plain_relative("nul.txt"));
        assert!(!is_plain_relative("dir/com1"));
        assert!(!is_plain_relative("a\nb"));
    }

    #[test]
    fn accepts_only_printed_object_ids() {
        let sha = "a".repeat(40);
        assert_eq!(plain_object_id(&format!("{sha}\n")), Some(sha.clone()));
        assert_eq!(plain_object_id(&sha), Some(sha));
        assert_eq!(plain_object_id(&"A".repeat(40)), None);
        assert_eq!(plain_object_id(" abc\n"), None);
        assert!(is_object_id(&"F".repeat(64)));
        assert!(!is_object_id(&"g".repeat(40)));
    }

    #[test]
    fn reads_small_text_files_under_the_root() {
        let dir = tempfile::tempdir().expect("dir");
        let root = node_realpath(&dir.path().to_string_lossy()).expect("root");
        let toplevel = root.replace('\\', "/");
        let server = ServerDirs {
            state_dir: dir.path().join("state"),
            secrets_dir: dir.path().join("state").join("secrets"),
            mtls_dir: dir.path().join("state").join("mtls"),
        };
        std::fs::create_dir_all(dir.path().join("src")).expect("src");
        std::fs::write(dir.path().join("src").join("a.txt"), "\u{feff}hi\r\n").expect("a");
        std::fs::write(dir.path().join("bin"), b"a\0b").expect("bin");
        std::fs::write(dir.path().join("latin1"), b"caf\xe9").expect("latin1");
        std::fs::write(dir.path().join("ident"), "$Id: x $").expect("ident");
        std::fs::write(dir.path().join("big"), vec![b'a'; FILE_MAX_BYTES + 1]).expect("big");
        std::fs::write(dir.path().join("max"), vec![b'a'; FILE_MAX_BYTES]).expect("max");
        assert_eq!(
            working_tree_file(&toplevel, "src/a.txt", &server).as_deref(),
            Some("\u{feff}hi\r\n")
        );
        assert_eq!(
            working_tree_file(&toplevel, "max", &server).map(|text| text.len()),
            Some(FILE_MAX_BYTES)
        );
        for path in [
            "bin",
            "latin1",
            "ident",
            "big",
            "src",
            "missing",
            "src/../bin",
        ] {
            assert_eq!(working_tree_file(&toplevel, path, &server), None, "{path}");
        }
    }
}
