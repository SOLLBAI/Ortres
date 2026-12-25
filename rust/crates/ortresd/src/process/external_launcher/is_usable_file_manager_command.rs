#![allow(dead_code)]

//! Port of `apps/server/src/process/externalLauncher.ts` lines 320–632 (part 2 of 3): which
//! editors and file managers this host offers, and how a launch request resolves to a command.
//!
//! The Effect services (platform, config env, file system, command lookup, spawner) are the
//! fields of [`Services`].

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ortres_shared::editor::{Editor, EditorResolutionSeams, VersionProbe, resolve_editor_command};
use ortres_shared::host_process;
use ortres_shared::shell::{CommandResolutionCache, resolve_spawn_executable_with_node};
use serde_json::{Value, json};

use super::build_file_manager_reveal_power_shell_source::{
    NodeChildProcessSpawner, normalize_windows_file_manager_path, power_shell_file_manager_launch,
    read_graphical_session_env, resolve_file_manager_reveal_launch,
};
use super::{
    EditorDefinition, EditorLaunch, EditorLaunchStyle, LaunchEditorPosition, ProcessLaunch,
    ProcessLaunchOptions, WINDOWS_POWERSHELL_DETACHED, WSL_POWERSHELL_COMMAND,
    detached_ignore_stdio_options, escape_power_shell_string_literal,
    file_manager_command_for_platform, has_graphical_linux_session,
    has_usable_linux_directory_handler, read_browser_launch_env, read_command_lookup_env,
    resolve_command_editor_args, resolve_power_shell_path, resolve_windows_browser_launch,
    resolve_wsl_power_shell_path, should_use_windows_host_from_wsl,
};
use crate::windows_verbatim_spawn::{WindowsVerbatimSpawn, spawn_detached_verbatim};

pub type Env = HashMap<String, String>;
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `ChildProcess.make(command, args, options)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandardCommand {
    pub command: String,
    pub args: Vec<String>,
    pub options: ProcessLaunchOptions,
    /// The whole child environment (`extendEnv: false`), or the server's own.
    pub env: Option<Env>,
}

impl StandardCommand {
    pub fn new(command: &str, args: &[&str]) -> Self {
        Self {
            command: command.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            options: ProcessLaunchOptions {
                stdin: Some("ignore".to_string()),
                stderr: Some("ignore".to_string()),
                ..ProcessLaunchOptions::default()
            },
            env: None,
        }
    }
}

/// `ChildProcessSpawner`. Dropping an `output` future must end its child.
pub trait ChildProcessSpawner: Send + Sync {
    /// The child's stdout and exit code.
    fn output(&self, command: StandardCommand) -> BoxFuture<'_, std::io::Result<(String, i64)>>;
    /// Starts the child and lets go of it (`handle.unref`).
    fn spawn_unref(&self, command: StandardCommand) -> BoxFuture<'_, std::io::Result<()>>;
}

/// `SpawnExecutableResolution`: command, platform, env.
pub type SpawnExecutableResolver = Box<dyn Fn(&str, &str, &Env) -> Option<String> + Send + Sync>;

/// `FileSystem.exists`.
pub type Exists = Box<dyn Fn(&str) -> std::io::Result<bool> + Send + Sync>;

/// What the launcher reads from its host.
pub struct Services {
    pub platform: String,
    /// `Config` values: what `readBrowserLaunchEnv` and `readCommandLookupEnv` pick from.
    pub config_env: Env,
    /// `HostProcess.Environment`.
    pub host_environment: Env,
    pub home_directory: String,
    pub commands: EditorResolutionSeams,
    pub resolve_executable: SpawnExecutableResolver,
    pub command_cache: Mutex<CommandResolutionCache>,
    pub spawner: Arc<dyn ChildProcessSpawner>,
    pub exists: Exists,
    pub is_directory: Box<dyn Fn(&str) -> bool + Send + Sync>,
    pub windows_verbatim_spawn: WindowsVerbatimSpawn,
}

/// Runs `<command> --version` through `spawner`.
fn version_probe(spawner: &Arc<dyn ChildProcessSpawner>) -> Box<VersionProbe> {
    let spawner = Arc::clone(spawner);
    Box::new(move |command| {
        let spawner = Arc::clone(&spawner);
        Box::pin(async move {
            spawner
                .output(StandardCommand::new(&command, &["--version"]))
                .await
                .ok()
        })
    })
}

impl Services {
    /// This process's host.
    pub fn live() -> Self {
        let environment: Env = host_process::environment()
            .into_iter()
            .filter_map(|(key, value)| Some((key, value?)))
            .collect();
        let platform = host_process::platform();
        // On POSIX Node repairs a missing HOME, which only its environment carries.
        let home_directory = environment
            .get("HOME")
            .filter(|home| platform != "win32" && !home.is_empty())
            .cloned()
            .unwrap_or_else(host_process::home_directory);
        let spawner: Arc<dyn ChildProcessSpawner> = Arc::new(NodeChildProcessSpawner);
        Self {
            platform: platform.to_string(),
            config_env: environment.clone(),
            host_environment: environment,
            home_directory,
            commands: EditorResolutionSeams::for_platform(platform, version_probe(&spawner)),
            resolve_executable: Box::new(resolve_spawn_executable_with_node),
            command_cache: Mutex::default(),
            spawner,
            exists: Box::new(|path| std::path::Path::new(path).try_exists()),
            is_directory: Box::new(|path| std::path::Path::new(path).is_dir()),
            windows_verbatim_spawn: Arc::new(spawn_detached_verbatim),
        }
    }

    pub(super) fn is_command_available(&self, command: &str, env: &Env) -> bool {
        (self.commands.is_command_available)(command, env)
    }
}

/// `ExternalLauncherError` from `packages/contracts/src/editor.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalLauncherError {
    UnknownEditor {
        editor: String,
    },
    UnsupportedEditor {
        editor: String,
    },
    CommandNotFound {
        editor: String,
        command: String,
    },
    UnsupportedTarget {
        editor: String,
    },
    RevealTargetMissing {
        editor: String,
        target: String,
    },
    BrowserSpawn {
        target: String,
        command: String,
        args: Vec<String>,
        /// As `Schema.Defect()` writes it.
        cause: Box<Value>,
    },
    EditorSpawn {
        editor: String,
        target: String,
        command: String,
        args: Vec<String>,
        /// As `Schema.Defect()` writes it.
        cause: Box<Value>,
    },
}

pub(super) fn command_line(command: &str, args: &[String]) -> String {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

impl fmt::Display for ExternalLauncherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownEditor { editor } => write!(f, "Unknown editor: {editor}"),
            Self::UnsupportedEditor { editor } => write!(f, "Unsupported editor: {editor}"),
            Self::CommandNotFound { command, .. } => {
                write!(f, "Editor command not found: {command}")
            }
            Self::UnsupportedTarget { editor } => write!(
                f,
                "{editor} cannot open a path containing line breaks or double quotes"
            ),
            Self::RevealTargetMissing { target, .. } => {
                write!(f, "No file or folder exists at {target}")
            }
            Self::BrowserSpawn {
                target,
                command,
                args,
                ..
            } => write!(
                f,
                "Failed to launch browser target '{target}' with '{}'",
                command_line(command, args)
            ),
            Self::EditorSpawn {
                editor,
                target,
                command,
                args,
                ..
            } => write!(
                f,
                "Failed to launch '{target}' in {editor} with '{}'",
                command_line(command, args)
            ),
        }
    }
}

impl std::error::Error for ExternalLauncherError {}

impl ExternalLauncherError {
    /// The error as its `Schema.TaggedError` encodes it.
    pub fn to_wire(&self) -> Value {
        match self {
            Self::UnknownEditor { editor } => {
                json!({ "_tag": "ExternalLauncherUnknownEditorError", "editor": editor })
            }
            Self::UnsupportedEditor { editor } => {
                json!({ "_tag": "ExternalLauncherUnsupportedEditorError", "editor": editor })
            }
            Self::CommandNotFound { editor, command } => json!({
                "_tag": "ExternalLauncherCommandNotFoundError",
                "editor": editor,
                "command": command,
            }),
            Self::UnsupportedTarget { editor } => {
                json!({ "_tag": "ExternalLauncherUnsupportedTargetError", "editor": editor })
            }
            Self::RevealTargetMissing { editor, target } => json!({
                "_tag": "ExternalLauncherRevealTargetMissingError",
                "editor": editor,
                "target": target,
            }),
            Self::BrowserSpawn {
                target,
                command,
                args,
                cause,
            } => json!({
                "_tag": "ExternalLauncherBrowserSpawnError",
                "command": command,
                "args": args,
                "cause": cause,
                "target": target,
            }),
            Self::EditorSpawn {
                editor,
                target,
                command,
                args,
                cause,
            } => json!({
                "_tag": "ExternalLauncherEditorSpawnError",
                "command": command,
                "args": args,
                "cause": cause,
                "editor": editor,
                "target": target,
            }),
        }
    }
}

/// `LaunchEditorInput` from `packages/contracts/src/editor.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaunchEditorInput {
    pub cwd: String,
    pub editor: String,
    pub position: Option<LaunchEditorPosition>,
    pub project_root: Option<String>,
    pub reveal: Option<bool>,
}

struct EditorEntry {
    id: &'static str,
    label: &'static str,
    commands: Option<&'static [&'static str]>,
    base_args: &'static [&'static str],
    launch_style: EditorLaunchStyle,
}

const fn entry(
    id: &'static str,
    label: &'static str,
    commands: &'static [&'static str],
    base_args: &'static [&'static str],
    launch_style: EditorLaunchStyle,
) -> EditorEntry {
    EditorEntry {
        id,
        label,
        commands: Some(commands),
        base_args,
        launch_style,
    }
}

use EditorLaunchStyle::{DirectPath, Goto, LineColumn};

/// `EDITORS` from `packages/contracts/src/editor.ts`, without the remote-link fields.
const EDITORS: &[EditorEntry] = &[
    // File and workspace opens must target the IDE even when the Agents Window is active.
    entry("cursor", "Cursor", &["cursor"], &["--classic"], Goto),
    entry("trae", "Trae", &["trae"], &[], Goto),
    entry("kiro", "Kiro", &["kiro"], &["ide"], Goto),
    entry("vscode", "VS Code", &["code"], &[], Goto),
    entry(
        "vscode-insiders",
        "VS Code Insiders",
        &["code-insiders"],
        &[],
        Goto,
    ),
    entry("vscodium", "VSCodium", &["codium"], &[], Goto),
    entry("zed", "Zed", &["zed", "zeditor"], &[], DirectPath),
    // The IDE ships antigravity-ide; agy is the standalone CLI.
    entry(
        "antigravity",
        "Antigravity",
        &["antigravity-ide", "agy-ide"],
        &[],
        Goto,
    ),
    entry("idea", "IntelliJ IDEA", &["idea"], &[], LineColumn),
    entry("aqua", "Aqua", &["aqua"], &[], LineColumn),
    entry("clion", "CLion", &["clion"], &[], LineColumn),
    entry("datagrip", "DataGrip", &["datagrip"], &[], LineColumn),
    entry("dataspell", "DataSpell", &["dataspell"], &[], LineColumn),
    entry("goland", "GoLand", &["goland"], &[], LineColumn),
    entry("phpstorm", "PhpStorm", &["phpstorm"], &[], LineColumn),
    entry("pycharm", "PyCharm", &["pycharm"], &[], LineColumn),
    entry("rider", "Rider", &["rider"], &[], LineColumn),
    entry("rubymine", "RubyMine", &["rubymine"], &[], LineColumn),
    entry("rustrover", "RustRover", &["rustrover"], &[], LineColumn),
    entry("webstorm", "WebStorm", &["webstorm"], &[], LineColumn),
    EditorEntry {
        id: "file-manager",
        label: "File Manager",
        commands: None,
        base_args: &[],
        launch_style: DirectPath,
    },
];

/// `EditorId`.
pub fn is_editor_id(id: &str) -> bool {
    EDITORS.iter().any(|editor| editor.id == id)
}

impl EditorEntry {
    fn to_shared(&self) -> Editor {
        let owned = |values: &[&str]| values.iter().map(|value| (*value).to_string()).collect();
        Editor {
            id: self.id.to_string(),
            label: self.label.to_string(),
            commands: self.commands.map(owned),
            base_args: owned(self.base_args),
            launch_style: match self.launch_style {
                DirectPath => "direct-path",
                Goto => "goto",
                LineColumn => "line-column",
            },
        }
    }
}

pub(super) async fn is_usable_file_manager_command(
    services: &Services,
    command: &str,
    env: &Env,
) -> bool {
    if !services.is_command_available(command, env) {
        return false;
    }
    if command != "xdg-open" {
        return true;
    }
    let has_probe = services.is_command_available("xdg-mime", env);
    has_usable_linux_directory_handler(
        env,
        move |_, _| Box::pin(std::future::ready(has_probe)),
        || async {
            services
                .spawner
                .output(StandardCommand::new(
                    "xdg-mime",
                    &["query", "default", "inode/directory"],
                ))
                .await
                .ok()
        },
    )
    .await
}

// WSL may lack Explorer on PATH or a distro name while WSLg still offers a Linux file manager.
async fn resolve_usable_file_manager_command(services: &Services, env: &Env) -> Option<String> {
    let platform = &services.platform;
    if let Some(command) = file_manager_command_for_platform(platform, env)
        && is_usable_file_manager_command(services, &command, env).await
    {
        return Some(command);
    }
    if should_use_windows_host_from_wsl(platform, env)
        && has_graphical_linux_session(env)
        && is_usable_file_manager_command(services, "xdg-open", env).await
    {
        return Some("xdg-open".to_string());
    }
    None
}

// Reveal uses PowerShell on Windows/WSL, so probe it separately from Explorer availability.
// Linux relies on the file-manager gate's handler probe; WSL re-probes because the gate may use Explorer.
async fn file_manager_reveal_kind_for_platform(
    services: &Services,
    env: &Env,
) -> Option<&'static str> {
    let platform = services.platform.as_str();
    if platform == "darwin" {
        return Some("finder");
    }
    if platform == "win32" {
        return services
            .is_command_available(&resolve_power_shell_path(env), env)
            .then_some("file-explorer");
    }
    if should_use_windows_host_from_wsl(platform, env) {
        if env
            .get("WSL_DISTRO_NAME")
            .is_some_and(|name| !name.trim().is_empty())
            && services.is_command_available("explorer.exe", env)
            && services.is_command_available(WSL_POWERSHELL_COMMAND, env)
        {
            return Some("file-explorer");
        }
        return (has_graphical_linux_session(env)
            && is_usable_file_manager_command(services, "xdg-open", env).await)
            .then_some("files");
    }
    has_graphical_linux_session(env).then_some("files")
}

fn wsl_unc_fallback_path(target: &str, distro_name: &str) -> String {
    let relative_path = target.trim_start_matches('/').replace('/', "\\");
    let separator = if relative_path.is_empty() { "" } else { "\\" };
    format!("\\\\wsl.localhost\\{distro_name}{separator}{relative_path}")
}

// wslpath -w is mount-aware, so a drive remapped in /etc/wsl.conf resolves to the
// real letter and a Linux path resolves to the \\wsl.localhost UNC path. Fall back
// to the UNC form by hand when wslpath is missing or fails.
pub async fn resolve_wsl_file_manager_path(
    spawner: &dyn ChildProcessSpawner,
    target: &str,
    distro_name: &str,
) -> String {
    let probe = spawner.output(StandardCommand::new("wslpath", &["-w", target]));
    match tokio::time::timeout(Duration::from_secs(2), probe).await {
        Ok(Ok((stdout, 0))) if !stdout.trim().is_empty() => stdout.trim().to_string(),
        _ => wsl_unc_fallback_path(target, distro_name),
    }
}

fn build_browser_launch(target: &str, platform: &str, env: &Env) -> ProcessLaunch {
    let open_with = |command: &str| ProcessLaunch {
        command: command.to_string(),
        args: vec![target.to_string()],
        options: detached_ignore_stdio_options(),
        wait_for_exit: None,
    };
    if platform == "darwin" {
        return open_with("open");
    }
    if platform == "win32" {
        return resolve_windows_browser_launch(
            target,
            &resolve_power_shell_path(env),
            WINDOWS_POWERSHELL_DETACHED,
        );
    }
    if should_use_windows_host_from_wsl(platform, env) {
        return resolve_windows_browser_launch(target, resolve_wsl_power_shell_path(), true);
    }
    open_with("xdg-open")
}

async fn build_available_editors(services: &Services, env: &Env) -> Vec<String> {
    let mut available = Vec::new();
    for editor in EDITORS {
        let found = if editor.commands.is_none() {
            resolve_usable_file_manager_command(services, env)
                .await
                .is_some()
        } else {
            resolve_editor_command(
                &editor.to_shared(),
                env,
                &services.platform,
                &services.commands,
            )
            .await
            .is_some()
        };
        if found {
            available.push(editor.id.to_string());
        }
    }
    available
}

pub(super) fn resolve_browser_launch(services: &Services, target: &str) -> ProcessLaunch {
    let env = read_browser_launch_env(&services.config_env);
    build_browser_launch(target, &services.platform, &env)
}

// Editors and the file manager open on the desktop session, so a boot-started
// server discovers and launches them with that session's display.
async fn read_editor_env(services: &Services) -> Env {
    let mut env = read_browser_launch_env(&services.config_env);
    env.extend(read_command_lookup_env(&services.config_env));
    if !has_graphical_linux_session(&env) {
        env.extend(read_graphical_session_env(services).await);
    }
    env
}

pub(super) async fn resolve_available_editors(services: &Services) -> Vec<String> {
    let env = read_editor_env(services).await;
    build_available_editors(services, &env).await
}

/// `FileManagerRevealKind`: `"finder"`, `"file-explorer"` or `"files"`.
pub(super) async fn resolve_file_manager_reveal_kind(services: &Services) -> Option<&'static str> {
    let env = read_editor_env(services).await;
    file_manager_reveal_kind_for_platform(services, &env).await
}

pub(super) const EDITOR_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(60);

/// `/:\d+(?=:|$)/`
fn has_position_segment(target: &str) -> bool {
    target
        .split(':')
        .skip(1)
        .any(|segment| !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()))
}

pub(super) async fn resolve_editor_launch(
    services: &Services,
    input: &LaunchEditorInput,
) -> Result<EditorLaunch, ExternalLauncherError> {
    let platform = services.platform.as_str();
    let env = read_editor_env(services).await;
    let Some(editor_def) = EDITORS.iter().find(|editor| editor.id == input.editor) else {
        return Err(ExternalLauncherError::UnknownEditor {
            editor: input.editor.clone(),
        });
    };
    let target = input.cwd.as_str();
    let mut position = input.position.clone();
    if editor_def.id == "zed"
        && let Some(LaunchEditorPosition {
            line: Some(line),
            column,
        }) = &position
    {
        // Zed resolves existing paths before positions, so ambiguous spellings must stay literal.
        let suffix = column
            .map(|column| format!(":{column}"))
            .unwrap_or_default();
        if has_position_segment(target)
            || (services.exists)(&format!("{target}:{line}{suffix}")).unwrap_or(true)
        {
            position = Some(LaunchEditorPosition {
                line: None,
                column: None,
            });
        }
    }

    if let Some(commands) = editor_def.commands {
        let resolved =
            resolve_editor_command(&editor_def.to_shared(), &env, platform, &services.commands)
                .await;
        let Some((command, mut args)) = resolved else {
            return Err(ExternalLauncherError::CommandNotFound {
                editor: editor_def.id.to_string(),
                command: commands.first().copied().unwrap_or_default().to_string(),
            });
        };
        let is_directory = editor_def.launch_style == Goto && (services.is_directory)(target);
        args.extend(resolve_command_editor_args(
            &EditorDefinition {
                id: editor_def.id,
                launch_style: editor_def.launch_style,
            },
            target,
            is_directory,
            input.project_root.as_deref(),
            position.as_ref(),
        ));
        return Ok(EditorLaunch {
            editor: editor_def.id.to_string(),
            target: target.to_string(),
            command,
            args,
            detached: None,
            wait_for_exit: None,
        });
    }

    let Some(command) = resolve_usable_file_manager_command(services, &env).await else {
        return Err(ExternalLauncherError::UnsupportedEditor {
            editor: input.editor.clone(),
        });
    };

    if input.reveal == Some(true) {
        // Explorer answers /select of a missing path by opening its default folder, not the parent.
        if !(services.exists)(target).unwrap_or(true) {
            return Err(ExternalLauncherError::RevealTargetMissing {
                editor: editor_def.id.to_string(),
                target: target.to_string(),
            });
        }
        return Ok(resolve_file_manager_reveal_launch(services, target, &env, &command).await);
    }

    if platform == "win32" {
        // ShellExecute honours replacement folder handlers that explorer.exe bypasses.
        let literal =
            escape_power_shell_string_literal(&normalize_windows_file_manager_path(target));
        return Ok(EditorLaunch {
            detached: Some(WINDOWS_POWERSHELL_DETACHED),
            ..power_shell_file_manager_launch(
                target,
                &format!("Invoke-Item -LiteralPath {literal}"),
                &resolve_power_shell_path(&env),
            )
        });
    }

    let args = match env.get("WSL_DISTRO_NAME") {
        Some(distro) if command == "explorer.exe" => {
            vec![resolve_wsl_file_manager_path(services.spawner.as_ref(), target, distro).await]
        }
        _ => vec![target.to_string()],
    };
    Ok(EditorLaunch {
        editor: editor_def.id.to_string(),
        target: target.to_string(),
        command,
        args,
        detached: None,
        wait_for_exit: None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod tests {
    use super::*;

    pub type SpawnResult =
        Box<dyn Fn(&StandardCommand) -> Result<(String, i64), String> + Send + Sync>;

    pub struct FakeSpawner {
        pub spawned: Mutex<Vec<StandardCommand>>,
        result: SpawnResult,
    }
    impl ChildProcessSpawner for FakeSpawner {
        fn output(
            &self,
            command: StandardCommand,
        ) -> BoxFuture<'_, std::io::Result<(String, i64)>> {
            let result = (self.result)(&command).map_err(std::io::Error::other);
            self.spawned.lock().unwrap().push(command);
            Box::pin(std::future::ready(result))
        }
        fn spawn_unref(&self, command: StandardCommand) -> BoxFuture<'_, std::io::Result<()>> {
            let result = (self.result)(&command)
                .map(|_| ())
                .map_err(std::io::Error::other);
            self.spawned.lock().unwrap().push(command);
            Box::pin(std::future::ready(result))
        }
    }

    pub fn env(entries: &[(&str, &str)]) -> Env {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    /// `layerTest`: `available` are the commands found on this host.
    pub fn services(
        platform: &str,
        entries: &[(&str, &str)],
        available: &[&str],
        result: SpawnResult,
    ) -> (Services, Arc<FakeSpawner>) {
        let spawner = Arc::new(FakeSpawner {
            spawned: Mutex::default(),
            result,
        });
        let found: Arc<Vec<String>> =
            Arc::new(available.iter().map(|name| (*name).to_string()).collect());
        let (one, many, any) = (Arc::clone(&found), Arc::clone(&found), found);
        let services = Services {
            platform: platform.to_string(),
            config_env: env(entries),
            host_environment: env(entries),
            home_directory: "/Users/server".to_string(),
            commands: EditorResolutionSeams {
                resolve_command_path: Box::new(move |command, _| {
                    one.contains(&command.to_string())
                        .then(|| command.to_string())
                }),
                resolve_command_paths: Box::new(move |command, _, _| {
                    many.iter()
                        .filter(|name| *name == command)
                        .cloned()
                        .collect()
                }),
                is_command_available: Box::new(move |command, _| {
                    any.contains(&command.to_string())
                }),
                probe_version: Box::new(|_| Box::pin(std::future::ready(None))),
                system_directory: Box::new(str::to_owned),
            },
            resolve_executable: Box::new(|command, _, _| Some(command.to_string())),
            command_cache: Mutex::default(),
            spawner: spawner.clone(),
            exists: Box::new(|_| Ok(false)),
            is_directory: Box::new(|_| false),
            windows_verbatim_spawn: Arc::new(|_, _| Ok(())),
        };
        (services, spawner)
    }

    /// `layerTest` with the host's files: commands are looked up on the `PATH` in `entries`.
    pub fn file_services(
        platform: &str,
        entries: &[(&str, &str)],
        result: SpawnResult,
    ) -> (Services, Arc<FakeSpawner>) {
        let (fake, spawner) = services(platform, entries, &[], result);
        let shared: Arc<dyn ChildProcessSpawner> = spawner.clone();
        let services = Services {
            commands: EditorResolutionSeams::for_platform(platform, version_probe(&shared)),
            exists: Box::new(|path| std::path::Path::new(path).try_exists()),
            is_directory: Box::new(|path| std::path::Path::new(path).is_dir()),
            ..fake
        };
        (services, spawner)
    }

    pub fn succeed() -> SpawnResult {
        Box::new(|_| Ok((String::new(), 0)))
    }

    pub fn input(editor: &str, cwd: &str) -> LaunchEditorInput {
        LaunchEditorInput {
            editor: editor.to_string(),
            cwd: cwd.to_string(),
            ..LaunchEditorInput::default()
        }
    }

    pub fn at(line: Option<i64>, column: Option<i64>) -> Option<LaunchEditorPosition> {
        Some(LaunchEditorPosition { line, column })
    }

    // TS: "resolveWslFileManagerPath resolves $target to $expected"
    #[tokio::test]
    async fn resolve_wsl_file_manager_path_resolves_targets() {
        for (target, wslpath, expected) in [
            ("/mnt/d/project", Some("E:\\project"), "E:\\project"),
            (
                "/home/user/repo",
                None,
                "\\\\wsl.localhost\\Ubuntu-24.04\\home\\user\\repo",
            ),
            ("/", None, "\\\\wsl.localhost\\Ubuntu-24.04"),
        ] {
            let (services, spawner) = services(
                "linux",
                &[],
                &[],
                Box::new(move |_| {
                    Ok(wslpath.map_or((String::new(), 1), |path| (format!("{path}\n"), 0)))
                }),
            );
            assert_eq!(
                resolve_wsl_file_manager_path(services.spawner.as_ref(), target, "Ubuntu-24.04")
                    .await,
                expected
            );
            assert_eq!(spawner.spawned.lock().unwrap()[0].command, "wslpath");
        }
    }

    // TS: "opens a project folder in a new VS Code window and a file in the existing one"
    #[tokio::test]
    async fn opens_a_project_folder_in_a_new_window_and_a_file_in_the_existing_one() {
        let (mut services, _) = services(
            "linux",
            &[("DISPLAY", ":0")],
            &["code", "zeditor", "idea"],
            succeed(),
        );
        services.is_directory =
            Box::new(|path| ["/p", "/p/build:2026", "/p/a:12:1:1"].contains(&path));
        services.exists = Box::new(|path| Ok(["/p/a:12:1:1", "/p/position.txt:7"].contains(&path)));
        for (editor, cwd, position, expected) in [
            ("vscode", "/p", None, vec!["--new-window", "/p"]),
            (
                "vscode",
                "/p/file.ts:3:7",
                None,
                vec!["--goto", "/p/file.ts:3:7"],
            ),
            (
                "vscode",
                "/p/build:2026",
                None,
                vec!["--new-window", "/p/build:2026"],
            ),
            ("vscode", "/p/a:12", at(None, None), vec!["/p/a:12"]),
            ("zed", "/p/a:12", at(None, None), vec!["/p/a:12"]),
            (
                "zed",
                "/p/position.txt",
                at(Some(5), Some(3)),
                vec!["/p/position.txt:5:3"],
            ),
            (
                "zed",
                "/p/position.txt",
                at(Some(7), None),
                vec!["/p/position.txt"],
            ),
            (
                "idea",
                "/p/a:12",
                at(Some(5), Some(3)),
                vec!["--line", "5", "--column", "2", "/p/a:12"],
            ),
        ] {
            let launch = resolve_editor_launch(
                &services,
                &LaunchEditorInput {
                    position,
                    ..input(editor, cwd)
                },
            )
            .await
            .unwrap();
            assert_eq!(launch.args, expected, "{editor} {cwd}");
        }
    }

    // TS: "a Linux server without a display offers and opens the file manager on the desktop
    // session's display" (discovery half)
    #[tokio::test]
    async fn a_server_without_a_display_offers_the_sessions_file_manager() {
        for (data, offered) in [
            (r#"["DISPLAY=:0","HOME=/home/user"]"#, true),
            (r#"["HOME=/home/user"]"#, false),
        ] {
            let (services, _) = services(
                "linux",
                &[],
                &["xdg-open", "xdg-mime"],
                Box::new(move |command| {
                    Ok(match command.command.as_str() {
                        "busctl" => (format!(r#"{{"type":"as","data":{data}}}"#), 0),
                        _ => ("org.kde.dolphin.desktop\n".to_string(), 0),
                    })
                }),
            );
            assert_eq!(
                resolve_available_editors(&services)
                    .await
                    .contains(&"file-manager".to_string()),
                offered
            );
            assert_eq!(
                resolve_file_manager_reveal_kind(&services).await,
                offered.then_some("files")
            );
        }
    }

    #[tokio::test]
    async fn reveal_kind_follows_the_platform() {
        let powershell = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
        for (platform, available, expected) in [
            ("darwin", vec![], Some("finder")),
            ("win32", vec![powershell], Some("file-explorer")),
            ("win32", vec![], None),
        ] {
            let (services, _) = services(platform, &[], &available, succeed());
            assert_eq!(resolve_file_manager_reveal_kind(&services).await, expected);
        }
        let wsl = [
            ("WSL_DISTRO_NAME", "Ubuntu-24.04"),
            ("WSL_INTEROP", "/run/WSL/1_interop"),
        ];
        let (services, _) = services(
            "linux",
            &wsl,
            &["explorer.exe", "powershell.exe"],
            succeed(),
        );
        assert_eq!(
            resolve_file_manager_reveal_kind(&services).await,
            Some("file-explorer")
        );
    }

    #[tokio::test]
    async fn unknown_missing_and_unsupported_editors_fail() {
        let (services, _) = services("linux", &[], &[], Box::new(|_| Err("missing".into())));
        for (editor, message) in [
            ("nano", "Unknown editor: nano"),
            ("vscode", "Editor command not found: code"),
            ("file-manager", "Unsupported editor: file-manager"),
        ] {
            let error = resolve_editor_launch(&services, &input(editor, "/workspace"))
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), message);
        }
    }

    #[test]
    fn browser_launch_follows_the_platform() {
        let launch = |platform, entries: &[(&str, &str)]| {
            build_browser_launch("https://example.com", platform, &env(entries))
        };
        assert_eq!(launch("darwin", &[]).command, "open");
        assert_eq!(launch("linux", &[]).command, "xdg-open");
        let windows = launch("win32", &[]);
        assert_eq!(windows.options.detached, Some(false));
        let wsl = launch("linux", &[("WSL_DISTRO_NAME", "Ubuntu")]);
        assert_eq!(wsl.command, resolve_wsl_power_shell_path());
        assert_eq!(wsl.options.detached, Some(true));
    }
}
