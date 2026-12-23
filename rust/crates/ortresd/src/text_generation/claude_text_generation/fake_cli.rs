//! A CLI played in memory: what `writeFakeCli` scripts do for the TypeScript tests.

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::future::{BoxFuture, FutureExt as _, Shared};
use futures::stream::{self, BoxStream};
use ortres_provider::provider_core::server_text_generation_operations::BranchNames;
use serde_json::Value;
use tokio::sync::{Notify, watch};

use super::CliTextGenerationServices;
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

#[derive(Debug, Clone)]
pub struct Invocation {
    pub args: Vec<String>,
    pub cwd: String,
    pub env: HashMap<String, String>,
}

impl Invocation {
    pub fn is_mcp_list(&self) -> bool {
        ["mcp", "list"]
            .iter()
            .all(|word| self.args.iter().any(|arg| arg == word))
    }

    pub fn value_after(&self, flag: &str) -> Option<&str> {
        let index = self.args.iter().position(|arg| arg == flag)?;
        self.args.get(index + 1).map(String::as_str)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

pub fn fail(message: &str, exit_code: i32) -> Reply {
    Reply {
        stderr: format!("{message}\n"),
        exit_code,
        ..Reply::default()
    }
}

/// Answers one run from its command line and stdin; `None` never exits.
pub type Script = Arc<dyn Fn(&Invocation, &str) -> Option<Reply> + Send + Sync>;

pub struct FakeCli {
    script: Script,
    pub started: Arc<Notify>,
    pub ended: Arc<Notify>,
}

impl FakeCli {
    pub fn new(script: Script) -> Self {
        Self {
            script,
            started: Arc::default(),
            ended: Arc::default(),
        }
    }
}

struct FakeProcess {
    stdin: watch::Sender<Option<String>>,
    reply: Shared<BoxFuture<'static, Reply>>,
    ended: Arc<Notify>,
}

/// Dropping the handle is what ends a real child.
impl Drop for FakeProcess {
    fn drop(&mut self) {
        self.ended.notify_one();
    }
}

impl ChildProcessSpawner for FakeCli {
    fn spawn(
        &self,
        _command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        _extend_env: bool,
        _shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        let invocation = Invocation {
            args,
            cwd: cwd.unwrap_or_default(),
            env: env.unwrap_or_default(),
        };
        let script = Arc::clone(&self.script);
        let (stdin, mut received) = watch::channel(None::<String>);
        let reply = async move {
            let input = if invocation.is_mcp_list() {
                String::new()
            } else {
                match received.wait_for(Option::is_some).await {
                    Ok(input) => input.clone().unwrap_or_default(),
                    Err(_) => String::new(),
                }
            };
            match script(&invocation, &input) {
                Some(reply) => reply,
                None => futures::future::pending().await,
            }
        };
        let process = FakeProcess {
            stdin,
            reply: reply.boxed().shared(),
            ended: Arc::clone(&self.ended),
        };
        self.started.notify_one();
        Box::pin(async move { Ok(Arc::new(process) as Arc<dyn ChildProcessHandle>) })
    }
}

impl ChildProcessHandle for FakeProcess {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        let reply = self.reply.clone();
        stream::once(async move { Ok(reply.await.stdout.into_bytes()) }).boxed()
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        let reply = self.reply.clone();
        stream::once(async move { Ok(reply.await.stderr.into_bytes()) }).boxed()
    }

    fn write_stdin(&self, input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        self.stdin
            .send_replace(Some(String::from_utf8_lossy(&input).into_owned()));
        Box::pin(async { Ok(()) })
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        let reply = self.reply.clone();
        Box::pin(async move { Ok(reply.await.exit_code) })
    }
}

/// Every branch name in these tests is already in its final form.
struct PlainBranchNames;

impl BranchNames for PlainBranchNames {
    fn format_generated_branch_name(&self, raw: &str, _naming: Option<&Value>) -> String {
        raw.to_string()
    }

    fn sanitize_feature_branch_name(&self, raw: &str) -> String {
        raw.to_string()
    }
}

pub fn services(cli: FakeCli, attachments_dir: &str) -> CliTextGenerationServices {
    CliTextGenerationServices {
        spawner: Arc::new(cli),
        attachments_dir: attachments_dir.to_string(),
        branch_names: Arc::new(PlainBranchNames),
    }
}

/// An environment whose PATH finds no installed CLI, so the arguments reach the spawner as given.
pub fn environment() -> Vec<(String, String)> {
    vec![("PATH".to_string(), String::new())]
}

pub fn current_directory() -> String {
    std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}
