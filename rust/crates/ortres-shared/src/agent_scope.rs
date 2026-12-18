#![allow(dead_code)]

//! Port of `packages/shared/src/AgentScope.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

pub const AGENT_OOM_SCORE_ADJ: i64 = 800;

pub const RAISE_OOM_SCORE_LINE: &str = "{ echo 800 >/proc/self/oom_score_adj; } 2>/dev/null";

pub const LAUNCH_SCRIPT: &str = "{ echo 800 >/proc/self/oom_score_adj; } 2>/dev/null\nexec \"$@\"";

// systemd-run needs XDG_RUNTIME_DIR to reach this user's manager.
pub const SCOPED_LAUNCH_SCRIPT: &str = "{ echo 800 >/proc/self/oom_score_adj; } 2>/dev/null\n: \"${XDG_RUNTIME_DIR:=$1}\"\nexport XDG_RUNTIME_DIR\nshift\nexec \"$@\"";

/// `AgentScopeThreadId` default (`undefined`).
pub const AGENT_SCOPE_THREAD_ID: Option<&str> = None;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentScopeCommand {
    pub command: String,
    pub args: Vec<String>,
    pub unit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSystemdScope {
    pub systemd_run: String,
    pub slice: String,
    pub unit: String,
    pub runtime_dir: String,
    pub options: Vec<String>,
}

/// `AgentScopeShape`.
pub trait AgentScopeShape: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        name: String,
        thread_id: Option<String>,
        env: Option<HashMap<String, String>>,
        survives_restart: Option<bool>,
        shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>>;

    fn oom_killed(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>>;

    fn stop(&self, unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>>;

    fn kill(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>>;

    fn clear(&self, thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// `AgentScope` default value: no wrapping, no OOM tracking, no scope state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentScope;

impl AgentScopeShape for AgentScope {
    #[allow(clippy::too_many_arguments)]
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        _name: String,
        _thread_id: Option<String>,
        _env: Option<HashMap<String, String>>,
        _survives_restart: Option<bool>,
        _shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
        Box::pin(async move {
            AgentScopeCommand {
                command,
                args,
                unit: None,
            }
        })
    }

    fn oom_killed(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }

    fn stop(&self, _unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn kill(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }

    fn clear(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }
}

/// `quoteShell`.
pub fn quote_shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `agentScopeLauncherScript`: an executable file for launchers that take a path.
pub fn agent_scope_launcher_script(launch: &AgentScopeCommand) -> String {
    let mut values = Vec::with_capacity(launch.args.len() + 1);
    values.push(quote_shell(&launch.command));
    values.extend(launch.args.iter().map(|argument| quote_shell(argument)));
    let command = values.join(" ");
    format!("#!/bin/sh\nexec {command} \"$@\"\n")
}

/// `agentScopeCommand`.
pub fn agent_scope_command(
    command: &str,
    args: &[String],
    scope: Option<&AgentSystemdScope>,
) -> AgentScopeCommand {
    match scope {
        None => AgentScopeCommand {
            command: "/bin/sh".to_string(),
            args: {
                let mut values = vec![
                    "-c".to_string(),
                    LAUNCH_SCRIPT.to_string(),
                    "t3-agent".to_string(),
                    command.to_string(),
                ];
                values.extend(args.iter().cloned());
                values
            },
            unit: None,
        },
        Some(scope) => AgentScopeCommand {
            command: "/bin/sh".to_string(),
            args: {
                let mut values = vec![
                    "-c".to_string(),
                    SCOPED_LAUNCH_SCRIPT.to_string(),
                    "t3-agent".to_string(),
                    scope.runtime_dir.clone(),
                    scope.systemd_run.clone(),
                    "--user".to_string(),
                    "--scope".to_string(),
                    "--quiet".to_string(),
                    format!("--slice={}", scope.slice),
                    format!("--unit={}", scope.unit),
                ];
                values.extend(scope.options.iter().cloned());
                values.push("--".to_string());
                values.push(command.to_string());
                values.extend(args.iter().cloned());
                values
            },
            unit: None,
        },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn constants_match_the_ts() {
        assert_eq!(AGENT_OOM_SCORE_ADJ, 800);
        assert_eq!(
            RAISE_OOM_SCORE_LINE,
            "{ echo 800 >/proc/self/oom_score_adj; } 2>/dev/null"
        );
        assert_eq!(
            LAUNCH_SCRIPT,
            "{ echo 800 >/proc/self/oom_score_adj; } 2>/dev/null\nexec \"$@\""
        );
        assert_eq!(
            SCOPED_LAUNCH_SCRIPT,
            "{ echo 800 >/proc/self/oom_score_adj; } 2>/dev/null\n: \"${XDG_RUNTIME_DIR:=$1}\"\nexport XDG_RUNTIME_DIR\nshift\nexec \"$@\""
        );
        assert_eq!(AGENT_SCOPE_THREAD_ID, None);
    }

    #[test]
    fn wraps_with_and_without_a_systemd_scope() {
        let plain = agent_scope_command("/bin/sh", &strings(&["-c", "echo hi"]), None);
        assert_eq!(plain.command, "/bin/sh");
        assert_eq!(
            plain.args,
            strings(&["-c", LAUNCH_SCRIPT, "t3-agent", "/bin/sh", "-c", "echo hi"])
        );
        assert_eq!(plain.unit, None);

        let scope = AgentSystemdScope {
            systemd_run: "/usr/bin/systemd-run".to_string(),
            slice: "t3.slice".to_string(),
            unit: "t3-agent-1.scope".to_string(),
            runtime_dir: "/run/user/1000".to_string(),
            options: strings(&["--property=KillMode=control-group"]),
        };
        let scoped = agent_scope_command("codex", &strings(&["--version"]), Some(&scope));
        assert_eq!(
            scoped.args,
            strings(&[
                "-c",
                SCOPED_LAUNCH_SCRIPT,
                "t3-agent",
                "/run/user/1000",
                "/usr/bin/systemd-run",
                "--user",
                "--scope",
                "--quiet",
                "--slice=t3.slice",
                "--unit=t3-agent-1.scope",
                "--property=KillMode=control-group",
                "--",
                "codex",
                "--version",
            ])
        );
        assert_eq!(scoped.unit, None);
    }

    #[test]
    fn launcher_script_quotes_command_and_args() {
        let launch = AgentScopeCommand {
            command: "/bin/sh".to_string(),
            args: strings(&["launch's", "a b"]),
            unit: None,
        };
        assert_eq!(quote_shell("launch's"), "'launch'\\''s'");
        assert_eq!(
            agent_scope_launcher_script(&launch),
            "#!/bin/sh\nexec '/bin/sh' 'launch'\\''s' 'a b' \"$@\"\n"
        );
    }

    struct NoopWake;

    impl std::task::Wake for NoopWake {
        fn wake(self: std::sync::Arc<Self>) {}
    }

    fn block_on_ready<F: Future + Unpin>(mut future: F) -> F::Output {
        let waker = std::task::Waker::from(std::sync::Arc::new(NoopWake));
        let mut context = std::task::Context::from_waker(&waker);
        match Pin::new(&mut future).poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("expected a ready future"),
        }
    }

    #[test]
    fn default_agent_scope_passes_commands_through() {
        let scope = AgentScope;
        let wrapped = block_on_ready(scope.wrap(
            "codex".to_string(),
            strings(&["exec"]),
            "name".to_string(),
            None,
            None,
            None,
            None,
        ));
        assert_eq!(
            wrapped,
            AgentScopeCommand {
                command: "codex".to_string(),
                args: strings(&["exec"]),
                unit: None,
            }
        );
        assert!(!block_on_ready(scope.oom_killed("thread".to_string())));
        block_on_ready(scope.stop("unit".to_string()));
        assert!(!block_on_ready(scope.kill("thread".to_string())));
        block_on_ready(scope.clear("thread".to_string()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn raises_the_oom_score_and_execs_the_command_with_its_arguments_in_the_same_process() {
        use std::os::unix::fs::PermissionsExt;

        let launch = agent_scope_command(
            "/bin/sh",
            &strings(&[
                "-c",
                "printf \"%s\\n\" \"$$\" \"$(cat /proc/self/oom_score_adj)\" \"$@\"",
                "agent",
                "a b",
                "$HOME",
            ]),
            None,
        );
        let mut child = std::process::Command::new(&launch.command)
            .args(&launch.args)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn command");
        let pid = child.id();
        let output = child.wait_with_output().expect("wait command");
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        let mut lines = stdout.trim_end().split('\n');
        let reported_pid: u32 = lines.next().expect("pid line").parse().expect("pid");
        let score: i64 = lines.next().expect("score line").parse().expect("score");
        let args: Vec<String> = lines.map(str::to_string).collect();
        assert_eq!(reported_pid, pid);
        assert_eq!(score, AGENT_OOM_SCORE_ADJ);
        assert_eq!(args, strings(&["a b", "$HOME"]));

        let directory = std::env::temp_dir().join(format!(
            "t3-agent-launcher-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        std::fs::create_dir_all(&directory).expect("temp directory");
        let launcher = directory.join("launch's");
        std::fs::write(&launcher, agent_scope_launcher_script(&launch)).expect("write launcher");
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))
            .expect("chmod launcher");
        let mut launched_child = std::process::Command::new(&launcher)
            .args(["--flag", "it's"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn launcher");
        let launched_pid = launched_child.id();
        let launched_output = launched_child.wait_with_output().expect("wait launcher");
        let launched_stdout = String::from_utf8(launched_output.stdout).expect("utf8 stdout");
        let mut launched_lines = launched_stdout.trim_end().split('\n');
        let launched_reported_pid: u32 = launched_lines
            .next()
            .expect("launched pid line")
            .parse()
            .expect("launched pid");
        let launched_score: i64 = launched_lines
            .next()
            .expect("launched score line")
            .parse()
            .expect("launched score");
        let launched_args: Vec<String> = launched_lines.map(str::to_string).collect();
        assert_eq!(launched_reported_pid, launched_pid);
        assert_eq!(launched_score, AGENT_OOM_SCORE_ADJ);
        assert_eq!(launched_args, strings(&["a b", "$HOME", "--flag", "it's"]));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
