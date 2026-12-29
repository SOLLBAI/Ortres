//! `isolatedFetch` of `GitVcsDriverCore.ts`: a fetch that leaves nothing half done in the
//! repository, whenever it ends.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::git_command_error::message_of;
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::list_refs::parent_if_dot_git;
use crate::project::project_service::blocking;

const TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Named like Git's own quarantine, so that `git gc` removes one a crash left.
const PREFIX: &str = "tmp_objdir-t3code-";
/// `STATUS_UPSTREAM_REFRESH_ENV`: nothing may ask the user.
const NEVER_ASK: [(&str, &str); 5] = [
    ("GCM_INTERACTIVE", "never"),
    ("GIT_ASKPASS", ""),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("SSH_ASKPASS", ""),
    ("SSH_ASKPASS_REQUIRE", "never"),
];

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// An entry as Git prints it when it needs quoting, so that a path with the separator stays one.
fn quoted(entry: &str) -> String {
    if entry.starts_with('"') {
        return entry.to_owned();
    }
    let escaped = entry.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// `GIT_ALTERNATE_OBJECT_DIRECTORIES` for the objects of the repository and what `count-objects -v`
/// says it borrows. Flat, as one level more can pass Git's limit.
fn alternates(repository_objects: &str, count_objects: &str) -> String {
    let borrowed = (count_objects.split('\n')).filter_map(|line| line.strip_prefix("alternate: "));
    let entries: Vec<String> = std::iter::once(repository_objects)
        .chain(borrowed)
        .map(quoted)
        .collect();
    entries.join(if cfg!(windows) { ";" } else { ":" })
}

fn is_object_directory(name: &str) -> bool {
    let is_hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    name == "pack" || (name.len() == 2 && name.chars().all(is_hex))
}

fn names(directory: &Path) -> io::Result<Vec<String>> {
    fs::read_dir(directory)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// Moves finished packs and loose objects into the repository. The index of a pack goes last: Git
/// reads a pack as soon as it sees the index.
fn adopt(private: &Path, repository: &Path) -> io::Result<()> {
    for directory in names(private)? {
        if !is_object_directory(&directory) {
            continue;
        }
        let from = private.join(&directory);
        let mut objects = names(&from)?;
        objects.retain(|name| !name.starts_with("tmp_"));
        objects.sort_by_key(|name| name.ends_with(".idx"));
        if objects.is_empty() {
            continue;
        }
        let to = repository.join(&directory);
        fs::create_dir_all(&to)?;
        for name in objects {
            let target = to.join(&name);
            if !target.exists() {
                fs::rename(from.join(&name), target)?;
            }
        }
    }
    Ok(())
}

struct Fetching<'a> {
    git: &'a str,
    cwd: String,
    common_dir: &'a str,
}

impl Fetching<'_> {
    async fn run(
        &self,
        operation: &str,
        args: &[&str],
        env: Vec<(String, String)>,
    ) -> Result<GitResult, String> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut run = GitRun::new(operation, &self.cwd, args);
        if !env.is_empty() {
            run.env = env;
            run.timeout = Some(TIMEOUT);
            run.fallback_error_detail =
                Some("Background Git fetch exited with a non-zero status.");
        }
        (execute_git(self.git, &run).await).map_err(|failure| match failure {
            GitFailure::Error(error) => message_of(&error),
            GitFailure::HandBack => format!("Git could not be started for {operation}"),
        })
    }

    async fn into_private(&self, private: &Path, remote: &str) -> Result<(), String> {
        let objects = Path::new(self.common_dir).join("objects");
        let counted = self
            .run(
                "GitVcsDriver.fetchRemoteForStatus.alternates",
                &["--git-dir", self.common_dir, "count-objects", "-v"],
                Vec::new(),
            )
            .await?;
        let borrowed = alternates(&text(&objects), &counted.stdout);
        let env = |writable: &Path| -> Vec<(String, String)> {
            let own = [
                ("GIT_OBJECT_DIRECTORY", text(writable)),
                ("GIT_ALTERNATE_OBJECT_DIRECTORIES", borrowed.clone()),
            ];
            let never_ask = NEVER_ASK.map(|(name, value)| (name, value.to_owned()));
            let all = never_ask.into_iter().chain(own);
            all.map(|(name, value)| (name.to_owned(), value)).collect()
        };
        // A dry run downloads without moving refs, which must not point at objects that are missing.
        let downloaded = self
            .run(
                "GitVcsDriver.fetchRemoteForStatus.download",
                &[
                    "--git-dir",
                    self.common_dir,
                    "fetch",
                    "--dry-run",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--",
                    remote,
                ],
                env(private),
            )
            .await?;
        let (from, to) = (private.to_owned(), objects);
        blocking(move || adopt(&from, &to))
            .await
            .map_err(unusable)?;
        // A dry run names each ref it would move, and is silent when there is none.
        if downloaded.stderr.trim().is_empty() {
            return Ok(());
        }
        // Where `pack` is a file, every transfer fails. So this only moves refs, and moves nothing
        // if the remote went on since the dry run.
        let sealed = private.join("sealed");
        let made = sealed.clone();
        blocking(move || {
            fs::create_dir(&made)?;
            fs::write(made.join("pack"), "")
        })
        .await
        .map_err(unusable)?;
        self.run(
            "GitVcsDriver.fetchRemoteForStatus",
            &[
                "-c",
                "fetch.unpackLimit=1",
                "--git-dir",
                self.common_dir,
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                remote,
            ],
            env(&sealed),
        )
        .await?;
        Ok(())
    }
}

fn unusable(error: io::Error) -> String {
    format!("Background Git fetch could not use its object directory: {error}")
}

pub async fn isolated_fetch(git: &str, common_dir: &str, remote: &str) -> Result<(), String> {
    let objects = Path::new(common_dir).join("objects");
    let made = blocking(move || tempfile::Builder::new().prefix(PREFIX).tempdir_in(objects));
    let private = made.await.map_err(unusable)?;
    let fetching = Fetching {
        git,
        cwd: parent_if_dot_git(common_dir),
        common_dir,
    };
    let fetched = fetching.into_private(private.path(), remote).await;
    if let Err(error) = blocking(move || private.close()).await {
        tracing::warn!(%error, "the object directory of a background Git fetch stays");
    }
    fetched
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn lists_every_object_directory_quoted() {
        let counted = "count: 0\nalternate: /a/b\nalternate: \"/c\\td\"\nsize: 0\n";
        let separator = if cfg!(windows) { ";" } else { ":" };
        let expected = ["\"C:\\\\r\\\"x\"", "\"/a/b\"", "\"/c\\td\""].join(separator);
        assert_eq!(alternates("C:\\r\"x", counted), expected);
    }

    #[test]
    fn adopts_only_finished_objects() {
        let folder = tempfile::tempdir().unwrap();
        let (private, repository) = (folder.path().join("private"), folder.path().join("objects"));
        for (name, content) in [
            ("pack/pack-1.idx", "new"),
            ("pack/pack-1.pack", "new"),
            ("pack/tmp_pack_x", "part"),
            ("ab/cdef", "new"),
            ("info/packs", "no object"),
            ("incoming/aa", "no object"),
        ] {
            let path = private.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        fs::create_dir_all(repository.join("ab")).unwrap();
        fs::write(repository.join("ab/cdef"), "kept").unwrap();
        adopt(&private, &repository).unwrap();
        let read = |name: &str| fs::read_to_string(repository.join(name)).ok();
        assert_eq!(read("pack/pack-1.idx").as_deref(), Some("new"));
        assert_eq!(read("pack/pack-1.pack").as_deref(), Some("new"));
        assert_eq!(read("ab/cdef").as_deref(), Some("kept"));
        for absent in ["pack/tmp_pack_x", "info/packs", "incoming/aa"] {
            assert_eq!(read(absent), None, "{absent}");
        }
    }
}
