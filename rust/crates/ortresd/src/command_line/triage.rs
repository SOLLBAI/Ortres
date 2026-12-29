//! Port of `apps/server/src/cli/triage.ts`: writes the triage files, then starts an agent CLI on
//! them in this terminal.

use std::io::{BufRead, IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::is_command_available::is_command_available;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_shared::shell::{ResolvedSpawnCommand, resolve_command_path_on};

use super::Failure;
use super::home::{Home, Host, version};
use super::parse::Invocation;
use crate::cli::invocation::resolve_cli_command;
use crate::triage_prompt::{TriageEntry, build_triage_launch_prompt};
use crate::triage_session::{
    ServerDerivedPaths, WriteTriageSessionInput, WriteTriageSessionResult, describe_server_process,
    write_triage_session,
};

#[derive(Debug, PartialEq, Eq)]
struct Agent {
    id: &'static str,
    command: &'static str,
    label: &'static str,
    state_variable: &'static str,
    state_folder: &'static str,
    prompt_args: &'static [&'static str],
}

static AGENTS: [Agent; 3] = [
    Agent {
        id: "claude",
        command: "claude",
        label: "Claude Code",
        state_variable: "CLAUDE_CONFIG_DIR",
        state_folder: ".claude",
        prompt_args: &[],
    },
    Agent {
        id: "codex",
        command: "codex",
        label: "Codex",
        state_variable: "CODEX_HOME",
        state_folder: ".codex",
        prompt_args: &[],
    },
    Agent {
        id: "antigravity",
        command: "agy",
        label: "Antigravity",
        state_variable: "GEMINI_HOME",
        state_folder: ".gemini",
        prompt_args: &["--prompt-interactive"],
    },
];

/// `matchAgentAnswer`: a number of the menu, or an id.
fn answered<'a>(agents: &[&'a Agent], answer: &str) -> Option<&'a Agent> {
    let answer = js_trim(answer);
    let mut numbered = agents.iter().enumerate();
    let by_number = numbered.find(|(index, _)| (index + 1).to_string() == answer);
    let by_id = || {
        let answer = answer.to_lowercase();
        agents.iter().find(|agent| agent.id == answer)
    };
    by_number.map(|(_, agent)| agent).or_else(by_id).copied()
}

/// Asks until an answer fits. `None` once the input ends.
fn pick<'a>(
    agents: &[&'a Agent],
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> std::io::Result<Option<&'a Agent>> {
    let menu = agents.iter().enumerate();
    let menu: Vec<_> = menu
        .map(|(index, agent)| format!("  [{}] {}", index + 1, agent.label))
        .collect();
    loop {
        write!(output, "Run triage with:\n{}\n> ", menu.join("\n"))?;
        output.flush()?;
        let mut answer = String::new();
        if input.read_line(&mut answer)? == 0 {
            return Ok(None);
        }
        if let Some(agent) = answered(agents, &answer) {
            return Ok(Some(agent));
        }
    }
}

/// `Err` is for a requested one that is not there.
fn choose<'a>(installed: &[&'a Agent], requested: Option<&str>) -> Result<Choice<'a>, Failure> {
    if let Some(requested) = requested {
        if let Some(agent) = installed.iter().find(|agent| agent.id == requested) {
            return Ok(Choice::Agent(agent));
        }
        let known = AGENTS.iter().find(|agent| agent.id == requested);
        let command = known.map_or(requested, |agent| agent.command);
        return Err(Failure::from(format!(
            "`{command}` is not installed or was not found on PATH."
        )));
    }
    Ok(match installed {
        [] => Choice::NoneInstalled,
        [agent] => Choice::Agent(agent),
        _ => Choice::Ask,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Choice<'a> {
    Agent(&'a Agent),
    NoneInstalled,
    Ask,
}

fn files_text(session: &WriteTriageSessionResult) -> String {
    format!(
        "The triage prompt and machine context were written to:\n  {}\n  {}",
        session.prompt_file_path, session.context_file_path
    )
}

fn no_agent_text(session: &WriteTriageSessionResult) -> String {
    format!(
        "No supported agent CLI (claude, codex, agy) was found on this machine.\n\n{}\n\nPaste the prompt file into any coding agent to run triage by hand.",
        files_text(session)
    )
}

fn failed_text(
    agent: &Agent,
    code: i32,
    state_folder: &str,
    session: &WriteTriageSessionResult,
) -> String {
    let label = agent.label;
    format!(
        "\n{label} exited with code {code}.\n\n{label} keeps its state in {state_folder}.\nIf that drive is out of space, free some up or set {} to a folder on another drive.\n\n{}\n\nTo retry, start `{}` yourself with any flags it suggested, or use any coding agent, and give it this prompt:\n{}",
        agent.state_variable,
        files_text(session),
        agent.command,
        build_triage_launch_prompt(&session.prompt_file_path)
    )
}

fn write_session(home: &Home, host: &Host) -> Result<WriteTriageSessionResult, Failure> {
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let logs_dir = home.state_dir.join("logs");
    let input = WriteTriageSessionInput {
        base_dir: text(home.base_dir.clone()),
        paths: ServerDerivedPaths {
            state_dir: text(home.state_dir.clone()),
            db_path: text(home.database()),
            settings_path: text(home.state_dir.join("settings.json")),
            server_log_path: None,
            provider_event_log_path: text(logs_dir.join("provider").join("events.log")),
            terminal_logs_dir: text(logs_dir.join("terminals")),
            logs_dir: text(logs_dir),
            provider_status_cache_dir: text(home.base_dir.join("caches")),
            secrets_dir: text(home.secrets_dir()),
        },
        entry: TriageEntry::Cli {
            cli_version: version(),
            launched_as: resolve_cli_command(&host.process(), "triage"),
        },
        server: describe_server_process(&home.runtime_state()),
        source_clone: None,
        node_version: "none (ortresd)".to_owned(),
    };
    let session = write_triage_session(&input);
    session.map_err(|error| Failure::from(format!("Could not write the triage files: {error}")))
}

/// Has this terminal until it ends, and gives its exit code.
fn run_agent(spawn: &ResolvedSpawnCommand, folder: &str) -> std::io::Result<i32> {
    let mut process = if spawn.shell {
        through_shell(spawn)
    } else {
        let mut process = Command::new(&spawn.command);
        process.args(&spawn.args);
        process
    };
    let status = process.current_dir(folder).status()?;
    Ok(status.code().unwrap_or(1))
}

/// Node's `shell: true`; `resolve_spawn_command` has quoted every part.
fn through_shell(spawn: &ResolvedSpawnCommand) -> Command {
    let mut line = spawn.command.clone();
    for arg in &spawn.args {
        line.push(' ');
        line.push_str(arg);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        let shell = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut process = Command::new(shell);
        process
            .args(["/d", "/s", "/c"])
            .raw_arg(format!("\"{line}\""));
        process
    }
    #[cfg(not(windows))]
    {
        let mut process = Command::new("/bin/sh");
        process.args(["-c", &line]);
        process
    }
}

pub fn run(invocation: &Invocation, host: &Host) -> Result<i32, Failure> {
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let session = write_session(&home, host)?;
    let installed: Vec<_> = AGENTS
        .iter()
        .filter(|agent| is_command_available(agent.command, None))
        .collect();
    let agent = match choose(&installed, invocation.flag("agent"))? {
        Choice::Agent(agent) => agent,
        Choice::NoneInstalled => {
            println!("{}", no_agent_text(&session));
            return Ok(0);
        }
        Choice::Ask => {
            let (input, output) = (std::io::stdin(), std::io::stdout());
            // Without both, the question would wait unseen.
            if !input.is_terminal() || !output.is_terminal() {
                return Err(Failure::from(
                    "Multiple supported agent CLIs are installed and there is no terminal to ask which to use. Re-run with --agent claude, --agent codex, or --agent antigravity."
                        .to_owned(),
                ));
            }
            let picked = pick(&installed, &mut input.lock(), &mut output.lock());
            let Some(agent) = picked.map_err(|error| error.to_string())? else {
                println!("\nNo agent started.");
                return Ok(0);
            };
            agent
        }
    };

    let mut args = Vec::new();
    if let Some(model) = invocation.flag("model") {
        args.extend(["--model".to_owned(), model.to_owned()]);
    }
    args.extend(agent.prompt_args.iter().map(|arg| (*arg).to_owned()));
    args.push(build_triage_launch_prompt(&session.prompt_file_path));
    let spawn = resolve_spawn_command(
        &command_path(agent, host),
        &args,
        &SpawnCommandOptions::default(),
    );
    println!("Starting {}. It will ask what went wrong.\n", agent.label);
    let code = run_agent(&spawn, &session.session_dir)
        .map_err(|_| Failure::from(format!("Could not start `{}`.", spawn.command)))?;
    if code != 0 {
        let given = host.variable(agent.state_variable).map(js_trim);
        let folder = given.filter(|folder| !folder.is_empty()).map_or_else(
            || Path::new(&host.home_directory).join(agent.state_folder),
            PathBuf::from,
        );
        let folder = folder.to_string_lossy();
        println!("{}", failed_text(agent, code, &folder, &session));
    }
    Ok(code)
}

/// The agent starts in another folder, where a relative entry of `PATH` would name something else.
/// Windows keeps the bare name, for its `.cmd` files.
fn command_path(agent: &Agent, host: &Host) -> String {
    if host_process::is_windows() {
        return agent.command.to_owned();
    }
    let environment = host.process().environment;
    let found = resolve_command_path_on(host_process::platform(), agent.command, &environment);
    found.map_or_else(
        || agent.command.to_owned(),
        |path| {
            let path = host.working_directory.join(path);
            path.to_string_lossy().into_owned()
        },
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "triage_tests.rs"]
mod tests;
