#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The error of a `Result` whose value has no `Debug`.
pub fn error_of<T>(result: Result<T, serde_json::Value>) -> serde_json::Value {
    match result {
        Ok(_) => panic!("Git was expected to fail"),
        Err(error) => error,
    }
}

/// A repository in a folder of its own, removed at the end of the test.
pub struct TestRepository {
    path: PathBuf,
    /// Removes it.
    _folder: Option<tempfile::TempDir>,
}

impl TestRepository {
    /// An empty repository on `main`, without a commit.
    pub fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self {
            path: Self::at(folder.path(), &[]).path,
            _folder: Some(folder),
        }
    }

    /// `git init <init_args>` in the folder `path`, which it makes and the test removes.
    pub fn at(path: &Path, init_args: &[&str]) -> Self {
        std::fs::create_dir_all(path).unwrap();
        let repository = Self {
            path: path.to_owned(),
            _folder: None,
        };
        repository.git(&[&["init", "-q", "-b", "main"], init_args].concat());
        repository
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn cwd(&self) -> String {
        self.path().to_str().unwrap().to_owned()
    }

    pub fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
        let path = self.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// `None` when there is no such file.
    pub fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.path().join(path)).ok()
    }

    pub fn commit_all(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    /// What `git <args>` prints, without the user's settings. Fails the test when Git does.
    pub fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(self.path())
            .env("GIT_CONFIG_GLOBAL", self.path().join(".no-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs([("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t")])
            .envs([("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t")])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {error}");
        String::from_utf8(output.stdout).unwrap()
    }
}
