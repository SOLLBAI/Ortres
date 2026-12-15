//! Runs git the way `VcsProcess` in apps/server/src/vcs/VcsProcess.ts does, so its
//! output matches Node's: the same executable (Node resolves it, see sidecar.ts),
//! inherited repository selectors removed, `LANGUAGE=C`, and the server's git config.

use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// Removed so git finds the repository from its working directory.
const REPOSITORY_SELECTORS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// `SERVER_GIT_CONFIG` in VcsProcess.ts.
const SERVER_GIT_CONFIG: &[(&str, &str)] = &[
    ("safe.bareRepository", "explicit"),
    ("maintenance.auto", "false"),
    ("gc.auto", "0"),
];

pub enum GitRun {
    Output(String),
    /// Node answers its empty result: git failed, timed out or was killed.
    Failed,
    /// Node answers: git could not start, or its output is not text Rust can match.
    Defer,
}

/// Runs `git <args>` in `cwd`, stopping it after `timeout` or `max_output` bytes.
pub async fn run(
    git: &str,
    args: &[&str],
    cwd: &str,
    timeout: Duration,
    max_output: usize,
) -> GitRun {
    // Node appends to an inherited GIT_CONFIG_COUNT, or adds nothing when it is invalid.
    if std::env::vars_os().any(|(key, _)| {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
    }) {
        return GitRun::Defer;
    }
    let mut command = Command::new(git);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .env("LANGUAGE", "C")
        .env("GIT_CONFIG_COUNT", SERVER_GIT_CONFIG.len().to_string());
    for name in REPOSITORY_SELECTORS {
        command.env_remove(name);
    }
    for (index, (key, value)) in SERVER_GIT_CONFIG.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = command.spawn() else {
        return GitRun::Defer;
    };
    let Some(stdout) = child.stdout.take() else {
        return GitRun::Defer;
    };
    let finished = tokio::time::timeout(timeout, async move {
        let mut output = Vec::new();
        let limit = u64::try_from(max_output)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if stdout.take(limit).read_to_end(&mut output).await.is_err() {
            return GitRun::Defer;
        }
        // Node keeps the first bytes of a longer output, cut mid-entry.
        if output.len() > max_output {
            return GitRun::Defer;
        }
        match child.wait().await {
            Ok(status) if status.success() => match String::from_utf8(output) {
                Ok(text) => GitRun::Output(text),
                Err(_) => GitRun::Defer,
            },
            Ok(_) => GitRun::Failed,
            Err(_) => GitRun::Defer,
        }
    })
    .await;
    finished.unwrap_or(GitRun::Failed)
}
