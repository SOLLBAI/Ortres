#![cfg(test)]
#![allow(dead_code, clippy::type_complexity)]

//! `TestSourceControlHost`: answers `process.run` and `git.remotes` and nothing else.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;

use serde_json::{Value, json};

use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlGitRemoteBranch, SourceControlHost,
    SourceControlProcessInput, SourceControlProcessOutput,
};

type Run = Arc<
    dyn Fn(
            SourceControlProcessInput,
        ) -> BoxFuture<'static, Result<SourceControlProcessOutput, Value>>
        + Send
        + Sync,
>;

pub(crate) struct ProbeHost {
    pub run: Run,
    /// What `git.remotes` lists.
    pub remotes: Value,
    /// The server settings; a test changes them as Node would.
    pub settings: Arc<Mutex<Value>>,
}

pub(crate) fn output(stdout: String) -> SourceControlProcessOutput {
    SourceControlProcessOutput {
        exit_code: json!(0),
        stdout,
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: None,
        stderr_invalid_utf8: None,
    }
}

impl ProbeHost {
    /// Answers every command with its version, except those `fail` gives a `VcsError` for.
    pub(crate) fn versions(fail: fn(&str) -> Option<Value>) -> Self {
        Self {
            run: Arc::new(move |input| {
                let answer = match fail(&input.command) {
                    Some(cause) => Err(cause),
                    None => Ok(output(format!("{} version test\n", input.command))),
                };
                Box::pin(std::future::ready(answer))
            }),
            remotes: json!({ "remotes": [] }),
            settings: Arc::default(),
        }
    }
}

impl SourceControlHost for ProbeHost {
    fn get(&self) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
        let settings = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Box::pin(std::future::ready(Ok(settings)))
    }

    fn get_with_secrets(
        &self,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn update(&self, _: Value) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn run(
        &self,
        input: SourceControlProcessInput,
    ) -> Pin<Box<dyn Future<Output = Result<SourceControlProcessOutput, Value>> + Send + '_>> {
        (self.run)(input)
    }

    fn execute(
        &self,
        _: String,
        _: String,
        _: Vec<String>,
        _: Option<usize>,
        _: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<SourceControlGitOutput, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn resolve_commit(
        &self,
        _: String,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn remotes(
        &self,
        _: String,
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
        let remotes = self.remotes.clone();
        let list: Pin<Box<dyn Future<Output = Result<Value, Value>> + Send>> =
            Box::pin(std::future::ready(Ok(remotes)));
        Box::pin(std::future::ready(Ok(list)))
    }

    fn read_config_value(
        &self,
        _: String,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn resolve_primary_remote_name(
        &self,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn ensure_remote(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn list_local_branch_names(
        &self,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn fetch_remote_branch(
        &self,
        _: SourceControlGitRemoteBranch,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn fetch_remote_tracking_branch(
        &self,
        _: SourceControlGitRemoteBranch,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn set_branch_upstream(
        &self,
        _: SourceControlGitRemoteBranch,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn create_branch(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn write_config_value(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn switch_ref(
        &self,
        _: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, Value>> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}
