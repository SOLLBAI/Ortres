#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Every case of `ProjectSetupScriptRunner.test.ts`, then what that file leaves out: links,
//! finding the project, the settle trigger, errors and two runs for one worktree.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::{Notify, Semaphore};

use super::*;
use crate::project::project_service::ProjectCreateInput;
use crate::project::project_service::test_fixture::Fixture;
use crate::stale_while_revalidate::Clock as _;
use crate::stale_while_revalidate::tests::ManualClock;
use crate::workspace::restore_missing_worktree::WorktreeThread;

const THREAD_ID: &str = "thread-1";
const TERMINAL_ID: &str = "setup-setup";
const WORKTREE: &str = "/repo/.t3/worktrees/feature";
const READING: &str = "\r\n% \x1b[?2004h";

fn event(event_type: &str, fields: Value) -> Value {
    let mut event = json!({
        "threadId": THREAD_ID, "terminalId": TERMINAL_ID, "sequence": 1,
        "createdAt": "2026-01-01T00:00:00.000Z", "type": event_type,
    });
    for (name, value) in fields.as_object().unwrap() {
        event[name] = value.clone();
    }
    event
}

fn output(data: impl Into<String>) -> Value {
    event("output", json!({ "data": data.into() }))
}

fn activity(has_running_subprocess: bool, label: &str) -> Value {
    let fields = json!({ "hasRunningSubprocess": has_running_subprocess, "label": label });
    event("activity", fields)
}

/// A terminal's saved history.
type Session = String;

#[derive(Default)]
struct Terminals {
    listeners: Mutex<BTreeMap<u64, Listener>>,
    next_listener: AtomicU64,
    /// History of a session `open` starts.
    history: String,
    session: Mutex<Option<Session>>,
    opened_sessions: Mutex<Vec<Session>>,
    opens: Mutex<Vec<OpenInput>>,
    /// Every open waits for a permit when set, and says so on `opening`.
    hold_open: Option<Semaphore>,
    opening: Notify,
    open_error: Option<TerminalError>,
    /// `None` runs zsh.
    shell: Option<Result<String, TerminalError>>,
    writes: Mutex<Vec<String>>,
    wrote: Notify,
    write_error: Option<TerminalError>,
    close_error: Option<TerminalError>,
    /// Every close waits for a permit once set.
    hold_close: Mutex<Option<Arc<Semaphore>>>,
    close_calls: AtomicU64,
    closed: Mutex<Vec<String>>,
    closed_idle: Mutex<Vec<String>>,
    closing: Notify,
}

struct Unsubscribe(Arc<Terminals>, u64);

impl Drop for Unsubscribe {
    fn drop(&mut self) {
        self.0.listeners.lock().unwrap().remove(&self.1);
    }
}

impl Terminals {
    fn emit(&self, event: &Value) {
        // As the host does: listeners run under the lock.
        for listener in self.listeners.lock().unwrap().values() {
            listener(event);
        }
    }

    fn listener_count(&self) -> usize {
        self.listeners.lock().unwrap().len()
    }

    fn writes(&self) -> Vec<String> {
        self.writes.lock().unwrap().clone()
    }

    async fn take_write(&self) -> String {
        loop {
            let wrote = self.wrote.notified();
            if let Some(data) = pop_front(&self.writes) {
                return data;
            }
            wrote.await;
        }
    }
}

fn pop_front<T>(items: &Mutex<Vec<T>>) -> Option<T> {
    let mut items = items.lock().unwrap();
    (!items.is_empty()).then(|| items.remove(0))
}

impl TerminalManager for Arc<Terminals> {
    fn open(&self, input: OpenInput) -> BoxFuture<'_, Result<Value, TerminalError>> {
        Box::pin(async move {
            self.opens.lock().unwrap().push(input);
            if let Some(hold) = &self.hold_open {
                self.opening.notify_one();
                hold.acquire().await.unwrap().forget();
            }
            if let Some(error) = &self.open_error {
                return Err(error.clone());
            }
            let mut session = self.session.lock().unwrap();
            let session = session.get_or_insert_with(|| self.history.clone());
            self.opened_sessions.lock().unwrap().push(session.clone());
            Ok(json!({ "history": session }))
        })
    }

    fn get_shell(&self, _thread_id: &str, _terminal_id: &str) -> Result<String, TerminalError> {
        self.shell
            .clone()
            .unwrap_or_else(|| Ok("/bin/zsh".to_owned()))
    }

    fn subscribe(&self, listener: Listener) -> TerminalSubscription {
        let id = self.next_listener.fetch_add(1, Ordering::SeqCst);
        self.listeners.lock().unwrap().insert(id, listener);
        Box::new(Unsubscribe(Arc::clone(self), id))
    }

    fn write(&self, input: &WriteInput) -> Result<(), TerminalError> {
        if let Some(error) = &self.write_error {
            return Err(error.clone());
        }
        self.writes.lock().unwrap().push(input.data.clone());
        self.wrote.notify_one();
        Ok(())
    }

    fn close<'a>(
        &'a self,
        _thread_id: &'a str,
        terminal_id: &'a str,
    ) -> BoxFuture<'a, Result<(), TerminalError>> {
        Box::pin(async move {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            let hold = self.hold_close.lock().unwrap().clone();
            if let Some(hold) = hold {
                hold.acquire().await.unwrap().forget();
            }
            if let Some(error) = &self.close_error {
                return Err(error.clone());
            }
            *self.session.lock().unwrap() = None;
            self.closed.lock().unwrap().push(terminal_id.to_owned());
            self.emit(&event("closed", json!({ "terminalId": terminal_id })));
            self.closing.notify_one();
            Ok(())
        })
    }

    fn close_idle<'a>(&'a self, _thread_id: &'a str, terminal_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.closed_idle
                .lock()
                .unwrap()
                .push(terminal_id.to_owned());
        })
    }
}

fn not_running() -> TerminalError {
    TerminalError::NotRunning {
        thread_id: THREAD_ID.to_owned(),
        terminal_id: TERMINAL_ID.to_owned(),
    }
}

fn setup_script(command: &str) -> ProjectScript {
    serde_json::from_value(json!({
        "id": "setup", "name": "Setup", "command": command, "icon": "configure",
        "runOnWorktreeCreate": true,
    }))
    .unwrap()
}

/// The runner over fake terminals, and what the tests look at behind it.
struct Harness {
    runner: ProjectSetupScriptRunner,
    terminals: Arc<Terminals>,
    clock: ManualClock,
    fixture: Fixture,
    projects: Arc<ProjectService>,
    output_lines: Arc<Mutex<Vec<String>>>,
    input: ProjectSetupScriptRunnerInput,
}

fn harness(terminals: Terminals, command: &str) -> Harness {
    harness_of(terminals, command, Ok(None))
}

fn harness_of(
    terminals: Terminals,
    command: &str,
    thread: Result<Option<WorktreeThread>, Value>,
) -> Harness {
    let terminals = Arc::new(terminals);
    let clock = ManualClock::new();
    let fixture = Fixture::new();
    let projects = Arc::new(fixture.service());
    let output_lines = Arc::new(Mutex::new(Vec::new()));
    let runner = make(ProjectSetupScriptRunnerDeps {
        projects: Arc::clone(&projects),
        get_thread_shell: Arc::new(move |_| Box::pin(std::future::ready(thread.clone()))),
        terminal_manager: Arc::new(Arc::clone(&terminals)),
        server_settings: Arc::clone(&fixture.settings) as Arc<dyn ServerSettingsService>,
        uuid_v4: Arc::new(random_uuid_v4),
        now: {
            let clock = clock.clone();
            Arc::new(move || i64::try_from(clock.now_nanos() / 1_000_000).unwrap())
        },
        sleep: {
            let clock = clock.clone();
            Arc::new(move |duration| {
                Box::pin(clock.sleep_until(clock.now_nanos() + duration.as_nanos()))
            })
        },
    });
    let on_output_line: OnOutputLine = {
        let lines = Arc::clone(&output_lines);
        Arc::new(move |line: &str| lines.lock().unwrap().push(line.to_owned()))
    };
    Harness {
        runner,
        terminals,
        clock,
        fixture,
        projects,
        output_lines,
        input: ProjectSetupScriptRunnerInput {
            thread_id: THREAD_ID.to_owned(),
            worktree_path: WORKTREE.to_owned(),
            observe_completion: Some(ObserveCompletion {
                on_output_line: Some(on_output_line),
            }),
            project: Some(ProjectSetupScriptProject {
                id: "project-1".to_owned(),
                workspace_root: "/repo".to_owned(),
                scripts: vec![setup_script(command)],
            }),
            ..ProjectSetupScriptRunnerInput::default()
        },
    }
}

type Completion = BoxFuture<'static, ProjectSetupScriptCompletion>;

impl Harness {
    async fn run(&self) -> Result<ProjectSetupScriptRunnerResult, ProjectSetupScriptRunnerError> {
        self.runner.run_for_thread(self.input.clone()).await
    }

    async fn started(&self) -> ProjectSetupScriptRunnerResultStarted {
        match self.run().await {
            Ok(ProjectSetupScriptRunnerResult::Started(started)) => started,
            Ok(_) => panic!("setup did not start"),
            Err(error) => panic!("setup failed: {error:?}"),
        }
    }

    async fn error(&self) -> ProjectSetupScriptRunnerError {
        match self.run().await {
            Ok(_) => panic!("setup did not fail"),
            Err(error) => error,
        }
    }

    async fn completion(&self) -> Completion {
        self.started()
            .await
            .completion
            .expect("setup did not start an observed run")
    }

    /// `TestClock.adjust`, second by second.
    async fn adjust(&self, seconds: u64) {
        run_tasks().await;
        for _ in 0..seconds {
            self.clock.advance(Duration::from_secs(1));
            run_tasks().await;
        }
    }

    fn take_output_lines(&self) -> Vec<String> {
        std::mem::take(&mut *self.output_lines.lock().unwrap())
    }
}

/// The fakes never wait for I/O, so every task blocks on the clock or an event within a few polls.
async fn run_tasks() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// The sentinel in `written`: its prefix, 32 hexadecimal digits and a colon.
fn sentinel_of(written: &str) -> String {
    let start = written.find("__T3_SETUP_DONE___").unwrap();
    let end = start + written[start..].find(':').unwrap();
    let token = &written[start + "__T3_SETUP_DONE___".len()..end];
    assert_eq!(token.len(), 32);
    assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    written[start..=end].to_owned()
}

fn environment(input: &OpenInput) -> BTreeMap<String, String> {
    input.env.clone().unwrap().into_iter().collect()
}

#[tokio::test]
async fn keeps_setup_scripts_independent_of_the_interactive_shell_preference() {
    let harness = harness(Terminals::default(), "vp i");
    let _started = harness.started().await;
    let opens = harness.terminals.opens.lock().unwrap();
    assert_eq!(environment(&opens[0])["ORTRES_TERMINAL_SHELL"], "");
}

#[tokio::test]
async fn writes_immediately_when_the_spawned_fallback_is_powershell() {
    let shell = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
    let terminals = Terminals {
        shell: Some(Ok(shell.to_owned())),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let _started = harness.started().await;
    let submitted = harness.terminals.take_write().await;
    let sentinel = sentinel_of(&submitted);
    assert_eq!(
        submitted,
        format!(
            " $global:LASTEXITCODE = $null; & {{\rvp i\r}}; if ($null -ne $LASTEXITCODE) {{ $__t3c = $LASTEXITCODE }} elseif ($?) {{ $__t3c = 0 }} else {{ $__t3c = 1 }}; Write-Host \"{sentinel}$__t3c\"\r"
        )
    );
    assert!(!submitted.contains("\x1b[200~"));
}

#[tokio::test]
async fn types_an_escaped_nushell_wrapper_once_its_line_editor_starts() {
    let command =
        "print \"quoted\"; print 'C:\\tools'; print \"$env.PATH\"\nexit 7 # comment\r\n\t";
    let escaped = r#"print \"quoted\"; print 'C:\\tools'; print \"$env.PATH\"\u{a}exit 7 # comment\u{d}\u{a}\u{9}"#;
    let terminals = Terminals {
        shell: Some(Ok("/opt/homebrew/bin/nu".to_owned())),
        ..Terminals::default()
    };
    let harness = harness(terminals, command);
    let _started = harness.started().await;
    harness.adjust(1).await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
    harness.terminals.emit(&output("> \x1b[?2004h"));
    let written = harness.terminals.take_write().await;
    let sentinel = sentinel_of(&written);
    let run = r#"if $__t3f == null { $env.LAST_EXIT_CODE = 1 } else { try { [$"rm --permanent ($__t3f | to nuon)" "ESCAPED"] | str join (char newline) | save --force --raw $__t3f; ^$nu.current-exe --login --commands $"cd $env.ORTRES_WORKTREE_PATH; source ($__t3f | to nuon)" } catch {|e| if $e != null and $e.exit_code? == null { print -e $e.msg }; if $env.LAST_EXIT_CODE == 0 { $env.LAST_EXIT_CODE = 1 } } }"#;
    let expected = [
        "$env.LAST_EXIT_CODE = 0",
        "let __t3f = try { mktemp --tmpdir-path $env.ORTRES_WORKTREE_PATH --suffix .nu .t3-setup-XXXXXXXX } catch {|e| print -e $e.msg; null }",
        &run.replace("ESCAPED", escaped),
        "let __t3c = $env.LAST_EXIT_CODE",
        "try { if $__t3f != null and ($__t3f | path exists) { rm --permanent $__t3f } } catch {|e| print -e $e.msg }",
        &r#"print $"\nSENTINEL($__t3c)""#.replace("SENTINEL", &sentinel),
    ];
    assert_eq!(written, format!(" {}\r", expected.join("; ")));
}

#[tokio::test]
async fn replaces_a_surviving_setup_shell_and_types_only_once_the_line_editor_starts() {
    let terminals = Terminals {
        session: Mutex::new(Some("previous setup in the deleted checkout".to_owned())),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let started = harness.started().await;
    let terminals = &harness.terminals;
    assert_eq!(started.terminal_id, TERMINAL_ID);
    assert_eq!(*terminals.opened_sessions.lock().unwrap(), [""]);

    terminals.emit(&output("Missing Node.\r\nInstall it? [y/N]: "));
    terminals.emit(&activity(true, "fnm"));
    harness.adjust(60).await;
    assert_eq!(terminals.writes(), Vec::<String>::new());
    assert_eq!(
        harness.take_output_lines(),
        ["Missing Node.", "Install it? [y/N]:"]
    );

    terminals.emit(&activity(false, "zsh"));
    terminals.emit(&output(READING));
    let command = terminals.take_write().await;
    assert!(command.contains("vp i"));
    let sentinel = sentinel_of(&command);
    terminals.emit(&output(format!("{sentinel}0\r\n% ")));
    let completion = started.completion.unwrap().await;
    assert_eq!(
        completion,
        ProjectSetupScriptCompletion {
            exit_code: Some(0),
            duration_ms: 60_000
        }
    );
    assert_eq!(*terminals.closed_idle.lock().unwrap(), [TERMINAL_ID]);
    assert_eq!(terminals.listener_count(), 0);
}

#[tokio::test]
async fn drops_whole_escape_sequences_from_output_lines() {
    let harness = harness(Terminals::default(), "vp i");
    let _started = harness.started().await;
    harness.terminals.emit(&output(
        "\x1b7\x1b[24;0fProgress: [ 40%]\x1b8\r\n\x1b%G\x1b#8\x1b[4:3mdone\x1bM\r\n",
    ));
    assert_eq!(harness.take_output_lines(), ["Progress: [ 40%]", "done"]);
}

#[tokio::test]
async fn keeps_emoji_whole_when_capping_a_long_output_line_or_partial_line_buffer() {
    let harness = harness(Terminals::default(), "vp i");
    let _started = harness.started().await;
    let terminals = &harness.terminals;
    terminals.emit(&output(format!("x{}\r\n", "🙂".repeat(250))));
    terminals.emit(&output(format!("{}x", "🙂".repeat(2_100))));
    terminals.emit(&output("\r\n"));
    let expected = [format!("x{}", "🙂".repeat(199)), "🙂".repeat(200)];
    assert_eq!(harness.take_output_lines(), expected);
}

#[tokio::test]
async fn types_into_a_quiet_shell_that_has_no_line_editor() {
    let command = "printf '%s\\n' 'setup-ready'\n".repeat(120);
    let harness = harness(Terminals::default(), &command);
    let _started = harness.started().await;
    harness.adjust(2).await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
    harness.adjust(1).await;
    let submitted = harness.terminals.take_write().await;
    assert!(submitted.contains("setup-ready"));
    assert!(!submitted.contains("\x1b[200~"));
}

#[tokio::test]
async fn ignores_line_editor_state_restored_from_an_earlier_shell() {
    let terminals = Terminals {
        history: format!("old run{READING}"),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let _started = harness.started().await;
    harness.terminals.emit(&activity(true, "fnm"));
    harness.adjust(60).await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
}

#[tokio::test]
async fn forgets_a_busy_startup_child_when_the_shell_restarts() {
    let harness = harness(Terminals::default(), "vp i");
    let _started = harness.started().await;
    harness.terminals.emit(&activity(true, "fnm"));
    harness.adjust(60).await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
    harness
        .terminals
        .emit(&event("restarted", json!({ "snapshot": {} })));
    // The restart lands inside a quiet window, so the next full window decides.
    harness.adjust(6).await;
    assert!(harness.terminals.take_write().await.contains("vp i"));
}

#[tokio::test]
async fn stops_pending_setup_when_cancelled_during_opening() {
    let terminals = Terminals {
        hold_open: Some(Semaphore::new(0)),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let terminals = &harness.terminals;
    {
        let mut start = Box::pin(harness.run());
        tokio::select! {
            _ = &mut start => panic!("the terminal opened"),
            () = terminals.opening.notified() => {}
        }
        assert_eq!(terminals.listener_count(), 2);
    }
    assert_eq!(terminals.listener_count(), 0);
    terminals.emit(&output(READING));
    harness.adjust(6).await;
    assert_eq!(terminals.writes(), Vec::<String>::new());
}

#[tokio::test]
async fn closes_a_terminal_that_opens_after_its_setup_was_cancelled() {
    let terminals = Terminals {
        hold_open: Some(Semaphore::new(0)),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let terminals = &harness.terminals;
    {
        let mut start = Box::pin(harness.run());
        tokio::select! {
            _ = &mut start => panic!("the terminal opened"),
            () = terminals.opening.notified() => {}
        }
    }
    run_tasks().await;
    terminals.hold_open.as_ref().unwrap().add_permits(1);
    run_tasks().await;
    assert_eq!(terminals.opened_sessions.lock().unwrap().len(), 1);
    assert_eq!(*terminals.session.lock().unwrap(), None);
}

#[tokio::test]
async fn a_setup_cancelled_during_opening_leaves_the_terminal_of_the_next_one() {
    let terminals = Terminals {
        hold_open: Some(Semaphore::new(0)),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let terminals = &harness.terminals;
    let mut first = Box::pin(harness.run());
    tokio::select! {
        _ = &mut first => panic!("the terminal opened"),
        () = terminals.opening.notified() => {}
    }
    let opening = terminals.hold_open.as_ref().unwrap();
    let closing = Arc::new(Semaphore::new(0));
    *terminals.hold_close.lock().unwrap() = Some(Arc::clone(&closing));
    let close_calls = || terminals.close_calls.load(Ordering::SeqCst);
    let opens = || terminals.opens.lock().unwrap().len();
    let mut second = Box::pin(harness.started());
    assert!(futures::poll!(&mut second).is_pending());
    drop(first);
    run_tasks().await;
    // The terminal is closed while it still opens.
    assert_eq!(close_calls(), 2);
    assert!(futures::poll!(&mut second).is_pending());
    assert_eq!(opens(), 1);
    closing.add_permits(1);
    run_tasks().await;
    assert!(futures::poll!(&mut second).is_pending());
    assert_eq!(opens(), 1);
    // Then again, once it has opened.
    opening.add_permits(1);
    run_tasks().await;
    assert_eq!(close_calls(), 3);
    assert!(futures::poll!(&mut second).is_pending());
    assert_eq!(opens(), 1);
    // The next run has its turn only now: its own close and open.
    closing.add_permits(2);
    opening.add_permits(1);
    let _started = second.await;
    run_tasks().await;
    assert_eq!(close_calls(), 4);
    assert_eq!(terminals.opened_sessions.lock().unwrap().len(), 2);
    assert!(terminals.session.lock().unwrap().is_some());
}

#[tokio::test]
async fn stops_pending_setup_when_cancelled_during_completion() {
    let harness = harness(Terminals::default(), "vp i");
    let mut completion = harness.completion().await;
    let terminals = &harness.terminals;
    terminals.closed.lock().unwrap().clear();
    terminals.closing.notified().await;
    assert!(futures::poll!(&mut completion).is_pending());
    assert_eq!(terminals.listener_count(), 2);
    drop(completion);
    assert_eq!(terminals.listener_count(), 0);
    terminals.emit(&output(READING));
    terminals.closing.notified().await;
    assert_eq!(*terminals.closed.lock().unwrap(), [TERMINAL_ID]);
    harness.adjust(6).await;
    assert_eq!(terminals.writes(), Vec::<String>::new());
}

#[tokio::test]
async fn does_not_type_into_a_shell_that_exits_during_startup_before_shell_lookup() {
    let terminals = Terminals {
        shell: Some(Err(not_running())),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    assert_eq!(harness.completion().await.await.exit_code, None);
    harness.adjust(60).await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
    assert_eq!(harness.terminals.listener_count(), 0);
}

#[tokio::test]
async fn does_not_type_into_a_shell_that_exits_during_startup() {
    let harness = harness(Terminals::default(), "vp i");
    let completion = harness.completion().await;
    let exited = event("exited", json!({ "exitCode": 1, "exitSignal": null }));
    harness.terminals.emit(&exited);
    assert_eq!(completion.await.exit_code, None);
    harness.adjust(60).await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
    assert_eq!(harness.terminals.listener_count(), 0);
    // Only a run that ended well has its terminal closed.
    assert_eq!(
        *harness.terminals.closed_idle.lock().unwrap(),
        Vec::<String>::new()
    );
}

#[cfg(unix)]
struct ObservedSetup {
    submitted: String,
    shell_input: String,
    lines: Vec<String>,
    exit_code: Option<i64>,
}

#[cfg(unix)]
fn bash(script: &str) -> std::process::Output {
    std::process::Command::new("/bin/bash")
        .args(["--noprofile", "--norc", "-c", script])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .unwrap()
}

#[cfg(unix)]
async fn run_observed_setup(command: &str) -> ObservedSetup {
    let harness = harness(Terminals::default(), command);
    let completion = harness.completion().await;
    let terminals = &harness.terminals;
    terminals.emit(&output("\x1b[?2004h"));
    let submitted = terminals.take_write().await;
    let shell_input = submitted
        .replacen("\x1b[200~", "", 1)
        .replacen("\x1b[201~", "", 1);
    // Enter becomes a newline at the terminal boundary; the assertions on `submitted` cover
    // line-editor submissions and canonical TTY limits that bash -c bypasses.
    let child = bash(&shell_input.replace('\r', "\n"));
    terminals.emit(&output(format!("{submitted}\n")));
    let printed = [child.stdout, child.stderr].concat();
    terminals.emit(&output(String::from_utf8(printed).unwrap()));
    terminals.emit(&event("closed", json!({})));
    ObservedSetup {
        submitted,
        shell_input,
        lines: harness.take_output_lines(),
        exit_code: completion.await.exit_code,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn submits_one_line_while_preserving_multiline_shell_syntax_and_literal_text() {
    let command = [
        r#"printf '%s\n' "it's ready" 'literal \n $(printf wrong) `printf wrong` café'"#,
        "cat <<'END'",
        r"$literal \path 雪",
        "END",
        r"printf '%s\n' done # trailing comment",
    ];
    let result = run_observed_setup(&command.join("\r\n")).await;
    let line = result.submitted.strip_suffix('\r').unwrap();
    assert!(!line.contains(['\r', '\n']));
    assert_eq!(
        result.lines,
        [
            "it's ready",
            r"literal \n $(printf wrong) `printf wrong` café",
            r"$literal \path 雪",
            "done",
        ]
    );
    assert_eq!(result.exit_code, Some(0));
}

#[cfg(unix)]
#[tokio::test]
async fn completes_long_scripts_without_exceeding_canonical_terminal_line_limits() {
    let expected: Vec<String> = (0..120)
        .map(|index| format!(r"line-{index}: café 雪 'quoted' \path"))
        .collect();
    let command: Vec<String> = (expected.iter())
        .map(|line| format!(r#"printf '%s\n' "{}""#, line.replace('\\', r"\\")))
        .collect();
    let command = command.join("\n");
    assert!(command.len() > 4_096);

    let result = run_observed_setup(&command).await;
    assert_eq!(result.lines, expected);
    assert_eq!(result.exit_code, Some(0));
    assert!(result.submitted.starts_with(" \x1b[200~"));
    assert!(result.submitted.ends_with("\x1b[201~\r"));
    assert!(!result.submitted[..result.submitted.len() - 1].contains('\r'));
    for line in result.shell_input[..result.shell_input.len() - 1].split('\n') {
        assert!(line.len() < 1_024);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn preserves_a_trailing_backslash_newline_even_when_losing_it_would_still_exit_zero() {
    let result = run_observed_setup("printf '%s\\n' direct\\\n").await;
    assert_eq!(result.lines, ["direct"]);
    assert_eq!(result.exit_code, Some(0));
}

#[cfg(unix)]
#[tokio::test]
async fn reports_a_nonzero_completion_for_an_explicit_exit() {
    assert_eq!(run_observed_setup("exit 7").await.exit_code, Some(7));
}

/// The TypeScript case expects 2, which macOS's bash 3.2 does not exit with: the expected code is
/// what this machine's bash gives a syntax error in `eval`.
#[cfg(unix)]
#[tokio::test]
async fn reports_a_nonzero_completion_for_a_syntax_error() {
    let expected =
        bash(r#"( eval "if then" ) 2>/dev/null; printf '%s ' "$?" "${BASH_VERSINFO[0]}""#);
    let expected = String::from_utf8(expected.stdout).unwrap();
    let (code, version) = expected.trim_end().split_once(' ').unwrap();
    let code: i64 = code.parse().unwrap();
    assert_ne!(code, 0);
    if version != "3" {
        assert_eq!(code, 2);
    }
    assert_eq!(run_observed_setup("if then").await.exit_code, Some(code));
}

fn thread_with(link_origin: Option<Value>) -> WorktreeThread {
    WorktreeThread {
        id: THREAD_ID.to_owned(),
        project_id: "project-1".to_owned(),
        worktree_path: Some(WORKTREE.to_owned()),
        branch: None,
        link_origin,
    }
}

#[tokio::test]
async fn runs_nothing_for_a_thread_a_link_below_full_access_started() {
    for (access, runs) in [("supervised", false), ("full-access", true)] {
        let origin = json!({ "sessionId": "s", "label": "Laptop", "access": access });
        let thread = Ok(Some(thread_with(Some(origin))));
        let harness = harness_of(Terminals::default(), "vp i", thread);
        let result = harness.run().await.unwrap();
        let started = matches!(result, ProjectSetupScriptRunnerResult::Started(_));
        assert_eq!(started, runs);
        let skipped = matches!(result, ProjectSetupScriptRunnerResult::SkippedForLink);
        assert_eq!(skipped, !runs);
        assert_eq!(
            harness.terminals.opens.lock().unwrap().len(),
            usize::from(runs)
        );
    }
}

#[tokio::test]
async fn runs_nothing_when_the_thread_cannot_be_read() {
    let harness = harness_of(Terminals::default(), "vp i", Err(json!("disk I/O error")));
    let error = harness.error().await;
    assert_eq!(error.tag(), "ProjectSetupScriptOperationError");
    assert_eq!(
        error.message(),
        "Project setup script operation 'readThread' failed for thread 'thread-1' in '/repo/.t3/worktrees/feature'."
    );
    assert_eq!(harness.terminals.opens.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn finds_the_project_by_id_then_by_its_folder() {
    let mut harness = harness(Terminals::default(), "vp i");
    harness.input.project = None;
    let created = harness.projects.create(ProjectCreateInput {
        command_id: "command-1".to_owned(),
        project_id: "project-1".to_owned(),
        title: "Project".to_owned(),
        workspace_root: "/repo".to_owned(),
        create_workspace_root_if_missing: None,
        scripts: Some(vec![setup_script("vp i")]),
        tracked_folders: None,
    });
    created.await.unwrap();

    for (project_id, project_cwd) in [
        (Some("project-1"), None),
        (Some("missing"), Some("/repo")),
        (Some(""), Some("/repo")),
        (None, Some("/repo")),
    ] {
        harness.input.project_id = project_id.map(str::to_owned);
        harness.input.project_cwd = project_cwd.map(str::to_owned);
        let started = harness.started().await;
        assert_eq!(started.script_id, "setup");
        assert_eq!(started.script_name, "Setup");
        assert_eq!(started.script_command, "vp i");
        assert_eq!(started.cwd, WORKTREE);
        assert!(started.r#async);
        let opens = harness.terminals.opens.lock().unwrap();
        let environment = environment(opens.last().unwrap());
        assert_eq!(environment["ORTRES_PROJECT_ROOT"], "/repo");
        assert_eq!(environment["ORTRES_WORKTREE_PATH"], WORKTREE);
    }

    harness.input.project_id = Some("missing".to_owned());
    harness.input.project_cwd = Some("/elsewhere".to_owned());
    let error = harness.error().await;
    assert_eq!(error.tag(), "ProjectSetupScriptProjectNotFoundError");
    assert_eq!(
        error.message(),
        "Project was not found for setup script execution for thread 'thread-1' in '/repo/.t3/worktrees/feature'."
    );
}

#[tokio::test]
async fn has_no_script_to_run_when_none_is_for_the_trigger() {
    let mut harness = harness(Terminals::default(), "vp i");
    harness.input.trigger = ProjectSetupScriptTrigger::Settle;
    let result = harness.run().await.unwrap();
    assert!(matches!(result, ProjectSetupScriptRunnerResult::NoScript));
    assert_eq!(harness.terminals.opens.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn settles_in_a_new_terminal_each_time_with_the_settings_script() {
    let mut harness = harness(Terminals::default(), "vp i");
    harness.fixture.settings.update(json!({
        "projectSettingsOverrides": { "project-1": { "defaultProjectScripts": [{
            "id": "tidy", "name": "Tidy", "command": "vp clean\nvp fmt", "icon": "lint",
            "runOnWorktreeCreate": false, "runOnSettle": true, "stopOnSettle": true,
            "async": false,
        }] } },
    }));
    harness.input.trigger = ProjectSetupScriptTrigger::Settle;
    harness.input.observe_completion = None;
    let (first, second) = (harness.started().await, harness.started().await);
    for started in [&first, &second] {
        let suffix = started.terminal_id.strip_prefix("settle-tidy-").unwrap();
        assert_eq!(suffix.len(), 8);
        assert!(started.completion.is_none());
        assert!(!started.r#async);
    }
    assert_ne!(first.terminal_id, second.terminal_id);
    assert_eq!(
        *harness.terminals.closed.lock().unwrap(),
        Vec::<String>::new()
    );

    let mut ready = output(READING);
    ready["terminalId"] = first.terminal_id.into();
    harness.terminals.emit(&ready);
    // An unobserved script is typed as it is.
    assert_eq!(harness.terminals.take_write().await, " vp clean\nvp fmt\r");
    let opens = harness.terminals.opens.lock().unwrap();
    assert_eq!(opens[0].stop_on_settle, Some(true));
    assert_eq!(opens[0].worktree_path, Some(Some(WORKTREE.to_owned())));
    let environment = environment(&opens[0]);
    assert_eq!(environment["COLORTERM"], "");
    assert_eq!(environment["NO_COLOR"], "1");
    assert_eq!(environment["FORCE_COLOR"], "0");
}

#[tokio::test]
async fn refuses_to_observe_a_script_in_cmd() {
    let shell = "C:\\Windows\\System32\\cmd.exe";
    let terminals = Terminals {
        shell: Some(Ok(shell.to_owned())),
        ..Terminals::default()
    };
    let mut harness = harness(terminals, "vp i");
    let error = harness.error().await;
    assert_eq!(error.tag(), "ProjectSetupScriptUnsupportedShellError");
    assert_eq!(
        error.message(),
        "Project script completion is not supported in cmd.exe. Install PowerShell and retry."
    );
    assert_eq!(
        *harness.terminals.closed_idle.lock().unwrap(),
        [TERMINAL_ID]
    );
    assert_eq!(harness.terminals.listener_count(), 0);

    harness.input.observe_completion = None;
    let _started = harness.started().await;
    assert_eq!(harness.terminals.take_write().await, " vp i\r");
}

#[tokio::test]
async fn stops_listening_when_the_terminal_does_not_open() {
    let unavailable = || Some(TerminalError::Unavailable("no pty".to_owned()));
    let failures = [
        Terminals {
            close_error: unavailable(),
            ..Terminals::default()
        },
        Terminals {
            open_error: unavailable(),
            ..Terminals::default()
        },
        Terminals {
            shell: Some(Err(TerminalError::Unavailable("no pty".to_owned()))),
            ..Terminals::default()
        },
    ];
    for terminals in failures {
        let harness = harness(terminals, "vp i");
        let error = harness.error().await;
        assert_eq!(
            error.message(),
            "Project setup script operation 'openTerminal' failed for thread 'thread-1' in '/repo/.t3/worktrees/feature'."
        );
        assert_eq!(harness.terminals.listener_count(), 0);
    }
}

#[tokio::test]
async fn completes_without_an_exit_code_when_the_command_cannot_be_typed() {
    let terminals = Terminals {
        write_error: Some(not_running()),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let completion = harness.completion().await;
    harness.terminals.emit(&output(READING));
    assert_eq!(completion.await.exit_code, None);
    assert_eq!(harness.terminals.listener_count(), 0);
}

#[tokio::test]
async fn waits_a_second_at_most_for_the_prompt_to_return() {
    let harness = harness(Terminals::default(), "vp i");
    let mut completion = harness.completion().await;
    harness.terminals.emit(&output(READING));
    let sentinel = sentinel_of(&harness.terminals.take_write().await);
    harness.terminals.emit(&output(format!("{sentinel}3\r\n")));
    assert!(futures::poll!(&mut completion).is_pending());
    harness.clock.advance(Duration::from_secs(1));
    assert_eq!(completion.await.exit_code, Some(3));
}

#[tokio::test]
async fn does_not_take_the_echoed_command_for_output_or_a_completion() {
    let harness = harness(Terminals::default(), "echo one\necho two");
    let mut completion = harness.completion().await;
    harness.terminals.emit(&output(READING));
    let command = harness.terminals.take_write().await;
    let sentinel = sentinel_of(&command);
    harness.terminals.emit(&output(format!("% {command}\n")));
    harness
        .terminals
        .emit(&output(format!("one\r\n{sentinel}\r\n")));
    assert_eq!(harness.take_output_lines(), ["one"]);
    assert!(futures::poll!(&mut completion).is_pending());
    // The sentinel of another run does not complete this one.
    let other = format!("__T3_SETUP_DONE___{}:0\r\n", "0".repeat(32));
    harness.terminals.emit(&output(other));
    assert!(futures::poll!(&mut completion).is_pending());
}

#[tokio::test]
async fn a_completion_nobody_waits_for_leaves_the_setup_running() {
    let harness = harness(Terminals::default(), "vp i");
    let completion = harness.completion().await;
    harness.terminals.closing.notified().await;
    drop(completion);
    harness.terminals.emit(&output(READING));
    assert!(harness.terminals.take_write().await.contains("vp i"));
    run_tasks().await;
    assert_eq!(*harness.terminals.closed.lock().unwrap(), [TERMINAL_ID]);
    assert_eq!(harness.terminals.listener_count(), 0);
}

#[tokio::test]
async fn a_second_setup_for_the_worktree_ends_the_first() {
    let harness = harness(Terminals::default(), "vp i");
    let first = harness.completion().await;
    let second = harness.completion().await;
    assert_eq!(first.await.exit_code, None);
    harness.terminals.emit(&output(READING));
    let command = harness.terminals.take_write().await;
    harness.adjust(6).await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
    let sentinel = sentinel_of(&command);
    harness
        .terminals
        .emit(&output(format!("{sentinel}0\r\n% ")));
    assert_eq!(second.await.exit_code, Some(0));
}

#[tokio::test]
async fn two_setups_started_at_once_type_the_script_once() {
    let terminals = Terminals {
        hold_open: Some(Semaphore::new(0)),
        ..Terminals::default()
    };
    let harness = harness(terminals, "vp i");
    let terminals = &harness.terminals;
    let release = async {
        terminals.opening.notified().await;
        run_tasks().await;
        assert_eq!(terminals.opens.lock().unwrap().len(), 1);
        terminals.hold_open.as_ref().unwrap().add_permits(2);
    };
    let (first, second, ()) = tokio::join!(harness.completion(), harness.completion(), release);
    assert_eq!(first.await.exit_code, None);
    terminals.emit(&output(READING));
    let command = terminals.take_write().await;
    harness.adjust(6).await;
    assert_eq!(terminals.writes(), Vec::<String>::new());
    let sentinel = sentinel_of(&command);
    terminals.emit(&output(format!("{sentinel}0\r\n% ")));
    assert_eq!(second.await.exit_code, Some(0));
}

#[tokio::test]
async fn dropping_the_runner_types_nothing_more() {
    let harness = harness(Terminals::default(), "vp i");
    let started = harness.started().await;
    drop(harness.runner);
    drop(started);
    run_tasks().await;
    assert_eq!(harness.terminals.listener_count(), 0);
    harness.terminals.emit(&output(READING));
    run_tasks().await;
    assert_eq!(harness.terminals.writes(), Vec::<String>::new());
}

#[test]
fn reads_the_line_editor_state_from_the_last_marker() {
    let (on, off) = (BRACKETED_PASTE_ON, BRACKETED_PASTE_OFF);
    assert!(line_editor_reading(&format!("{off}% {on}"), false));
    assert!(!line_editor_reading(&format!("{on}% {off}"), true));
    assert!(line_editor_reading("plain", true));
    assert!(!line_editor_reading("plain", false));
}

#[tokio::test]
async fn reads_a_line_editor_marker_split_between_two_outputs() {
    let harness = harness(Terminals::default(), "vp i");
    let _started = harness.started().await;
    harness.terminals.emit(&output("雪% \x1b[?20"));
    harness.terminals.emit(&output("04h"));
    assert!(harness.terminals.take_write().await.contains("vp i"));
}

#[test]
fn resolves_the_shell_a_completion_is_wrapped_for() {
    use CompletionShell::{Fish, Nushell, Posix, Powershell};
    for (shell, expected) in [
        ("/bin/zsh", Some(Posix)),
        ("C:\\Windows\\System32\\CMD.EXE", None),
        ("/usr/local/bin/fish", Some(Fish)),
        ("nu", Some(Nushell)),
        ("C:/Program Files/PowerShell/7/pwsh.exe", Some(Powershell)),
        ("powershell.exe", Some(Powershell)),
        ("C:\\Program Files\\Git\\bin\\bash.exe", Some(Posix)),
    ] {
        assert_eq!(resolve_completion_shell(shell), expected, "{shell}");
    }
}

#[test]
fn wraps_a_fish_command() {
    let wrapped = wrap_command_for_completion("a\r\nb\nc", CompletionShell::Fish, "S:");
    assert_eq!(wrapped, "begin\ra\rb\rc\rend; printf '\\nS:%s\\n' $status");
}

/// The runner over a real terminal host that runs bash.
#[cfg(unix)]
mod real_terminal {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::project::project_service::test_fixture::temp_directory;
    use crate::terminal_host::{HostOptions, LaunchHooks, TerminalPorts};
    use crate::terminal_native_pty::NativePty;
    use crate::terminal_processes::SystemProcesses;

    struct Launch;

    impl LaunchHooks for Launch {
        fn lease<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<Box<dyn Send>, String>> {
            Box::pin(async { Ok(Box::new(()) as Box<dyn Send>) })
        }

        fn restore<'a>(&'a self, _input: &'a OpenInput) -> BoxFuture<'a, bool> {
            Box::pin(async { false })
        }

        fn provider_env<'a>(
            &'a self,
            _provider_instance_id: &'a str,
            env: &'a [(String, String)],
        ) -> BoxFuture<'a, Result<Vec<(String, String)>, TerminalError>> {
            Box::pin(async { Ok(env.to_vec()) })
        }
    }

    struct Ports;

    impl TerminalPorts for Ports {
        fn register(&self, _thread_id: &str, _terminal_id: &str, _process_ids: &[u64]) {}
        fn unregister(&self, _thread_id: &str, _terminal_id: &str) {}
    }

    /// A lease that somebody else has until `release` gets a permit.
    struct HeldLease {
        asked: Notify,
        release: Semaphore,
    }

    impl LaunchHooks for Arc<HeldLease> {
        fn lease<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<Box<dyn Send>, String>> {
            Box::pin(async {
                self.asked.notify_one();
                self.release.acquire().await.unwrap().forget();
                Ok(Box::new(()) as Box<dyn Send>)
            })
        }

        fn restore<'a>(&'a self, _input: &'a OpenInput) -> BoxFuture<'a, bool> {
            Box::pin(async { false })
        }

        fn provider_env<'a>(
            &'a self,
            _provider_instance_id: &'a str,
            env: &'a [(String, String)],
        ) -> BoxFuture<'a, Result<Vec<(String, String)>, TerminalError>> {
            Box::pin(async { Ok(env.to_vec()) })
        }
    }

    fn terminal_host(home: &str) -> Arc<TerminalHost> {
        terminal_host_of(home, Arc::new(Launch))
    }

    fn terminal_host_of(home: &str, launch: Arc<dyn LaunchHooks>) -> Arc<TerminalHost> {
        // Bash 5.1 and later turns bracketed paste on in one write and prints its prompt in the
        // next. A prompt that comes in two parts can look like use, which keeps the terminal open.
        let inputrc = Path::new(home).join(".inputrc");
        if std::env::var_os("TRY_BEFORE").is_none() {
        std::fs::write(inputrc, "set enable-bracketed-paste off\n").unwrap();
        }
        let mut options = HostOptions::new(
            Path::new(home).join("logs"),
            Arc::new(NativePty),
            launch,
            Arc::new(Ports),
            Arc::new(SystemProcesses::new(
                ortres_shared::host_process::platform(),
                String::new(),
            )),
        );
        options.shell = Some("/bin/bash".to_owned());
        let env = [
            ("HOME".to_owned(), home.to_owned()),
            ("PATH".to_owned(), std::env::var("PATH").unwrap()),
            ("TERM".to_owned(), "xterm-256color".to_owned()),
        ];
        options.env = Arc::new(move || env.to_vec());
        TerminalHost::start(options).unwrap()
    }

    /// Fails instead of hanging when a real shell never gets there.
    async fn soon<T>(work: impl Future<Output = T>) -> T {
        let limit = Duration::from_secs(60);
        (tokio::time::timeout(limit, work).await).expect("the terminal did not get there")
    }

    /// A harness whose quiet window lasts a tenth of the real one. The wait for the prompt after
    /// the command never runs out: a prompt that comes later counts as activity and keeps the
    /// terminal open.
    fn real_harness(host: &Arc<TerminalHost>, worktree: &str, command: &str) -> Harness {
        let mut harness = harness(Terminals::default(), command);
        harness.runner.deps.terminal_manager = Arc::new(Arc::clone(host));
        harness.runner.deps.sleep = Arc::new(|duration| match duration == SHELL_QUIET_FALLBACK {
            true => Box::pin(tokio::time::sleep(duration / 10)),
            false => Box::pin(std::future::pending()),
        });
        harness.input.worktree_path = worktree.to_owned();
        harness
    }

    #[tokio::test]
    async fn runs_a_setup_in_a_real_terminal_and_closes_it_when_it_ends_well() {
        let (_folder, home) = temp_directory("t3-setup-script-");
        let host = terminal_host(&home);
        let script = "printf 'in %s\\n' \"$ORTRES_WORKTREE_PATH\"\nprintf 'second\\n'";
        let harness = real_harness(&host, &home, script);
        let started = harness.started().await;
        assert_eq!(started.terminal_id, TERMINAL_ID);
        let completion = soon(started.completion.unwrap()).await;
        assert_eq!(completion.exit_code, Some(0));
        let lines = harness.take_output_lines();
        assert!(lines.contains(&format!("in {home}")), "{lines:?}");
        assert!(lines.contains(&"second".to_owned()), "{lines:?}");
        assert!(host.shell(THREAD_ID, TERMINAL_ID).is_err());

        let failing = real_harness(&host, &home, "exit 3");
        let completion = soon(failing.completion().await).await;
        assert_eq!(completion.exit_code, Some(3));
        assert!(host.shell(THREAD_ID, TERMINAL_ID).is_ok());
        host.shutdown().await;
    }

    #[tokio::test]
    async fn closes_a_real_terminal_when_its_setup_is_cancelled() {
        let (_folder, home) = temp_directory("t3-setup-script-");
        let host = terminal_host(&home);
        let harness = real_harness(&host, &home, "printf 'running\\n'; sleep 600");
        let mut completion = harness.completion().await;
        let (running, closed) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let _subscription = host.subscribe({
            let (running, closed) = (Arc::clone(&running), Arc::clone(&closed));
            let printed = Mutex::new(String::new());
            Arc::new(move |event| match event["type"].as_str() {
                Some("output") => {
                    let mut printed = printed.lock().unwrap();
                    printed.push_str(event["data"].as_str().unwrap());
                    if printed.contains("running\r\n") {
                        running.notify_one();
                    }
                }
                Some("closed") => closed.notify_one(),
                _ => {}
            })
        });
        tokio::select! {
            _ = &mut completion => panic!("the setup ended"),
            () = soon(running.notified()) => {}
        }
        drop(completion);
        soon(closed.notified()).await;
        assert!(host.shell(THREAD_ID, TERMINAL_ID).is_err());
        host.shutdown().await;
    }

    #[tokio::test]
    async fn leaves_no_real_terminal_when_cancelled_while_it_waits_for_the_worktree() {
        for granted_at_once in [true, false] {
            let (_folder, home) = temp_directory("t3-setup-script-");
            let launch = Arc::new(HeldLease {
                asked: Notify::new(),
                release: Semaphore::new(0),
            });
            let host = terminal_host_of(&home, Arc::new(Arc::clone(&launch)));
            let harness = real_harness(&host, &home, "sleep 600");
            {
                let mut run = Box::pin(harness.run());
                tokio::select! {
                    _ = &mut run => panic!("the terminal opened"),
                    () = soon(launch.asked.notified()) => {}
                }
            }
            if granted_at_once {
                launch.release.add_permits(1);
            }
            // The next setup's turn comes once this one is cleaned up.
            let key = (THREAD_ID.to_owned(), TERMINAL_ID.to_owned());
            soon(harness.runner.starting.with_lock(key, async {})).await;
            launch.release.add_permits(1);
            // Has its turn in the thread after an open that still runs.
            let turn = host.close(THREAD_ID, Some("another"), false);
            soon(turn).await.unwrap();
            assert!(host.shell(THREAD_ID, TERMINAL_ID).is_err());
            host.shutdown().await;
        }
    }
}
