#![allow(dead_code)]

//! Port of `packages/secret-provider-onepassword/src/server/driver.ts` (120 lines).
//!
//! Declarations: `ONE_PASSWORD_BINARY`, `READ_TIMEOUT`, `runOnePassword`,
//! `nonEmpty`, `readOne`, `readTogether`, `recover`, `driver`. Depends on the
//! `secret-provider-core` driver (#1938), `definition` (#2108), `shell`
//! (#2120–#2191), and `snapshotProbe` (#1211) ports. Effects become futures
//! over injected spawner/filesystem/secure-random slices.

use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::forge::secret_provider_onepassword::shared_definition::definition as one_password_definition;
use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunner};
use crate::server_driver::{SecretProviderDriver, define_secret_provider_driver};

pub const ONE_PASSWORD_BINARY: &str = "op";
// Bounds a read long enough to reach for a fingerprint reader, short enough not to wedge a rebuild.
pub const READ_TIMEOUT: Duration = Duration::from_secs(45);

/// `spawnAndCollect` of the 1Password CLI: its arguments in, stdout and exit code out. Stdout holds
/// the secrets, and nothing else the spawn reports may.
pub type SpawnFn = Arc<
    dyn Fn(Vec<String>) -> Pin<Box<dyn Future<Output = Result<SpawnOutput, SpawnError>> + Send>>
        + Send
        + Sync,
>;

type DriverRead = Arc<
    dyn Fn(&Value, &[String]) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, PartialEq)]
pub struct SpawnOutput {
    pub stdout: String,
    pub code: i64,
}

/// Only the failure's tag: its cause can name the arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnError {
    pub tag: String,
}

impl SpawnError {
    pub fn new(tag: &str) -> Self {
        Self {
            tag: tag.to_string(),
        }
    }
}

/// Runs `binary`, found on `PATH`, over the server's process runner.
pub fn process_spawn(runner: Arc<ProcessRunner>, binary: String) -> SpawnFn {
    Arc::new(move |args| {
        let runner = Arc::clone(&runner);
        let command = binary.clone();
        Box::pin(async move {
            let input = ProcessRunInput {
                command,
                args,
                cwd: None,
                spawn_cwd: None,
                timeout: None,
                env: None,
                stdin: None,
                on_stdout_chunk: None,
                on_spawn: None,
                max_output_bytes: None,
                output_mode: None,
                truncated_marker: None,
                timeout_behavior: None,
            };
            let output = runner.run(input).await.map_err(|error| {
                SpawnError::new(match error {
                    ProcessRunError::ProcessSpawnError(_) => "ProcessSpawnError",
                    ProcessRunError::ProcessStdinError(_) => "ProcessStdinError",
                    ProcessRunError::ProcessOutputLimitError(_) => "ProcessOutputLimitError",
                    ProcessRunError::ProcessReadError(_) => "ProcessReadError",
                    ProcessRunError::ProcessTimeoutError(_) => "ProcessTimeoutError",
                })
            })?;
            Ok(SpawnOutput {
                stdout: output.stdout,
                code: output.code.map_or(-1, i64::from),
            })
        })
    })
}

/// `--cache=false` skips the `op daemon`, which hangs on prompts a background server cannot show.
pub async fn run_one_password(spawn: &SpawnFn, args: &[&str]) -> Result<SpawnOutput, SpawnError> {
    let mut full_args = vec!["--cache=false".to_string()];
    full_args.extend(args.iter().map(|arg| (*arg).to_string()));
    spawn(full_args).await
}

// A secret is passed on verbatim; surrounding whitespace can be part of it.
pub fn non_empty(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

pub async fn read_one(
    spawn: &SpawnFn,
    account: &str,
    reference: &str,
) -> Result<Option<String>, SpawnError> {
    let result = run_one_password(
        spawn,
        &[
            "read",
            &format!("--account={account}"),
            "--no-newline",
            reference,
        ],
    )
    .await?;
    if result.code != 0 {
        eprintln!(
            "Could not read secret from 1Password (stage=read, exit_code={})",
            result.code
        );
        return Ok(None);
    }
    Ok(non_empty(&result.stdout))
}

/// `makeTempFileScoped`: a file of this batch's own, removed when the path is dropped.
fn write_template(directory: &Path, contents: &str) -> std::io::Result<tempfile::TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("ortres-op-inject-")
        .tempfile_in(directory)?;
    file.write_all(contents.as_bytes())?;
    Ok(file.into_temp_path())
}

/// One `op inject` costs one unlock for every reference in the template. `op` ignores piped stdin
/// from Node, so the template goes through a temp file. A random separator after every reference
/// keeps one secret from shifting the others, and leaves any trailing newline outside the values.
pub async fn read_together(
    spawn: &SpawnFn,
    account: &str,
    references: &[String],
    temp_directory: &Path,
) -> Result<Option<Vec<Option<String>>>, SpawnError> {
    let separator = format!("__t3-secret-{}__", uuid::Uuid::new_v4());
    let template: String = references
        .iter()
        .map(|reference| format!("{{{{ {reference} }}}}{separator}"))
        .collect();
    let template_path =
        write_template(temp_directory, &template).map_err(|_| SpawnError::new("PlatformError"))?;
    let result = run_one_password(
        spawn,
        &[
            "inject",
            &format!("--account={account}"),
            "-i",
            &template_path.to_string_lossy(),
        ],
    )
    .await?;
    let mut values: Vec<&str> = result.stdout.split(&separator).collect();
    let trailing = values.pop();
    if result.code != 0
        || values.len() != references.len()
        || trailing.is_none_or(|trailing| !trailing.trim().is_empty())
    {
        eprintln!(
            "Could not batch-read secrets from 1Password (stage=inject, exit_code={}, references={})",
            result.code,
            references.len()
        );
        return Ok(None);
    }
    Ok(Some(
        values
            .iter()
            .map(|value| non_empty(value))
            .collect::<Vec<_>>(),
    ))
}

/// `recover`: logs the failure tag and yields `None`.
pub async fn recover<Fut, A>(stage: &str, effect: Fut) -> Option<A>
where
    Fut: Future<Output = Result<A, SpawnError>>,
{
    match effect.await {
        Ok(value) => Some(value),
        Err(error) => {
            eprintln!("Could not run 1Password (stage={stage}, tag={})", error.tag);
            None
        }
    }
}

/// `driver.read` body: one deadline covers the batch and the fallback; a reference not read by
/// then is unreadable.
pub async fn read_with_driver(
    spawn: &SpawnFn,
    account: &str,
    references: &[String],
    temp_directory: &Path,
    timeout: Duration,
) -> Vec<Option<String>> {
    let mut values: Vec<Option<String>> = references.iter().map(|_| None).collect();
    let work = async {
        if references.len() > 1
            && let Some(Some(together)) = recover(
                "inject",
                read_together(spawn, account, references, temp_directory),
            )
            .await
        {
            return Some(together);
        }
        for (index, reference) in references.iter().enumerate() {
            values[index] = recover("read", read_one(spawn, account, reference))
                .await
                .flatten();
        }
        None
    };
    let outcome = tokio::time::timeout(timeout, work).await;
    match outcome {
        Ok(Some(together)) => together,
        Ok(None) => values,
        Err(_) => {
            eprintln!(
                "1Password did not answer in time (references={})",
                references.len()
            );
            values
        }
    }
}

/// Builds the 1Password driver; batch templates are written to `temp_directory`.
pub fn driver(spawn: SpawnFn, temp_directory: PathBuf) -> SecretProviderDriver {
    let shared_definition = &*one_password_definition;
    let definition = crate::server_driver::SecretProviderDefinition {
        kind: shared_definition.kind.clone(),
        label: shared_definition.label.clone(),
        config_schema: {
            let validate = Arc::clone(&shared_definition.config_schema);
            // The decoded struct, which drops other keys, is what the cache compares.
            Arc::new(move |value: &Value| {
                (validate)(value).map(|config| json!({ "account": config.account.as_str() }))
            })
        },
        is_reference: Arc::clone(&shared_definition.is_reference),
        reference_placeholder: shared_definition.reference_placeholder.clone(),
        invalid_reference_message: shared_definition.invalid_reference_message.clone(),
    };
    let kind = definition.kind.clone();
    let read: DriverRead = Arc::new(move |config: &Value, references: &[String]| {
        let spawn = Arc::clone(&spawn);
        let temp_directory = temp_directory.clone();
        let account = config
            .get("account")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let references: Vec<String> = references.to_vec();
        Box::pin(async move {
            read_with_driver(&spawn, &account, &references, &temp_directory, READ_TIMEOUT).await
        })
    });
    define_secret_provider_driver(kind, definition, read)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::process::node_child_process_spawner::NodeChildProcessSpawner;

    const OPENAI: &str = "op://Private/OpenAI/credential";
    const ANTHROPIC: &str = "op://Private/Anthropic/key";
    const GONE: &str = "op://Private/Gone/key";

    fn config() -> Value {
        json!({ "account": "my.1password.com" })
    }

    /// A program that logs its arguments and the template it was handed, and answers as `op` would.
    fn fake_op(folder: &Path) -> String {
        if cfg!(windows) {
            let script = r#"
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'calls.log') -Value ($args -join '|')
if ($args[1] -eq 'read') {
    if ($args[4] -like '*Gone*') { [Console]::Error.Write('sk-on-stderr'); exit 1 }
    [Console]::Out.Write('sk-single'); exit 0
}
$template = [IO.File]::ReadAllText($args[4])
Set-Content -LiteralPath (Join-Path $PSScriptRoot 'template.txt') -Value $template
if ($template -like '*Gone*') { [Console]::Error.Write('sk-on-stderr'); exit 1 }
$template = $template.Replace('{{ op://Private/OpenAI/credential }}', 'sk-a')
[Console]::Out.Write($template.Replace('{{ op://Private/Anthropic/key }}', ' sk-b '))
"#;
            std::fs::write(folder.join("op.ps1"), script).unwrap();
            let program = folder.join("op.cmd");
            std::fs::write(
                &program,
                "@powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass \
                 -File \"%~dp0op.ps1\" %*\r\n",
            )
            .unwrap();
            return program.to_string_lossy().into_owned();
        }
        let script = r#"#!/bin/sh
dir=$(dirname "$0")
(IFS='|'; printf '%s\n' "$*" >> "$dir/calls.log")
if [ "$2" = read ]; then
    case "$5" in *Gone*) printf sk-on-stderr >&2; exit 1 ;; esac
    printf sk-single
    exit 0
fi
cp "$5" "$dir/template.txt"
if grep -q Gone "$5"; then printf sk-on-stderr >&2; exit 1; fi
sed -e 's|{{ op://Private/OpenAI/credential }}|sk-a|' \
    -e 's|{{ op://Private/Anthropic/key }}| sk-b |' "$5"
"#;
        let program = folder.join("op");
        std::fs::write(&program, script).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        program.to_string_lossy().into_owned()
    }

    fn program_driver(folder: &Path) -> SecretProviderDriver {
        let environment = ortres_shared::host_process::environment()
            .into_iter()
            .filter_map(|(name, value)| value.map(|value| (name, value)))
            .collect::<HashMap<_, _>>();
        let runner = crate::process_runner::make(
            Arc::new(NodeChildProcessSpawner::default()),
            ortres_shared::host_process::platform(),
            environment,
            None,
        );
        driver(
            process_spawn(Arc::new(runner), fake_op(folder)),
            folder.to_path_buf(),
        )
    }

    fn calls(folder: &Path) -> Vec<Vec<String>> {
        std::fs::read_to_string(folder.join("calls.log"))
            .unwrap()
            .lines()
            .map(|line| line.split('|').map(str::to_owned).collect())
            .collect()
    }

    #[tokio::test]
    async fn reads_one_reference_from_the_account() {
        let folder = tempfile::tempdir().unwrap();
        let driver = program_driver(folder.path());
        let values = (driver.read)(&config(), &[OPENAI.to_string()]).await;
        assert_eq!(values, [Some("sk-single".to_string())]);
        assert_eq!(
            calls(folder.path()),
            [[
                "--cache=false",
                "read",
                "--account=my.1password.com",
                "--no-newline",
                OPENAI,
            ]]
        );
    }

    #[tokio::test]
    async fn reads_every_reference_in_one_call_over_a_template_that_is_then_removed() {
        let folder = tempfile::tempdir().unwrap();
        let driver = program_driver(folder.path());
        let references = [OPENAI.to_string(), ANTHROPIC.to_string()];
        let values = (driver.read)(&config(), &references).await;
        assert_eq!(
            values,
            [Some("sk-a".to_string()), Some(" sk-b ".to_string())]
        );
        let calls = calls(folder.path());
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0][..4],
            [
                "--cache=false",
                "inject",
                "--account=my.1password.com",
                "-i"
            ]
        );
        assert!(!Path::new(&calls[0][4]).exists());
        let template = std::fs::read_to_string(folder.path().join("template.txt")).unwrap();
        assert!(template.starts_with(&format!("{{{{ {OPENAI} }}}}__t3-secret-")));
        assert!(!calls[0].iter().any(|argument| argument.contains("sk-")));
    }

    #[tokio::test]
    async fn falls_back_to_single_reads_when_the_batch_fails() {
        let folder = tempfile::tempdir().unwrap();
        let driver = program_driver(folder.path());
        let values = (driver.read)(&config(), &[OPENAI.to_string(), GONE.to_string()]).await;
        assert_eq!(values, [Some("sk-single".to_string()), None]);
        assert_eq!(calls(folder.path()).len(), 3);
    }

    #[tokio::test]
    async fn a_missing_program_reads_as_unreadable() {
        let folder = tempfile::tempdir().unwrap();
        let runner = crate::process_runner::make(
            Arc::new(NodeChildProcessSpawner::default()),
            ortres_shared::host_process::platform(),
            HashMap::new(),
            None,
        );
        let missing = folder.path().join("no-op").to_string_lossy().into_owned();
        let driver = driver(
            process_spawn(Arc::new(runner), missing),
            folder.path().to_path_buf(),
        );
        let values = (driver.read)(&config(), &[OPENAI.to_string()]).await;
        assert_eq!(values, [None]);
    }

    #[tokio::test]
    async fn a_passed_deadline_keeps_what_was_already_read() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&asked);
        let spawn: SpawnFn = Arc::new(move |args| {
            let reference = args.last().cloned().unwrap_or_default();
            let batch = args.contains(&"inject".to_string());
            recorded.lock().unwrap().push(reference.clone());
            Box::pin(async move {
                if batch {
                    return Err(SpawnError::new("ProcessSpawnError"));
                }
                if reference == ANTHROPIC {
                    std::future::pending::<()>().await;
                }
                Ok(SpawnOutput {
                    stdout: "sk-a".to_string(),
                    code: 0,
                })
            })
        });
        let folder = tempfile::tempdir().unwrap();
        let values = read_with_driver(
            &spawn,
            "my.1password.com",
            &[OPENAI.to_string(), ANTHROPIC.to_string()],
            folder.path(),
            Duration::from_millis(200),
        )
        .await;
        assert_eq!(values, [Some("sk-a".to_string()), None]);
        assert_eq!(asked.lock().unwrap().len(), 3);
    }

    #[test]
    fn non_empty_keeps_verbatim_secrets() {
        assert_eq!(non_empty(" sk-b\n").as_deref(), Some(" sk-b\n"));
        assert_eq!(non_empty("  "), None);
        assert_eq!(non_empty(""), None);
        assert_eq!(ONE_PASSWORD_BINARY, "op");
        assert_eq!(READ_TIMEOUT, Duration::from_secs(45));
    }
}
