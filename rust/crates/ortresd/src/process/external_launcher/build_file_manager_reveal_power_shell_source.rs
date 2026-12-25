#![allow(dead_code)]

//! Port of `apps/server/src/process/externalLauncher.ts` lines 633–1040 (part 3 of 3): revealing
//! files, starting the resolved command, and the `ExternalLauncher` service.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ortres_paths::expand_home_path;
use ortres_shared::shell::ResolvedSpawnCommand;
use ortres_shared::shell::resolve_command_path::{
    SpawnCommandHost, SpawnCommandOptions, resolve_spawn_command_on,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::is_usable_file_manager_command::{
    BoxFuture, ChildProcessSpawner, EDITOR_DISCOVERY_CACHE_TTL, Env, ExternalLauncherError,
    LaunchEditorInput, Services, StandardCommand, command_line, is_usable_file_manager_command,
    resolve_available_editors, resolve_browser_launch, resolve_editor_launch,
    resolve_file_manager_reveal_kind, resolve_wsl_file_manager_path,
};
use super::{
    EditorLaunch, POWERSHELL_ARGUMENTS_PREFIX, ProcessLaunch, ProcessLaunchOptions,
    WINDOWS_POWERSHELL_DETACHED, WSL_POWERSHELL_COMMAND, encode_utf16_le_base64,
    escape_power_shell_string_literal, has_graphical_linux_session, is_windows_shim_unsafe_arg,
    read_browser_launch_env, read_command_lookup_env, resolve_power_shell_path,
    resolve_windows_root, should_use_windows_host_from_wsl,
};
use crate::process::node_child_process_spawner::to_platform_error;
use crate::stale_while_revalidate::{Clock, TokioClock, make_stale_while_revalidate_on};

const HELPER_TIMEOUT: Duration = Duration::from_secs(2);

// Replacement managers can register under Directory, Drive, or Folder. Explorer
// needs its /select argument passed verbatim through PowerShell because Node's
// argument quoting changes how Explorer parses it.
fn build_file_manager_reveal_power_shell_source(target: &str, parent: &str) -> String {
    let literal = escape_power_shell_string_literal(target);
    let parent_literal = escape_power_shell_string_literal(parent);
    let folder_class = match parent.as_bytes() {
        [letter, b':', b'\\'] if letter.is_ascii_alphabetic() => "Drive",
        _ => "Directory",
    };
    // Explorer's ordinary open/explore handlers may also be explicit defaults.
    [
        r"$ProgressPreference = 'SilentlyContinue'; $folderVerb = '",
        folder_class,
        r#"', 'Folder' | ForEach-Object { $key = "Registry::HKEY_CLASSES_ROOT\$_\shell"; $verb = (Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue).'(default)'; if ($verb -and $verb -ne 'none') { $handler = Get-ItemProperty -LiteralPath "$key\$verb\command" -ErrorAction SilentlyContinue; if ($handler.DelegateExecute -ne '{11dbb47c-a525-400b-9e80-a54615a090c0}' -and $handler.'(default)' -notmatch '^\s*"?(?:[^"]*[\\/])?explorer\.exe(?:["\s]|$)') { $verb } } }; if ($folderVerb) { Invoke-Item -LiteralPath "#,
        &parent_literal,
        r#" } else { Start-Process 'explorer.exe' -ArgumentList ('/select,"' + "#,
        &literal,
        r#" + '"') }"#,
    ]
    .concat()
}

pub(super) fn power_shell_file_manager_launch(
    target: &str,
    source: &str,
    powershell_command: &str,
) -> EditorLaunch {
    let mut args: Vec<String> = POWERSHELL_ARGUMENTS_PREFIX
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
    args.push(encode_utf16_le_base64(source));
    EditorLaunch {
        editor: "file-manager".to_string(),
        target: target.to_string(),
        command: powershell_command.to_string(),
        args,
        detached: None,
        wait_for_exit: None,
    }
}

pub(super) fn normalize_windows_file_manager_path(target: &str) -> String {
    target.replace('/', "\\")
}

/// Node's `dirname` for a path whose root is its first `root` bytes.
fn dirname_after_root(path: &str, root: usize, separator: char) -> String {
    let trimmed = path[root..].trim_end_matches(separator);
    match trimmed.rfind(separator) {
        Some(at) => {
            let parent = trimmed[..at].trim_end_matches(separator);
            format!("{}{parent}", &path[..root])
        }
        None if root == 0 => ".".to_string(),
        None => path[..root].to_string(),
    }
}

/// `NodePath.win32.dirname` for paths that already use backslashes.
fn win32_dirname(path: &str) -> String {
    let bytes = path.as_bytes();
    let root = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.get(2) == Some(&b'\\') { 3 } else { 2 }
    } else if let Some(rest) = path.strip_prefix("\\\\") {
        // \\server\share\ is the root of a UNC path.
        let mut separators = rest.match_indices('\\').map(|(at, _)| at + 2);
        match (separators.next(), separators.next()) {
            (Some(_), Some(share_end)) => share_end + 1,
            (Some(_), None) => path.len(),
            _ => 1,
        }
    } else {
        usize::from(path.starts_with('\\'))
    };
    dirname_after_root(path, root, '\\')
}

/// `NodePath.posix.dirname`.
fn posix_dirname(path: &str) -> String {
    dirname_after_root(path, usize::from(path.starts_with('/')), '/')
}

pub(super) async fn resolve_file_manager_reveal_launch(
    services: &Services,
    target: &str,
    env: &Env,
    command: &str,
) -> EditorLaunch {
    let platform = services.platform.as_str();
    let launch = |command: &str, args: Vec<String>| EditorLaunch {
        editor: "file-manager".to_string(),
        target: target.to_string(),
        command: command.to_string(),
        args,
        detached: None,
        wait_for_exit: None,
    };
    if platform == "darwin" {
        // `open -R` reports targets Finder cannot reveal only through its exit status.
        return EditorLaunch {
            wait_for_exit: Some(true),
            ..launch("open", vec!["-R".to_string(), target.to_string()])
        };
    }
    if platform == "win32" {
        let windows_target = normalize_windows_file_manager_path(target);
        return EditorLaunch {
            detached: Some(WINDOWS_POWERSHELL_DETACHED),
            ..power_shell_file_manager_launch(
                target,
                &build_file_manager_reveal_power_shell_source(
                    &windows_target,
                    &win32_dirname(&windows_target),
                ),
                &resolve_power_shell_path(env),
            )
        };
    }
    let parent = posix_dirname(target);
    if command == "explorer.exe"
        && should_use_windows_host_from_wsl(platform, env)
        && let Some(distro) = env.get("WSL_DISTRO_NAME")
    {
        let spawner = services.spawner.as_ref();
        if services.is_command_available(WSL_POWERSHELL_COMMAND, env) {
            // WSL names may contain quotes that Explorer's /select cannot encode.
            // Open the parent through the shell so replacement managers still apply.
            // .NET path parsing rejects characters that are legal in WSL filenames.
            let (explorer_target, parent) = tokio::join!(
                resolve_wsl_file_manager_path(spawner, target, distro),
                resolve_wsl_file_manager_path(spawner, &parent, distro),
            );
            let source = if explorer_target.contains('"') {
                format!(
                    "Invoke-Item -LiteralPath {}",
                    escape_power_shell_string_literal(&parent)
                )
            } else {
                build_file_manager_reveal_power_shell_source(&explorer_target, &parent)
            };
            return power_shell_file_manager_launch(target, &source, WSL_POWERSHELL_COMMAND);
        }
        if has_graphical_linux_session(env)
            && is_usable_file_manager_command(services, "xdg-open", env).await
        {
            return launch("xdg-open", vec![parent]);
        }
        let parent = resolve_wsl_file_manager_path(spawner, &parent, distro).await;
        return launch("explorer.exe", vec![parent]);
    }
    launch(command, vec![parent])
}

/// `path.toFileUrl(target).href` for a POSIX path.
fn to_file_url(target: &str) -> String {
    let absolute = if target.starts_with('/') {
        target.to_string()
    } else {
        format!(
            "{}/{target}",
            ortres_shared::host_process::working_directory()
        )
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in absolute.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    let mut href = "file://".to_string();
    for segment in &segments {
        href.push('/');
        for byte in segment.bytes() {
            if byte <= b' ' || byte >= 0x7f || b"\"#%<>?\\^`{}".contains(&byte) {
                href.push_str(&format!("%{byte:02X}"));
            } else {
                href.push(char::from(byte));
            }
        }
    }
    if segments.is_empty() || absolute.ends_with('/') {
        href.push('/');
    }
    href
}

async fn try_reveal_linux_item(services: &Services, target: &str) -> bool {
    let env = read_command_lookup_env(&services.config_env);
    if !services.is_command_available("gdbus", &env) {
        return false;
    }
    let mut command = StandardCommand::new(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
            // File URLs percent-encode the double quotes and backslashes GVariant would interpret.
            &format!("[\"{}\"]", to_file_url(target)),
            "",
        ],
    );
    command.options.stdout = Some("ignore".to_string());
    matches!(
        tokio::time::timeout(HELPER_TIMEOUT, services.spawner.output(command)).await,
        Ok(Ok((_, 0)))
    )
}

/// `/REG_SZ\s+none\s*$/im`
fn is_none_verb(stdout: &str) -> bool {
    regex::Regex::new(r"(?im)REG_SZ\s+none\s*$").is_ok_and(|pattern| pattern.is_match(stdout))
}

// Stock Windows answers "none"; any other verb may be a replacement file manager, which only
// the PowerShell reveal honors. Reading stdout is about 600 ms faster than spawner.string here.
async fn has_stock_windows_folder_verb(services: &Services) -> bool {
    let env = read_browser_launch_env(&services.config_env);
    let query = services.spawner.output(StandardCommand::new(
        &format!("{}\\System32\\reg.exe", resolve_windows_root(&env)),
        &["query", "HKCR\\Directory\\shell", "/ve"],
    ));
    match tokio::time::timeout(HELPER_TIMEOUT, query).await {
        Ok(Ok((stdout, code))) => code == 0 && is_none_verb(&stdout),
        _ => false,
    }
}

// Explorer parses /select itself, so it needs the argument verbatim rather than Node's quoting.
fn reveal_windows_item(services: &Services, target: &str) -> Result<(), ExternalLauncherError> {
    let env = read_browser_launch_env(&services.config_env);
    let command = format!("{}\\explorer.exe", resolve_windows_root(&env));
    let args = vec![format!(
        "/select,\"{}\"",
        normalize_windows_file_manager_path(target)
    )];
    (services.windows_verbatim_spawn)(&command, &args).map_err(|cause| {
        ExternalLauncherError::EditorSpawn {
            editor: "file-manager".to_string(),
            target: target.to_string(),
            command,
            args,
            cause: Box::new(error_cause(&cause.to_string())),
        }
    })
}

async fn launch_editor(
    services: &Services,
    input: &LaunchEditorInput,
    has_stock_folder_verb: impl AsyncFnOnce() -> bool,
) -> Result<(), ExternalLauncherError> {
    // Clients send `~/` host paths as written, and launches run without a shell to expand them.
    let home = &services.home_directory;
    let launch = resolve_editor_launch(
        services,
        &LaunchEditorInput {
            cwd: expand_home_path(&input.cwd, home),
            project_root: input
                .project_root
                .as_ref()
                .map(|root| expand_home_path(root, home)),
            ..input.clone()
        },
    )
    .await?;
    if input.editor == "file-manager" && input.reveal == Some(true) {
        let platform = services.platform.as_str();
        if platform == "linux"
            && launch.command == "xdg-open"
            && try_reveal_linux_item(services, &launch.target).await
        {
            return Ok(());
        }
        if platform == "win32" && has_stock_folder_verb().await {
            return reveal_windows_item(services, &launch.target);
        }
    }
    launch_editor_process(services, &launch).await
}

const GRAPHICAL_SESSION_ENV_KEYS: [&str; 3] = ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY"];

// The user manager's environment over D-Bus. `systemctl show-environment` would
// shell-quote values with spaces as $'...', while this JSON carries them raw.
#[derive(Deserialize)]
struct ManagerEnvironment {
    data: Vec<String>,
}

// Boot services miss the desktop environment imported later into the systemd user manager.
pub(super) async fn read_graphical_session_env(services: &Services) -> Env {
    if services.platform != "linux" || has_graphical_linux_session(&services.host_environment) {
        return Env::new();
    }
    let query = services.spawner.output(StandardCommand::new(
        "busctl",
        &[
            "--user",
            "--json=short",
            "get-property",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "Environment",
        ],
    ));
    let Ok(Ok((output, _))) = tokio::time::timeout(HELPER_TIMEOUT, query).await else {
        return Env::new();
    };
    let Ok(ManagerEnvironment { data }) = serde_json::from_str(&output) else {
        return Env::new();
    };
    data.iter()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| GRAPHICAL_SESSION_ENV_KEYS.contains(key))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// A JavaScript `Error`, as `Schema.Defect()` writes it.
fn error_cause(message: &str) -> Value {
    json!({ "name": "Error", "message": message })
}

/// The `PlatformError` of a command that did not start, as `Schema.Defect()` writes it.
fn spawn_cause(error: &std::io::Error, command: &str, args: &[String]) -> Value {
    let platform_error = to_platform_error("spawn", error, command, args);
    let tag = platform_error["reason"]["_tag"]
        .as_str()
        .unwrap_or("Unknown");
    let line = command_line(command, args);
    json!({
        "name": "PlatformError",
        "message": format!("{tag}: ChildProcess.spawn ({line})"),
        "cause": error_cause(&error.to_string()),
    })
}

/// `session_env` is the TS `launch.options.env`, added over the server's environment.
async fn launch_process(
    services: &Services,
    launch: &ProcessLaunch,
    session_env: Env,
    on_error: impl Fn(Value) -> ExternalLauncherError,
) -> Result<(), ExternalLauncherError> {
    // Inherited ELECTRON_RUN_AS_NODE would make Electron apps opened by this launcher run as Node and exit.
    let mut env = services.host_environment.clone();
    env.remove("ELECTRON_RUN_AS_NODE");
    env.extend(session_env);
    let command = StandardCommand {
        command: launch.command.clone(),
        args: launch.args.clone(),
        options: launch.options.clone(),
        env: Some(env),
    };
    let not_spawned =
        |error: std::io::Error| on_error(spawn_cause(&error, &launch.command, &launch.args));
    if launch.wait_for_exit == Some(true) {
        let (_, exit_code) = services
            .spawner
            .output(command)
            .await
            .map_err(not_spawned)?;
        if exit_code != 0 {
            let status = format!("{} exited with status {exit_code}", launch.command);
            return Err(on_error(error_cause(&status)));
        }
        return Ok(());
    }
    services
        .spawner
        .spawn_unref(command)
        .await
        .map_err(not_spawned)
}

async fn launch_browser(services: &Services, target: &str) -> Result<(), ExternalLauncherError> {
    let launch = resolve_browser_launch(services, target);
    launch_process(services, &launch, Env::new(), |cause| {
        ExternalLauncherError::BrowserSpawn {
            target: target.to_string(),
            command: launch.command.clone(),
            args: launch.args.clone(),
            cause: Box::new(cause),
        }
    })
    .await
}

async fn launch_editor_process(
    services: &Services,
    launch: &EditorLaunch,
) -> Result<(), ExternalLauncherError> {
    let env = read_command_lookup_env(&services.config_env);
    if !services.is_command_available(&launch.command, &env) {
        return Err(ExternalLauncherError::CommandNotFound {
            editor: launch.editor.clone(),
            command: launch.command.clone(),
        });
    }
    let ResolvedSpawnCommand {
        command,
        args,
        shell,
    } = resolve_spawn_command_on(
        &SpawnCommandHost::new(
            &services.platform,
            &services.host_environment,
            &*services.resolve_executable,
            &services.command_cache,
        ),
        &launch.command,
        &launch.args,
        &SpawnCommandOptions {
            env: Some(env),
            ..SpawnCommandOptions::default()
        },
    );
    if shell
        && launch
            .args
            .iter()
            .any(|arg| is_windows_shim_unsafe_arg(arg))
    {
        return Err(ExternalLauncherError::UnsupportedTarget {
            editor: launch.editor.clone(),
        });
    }
    let ignore = || Some("ignore".to_string());
    let process = ProcessLaunch {
        command,
        args,
        options: ProcessLaunchOptions {
            detached: Some(launch.detached.unwrap_or(true)),
            shell: Some(shell),
            stdin: ignore(),
            stdout: ignore(),
            stderr: ignore(),
        },
        wait_for_exit: Some(launch.wait_for_exit.unwrap_or(false)),
    };
    let session_env = read_graphical_session_env(services).await;
    launch_process(services, &process, session_env, |cause| {
        ExternalLauncherError::EditorSpawn {
            editor: launch.editor.clone(),
            target: launch.target.clone(),
            command: process.command.clone(),
            args: process.args.clone(),
            cause: Box::new(cause),
        }
    })
    .await
}

/// `ChildProcessSpawner` over tokio.
pub struct NodeChildProcessSpawner;

fn tokio_command(command: &StandardCommand) -> tokio::process::Command {
    #[cfg(windows)]
    let mut process = {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut process = if command.options.shell == Some(true) {
            // Node's `shell: true` on Windows.
            let mut process = tokio::process::Command::new(
                std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()),
            );
            process
                .args(["/d", "/s", "/c"])
                .raw_arg(format!("\"{}\"", command.command));
            process
        } else {
            tokio::process::Command::new(&command.command)
        };
        // ortresd has no console under the desktop app, so a helper would open one of its own.
        process.creation_flags(if command.options.detached == Some(true) {
            DETACHED_PROCESS
        } else {
            CREATE_NO_WINDOW
        });
        process
    };
    #[cfg(not(windows))]
    let mut process = {
        let mut process = tokio::process::Command::new(&command.command);
        if command.options.detached == Some(true) {
            process.process_group(0);
        }
        process
    };
    process.args(&command.args).stdin(Stdio::null());
    if let Some(env) = &command.env {
        process.env_clear().envs(env);
    }
    process
}

impl ChildProcessSpawner for NodeChildProcessSpawner {
    fn output(&self, command: StandardCommand) -> BoxFuture<'_, std::io::Result<(String, i64)>> {
        Box::pin(async move {
            let output = tokio_command(&command)
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await?;
            let code = output
                .status
                .code()
                .ok_or_else(|| std::io::Error::other(output.status.to_string()))?;
            Ok((
                String::from_utf8_lossy(&output.stdout).into_owned(),
                i64::from(code),
            ))
        })
    }

    fn spawn_unref(&self, command: StandardCommand) -> BoxFuture<'_, std::io::Result<()>> {
        Box::pin(async move {
            // Dropping the handle leaves the child running; tokio still reaps it.
            tokio_command(&command)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(drop)
        })
    }
}

type Cached<T> = Box<dyn Fn() -> BoxFuture<'static, Result<T, String>> + Send + Sync>;

pub struct ExternalLauncher {
    services: Arc<Services>,
    cached_available_editors: Cached<Vec<String>>,
    cached_file_manager_reveal_kind: Cached<Option<&'static str>>,
    cached_stock_windows_folder_verb: Cached<bool>,
}

/// `ExternalLauncher.layer`.
pub fn live() -> ExternalLauncher {
    make(Arc::new(Services::live()))
}

pub fn make(services: Arc<Services>) -> ExternalLauncher {
    make_on(services, Arc::new(TokioClock::new()))
}

fn make_on(services: Arc<Services>, clock: Arc<dyn Clock>) -> ExternalLauncher {
    let editors = Arc::clone(&services);
    let reveal_kind = Arc::clone(&services);
    let folder_verb = Arc::clone(&services);
    ExternalLauncher {
        services,
        cached_available_editors: Box::new(make_stale_while_revalidate_on(
            move || {
                let services = Arc::clone(&editors);
                Box::pin(async move { Ok(resolve_available_editors(&services).await) })
            },
            EDITOR_DISCOVERY_CACHE_TTL,
            Arc::clone(&clock),
        )),
        cached_file_manager_reveal_kind: Box::new(make_stale_while_revalidate_on(
            move || {
                let services = Arc::clone(&reveal_kind);
                Box::pin(async move { Ok(resolve_file_manager_reveal_kind(&services).await) })
            },
            EDITOR_DISCOVERY_CACHE_TTL,
            Arc::clone(&clock),
        )),
        cached_stock_windows_folder_verb: Box::new(make_stale_while_revalidate_on(
            move || {
                let services = Arc::clone(&folder_verb);
                Box::pin(async move { Ok(has_stock_windows_folder_verb(&services).await) })
            },
            EDITOR_DISCOVERY_CACHE_TTL,
            clock,
        )),
    }
}

impl ExternalLauncher {
    /// `Err` only when discovery outlasts the cache's refresh timeout.
    pub async fn resolve_available_editors(&self) -> Result<Vec<String>, String> {
        (self.cached_available_editors)().await
    }

    /// Requires file-manager in `resolve_available_editors`; Linux relies on its directory-handler probe.
    pub async fn resolve_file_manager_reveal_kind(&self) -> Result<Option<&'static str>, String> {
        (self.cached_file_manager_reveal_kind)().await
    }

    pub async fn launch_browser(&self, target: &str) -> Result<(), ExternalLauncherError> {
        launch_browser(&self.services, target).await
    }

    pub async fn launch_editor(
        &self,
        input: &LaunchEditorInput,
    ) -> Result<(), ExternalLauncherError> {
        launch_editor(&self.services, input, async || {
            (self.cached_stock_windows_folder_verb)()
                .await
                .unwrap_or(false)
        })
        .await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "external_launcher_tests.rs"]
mod file_tests;

#[cfg(test)]
#[path = "golden_tests.rs"]
mod golden_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use super::super::is_usable_file_manager_command::tests::{
        FakeSpawner, at, env, input, services, succeed,
    };
    use super::*;

    pub(super) fn reveal(target: &str) -> LaunchEditorInput {
        LaunchEditorInput {
            reveal: Some(true),
            ..input("file-manager", target)
        }
    }

    pub(super) fn decode(command: &StandardCommand) -> String {
        const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut bytes = Vec::new();
        let (mut bits, mut count) = (0u32, 0);
        for byte in command.args.last().unwrap().bytes().filter(|b| *b != b'=') {
            bits = (bits << 6)
                | u32::try_from(TABLE.iter().position(|t| *t == byte).unwrap()).unwrap();
            count += 6;
            if count >= 8 {
                count -= 8;
                bytes.push(u8::try_from((bits >> count) & 0xff).unwrap());
            }
        }
        let units: Vec<u16> = bytes
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16(&units).unwrap()
    }

    pub(super) fn commands(spawner: &FakeSpawner) -> Vec<StandardCommand> {
        spawner.spawned.lock().unwrap().clone()
    }

    // TS: "opens home-relative targets using the server home directory"
    #[tokio::test]
    async fn opens_home_relative_targets_using_the_server_home_directory() {
        let (services, spawner) = services("darwin", &[], &["open", "code", "idea"], succeed());
        let launcher = make(Arc::new(services));
        for cwd in [
            "~/Applications/My App.app",
            "/Applications/My App.app",
            "/tmp/a:12",
        ] {
            launcher
                .launch_editor(&LaunchEditorInput {
                    position: at(Some(5), None),
                    ..input("file-manager", cwd)
                })
                .await
                .unwrap();
        }
        launcher
            .launch_editor(&input("vscode", "~/notes/todo.md:3"))
            .await
            .unwrap();
        launcher
            .launch_editor(&LaunchEditorInput {
                project_root: Some("~/notes".to_string()),
                ..input("idea", "~/notes/todo.md:3")
            })
            .await
            .unwrap();
        // `expand_home_path` joins with the host separator.
        let args: Vec<Vec<String>> = commands(&spawner)
            .into_iter()
            .map(|command| {
                command
                    .args
                    .iter()
                    .map(|arg| arg.replace('\\', "/"))
                    .collect()
            })
            .collect();
        assert_eq!(
            args,
            [
                vec!["/Users/server/Applications/My App.app"],
                vec!["/Applications/My App.app"],
                vec!["/tmp/a:12"],
                vec!["--goto", "/Users/server/notes/todo.md:3"],
                vec![
                    "/Users/server/notes",
                    "--line",
                    "3",
                    "/Users/server/notes/todo.md"
                ],
            ]
        );
    }

    // TS: "reports a Finder reveal that open -R rejects"
    #[tokio::test]
    async fn reports_a_finder_reveal_that_open_r_rejects() {
        let (mut services, spawner) = services(
            "darwin",
            &[],
            &["open"],
            Box::new(|_| Ok((String::new(), 1))),
        );
        services.exists = Box::new(|_| Ok(true));
        let error = make(Arc::new(services))
            .launch_editor(&reveal("/tmp/linked-file.txt"))
            .await
            .unwrap_err();
        assert_eq!(commands(&spawner)[0].args, ["-R", "/tmp/linked-file.txt"]);
        assert!(
            matches!(&error, ExternalLauncherError::EditorSpawn { cause, .. }
            if cause["message"] == "open exited with status 1")
        );
        assert!(error.to_string().contains("/tmp/linked-file.txt"));
    }

    // TS: "launched browsers and editors do not inherit ELECTRON_RUN_AS_NODE"
    #[tokio::test]
    async fn launches_do_not_inherit_electron_run_as_node() {
        let entries = [("PATH", "/bin"), ("DISPLAY", ":0")];
        let (mut services, spawner) = services("linux", &entries, &["code"], succeed());
        services
            .host_environment
            .insert("ELECTRON_RUN_AS_NODE".into(), "1".into());
        let launcher = make(Arc::new(services));
        launcher
            .launch_browser("https://example.com")
            .await
            .unwrap();
        launcher
            .launch_editor(&input("vscode", "/workspace"))
            .await
            .unwrap();
        let spawned = commands(&spawner);
        assert_eq!(
            spawned
                .iter()
                .map(|command| command.command.as_str())
                .collect::<Vec<_>>(),
            ["xdg-open", "code"]
        );
        for command in spawned {
            assert_eq!(command.env, Some(env(&entries)));
        }
    }

    // TS: "a Linux editor launch without a display takes the desktop session's display from the
    // systemd user manager"
    #[tokio::test]
    async fn a_launch_without_a_display_takes_the_sessions_display() {
        let session = r#"{"type":"as","data":["DISPLAY=:0","HOME=/home/user","WAYLAND_DISPLAY=wayland-1","XAUTHORITY=/home/user/auth files/cookie"]}"#;
        let full = [
            ("PATH", "/bin"),
            ("DISPLAY", ":0"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("XAUTHORITY", "/home/user/auth files/cookie"),
        ];
        for (manager, expected) in [
            (Ok(session), env(&full)),
            (Ok("invalid JSON"), env(&full[..1])),
            (Ok(r#"{"data":[42]}"#), env(&full[..1])),
            (Err("NotFound"), env(&full[..1])),
        ] {
            let (services, spawner) = services(
                "linux",
                &[("PATH", "/bin")],
                &["codium"],
                Box::new(move |command| match command.command.as_str() {
                    "busctl" => manager
                        .map(|stdout: &str| (stdout.to_string(), 0))
                        .map_err(str::to_string),
                    _ => Ok((String::new(), 0)),
                }),
            );
            let launcher = make(Arc::new(services));
            launcher
                .launch_editor(&input("vscodium", "/workspace"))
                .await
                .unwrap();
            launcher
                .launch_browser("https://example.com")
                .await
                .unwrap();
            let spawned = commands(&spawner);
            let env_of = |name: &str| {
                spawned
                    .iter()
                    .find(|command| command.command == name)
                    .and_then(|command| command.env.clone())
            };
            // Only editors borrow the session display; a browser must not open on that screen.
            assert_eq!(env_of("xdg-open"), Some(env(&full[..1])));
            assert_eq!(env_of("codium"), Some(expected));
        }
    }

    // TS: "a Linux server without a display offers and opens the file manager on the desktop
    // session's display" (launch half)
    #[tokio::test]
    async fn opens_the_file_manager_on_the_sessions_display() {
        for (data, opens) in [
            (r#"{"data":["DISPLAY=:0","HOME=/home/user"]}"#, true),
            (r#"{"data":["HOME=/home/user"]}"#, false),
        ] {
            let (services, spawner) = services(
                "linux",
                &[("PATH", "/bin")],
                &["xdg-open", "xdg-mime"],
                Box::new(move |command| {
                    Ok(match command.command.as_str() {
                        "busctl" => (data.to_string(), 0),
                        "xdg-mime" => ("org.kde.dolphin.desktop\n".to_string(), 0),
                        _ => (String::new(), 0),
                    })
                }),
            );
            let opened = make(Arc::new(services))
                .launch_editor(&input("file-manager", "/workspace"))
                .await;
            assert_eq!(opened.is_ok(), opens);
            let open = commands(&spawner)
                .into_iter()
                .find(|command| command.command == "xdg-open");
            assert_eq!(
                open.map(|command| (command.args, command.env)),
                opens.then(|| (
                    vec!["/workspace".to_string()],
                    Some(env(&[("PATH", "/bin"), ("DISPLAY", ":0")]))
                ))
            );
        }
    }

    async fn launch_windows_shim_editor(
        cwd: &str,
    ) -> (Result<(), ExternalLauncherError>, Vec<StandardCommand>) {
        let (mut services, spawner) = services("win32", &[], &["code"], succeed());
        services.resolve_executable = Box::new(|command, _, _| {
            Some(if command == "code" {
                "C:\\Program Files\\Microsoft VS Code\\bin\\code.CMD".to_string()
            } else {
                command.to_string()
            })
        });
        let result = make(Arc::new(services))
            .launch_editor(&input("vscode", cwd))
            .await;
        (result, commands(&spawner))
    }

    // TS: "launches an installed editor with platform-safe arguments"
    #[tokio::test]
    async fn launches_an_installed_editor_with_platform_safe_arguments() {
        let (result, spawned) =
            launch_windows_shim_editor("C:\\workspace with spaces\\src\\index.ts:12:4").await;
        result.unwrap();
        assert_eq!(
            spawned[0].command,
            [
                r#"^"C:\Program^ Files\Microsoft^ VS^ Code\bin\code.CMD^""#,
                r#"^"--goto^""#,
                r#"^"C:\workspace^ with^ spaces\src\index.ts:12:4^""#,
            ]
            .join(" ")
        );
        assert!(spawned[0].args.is_empty());
        assert_eq!(spawned[0].options.shell, Some(true));
        assert_eq!(spawned[0].options.detached, Some(true));
    }

    // TS: "does not start a Windows command shim for a path with a $0"
    #[tokio::test]
    async fn does_not_start_a_windows_command_shim_for_unsafe_paths() {
        for cwd in [
            "C:\\workspace\\file.ts\r\ncalc.exe",
            "C:\\workspace\\file.ts\ncalc.exe",
            "C:\\workspace\\file.ts\" & calc.exe & \"",
        ] {
            let (result, spawned) = launch_windows_shim_editor(cwd).await;
            assert!(spawned.is_empty());
            assert!(matches!(
                result,
                Err(ExternalLauncherError::UnsupportedTarget { .. })
            ));
        }
    }

    // TS: "starts a Windows command shim for unicode paths with cmd metacharacters"
    #[tokio::test]
    async fn starts_a_windows_command_shim_for_unicode_paths_with_metacharacters() {
        let (result, spawned) =
            launch_windows_shim_editor("C:\\Users\\jö\\R&D (100%)\\naïve ^file!.ts:3:7").await;
        result.unwrap();
        assert!(
            spawned[0]
                .command
                .ends_with(r#" ^"--goto^" ^"C:\Users\jö\R^&D^ ^(100^%^)\naïve^ ^^file^!.ts:3:7^""#)
        );
    }

    // TS: "opens Windows folders through the default shell handler" (source text; the TS case
    // also runs it through PowerShell)
    #[tokio::test]
    async fn opens_windows_folders_through_the_default_shell_handler() {
        let powershell = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
        let (services, spawner) = services("win32", &[], &["explorer", powershell], succeed());
        make(Arc::new(services))
            .launch_editor(&input(
                "file-manager",
                "C:/workspace [draft]/author's ‘left’",
            ))
            .await
            .unwrap();
        let spawned = commands(&spawner);
        assert_eq!(spawned[0].command, powershell);
        assert_eq!(spawned[0].options.detached, Some(false));
        assert_eq!(
            decode(&spawned[0]),
            "Invoke-Item -LiteralPath 'C:\\workspace [draft]\\author''s ‘‘left’’'"
        );
    }

    #[test]
    fn a_reveal_names_the_folder_class_of_the_parent() {
        let source = |target: &str| {
            build_file_manager_reveal_power_shell_source(target, &win32_dirname(target))
        };
        let in_folder = source("C:\\repo\\file.txt");
        assert!(in_folder.contains("$folderVerb = 'Directory', 'Folder' |"));
        assert!(in_folder.contains("{ Invoke-Item -LiteralPath 'C:\\repo' }"));
        assert!(in_folder.ends_with(
            r#"else { Start-Process 'explorer.exe' -ArgumentList ('/select,"' + 'C:\repo\file.txt' + '"') }"#
        ));
        let in_drive = source("C:\\file.txt");
        assert!(in_drive.contains("$folderVerb = 'Drive', 'Folder' |"));
        assert!(in_drive.contains("{ Invoke-Item -LiteralPath 'C:\\' }"));
    }

    #[test]
    fn dirnames_match_node() {
        for (path, expected) in [
            ("C:\\a\\b", "C:\\a"),
            ("C:\\a\\", "C:\\"),
            ("\\\\srv\\share\\f", "\\\\srv\\share\\"),
            ("\\\\srv\\share\\d\\f", "\\\\srv\\share\\d"),
            ("a", "."),
        ] {
            assert_eq!(win32_dirname(path), expected);
        }
        for (path, expected) in [("/a/b/", "/a"), ("/a", "/"), ("/", "/"), ("a/b", "a")] {
            assert_eq!(posix_dirname(path), expected);
        }
    }

    // TS: "reveals a WSL file in Windows File Explorer through its UNC path"
    #[tokio::test]
    async fn reveals_a_wsl_file_through_its_unc_path() {
        let target = "/home/t3/workspace [draft]/author's ‘$media/clip|draft.mp4";
        let (mut services, spawner) = services(
            "linux",
            &[
                ("WSL_DISTRO_NAME", "Ubuntu-24.04"),
                ("WSL_INTEROP", "/run/WSL/1_interop"),
            ],
            &["explorer.exe", "powershell.exe", "xdg-open"],
            succeed(),
        );
        services.exists = Box::new(move |path| Ok(path == target));
        let launcher = make(Arc::new(services));
        assert_eq!(
            launcher.resolve_file_manager_reveal_kind().await,
            Ok(Some("file-explorer"))
        );
        assert!(
            launcher
                .resolve_available_editors()
                .await
                .unwrap()
                .contains(&"file-manager".to_string())
        );
        launcher.launch_editor(&reveal(target)).await.unwrap();
        let spawned = commands(&spawner).pop().unwrap();
        assert_eq!(spawned.command, "powershell.exe");
        assert_eq!(spawned.options.detached, Some(true));
        let source = decode(&spawned);
        assert!(source.contains("'Directory', 'Folder'"));
        assert!(source.contains(
            "Invoke-Item -LiteralPath '\\\\wsl.localhost\\Ubuntu-24.04\\home\\t3\\workspace [draft]\\author''s ‘‘$media'"
        ));
        assert!(source.contains(
            "'\\\\wsl.localhost\\Ubuntu-24.04\\home\\t3\\workspace [draft]\\author''s ‘‘$media\\clip|draft.mp4'"
        ));
    }

    const STOCK_FOLDER_VERB: &str =
        "\r\nHKEY_CLASSES_ROOT\\Directory\\shell\r\n    (Default)    REG_SZ    none\r\n\r\n";

    // TS: "selects the file with Explorer on stock Windows" and the two rows that keep PowerShell,
    // plus "does not ask Explorer to select a file that does not exist"
    #[tokio::test]
    async fn only_stock_windows_selects_an_existing_file_with_explorer() {
        for (stdout, code, exists, native) in [
            (STOCK_FOLDER_VERB, 0, true, true),
            ("    (Default)    REG_SZ    open\r\n", 0, true, false),
            ("", 1, true, false),
            (STOCK_FOLDER_VERB, 0, false, false),
        ] {
            let (mut services, spawner) = services(
                "win32",
                &[("SYSTEMROOT", "C:\\Windows")],
                &["explorer"],
                Box::new(move |_| Ok((stdout.to_string(), code))),
            );
            type Calls = Arc<Mutex<Vec<(String, Vec<String>)>>>;
            let verbatim: Calls = Arc::default();
            let sink = Arc::clone(&verbatim);
            services.exists = Box::new(move |_| Ok(exists));
            services.windows_verbatim_spawn = Arc::new(move |command, args| {
                sink.lock()
                    .unwrap()
                    .push((command.to_string(), args.to_vec()));
                Ok(())
            });
            let result = make(Arc::new(services))
                .launch_editor(&reveal("C:/Users/t3/my project/a,b.ts"))
                .await;
            let verbatim = verbatim.lock().unwrap().clone();
            if !exists {
                assert!(verbatim.is_empty());
                assert!(matches!(
                    result,
                    Err(ExternalLauncherError::RevealTargetMissing { .. })
                ));
                continue;
            }
            let spawned = commands(&spawner);
            assert_eq!(spawned.len(), 1);
            assert_eq!(spawned[0].command, "C:\\Windows\\System32\\reg.exe");
            if native {
                result.unwrap();
                assert_eq!(
                    verbatim,
                    [(
                        "C:\\Windows\\explorer.exe".to_string(),
                        vec!["/select,\"C:\\Users\\t3\\my project\\a,b.ts\"".to_string()]
                    )]
                );
            } else {
                assert!(verbatim.is_empty());
                // The PowerShell launch is reached; this host has no powershell.exe to run it.
                assert_eq!(
                    result,
                    Err(ExternalLauncherError::CommandNotFound {
                        editor: "file-manager".to_string(),
                        command: "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
                            .to_string(),
                    })
                );
            }
        }
    }

    // TS: "selects a file over D-Bus on " Linux and WSLg without interop PowerShell
    #[tokio::test]
    async fn selects_a_file_over_d_bus() {
        let target = "/workspace/media/a 'quoted' \"clip\" #100% ? é\\name.mp4";
        for wsl in [false, true] {
            let mut entries = vec![("WAYLAND_DISPLAY", "wayland-1")];
            let mut available = vec!["xdg-open", "xdg-mime", "gdbus"];
            if wsl {
                entries.push(("WSL_DISTRO_NAME", "Ubuntu-24.04"));
                entries.push(("WSL_INTEROP", "/run/WSL/1_interop"));
                available.push("explorer.exe");
            }
            let (mut services, spawner) = services(
                "linux",
                &entries,
                &available,
                Box::new(|_| Ok(("com.thisisgm.flea.desktop\n".to_string(), 0))),
            );
            services.exists = Box::new(|_| Ok(true));
            make(Arc::new(services))
                .launch_editor(&reveal(target))
                .await
                .unwrap();
            let spawned: Vec<StandardCommand> = commands(&spawner)
                .into_iter()
                .filter(|command| command.command != "xdg-mime")
                .collect();
            assert_eq!(spawned.len(), 1);
            assert_eq!(spawned[0].command, "gdbus");
            assert_eq!(
                spawned[0].args,
                [
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.FileManager1",
                    "--object-path",
                    "/org/freedesktop/FileManager1",
                    "--method",
                    "org.freedesktop.FileManager1.ShowItems",
                    "[\"file:///workspace/media/a%20'quoted'%20%22clip%22%20%23100%25%20%3F%20%C3%A9%5Cname.mp4\"]",
                    "",
                ]
            );
        }
    }
}
