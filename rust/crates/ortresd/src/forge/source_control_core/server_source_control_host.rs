#![allow(dead_code)]
//! Port of `packages/source-control-core/src/server/SourceControlHost.ts`.
//!
//! The TypeScript `Context.Service` tag is a trait here: `SourceControlHost` carries
//! the same `settings`, `process` and `git` operations, flattened because every
//! operation name is unique across the three groups (see each method's doc comment).
//! Contract model types that `ortres-types` does not generate yet are `serde_json::Value`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `SourceControlProcessInput`.
#[allow(clippy::type_complexity)]
#[derive(Clone)]
pub struct SourceControlProcessInput {
    pub operation: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub spawn_cwd: Option<String>,
    pub stdin: Option<String>,
    pub on_stdout_chunk: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
    pub env: Option<HashMap<String, Option<String>>>,
    pub allow_non_zero_exit: Option<bool>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
    /// `"error"` or `"truncate"`.
    pub output_mode: Option<String>,
    pub append_truncation_marker: Option<bool>,
    /// Returns a `VcsProcessExitFailureKind` (`"authentication"`, `"not-found"`,
    /// `"rate-limited"`, `"command-failed"`), or `None` for `null`.
    pub classify_failure: Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    /// `{ key, limit }` of the TS `concurrency` field.
    pub concurrency: Option<(String, usize)>,
    /// The error's detail when the command reports something it was asked for as missing.
    pub not_found_detail: Option<String>,
}

/// `SourceControlProcessOutput`. `exit_code` is `ChildProcessSpawner.ExitCode`
/// (a number or one of the named exit codes); it is kept as a JSON value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlProcessOutput {
    pub exit_code: Value,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_invalid_utf8: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_invalid_utf8: Option<bool>,
}

/// `SourceControlGitOutput`: `SourceControlProcessOutput` without the invalid-UTF-8 flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlGitOutput {
    pub exit_code: Value,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// `SourceControlGitRemoteBranch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlGitRemoteBranch {
    pub cwd: String,
    pub remote_name: String,
    pub remote_branch: String,
}

/// The `Context.Service` tag in `SourceControlHost.ts`.
const SERVICE_TAG: &str = "@ortres/source-control-core/server/SourceControlHost";

/// `SourceControlHost` service. Contract errors and settings are `serde_json::Value`
/// until the contract model types are generated into `ortres-types`.
#[allow(clippy::type_complexity)]
pub trait SourceControlHost: Send + Sync {
    /// `settings.get`.
    fn get(&self) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>>;

    /// `settings.getWithSecrets`.
    fn get_with_secrets(
        &self,
        kind: String,
    ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>>;

    /// `settings.update`.
    fn update(
        &self,
        patch: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>>;

    /// `process.run`.
    fn run(
        &self,
        input: SourceControlProcessInput,
    ) -> Pin<Box<dyn Future<Output = Result<SourceControlProcessOutput, Value>> + Send + '_>>;

    /// `git.execute`.
    fn execute(
        &self,
        operation: String,
        cwd: String,
        args: Vec<String>,
        max_output_bytes: Option<usize>,
        append_truncation_marker: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<SourceControlGitOutput, Value>> + Send + '_>>;

    /// `git.resolveCommit`; returns `commitSha`.
    fn resolve_commit(
        &self,
        cwd: String,
        revision: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>>;

    /// `git.remotes`: the outer effect resolves the repository, the inner lists remotes.
    fn remotes(
        &self,
        cwd: String,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Pin<Box<dyn Future<Output = Result<Value, Value>> + Send>>,
                        Value,
                    >,
                > + Send
                + '_,
        >,
    >;

    /// `git.readConfigValue`.
    fn read_config_value(
        &self,
        cwd: String,
        key: String,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, Value>> + Send + '_>>;

    /// `git.resolvePrimaryRemoteName`.
    fn resolve_primary_remote_name(
        &self,
        cwd: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>>;

    /// `git.ensureRemote`.
    fn ensure_remote(
        &self,
        cwd: String,
        preferred_name: String,
        url: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>>;

    /// `git.listLocalBranchNames`.
    fn list_local_branch_names(
        &self,
        cwd: String,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, Value>> + Send + '_>>;

    /// `git.fetchRemoteBranch`.
    fn fetch_remote_branch(
        &self,
        input: SourceControlGitRemoteBranch,
        local_branch: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>>;

    /// `git.fetchRemoteTrackingBranch`.
    fn fetch_remote_tracking_branch(
        &self,
        input: SourceControlGitRemoteBranch,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>>;

    /// `git.setBranchUpstream`.
    fn set_branch_upstream(
        &self,
        input: SourceControlGitRemoteBranch,
        branch: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>>;

    /// `git.createBranch`.
    fn create_branch(
        &self,
        cwd: String,
        branch: String,
        start_point: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>>;

    /// `git.writeConfigValue`.
    fn write_config_value(
        &self,
        cwd: String,
        key: String,
        value: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>>;

    /// `git.switchRef`.
    fn switch_ref(
        &self,
        input: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>>;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    fn ready<T: Send + 'static>(value: T) -> Pin<Box<dyn Future<Output = T> + Send>> {
        Box::pin(std::future::ready(value))
    }

    #[test]
    fn source_control_git_remote_branch_uses_camel_case_fields() {
        let branch = SourceControlGitRemoteBranch {
            cwd: "/repo".to_string(),
            remote_name: "origin".to_string(),
            remote_branch: "main".to_string(),
        };
        let value = serde_json::to_value(&branch).expect("json");
        assert_eq!(
            value,
            json!({
                "cwd": "/repo",
                "remoteName": "origin",
                "remoteBranch": "main",
            })
        );
        let decoded: SourceControlGitRemoteBranch = serde_json::from_value(value).expect("decode");
        assert_eq!(decoded, branch);
    }

    #[test]
    fn process_output_keeps_invalid_utf8_flags_and_git_output_omits_them() {
        let output = SourceControlProcessOutput {
            exit_code: json!(0),
            stdout: "out".to_string(),
            stderr: "err".to_string(),
            stdout_truncated: false,
            stderr_truncated: true,
            stdout_invalid_utf8: Some(false),
            stderr_invalid_utf8: Some(true),
        };
        let value = serde_json::to_value(&output).expect("json");
        assert_eq!(
            value,
            json!({
                "exitCode": 0,
                "stdout": "out",
                "stderr": "err",
                "stdoutTruncated": false,
                "stderrTruncated": true,
                "stdoutInvalidUtf8": false,
                "stderrInvalidUtf8": true,
            })
        );
        let minimal = SourceControlProcessOutput {
            exit_code: json!("Timeout"),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: None,
            stderr_invalid_utf8: None,
        };
        assert_eq!(
            serde_json::to_value(&minimal).expect("json"),
            json!({
                "exitCode": "Timeout",
                "stdout": "",
                "stderr": "",
                "stdoutTruncated": false,
                "stderrTruncated": false,
            })
        );
        let git = SourceControlGitOutput {
            exit_code: json!(1),
            stdout: "out".to_string(),
            stderr: "err".to_string(),
            stdout_truncated: false,
            stderr_truncated: true,
        };
        assert_eq!(
            serde_json::to_value(&git).expect("json"),
            json!({
                "exitCode": 1,
                "stdout": "out",
                "stderr": "err",
                "stdoutTruncated": false,
                "stderrTruncated": true,
            })
        );
    }

    #[test]
    fn process_input_holds_callbacks_and_optional_fields() {
        let chunks: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = chunks.clone();
        let input = SourceControlProcessInput {
            operation: "GitVcsDriver.checkpoints.captureCheckpoint".to_string(),
            command: "git".to_string(),
            args: vec!["status".to_string()],
            cwd: "/repo".to_string(),
            spawn_cwd: Some("/repo".to_string()),
            stdin: Some("input".to_string()),
            on_stdout_chunk: Some(Arc::new(move |chunk: &[u8]| {
                captured.lock().expect("lock").extend_from_slice(chunk);
            })),
            env: Some(HashMap::from([(
                "GIT_INDEX_FILE".to_string(),
                Some("index".to_string()),
            )])),
            allow_non_zero_exit: Some(true),
            timeout_ms: Some(30_000),
            max_output_bytes: Some(1_000_000),
            output_mode: Some("error".to_string()),
            append_truncation_marker: Some(true),
            classify_failure: Some(Arc::new(|stderr: &str| {
                stderr
                    .contains("authentication")
                    .then(|| "authentication".to_string())
            })),
            concurrency: Some(("github".to_string(), 2)),
            not_found_detail: Some("Repository not found.".to_string()),
        };
        (input.on_stdout_chunk.as_ref().expect("callback"))(b"abc");
        assert_eq!(chunks.lock().expect("lock").as_slice(), b"abc");
        assert_eq!(
            (input.classify_failure.as_ref().expect("classify"))("authentication failed"),
            Some("authentication".to_string())
        );
        assert_eq!(
            (input.classify_failure.as_ref().expect("classify"))("other"),
            None
        );
        assert_eq!(input.concurrency, Some(("github".to_string(), 2)));
        assert_eq!(input.output_mode.as_deref(), Some("error"));
        let cloned = input.clone();
        assert_eq!(cloned.args, vec!["status".to_string()]);
    }

    struct FakeHost;

    impl SourceControlHost for FakeHost {
        fn get(&self) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
            ready(Ok(json!({"get": true})))
        }

        fn get_with_secrets(
            &self,
            kind: String,
        ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
            ready(Ok(json!({"kind": kind})))
        }

        fn update(
            &self,
            patch: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
            ready(Ok(patch))
        }

        fn run(
            &self,
            input: SourceControlProcessInput,
        ) -> Pin<Box<dyn Future<Output = Result<SourceControlProcessOutput, Value>> + Send + '_>>
        {
            ready(Ok(SourceControlProcessOutput {
                exit_code: json!(0),
                stdout: input.command,
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: None,
                stderr_invalid_utf8: None,
            }))
        }

        fn execute(
            &self,
            operation: String,
            cwd: String,
            args: Vec<String>,
            max_output_bytes: Option<usize>,
            append_truncation_marker: Option<bool>,
        ) -> Pin<Box<dyn Future<Output = Result<SourceControlGitOutput, Value>> + Send + '_>>
        {
            ready(Ok(SourceControlGitOutput {
                exit_code: json!(0),
                stdout: format!("{operation} {cwd} {}", args.join(" ")),
                stderr: format!("{max_output_bytes:?} {append_truncation_marker:?}"),
                stdout_truncated: false,
                stderr_truncated: false,
            }))
        }

        fn resolve_commit(
            &self,
            cwd: String,
            revision: String,
        ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>> {
            ready(Ok(format!("{revision}@{cwd}")))
        }

        fn remotes(
            &self,
            cwd: String,
        ) -> Pin<
            Box<
                dyn Future<
                        Output = Result<
                            Pin<Box<dyn Future<Output = Result<Value, Value>> + Send>>,
                            Value,
                        >,
                    > + Send
                    + '_,
            >,
        > {
            ready(Ok(ready(Ok(json!({"cwd": cwd})))))
        }

        fn read_config_value(
            &self,
            cwd: String,
            key: String,
        ) -> Pin<Box<dyn Future<Output = Result<Option<String>, Value>> + Send + '_>> {
            ready(Ok(Some(format!("{cwd}:{key}"))))
        }

        fn resolve_primary_remote_name(
            &self,
            _cwd: String,
        ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>> {
            ready(Ok("origin".to_string()))
        }

        fn ensure_remote(
            &self,
            _cwd: String,
            preferred_name: String,
            _url: String,
        ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>> {
            ready(Ok(preferred_name))
        }

        fn list_local_branch_names(
            &self,
            _cwd: String,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, Value>> + Send + '_>> {
            ready(Ok(vec!["main".to_string()]))
        }

        fn fetch_remote_branch(
            &self,
            input: SourceControlGitRemoteBranch,
            local_branch: String,
        ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
            ready({
                {
                    let _ = (input, local_branch);
                };
                Ok(())
            })
        }

        fn fetch_remote_tracking_branch(
            &self,
            _input: SourceControlGitRemoteBranch,
        ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
            ready(Ok(()))
        }

        fn set_branch_upstream(
            &self,
            _input: SourceControlGitRemoteBranch,
            _branch: String,
        ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
            ready(Ok(()))
        }

        fn create_branch(
            &self,
            _cwd: String,
            _branch: String,
            _start_point: String,
        ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
            ready(Ok(()))
        }

        fn write_config_value(
            &self,
            _cwd: String,
            _key: String,
            _value: String,
        ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
            ready(Ok(()))
        }

        fn switch_ref(
            &self,
            input: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
            ready(Ok(input))
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn source_control_host_exposes_service_tag_and_every_operation() {
        assert_eq!(
            SERVICE_TAG,
            "@ortres/source-control-core/server/SourceControlHost"
        );
        let host: Box<dyn SourceControlHost> = Box::new(FakeHost);
        assert_eq!(block_on(host.get()).expect("get"), json!({"get": true}));
        assert_eq!(
            block_on(host.get_with_secrets("github".to_string())).expect("secrets"),
            json!({"kind": "github"})
        );
        assert_eq!(
            block_on(host.update(json!({"patch": true}))).expect("update"),
            json!({"patch": true})
        );
        let output = block_on(host.run(SourceControlProcessInput {
            operation: "op".to_string(),
            command: "git".to_string(),
            args: Vec::new(),
            cwd: "/repo".to_string(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: None,
            allow_non_zero_exit: None,
            timeout_ms: None,
            max_output_bytes: None,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        }))
        .expect("run");
        assert_eq!(output.stdout, "git");
        let git = block_on(host.execute(
            "op".to_string(),
            "/repo".to_string(),
            vec!["status".to_string()],
            Some(1_000_000),
            Some(false),
        ))
        .expect("execute");
        assert_eq!(git.stdout, "op /repo status");
        assert_eq!(
            block_on(host.resolve_commit("/repo".to_string(), "HEAD".to_string())).expect("commit"),
            "HEAD@/repo"
        );
        let inner = block_on(host.remotes("/repo".to_string())).expect("remotes");
        assert_eq!(block_on(inner).expect("inner"), json!({"cwd": "/repo"}));
        assert_eq!(
            block_on(host.read_config_value("/repo".to_string(), "user.name".to_string()))
                .expect("config"),
            Some("/repo:user.name".to_string())
        );
        assert_eq!(
            block_on(host.resolve_primary_remote_name("/repo".to_string())).expect("primary"),
            "origin"
        );
        assert_eq!(
            block_on(host.ensure_remote(
                "/repo".to_string(),
                "upstream".to_string(),
                "https://example.com/repo.git".to_string(),
            ))
            .expect("ensure"),
            "upstream"
        );
        assert_eq!(
            block_on(host.list_local_branch_names("/repo".to_string())).expect("branches"),
            vec!["main".to_string()]
        );
        let branch = SourceControlGitRemoteBranch {
            cwd: "/repo".to_string(),
            remote_name: "origin".to_string(),
            remote_branch: "main".to_string(),
        };
        block_on(host.fetch_remote_branch(branch.clone(), "main".to_string())).expect("fetch");
        block_on(host.fetch_remote_tracking_branch(branch.clone())).expect("tracking");
        block_on(host.set_branch_upstream(branch, "main".to_string())).expect("upstream");
        block_on(host.create_branch("/repo".to_string(), "main".to_string(), "HEAD".to_string()))
            .expect("create");
        block_on(host.write_config_value(
            "/repo".to_string(),
            "user.name".to_string(),
            "Test".to_string(),
        ))
        .expect("write");
        assert_eq!(
            block_on(host.switch_ref(json!({"cwd": "/repo", "refName": "main"}))).expect("switch"),
            json!({"cwd": "/repo", "refName": "main"})
        );
    }
}
