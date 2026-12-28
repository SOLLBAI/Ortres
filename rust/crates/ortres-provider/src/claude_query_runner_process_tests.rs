//! The "Claude CLI process" cases of `ClaudeAgentSdkQueryRunner.test.ts` that go through the
//! runner. A leftover job holds a FIFO open; its death ends the FIFO's reader without polling.

use std::collections::HashMap;
use std::future::Future;
use std::io::Read as _;
use std::path::PathBuf;
use std::pin::Pin;

use ortres_shared::agent_scope::AgentScopeCommand;
use pretty_assertions::assert_eq;
use tokio::sync::{mpsc, oneshot};

use super::*;
use crate::claude_process::{ProcessTableFuture, ProcessTableReader, PsProcessTable};

const LIMIT: Duration = Duration::from_secs(30);
/// Starts a job outside the CLI's process group, and goes on once it is outside: a job still in
/// the group dies with it, before anything reads the process table for it.
const OWN_GROUP_JOB: &str = r#"dir=$(dirname "$0")
mkfifo "$dir/moved"
perl -e 'setpgrp(0, 0); open(my $moved, ">", shift) or die; close($moved); exec @ARGV' \
  "$dir/moved" sleep 600 > "$dir/alive" &
echo $! > "$dir/leftover.pid"
read -r _ < "$dir/moved""#;

/// `fakeClaudeCli`; dropping it stops the job it left.
struct FakeClaude {
    dir: tempfile::TempDir,
}

impl FakeClaude {
    fn new(script: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("claude");
        crate::test_program::write_program(&cli, format!("#!/bin/sh\n{script}\n"));
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn fifo(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        path
    }

    /// When a writer opened the FIFO, and what it had read once the last one closed it.
    fn read_fifo(&self, name: &str) -> (oneshot::Receiver<()>, oneshot::Receiver<String>) {
        let path = self.fifo(name);
        let (opened, on_opened) = oneshot::channel();
        let (closed, on_closed) = oneshot::channel();
        std::thread::spawn(move || {
            let mut file = std::fs::File::open(path).unwrap();
            let _ = opened.send(());
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            let _ = closed.send(text);
        });
        (on_opened, on_closed)
    }
}

impl Drop for FakeClaude {
    fn drop(&mut self) {
        let pid = std::fs::read_to_string(self.path("leftover.pid")).unwrap_or_default();
        if pid.trim().parse::<u32>().is_ok_and(|pid| pid > 1) {
            let _ = std::process::Command::new("kill")
                .arg(pid.trim())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(LIMIT, future)
        .await
        .expect("the CLI answers in time")
}

fn track_nothing() -> TrackAgent {
    Arc::new(|| Box::new(|| ()))
}

fn layer_input(agent_scope: Arc<dyn AgentScopeShape>) -> ClaudeQueryRunnerLayerInput {
    ClaudeQueryRunnerLayerInput {
        history: Arc::new(no_worker()),
        host_environment: std::env::vars().collect(),
        agent_scope,
        protocol_logger_for: None,
        get_subagent_messages: Arc::new(|_, _, _| {
            async { Err("not looked up".to_owned()) }.boxed()
        }),
        log_warning: Arc::new(|_, _| ()),
        provider_processes: None,
        track_agent: track_nothing(),
    }
}

fn real_query_runner() -> ClaudeAgentSdkQueryRunner<ClaudeProcess> {
    layer_query_runner(layer_input(Arc::new(AgentScope)))
}

async fn open_fake_cli(
    runner: &ClaudeAgentSdkQueryRunner<ClaudeProcess>,
    cli: &FakeClaude,
) -> ClaudeAgentSdkQuerySession {
    let options = json!({
        "sessionId": "native-session-fake-cli",
        "model": "claude-sonnet-4-6",
        "tools": [],
        "permissionMode": "default",
        "pathToClaudeCodeExecutable": cli.path("claude").to_string_lossy(),
    });
    runner
        .open(&ClaudeAgentSdkQueryOpenInput {
            options: options.as_object().unwrap().clone(),
            thread_id: "thread-fake-cli".to_owned(),
            provider_session_id: "session-fake-cli".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap_or_else(|error| panic!("{}", error.cause))
}

/// `AgentScope` that names a unit without a wrapper, and tells which unit it stopped.
struct NamedScope(mpsc::UnboundedSender<String>);

impl AgentScopeShape for NamedScope {
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        name: String,
        thread_id: Option<String>,
        _env: Option<HashMap<String, String>>,
        _survives_restart: Option<bool>,
        _shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
        assert_eq!(name, "claude");
        assert_eq!(thread_id.as_deref(), Some("thread-fake-cli"));
        Box::pin(std::future::ready(AgentScopeCommand {
            command,
            args,
            unit: Some("t3code-claude-test.scope".to_owned()),
        }))
    }

    fn oom_killed(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        AgentScope.oom_killed(thread_id)
    }

    fn stop(&self, unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let _ = self.0.send(unit);
        Box::pin(std::future::ready(()))
    }

    fn kill(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        AgentScope.kill(thread_id)
    }

    fn clear(&self, thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        AgentScope.clear(thread_id)
    }
}

// ClaudeAgentSdkQueryRunner.test.ts:652 "stops what the CLI left running when the session closes"
#[tokio::test]
async fn stops_what_the_cli_left_running_when_the_session_closes() {
    let cli = FakeClaude::new(
        r#"dir=$(dirname "$0")
sleep 600 > "$dir/alive" &
echo $! > "$dir/leftover.pid"
cat > /dev/null"#,
    );
    let (started, stopped) = cli.read_fifo("alive");
    let (units, mut stopped_units) = mpsc::unbounded_channel();
    let runner = layer_query_runner(layer_input(Arc::new(NamedScope(units))));
    let session = open_fake_cli(&runner, &cli).await;
    within(started).await.unwrap();
    session.close().await;
    within(stopped).await.unwrap();
    assert_eq!(
        within(stopped_units.recv()).await.as_deref(),
        Some("t3code-claude-test.scope")
    );
}

// ClaudeAgentSdkQueryRunner.test.ts:700 "stops a job the CLI started in its own process group when
// the session closes"
#[tokio::test]
async fn stops_a_job_in_its_own_process_group_when_the_session_closes() {
    let cli = FakeClaude::new(&format!("{OWN_GROUP_JOB}\ncat > /dev/null"));
    let (started, stopped) = cli.read_fifo("alive");
    let session = open_fake_cli(&real_query_runner(), &cli).await;
    within(started).await.unwrap();
    session.close().await;
    within(stopped).await.unwrap();
}

// ClaudeAgentSdkQueryRunner.test.ts:733 "stops a job the CLI started in its own process group when
// the CLI exits"
#[tokio::test]
async fn stops_a_job_in_its_own_process_group_when_the_cli_exits() {
    let cli = FakeClaude::new(&format!("{OWN_GROUP_JOB}\nsleep 3"));
    let (_started, stopped) = cli.read_fifo("alive");
    let _session = open_fake_cli(&real_query_runner(), &cli).await;
    within(stopped).await.unwrap();
}

struct CountingTable(Arc<AtomicUsize>);

impl ProcessTableReader for CountingTable {
    fn read(&self) -> ProcessTableFuture<'_> {
        self.0.fetch_add(1, Ordering::SeqCst);
        PsProcessTable.read()
    }
}

// ClaudeAgentSdkQueryRunner.test.ts:942 "reads the CLI's process tree once when its turn ends and
// not while it is idle"
#[tokio::test]
async fn reads_the_process_tree_once_when_the_turn_ends_and_not_while_idle() {
    let cli = FakeClaude::new(&format!(
        r#"while read -r line; do case "$line" in *'"type":"user"'*) break;; esac; done
{OWN_GROUP_JOB}
echo '{{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"native-session-fake-cli"}}'
read -r _ < "$dir/exit""#
    ));
    let (_started, stopped) = cli.read_fifo("alive");
    let exit = cli.fifo("exit");
    let listings = Arc::new(AtomicUsize::new(0));
    // Only the first poll and the read of the turn's end fall within this test.
    let poll = Arc::new(ClaudeDescendantPoll::with_reader(
        Arc::new(CountingTable(Arc::clone(&listings))),
        Duration::from_secs(600),
    ));
    let mut runner = real_query_runner();
    let spawn_poll = Arc::clone(&poll);
    runner.spawn = Arc::new(move |options, _| {
        let poll = Arc::clone(&spawn_poll);
        async move { ClaudeProcess::spawn(options, None, &poll).await }.boxed()
    });
    let session = open_fake_cli(&runner, &cli).await;
    session
        .offer(user_message("Start a job."), None)
        .await
        .unwrap();
    let mut messages = session.messages();
    within(async {
        while let Some(Ok(message)) = messages.next().await {
            if matches!(&message, ClaudeInbound::Message(message) if message["type"] == "result") {
                return;
            }
        }
        panic!("the turn has no result");
    })
    .await;
    // An idle CLI is left out of polls.
    assert!(!poll.has_live());
    let listings_at_turn_end = listings.load(Ordering::SeqCst);
    // The CLI exits on its own, so only the turn-end read can have recorded the job.
    tokio::task::spawn_blocking(move || std::fs::write(exit, "\n"))
        .await
        .unwrap()
        .unwrap();
    within(stopped).await.unwrap();
    // Here the turn-end read comes before the result is delivered, so the one more is the exit's.
    assert_eq!(listings.load(Ordering::SeqCst), listings_at_turn_end + 1);
}

async fn startup_failure_message(script: &str) -> String {
    let cli = FakeClaude::new(script);
    let session = open_fake_cli(&real_query_runner(), &cli).await;
    let error = within(first_error(&session)).await;
    failure_message(&error)
}

// ClaudeAgentSdkQueryRunner.test.ts:1036 "keeps other startup stderr out of the turn failure"
#[tokio::test]
async fn keeps_other_startup_stderr_out_of_the_turn_failure() {
    const ROOT_REFUSAL: &str = "--dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons";
    let surrounded = startup_failure_message(&format!(
        "printf '%s\\n' 'token=sk-private-123\n{ROOT_REFUSAL}\nat /home/private/settings.json' >&2\nexit 1"
    ))
    .await;
    assert!(surrounded.contains(ROOT_REFUSAL), "{surrounded}");
    assert!(!surrounded.contains("sk-private-123"));
    assert!(!surrounded.contains("/home/private"));

    let unknown = startup_failure_message("echo token=sk-private-123 >&2\nexit 1").await;
    assert!(!unknown.contains("sk-private-123"));
    // The exit status carries no private text and tells the user the CLI itself died.
    assert!(
        unknown.contains("Claude Code process exited with code 1"),
        "{unknown}"
    );

    let missing = startup_failure_message(
        "echo 'No conversation found with session ID: sk-private-123' >&2\nexit 1",
    )
    .await;
    assert!(
        missing.contains("could not find this conversation"),
        "{missing}"
    );
    assert!(!missing.contains("sk-private-123"));
}

// ClaudeAgentSdkQueryRunner.test.ts:1059 "names a resumed conversation Claude Code cannot find"
#[tokio::test]
async fn names_a_resumed_conversation_claude_code_cannot_find() {
    let missing = "No conversation found with session ID: native-session-fake-cli";
    let result = json!({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": true,
        "num_turns": 0,
        "duration_ms": 0,
        "duration_api_ms": 0,
        "total_cost_usd": 0,
        "usage": {},
        "modelUsage": {},
        "permission_denials": [],
        "errors": [missing],
        "session_id": "native-session-fake-cli",
        "uuid": "00000000-0000-4000-8000-000000000000",
    });
    let message = startup_failure_message(&format!(
        "printf '%s\\n' '{result}'\nprintf '%s\\n' '{missing}' >&2\nexit 1"
    ))
    .await;
    assert!(
        message.contains("could not find this conversation"),
        "{message}"
    );
}

// ClaudeAgentSdkQueryRunner.test.ts:1203 "marks the CLI's jobs with its thread and counts it as an
// agent until it exits"
#[tokio::test]
async fn marks_the_jobs_with_the_thread_and_counts_the_cli_until_it_exits() {
    let cli = FakeClaude::new(
        r#"dir=$(dirname "$0")
printf '%s' "$ORTRES_THREAD_ID" > "$dir/thread"
cat > /dev/null"#,
    );
    let (_opened, thread) = cli.read_fifo("thread");
    let running_agents = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&running_agents);
    let (released, mut on_released) = mpsc::unbounded_channel();
    let runner = layer_query_runner(ClaudeQueryRunnerLayerInput {
        track_agent: Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            let count = Arc::clone(&count);
            let released = released.clone();
            Box::new(move || {
                count.fetch_sub(1, Ordering::SeqCst);
                let _ = released.send(());
            })
        }),
        ..layer_input(Arc::new(AgentScope))
    });
    let session = open_fake_cli(&runner, &cli).await;
    assert_eq!(within(thread).await.unwrap(), "thread-fake-cli");
    assert_eq!(running_agents.load(Ordering::SeqCst), 1);
    session.close().await;
    within(on_released.recv()).await.unwrap();
    assert_eq!(running_agents.load(Ordering::SeqCst), 0);
}

/// A history worker that writes `stdout` and `stderr`, and exits with `code`.
fn fake_worker(script: &str) -> (FakeClaude, ClaudeHistoryWorkerHost) {
    let worker = FakeClaude::new(script);
    let host = ClaudeHistoryWorkerHost {
        executable_path: worker.path("claude").to_string_lossy().into_owned(),
        is_executable: true,
        entry: String::new(),
    };
    (worker, host)
}

fn fork_input() -> ClaudeAgentSdkSessionForkInput {
    ClaudeAgentSdkSessionForkInput {
        session_id: FORK_SESSION_ID.to_owned(),
        options: json!({ "dir": "/repo", "upToMessageId": "m1" }),
        environment: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        thread_id: "thread-1".to_owned(),
        provider_session_id: "session-1".to_owned(),
    }
}

#[tokio::test]
async fn forks_through_the_history_worker_and_reports_its_failures() {
    let (worker, host) = fake_worker(
        r#"printf '%s\n' "$@" "$ELECTRON_RUN_AS_NODE" > "$(dirname "$0")/seen"
echo '{"sessionId":"forked-1","headMessageId":"m1"}'"#,
    );
    let mut harness = harness(Cli::default(), |_, _| Vec::new());
    harness.runner.history = Arc::new(host);
    assert_eq!(
        harness.runner.fork_session(&fork_input()).await.unwrap(),
        ClaudeSessionForkResult {
            session_id: "forked-1".to_owned(),
            head_message_id: Some("m1".to_owned()),
        }
    );
    assert_eq!(
        std::fs::read_to_string(worker.path("seen")).unwrap(),
        format!(
            "__claude-history\nforkSession\n{FORK_SESSION_ID}\n{{\"dir\":\"/repo\",\"upToMessageId\":\"m1\"}}\n1\n"
        )
    );
    assert_eq!(
        harness.seen.lock().unwrap().logged[1]["payload"],
        json!({ "type": "session.forked", "sessionId": "forked-1" })
    );

    for (script, failure) in [
        ("echo ' no such session ' >&2\nexit 1", "no such session"),
        ("exit 3", "Claude history worker exited with code 3."),
    ] {
        let (_worker, host) = fake_worker(script);
        harness.runner.history = Arc::new(host);
        let error = harness
            .runner
            .fork_session(&fork_input())
            .await
            .unwrap_err();
        assert_eq!(error.method, "forkSession");
        assert_eq!(error.cause.to_string(), failure);
    }
}

#[tokio::test]
async fn reads_settings_and_subagents_through_the_history_worker() {
    let (worker, host) = fake_worker(
        r#"printf '%s\n' "$2" "$3" "$4" "$CLAUDE_CONFIG_DIR" > "$(dirname "$0")/seen"
case "$2" in
  resolveSettings) echo '{"effective":{"model":"opus"},"sources":[]}' ;;
  *) echo '[{"type":"user"}]' ;;
esac"#,
    );
    let environment = vec![
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("CLAUDE_CONFIG_DIR".to_owned(), "/home/claude".to_owned()),
    ];
    let seen = || std::fs::read_to_string(worker.path("seen")).unwrap();

    let options = json!({ "settingSources": ["user"], "cwd": "/repo" });
    let settings = resolve_settings(&host, &options, &environment)
        .await
        .unwrap();
    assert_eq!(
        settings,
        json!({ "effective": { "model": "opus" }, "sources": [] })
    );
    assert_eq!(
        seen(),
        format!("resolveSettings\nnone\n{options}\n/home/claude\n")
    );

    let read = subagent_messages(Arc::new(host), environment);
    let options = json!({ "dir": "/repo", "limit": 1 });
    let messages = read(FORK_SESSION_ID.to_owned(), "agent-1".to_owned(), options).await;
    assert_eq!(messages, Ok(vec![json!({ "type": "user" })]));
    let options = json!({ "dir": "/repo", "limit": 1, "agentId": "agent-1" });
    assert_eq!(
        seen(),
        format!("getSubagentMessages\n{FORK_SESSION_ID}\n{options}\n/home/claude\n")
    );
}

#[tokio::test]
async fn only_a_forks_output_is_bounded() {
    let big = "head -c 9000000 /dev/zero | tr '\\000' ' '";
    let (_worker, host) = fake_worker(&format!("{big}\necho '[]'"));
    let environment = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
    let options = json!({});
    let read = |method| host.run(method, FORK_SESSION_ID, &options, &environment);
    assert!(read("getSessionMessages").await.is_ok());
    let error = read("forkSession").await.unwrap_err();
    assert!(
        error
            .cause
            .to_string()
            .contains("too much stdout (limit 8388608 bytes)")
    );
}
