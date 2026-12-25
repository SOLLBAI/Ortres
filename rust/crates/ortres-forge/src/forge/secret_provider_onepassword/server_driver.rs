#![allow(dead_code)]

//! Port of `packages/secret-provider-onepassword/src/server/driver.ts` (120 lines).
//!
//! Declarations: `ONE_PASSWORD_BINARY`, `READ_TIMEOUT`, `runOnePassword`,
//! `nonEmpty`, `readOne`, `readTogether`, `recover`, `driver`. Depends on the
//! `secret-provider-core` driver (#1938), `definition` (#2108), `shell`
//! (#2120–#2191), and `snapshotProbe` (#1211) ports. Effects become futures
//! over injected spawner/filesystem/secure-random slices.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::forge::secret_provider_onepassword::shared_definition::definition as one_password_definition;
use crate::server_driver::{SecretProviderDriver, define_secret_provider_driver};

pub const ONE_PASSWORD_BINARY: &str = "op";
// Bounds a read long enough to reach for a fingerprint reader, short enough not to wedge a rebuild.
pub const READ_TIMEOUT: Duration = Duration::from_secs(45);

/// `ChildProcessSpawner.spawnAndCollect` equivalent: stdout + exit code.
pub type SpawnFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
        ) -> Pin<Box<dyn Future<Output = Result<SpawnOutput, SpawnError>> + Send>>
        + Send
        + Sync,
>;

type DriverRead = Arc<
    dyn Fn(&Value, &[String]) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnOutput {
    pub stdout: String,
    pub code: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnError {
    pub tag: String,
    pub message: String,
}

impl SpawnError {
    pub fn new(tag: &str, message: impl Into<String>) -> Self {
        Self {
            tag: tag.to_string(),
            message: message.into(),
        }
    }
}

/// `--cache=false` skips the `op daemon`, which hangs on prompts a background server cannot show.
pub async fn run_one_password(spawn: &SpawnFn, args: &[&str]) -> Result<SpawnOutput, SpawnError> {
    let mut full_args = vec!["--cache=false".to_string()];
    full_args.extend(args.iter().map(|arg| (*arg).to_string()));
    spawn("op".to_string(), full_args).await
}

// A secret is passed on verbatim; surrounding whitespace can be part of it.
pub fn non_empty(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

pub async fn read_one(spawn: &SpawnFn, account: &str, reference: &str) -> Option<String> {
    match run_one_password(
        spawn,
        &[
            "read",
            &format!("--account={account}"),
            "--no-newline",
            reference,
        ],
    )
    .await
    {
        Ok(result) if result.code == 0 => non_empty(&result.stdout),
        Ok(result) => {
            eprintln!(
                "Could not read secret from 1Password (stage=read, exit_code={})",
                result.code
            );
            None
        }
        Err(_) => None,
    }
}

/// Filesystem slice for the inject template file.
pub type TempFileFn =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// One `op inject` costs one unlock for every reference in the template. `op` ignores piped stdin
/// from Node, so the template goes through a temp file. A random separator after every reference
/// keeps one secret from shifting the others, and leaves any trailing newline outside the values.
pub async fn read_together(
    spawn: &SpawnFn,
    account: &str,
    references: &[String],
    write_template: &TempFileFn,
    separator_uuid: &str,
    template_path: &str,
) -> Option<Vec<Option<String>>> {
    let separator = format!("__t3-secret-{separator_uuid}__");
    let template: String = references
        .iter()
        .map(|reference| format!("{{{{ {reference} }}}}{separator}"))
        .collect();
    write_template(template).await.ok()?;
    let result = run_one_password(
        spawn,
        &[
            "inject",
            &format!("--account={account}"),
            "-i",
            template_path,
        ],
    )
    .await
    .ok()?;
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
        return None;
    }
    Some(
        values
            .iter()
            .map(|value| non_empty(value))
            .collect::<Vec<_>>(),
    )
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

/// `driver.read` body (lines 94–119): one deadline covers batch and fallback.
pub async fn read_with_driver(
    spawn: &SpawnFn,
    account: &str,
    references: &[String],
    write_template: TempFileFn,
    separator_uuid: String,
    template_path: String,
    timeout: Duration,
) -> Vec<Option<String>> {
    let mut values: Vec<Option<String>> = references.iter().map(|_| None).collect();
    let work = async {
        if references.len() > 1
            && let Some(together) = read_together(
                spawn,
                account,
                references,
                &write_template,
                &separator_uuid,
                &template_path,
            )
            .await
        {
            return together;
        }
        for (index, reference) in references.iter().enumerate() {
            values[index] = read_one(spawn, account, reference).await;
        }
        values
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(values) => values,
        Err(_) => {
            eprintln!(
                "1Password did not answer in time (references={})",
                references.len()
            );
            references.iter().map(|_| None).collect()
        }
    }
}

/// Builds the 1Password driver over injected spawner/filesystem/secure-random slices.
pub fn driver(
    spawn: SpawnFn,
    write_template: TempFileFn,
    next_uuid: Arc<dyn Fn() -> String + Send + Sync>,
    template_path: String,
) -> SecretProviderDriver {
    let shared_definition = &*one_password_definition;
    let definition = crate::server_driver::SecretProviderDefinition {
        kind: shared_definition.kind.clone(),
        label: shared_definition.label.clone(),
        config_schema: {
            let validate = Arc::clone(&shared_definition.config_schema);
            Arc::new(move |value: &Value| (validate)(value).map(|_| value.clone()))
        },
        is_reference: Arc::clone(&shared_definition.is_reference),
        reference_placeholder: shared_definition.reference_placeholder.clone(),
        invalid_reference_message: shared_definition.invalid_reference_message.clone(),
    };
    let kind = definition.kind.clone();
    let read: DriverRead = Arc::new(move |config: &Value, references: &[String]| {
        let spawn = Arc::clone(&spawn);
        let write_template = Arc::clone(&write_template);
        let next_uuid = Arc::clone(&next_uuid);
        let template_path = template_path.clone();
        let account = config
            .get("account")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let references: Vec<String> = references.to_vec();
        Box::pin(async move {
            read_with_driver(
                &spawn,
                &account,
                &references,
                write_template,
                next_uuid(),
                template_path,
                READ_TIMEOUT,
            )
            .await
        })
    });
    define_secret_provider_driver(kind, definition, read)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type Invocations = Arc<Mutex<Vec<Vec<String>>>>;

    fn recording_spawn<F>(answer: F) -> (SpawnFn, Invocations)
    where
        F: Fn(&[String]) -> Result<SpawnOutput, SpawnError> + Send + Sync + 'static,
    {
        let invocations: Invocations = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&invocations);
        let answer = Arc::new(answer);
        let spawn: SpawnFn = Arc::new(move |_command, args| {
            let recorded = Arc::clone(&recorded);
            let answer = Arc::clone(&answer);
            Box::pin(async move {
                recorded.lock().expect("lock").push(args.clone());
                answer(&args)
            })
        });
        (spawn, invocations)
    }

    fn template_writer() -> (TempFileFn, Arc<Mutex<String>>) {
        let written = Arc::new(Mutex::new(String::new()));
        let clone = Arc::clone(&written);
        (
            Arc::new(move |contents| {
                let clone = Arc::clone(&clone);
                Box::pin(async move {
                    *clone.lock().expect("lock") = contents;
                    Ok(())
                })
            }),
            written,
        )
    }

    fn build_driver(spawn: SpawnFn, write_template: TempFileFn) -> SecretProviderDriver {
        super::driver(
            spawn,
            write_template,
            Arc::new(|| "uuid-1".to_string()),
            "/tmp/template".to_string(),
        )
    }

    fn config() -> Value {
        serde_json::json!({ "account": "my.1password.com" })
    }

    // TS: "reads one reference from the account"
    #[tokio::test]
    async fn reads_one_reference_from_the_account() {
        let (spawn, invocations) = recording_spawn(|_| {
            Ok(SpawnOutput {
                stdout: "sk-live".to_string(),
                code: 0,
            })
        });
        let (write_template, _written) = template_writer();
        let driver = build_driver(spawn, write_template);
        let values =
            (driver.read)(&config(), &["op://Private/OpenAI/credential".to_string()]).await;
        assert_eq!(values, [Some("sk-live".to_string())]);
        assert_eq!(
            invocations.lock().expect("lock").as_slice(),
            [[
                "--cache=false",
                "read",
                "--account=my.1password.com",
                "--no-newline",
                "op://Private/OpenAI/credential",
            ]]
        );
    }

    // TS: "reads a failed reference as undefined"
    #[tokio::test]
    async fn failed_reference_reads_as_undefined() {
        let (spawn, _invocations) = recording_spawn(|_| {
            Ok(SpawnOutput {
                stdout: String::new(),
                code: 1,
            })
        });
        let (write_template, _written) = template_writer();
        let driver = build_driver(spawn, write_template);
        let values =
            (driver.read)(&config(), &["op://Private/OpenAI/credential".to_string()]).await;
        assert_eq!(values, [None]);
    }

    // TS: "reads every reference in a single call"
    #[tokio::test]
    async fn reads_every_reference_in_a_single_call() {
        let secrets: std::collections::HashMap<&str, &str> = [
            ("op://Private/OpenAI/credential", "sk-a"),
            ("op://Private/Anthropic/key", " sk-b\n"),
        ]
        .into_iter()
        .collect();
        let written = Arc::new(Mutex::new(String::new()));
        let written_for_template = Arc::clone(&written);
        let write_template: TempFileFn = Arc::new(move |contents| {
            let written_for_template = Arc::clone(&written_for_template);
            Box::pin(async move {
                *written_for_template.lock().expect("lock") = contents;
                Ok(())
            })
        });
        let (spawn, invocations) = recording_spawn(move |args| {
            assert!(args.contains(&"inject".to_string()));
            let template = written.lock().expect("lock").clone();
            let mut output = String::new();
            let mut rest = template.as_str();
            while let Some(start) = rest.find("{{ ") {
                let end = rest[start..].find(" }}").expect("end") + start;
                let reference = &rest[start + 3..end];
                output.push_str(&rest[..start]);
                output.push_str(secrets.get(reference).copied().unwrap_or(""));
                rest = &rest[end + 3..];
            }
            output.push_str(rest);
            Ok(SpawnOutput {
                stdout: output,
                code: 0,
            })
        });
        let driver = super::driver(
            spawn,
            write_template,
            Arc::new(|| "uuid-1".to_string()),
            "/tmp/template".to_string(),
        );
        let values = (driver.read)(
            &config(),
            &[
                "op://Private/OpenAI/credential".to_string(),
                "op://Private/Anthropic/key".to_string(),
            ],
        )
        .await;
        assert_eq!(
            values,
            [Some("sk-a".to_string()), Some(" sk-b\n".to_string())]
        );
        let invocations = invocations.lock().expect("lock");
        assert_eq!(invocations.len(), 1);
        assert_eq!(
            invocations[0][..3],
            ["--cache=false", "inject", "--account=my.1password.com"]
        );
    }

    // TS: "falls back to one read at a time when the batch fails"
    #[tokio::test]
    async fn falls_back_to_single_reads_when_batch_fails() {
        let (spawn, invocations) = recording_spawn(|args| {
            if args.contains(&"inject".to_string())
                || args.last().map(String::as_str) == Some("op://Private/Gone/key")
            {
                Ok(SpawnOutput {
                    stdout: String::new(),
                    code: 1,
                })
            } else {
                Ok(SpawnOutput {
                    stdout: "sk-a".to_string(),
                    code: 0,
                })
            }
        });
        let (write_template, _written) = template_writer();
        let driver = build_driver(spawn, write_template);
        let values = (driver.read)(
            &config(),
            &[
                "op://Private/OpenAI/credential".to_string(),
                "op://Private/Gone/key".to_string(),
            ],
        )
        .await;
        assert_eq!(values, [Some("sk-a".to_string()), None]);
        assert_eq!(invocations.lock().expect("lock").len(), 3);
    }

    #[test]
    fn non_empty_keeps_verbatim_secrets() {
        assert_eq!(non_empty(" sk-b\n").as_deref(), Some(" sk-b\n"));
        assert_eq!(non_empty("  "), None);
        assert_eq!(non_empty(""), None);
        assert_eq!(ONE_PASSWORD_BINARY, "op");
        assert_eq!(READ_TIMEOUT, Duration::from_secs(45));
    }

    #[tokio::test]
    async fn batch_timeout_returns_undefined_values() {
        let spawn: SpawnFn = Arc::new(|_command, _args| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(SpawnOutput {
                    stdout: "late".to_string(),
                    code: 0,
                })
            })
        });
        let (write_template, _written) = template_writer();
        let values = read_with_driver(
            &spawn,
            "my.1password.com",
            &[
                "op://Private/OpenAI/credential".to_string(),
                "op://Private/Anthropic/key".to_string(),
            ],
            write_template,
            "uuid-1".to_string(),
            "/tmp/template".to_string(),
            Duration::from_millis(50),
        )
        .await;
        assert_eq!(values, [None, None]);
    }
}
