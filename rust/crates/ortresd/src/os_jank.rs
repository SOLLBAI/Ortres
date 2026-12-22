#![allow(dead_code)]
//! Port of `apps/server/src/os-jank.ts`.

use std::collections::HashMap;
use std::io::{ErrorKind, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::is_command_available::{resolve_windows_environment, set_windows_path};
use ortres_shared::shell::windows_environment_value_command::{
    CommandAvailability, LoginShellReadOptions, WindowsShellEnvironment,
    extract_environment_values, merge_path_values, read_environment_from_login_shell,
};
use ortres_shared::shell::{
    CommandAvailabilityOptions, ExecFileOptions, ExecFileSyncLike, WindowsEnvironmentProbeOptions,
    build_environment_capture_command, exec_file_sync, list_login_shell_candidates,
    merge_path_entries, read_path_from_launchctl, read_user_home_directory,
};
use serde_json::Value;

use crate::process::node_child_process_spawner::{NodeChildProcessSpawner, StdioOption};
use crate::process_runner::ChildProcessSpawner;

pub use ortres_paths::expand_home_path;

/// `HostProcess.Environment`.
type Environment = HashMap<String, String>;

fn log_path_hydration_warning(message: &str, error: &str) {
    let _ = writeln!(std::io::stderr(), "[server] {message} {error}");
}

// __MISE_DIFF is mise's record of the PATH entries it added. It must travel
// with the shell's PATH, or `mise x` can rebuild PATH behind a same-named
// wrapper (`exec mise x claude -- claude`) that then re-runs itself forever.
const LOGIN_SHELL_ENV_NAMES: [&str; 4] =
    ["PATH", "__MISE_DIFF", "JAVA_HOME", "ORTRES_FEATURE_FLAGS"];
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(15);
const SLOW_LOGIN_SHELL_TIMEOUT_MS: u64 = 20_000;

fn login_shell_env_names() -> Vec<String> {
    LOGIN_SHELL_ENV_NAMES.map(str::to_owned).to_vec()
}

fn read_login_shell_environment(
    shell: &str,
    exec_file: &ExecFileSyncLike,
) -> Result<Environment, String> {
    // Use a non-interactive login shell (-lc) on the synchronous startup path to avoid
    // blocking for seconds on heavy ~/.zshrc interactive setups; interactive-only PATH
    // entries are merged asynchronously via refresh_path_from_login_shell.
    let options = LoginShellReadOptions {
        interactive: Some(false),
    };
    read_environment_from_login_shell(
        shell,
        &login_shell_env_names(),
        Some(exec_file),
        Some(&options),
    )
}

/// `readSlowLoginShellEnvironment`.
fn read_slow_login_shell_environment(
    shell: &str,
    exec_file: &Arc<ExecFileSyncLike>,
) -> Result<Environment, String> {
    let exec_file = Arc::clone(exec_file);
    let slow = move |file: &str, args: &[String], options: &ExecFileOptions| {
        let options = ExecFileOptions {
            timeout: SLOW_LOGIN_SHELL_TIMEOUT_MS,
            ..options.clone()
        };
        exec_file(file, args, &options)
    };
    read_login_shell_environment(shell, &slow)
}

/// `applyLoginShellEnvironment`.
fn apply_login_shell_environment(
    env: &mut Environment,
    platform: &str,
    shell_environment: &Environment,
    fallback_path: Option<&str>,
) {
    let value = |name: &str| {
        shell_environment
            .get(name)
            .filter(|value| !value.is_empty())
    };
    let shell_path = shell_environment.get("PATH").map(String::as_str);
    let merged_path = merge_path_entries(
        shell_path.or(fallback_path),
        env.get("PATH").map(String::as_str),
        platform,
    );
    if let Some(merged_path) = merged_path {
        env.insert("PATH".to_owned(), merged_path);
    }
    if value("PATH").is_some()
        && let Some(mise_diff) = value("__MISE_DIFF")
    {
        env.insert("__MISE_DIFF".to_owned(), mise_diff.clone());
    }
    // Android SDK tools are Java programs. A keg-only JDK (Homebrew's openjdk)
    // is only reachable through the JAVA_HOME the shell profile sets.
    if env.get("JAVA_HOME").is_none_or(String::is_empty)
        && let Some(java_home) = value("JAVA_HOME")
    {
        env.insert("JAVA_HOME".to_owned(), java_home.clone());
    }
    // A headless server (systemd, launchd) reads no profile, yet flags belong where users export
    // them.
    if !env.contains_key("ORTRES_FEATURE_FLAGS")
        && let Some(flags) = value("ORTRES_FEATURE_FLAGS")
    {
        env.insert("ORTRES_FEATURE_FLAGS".to_owned(), flags.clone());
    }
}

/// What `fixPath` uses from the host and `@ortres/shared/shell`.
pub struct FixPathServices<'a> {
    pub platform: &'a str,
    /// `NodeOS.userInfo().homedir`.
    pub resolve_home_dir: &'a dyn Fn() -> Result<String, String>,
    /// `listLoginShellCandidates(platform, shell)`.
    pub list_login_shell_candidates: &'a dyn Fn(&str, Option<&str>) -> Vec<String>,
    /// `execFileSync`; a run past its timeout fails with `ErrorKind::TimedOut`.
    pub exec_file: Arc<ExecFileSyncLike>,
    /// `WindowsShellEnvironment`.
    pub read_windows_environment:
        &'a dyn Fn(&[String], Option<&WindowsEnvironmentProbeOptions>) -> Environment,
    /// `CommandAvailability`.
    pub is_command_available: &'a dyn Fn(&str, Option<CommandAvailabilityOptions>) -> bool,
}

impl FixPathServices<'_> {
    /// What the running server uses.
    pub fn live() -> Self {
        Self {
            platform: ortres_shared::host_process::platform(),
            resolve_home_dir: &read_user_home_directory,
            list_login_shell_candidates: &list_login_shell_candidates,
            exec_file: Arc::new(exec_file_sync),
            read_windows_environment: &|names, options| {
                WindowsShellEnvironment::default_value()(names, options)
            },
            is_command_available: CommandAvailability::default_value(),
        }
    }
}

/// `hydratePosixPath`.
fn hydrate_posix_path(env: &mut Environment, services: &FixPathServices<'_>) {
    let platform = services.platform;
    let mut shell_environment = Environment::new();
    let mut waited_for_slow_shell = false;
    let has_path =
        |environment: &Environment| environment.get("PATH").is_some_and(|path| !path.is_empty());
    let shell = env.get("SHELL").map(String::as_str);
    for shell in (services.list_login_shell_candidates)(platform, shell) {
        let timed_out = Arc::new(AtomicBool::new(false));
        let (exec_file, saw_timeout) = (Arc::clone(&services.exec_file), Arc::clone(&timed_out));
        let probe = move |file: &str, args: &[String], options: &ExecFileOptions| {
            exec_file(file, args, options).inspect_err(|error| {
                saw_timeout.store(error.kind() == ErrorKind::TimedOut, Ordering::Relaxed);
            })
        };
        let read = read_login_shell_environment(&shell, &probe);
        match read {
            Ok(environment) => shell_environment = environment,
            Err(error) => {
                log_path_hydration_warning(
                    &format!("Failed to read PATH from login shell {shell}."),
                    &error,
                );
                // A profile can be slow only while the machine boots. Wait for it once,
                // here: providers copy this env when they are built, so a later read
                // would never reach them.
                if !waited_for_slow_shell && timed_out.load(Ordering::Relaxed) {
                    waited_for_slow_shell = true;
                    match read_slow_login_shell_environment(&shell, &services.exec_file) {
                        Ok(environment) => shell_environment = environment,
                        Err(retry_error) => log_path_hydration_warning(
                            &format!("Failed to read PATH from slow login shell {shell}."),
                            &retry_error,
                        ),
                    }
                }
            }
        }
        if has_path(&shell_environment) {
            break;
        }
    }

    let launchctl_path = if platform == "darwin" && !has_path(&shell_environment) {
        read_path_from_launchctl(&*services.exec_file)
    } else {
        None
    };
    apply_login_shell_environment(env, platform, &shell_environment, launchctl_path.as_deref());
}

/// `hydratePosixHome`.
pub fn hydrate_posix_home(
    env: &mut Environment,
    resolve_home_dir: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    if env
        .get("HOME")
        .is_some_and(|home| !js_trim(home).is_empty())
    {
        return Ok(());
    }
    let home_dir = resolve_home_dir()?;
    if !home_dir.is_empty() {
        env.insert("HOME".to_owned(), home_dir);
    }
    Ok(())
}

/// `fixPath`.
pub fn fix_path(
    env: &mut Environment,
    shell_environment_prepared: bool,
    services: &FixPathServices<'_>,
) {
    if services.platform == "win32" {
        // Desktop already populated the child env; repeating PowerShell probes costs seconds.
        if shell_environment_prepared {
            return;
        }
        let repaired_environment = resolve_windows_environment(
            env,
            services.read_windows_environment,
            services.is_command_available,
        );
        for (key, value) in repaired_environment {
            if key == "PATH" {
                set_windows_path(env, Some(&value));
            } else {
                env.insert(key, value);
            }
        }
        return;
    }

    if services.platform != "darwin" && services.platform != "linux" {
        return;
    }

    if let Err(defect) = hydrate_posix_home(env, services.resolve_home_dir) {
        log_path_hydration_warning("Failed to hydrate HOME from the user account.", &defect);
    }
    if shell_environment_prepared {
        return;
    }
    hydrate_posix_path(env, services);
}

/// `readLoginShellOutput`; `None` when the shell takes longer than `LOGIN_SHELL_TIMEOUT`.
async fn read_login_shell_output(
    shell: &str,
    command: String,
    env: &Environment,
    spawner: &dyn ChildProcessSpawner,
) -> Option<Result<String, Value>> {
    let read = async {
        let child = spawner
            .spawn(
                shell.to_owned(),
                vec!["-ilc".to_owned(), command],
                None,
                Some(env.clone()),
                false,
                false,
                // A profile that traps SIGTERM would otherwise hold the scope open
                // past the timeout while cleanup waits for the exit.
                1_000,
            )
            .await?;
        let stdout = async {
            let mut bytes = Vec::new();
            let mut chunks = child.stdout();
            while let Some(chunk) = chunks.next().await {
                bytes.extend(chunk?);
            }
            Ok::<_, Value>(String::from_utf8_lossy(&bytes).into_owned())
        };
        let (stdout, exit_code) = tokio::try_join!(stdout, child.exit_code())?;
        if exit_code == 0 {
            return Ok(stdout);
        }
        tracing::warn!("Login shell {shell} exited with code {exit_code} while reading PATH.");
        Ok(String::new())
    };
    tokio::time::timeout(LOGIN_SHELL_TIMEOUT, read).await.ok()
}

/// What `refreshPathFromLoginShell` uses from the host and `@ortres/shared/shell`.
pub struct RefreshPathServices<'a> {
    pub platform: &'a str,
    /// `listLoginShellCandidates(platform, shell)`.
    pub list_login_shell_candidates: &'a (dyn Fn(&str, Option<&str>) -> Vec<String> + Sync),
    /// Ignores stdin and stderr.
    pub spawner: &'a dyn ChildProcessSpawner,
}

impl RefreshPathServices<'_> {
    /// What the running server uses.
    pub fn live() -> Self {
        Self {
            platform: ortres_shared::host_process::platform(),
            list_login_shell_candidates: &list_login_shell_candidates,
            spawner: &NodeChildProcessSpawner {
                stdin: StdioOption::Ignore,
                stderr: StdioOption::Ignore,
            },
        }
    }
}

/// `refreshPathFromLoginShell`. Runs even when the desktop prepared the environment: that capture
/// was taken once at launch. Only the user's own shell counts; a fallback shell's PATH is not
/// their environment. Failure leaves PATH alone.
pub async fn refresh_path_from_login_shell(
    env: &mut Environment,
    services: &RefreshPathServices<'_>,
) {
    let platform = services.platform;
    if platform != "darwin" && platform != "linux" {
        return;
    }
    let shell = env.get("SHELL").map(String::as_str);
    let candidates = (services.list_login_shell_candidates)(platform, shell);
    let Some(shell) = candidates.first().filter(|shell| !shell.is_empty()) else {
        return;
    };
    let names = login_shell_env_names();
    let output = match build_environment_capture_command(shell, &names) {
        Ok(command) => read_login_shell_output(shell, command, env, services.spawner).await,
        Err(error) => Some(Err(Value::String(error))),
    };
    let output = match output {
        Some(Ok(output)) => output,
        Some(Err(cause)) => {
            tracing::warn!(%cause, "Failed to read PATH from login shell {shell}.");
            String::new()
        }
        None => {
            tracing::warn!(
                "Timed out reading PATH from login shell {shell} after {}s; PATH is unchanged.",
                LOGIN_SHELL_TIMEOUT.as_secs()
            );
            return;
        }
    };
    let shell_environment = extract_environment_values(&output, &names);
    if shell_environment.contains_key("PATH") {
        apply_login_shell_environment(env, platform, &shell_environment, None);
    } else {
        tracing::warn!("Login shell {shell} printed no PATH; PATH is unchanged.");
    }
}

/// `refreshWindowsPath`. Installers write PATH to the registry, which the server's launch-time
/// PATH never sees again. Returns whether PATH gained a directory.
pub fn refresh_windows_path(
    env: &mut Environment,
    platform: &str,
    read_environment: impl FnOnce(&[String], Option<&WindowsEnvironmentProbeOptions>) -> Environment,
) -> bool {
    if platform != "win32" {
        return false;
    }
    let options = WindowsEnvironmentProbeOptions {
        load_profile: Some(false),
    };
    let registry = read_environment(&["PATH".to_owned()], Some(&options));
    let current_path = ["PATH", "Path", "path"]
        .iter()
        .find_map(|name| env.get(*name));
    let merged_path = merge_path_values(
        current_path.map(String::as_str),
        registry.get("PATH").map(String::as_str),
        "win32",
    );
    match merged_path {
        Some(merged_path) if Some(&merged_path) != current_path => {
            set_windows_path(env, Some(&merged_path));
            true
        }
        _ => false,
    }
}

/// `path.resolve`.
fn resolve(path: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    ortres_fs::read_file::resolve_absolute(&cwd.join(path).to_string_lossy())
}

/// `resolveBaseDir`; `legacy_home` is `ORTRES_LEGACY_HOME`.
pub fn resolve_base_dir(raw: Option<&str>, legacy_home: Option<&str>, home: &str) -> String {
    let raw = raw.map(js_trim).filter(|raw| !raw.is_empty());
    if let Some(raw) = raw {
        return resolve(&expand_home_path(raw, home));
    }
    // Set when the home move was skipped or failed, so this release keeps reading the old folder.
    match legacy_home.map(js_trim).filter(|home| !home.is_empty()) {
        Some(legacy_home) => resolve(legacy_home),
        // `path.join(home, ".ortres")`.
        None => expand_home_path("~/.ortres", home),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::future::BoxFuture;
    use futures::stream::BoxStream;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::process_runner::ChildProcessHandle;

    fn environment(entries: &[(&str, &str)]) -> Environment {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn captured(entries: &[(&str, &str)]) -> String {
        let blocks = entries.iter().map(|(name, value)| {
            format!("__ORTRES_ENV_{name}_START__\n{value}\n__ORTRES_ENV_{name}_END__\n")
        });
        blocks.collect()
    }

    /// The candidates of an account whose own shell is `$SHELL`.
    fn candidates(platform: &str, shell: Option<&str>) -> Vec<String> {
        let fallback = if platform == "darwin" {
            "/bin/zsh"
        } else {
            "/bin/bash"
        };
        let mut candidates: Vec<_> = shell.into_iter().chain([fallback]).collect();
        candidates.dedup();
        candidates.into_iter().map(str::to_owned).collect()
    }

    fn fix(
        env: &mut Environment,
        platform: &str,
        exec_file: impl Fn(&str, &[String], &ExecFileOptions) -> Result<String, std::io::Error>
        + Send
        + Sync
        + 'static,
    ) {
        let services = FixPathServices {
            platform,
            resolve_home_dir: &|| Ok("/home/me".to_owned()),
            list_login_shell_candidates: &candidates,
            exec_file: Arc::new(exec_file),
            read_windows_environment: &|_, _| environment(&[("PATH", "C:\\Tools")]),
            is_command_available: &|_, _| true,
        };
        fix_path(env, false, &services);
    }

    #[test]
    fn hydrates_home_independently_of_a_blank_process_home() {
        // The account's entry, never `HOME`, so a blank one in this process changes nothing.
        let home = read_user_home_directory().unwrap();
        assert!(std::path::Path::new(&home).is_absolute());
        let mut env = environment(&[("HOME", " ")]);
        hydrate_posix_home(&mut env, read_user_home_directory).unwrap();
        assert_eq!(env["HOME"], home);
    }

    #[test]
    fn asks_launchctl_when_no_login_shell_prints_a_path_on_macos() {
        let mut env = environment(&[("SHELL", "/bin/zsh"), ("PATH", "/usr/bin")]);
        fix(&mut env, "darwin", |file, _, _| {
            Ok(if file == "/bin/launchctl" {
                "/opt/homebrew/bin\n".to_owned()
            } else {
                String::new()
            })
        });
        assert_eq!(env["PATH"], "/opt/homebrew/bin:/usr/bin");
    }

    #[test]
    fn preserves_an_explicitly_configured_home() {
        let mut env = environment(&[("HOME", "/custom/home")]);
        hydrate_posix_home(&mut env, || panic!("HOME lookup should not run")).unwrap();
        assert_eq!(env["HOME"], "/custom/home");
    }

    #[test]
    fn hydrates_path_when_the_desktop_handoff_is_absent() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let mut env = environment(&[("SHELL", "/bin/bash"), ("PATH", "/usr/bin")]);
        fix(&mut env, "linux", move |_, args, _| {
            recorded.lock().unwrap().push(args[0].clone());
            Ok(captured(&[("PATH", "/opt/tools/bin")]))
        });
        assert_eq!(*calls.lock().unwrap(), ["-lc"]);
        assert_eq!(env["PATH"], "/opt/tools/bin:/usr/bin");
    }

    fn timed_out(file: &str) -> std::io::Error {
        std::io::Error::new(ErrorKind::TimedOut, format!("spawnSync {file} ETIMEDOUT"))
    }

    #[test]
    fn waits_longer_for_a_login_shell_that_times_out_at_startup() {
        let mut env = environment(&[("SHELL", "/bin/zsh"), ("PATH", "/usr/bin")]);
        fix(&mut env, "linux", |file, _, options| {
            // This profile takes 8 seconds while the machine is under load.
            if options.timeout < 8_000 {
                return Err(timed_out(file));
            }
            Ok(captured(&[("PATH", "/opt/tools/bin")]))
        });
        assert_eq!(env["PATH"], "/opt/tools/bin:/usr/bin");
    }

    #[test]
    fn waits_longer_for_only_one_hung_login_shell() {
        let timeouts = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&timeouts);
        let mut env = environment(&[("SHELL", "/bin/zsh"), ("PATH", "/usr/bin")]);
        fix(&mut env, "linux", move |file, _, options| {
            recorded.lock().unwrap().push(options.timeout);
            Err(timed_out(file))
        });
        assert_eq!(*timeouts.lock().unwrap(), [5_000, 20_000, 5_000]);
        assert_eq!(env["PATH"], "/usr/bin");
    }

    #[test]
    fn keeps_mises_path_record_with_the_login_shell_path() {
        let mut env = environment(&[("SHELL", "/bin/bash"), ("PATH", "/usr/bin")]);
        fix(&mut env, "linux", |_, _, _| {
            Ok(captured(&[
                (
                    "PATH",
                    "/home/me/.local/bin:/mise/installs/claude/latest:/mise/shims",
                ),
                ("__MISE_DIFF", "mise-diff"),
            ]))
        });
        assert_eq!(env["__MISE_DIFF"], "mise-diff");
    }

    #[test]
    fn hydrates_missing_java_home_and_feature_flags_and_keeps_explicit_ones() {
        let mut missing = environment(&[("SHELL", "/bin/zsh"), ("PATH", "/usr/bin")]);
        let mut explicit = missing.clone();
        explicit.extend(environment(&[
            ("JAVA_HOME", "/custom/jdk"),
            ("ORTRES_FEATURE_FLAGS", ""),
        ]));
        for env in [&mut missing, &mut explicit] {
            fix(env, "darwin", |_, _, _| {
                Ok(captured(&[
                    ("PATH", "/opt/homebrew/bin"),
                    ("JAVA_HOME", "/opt/homebrew/opt/openjdk@17"),
                    ("ORTRES_FEATURE_FLAGS", "tanstack_source"),
                ]))
            });
        }
        assert_eq!(missing["JAVA_HOME"], "/opt/homebrew/opt/openjdk@17");
        assert_eq!(explicit["JAVA_HOME"], "/custom/jdk");
        assert_eq!(missing["ORTRES_FEATURE_FLAGS"], "tanstack_source");
        assert_eq!(explicit["ORTRES_FEATURE_FLAGS"], "");
    }

    #[test]
    fn replaces_a_path_spelled_windows_path_instead_of_adding_a_second_key() {
        let mut env = environment(&[("Path", "C:\\Windows")]);
        fix(&mut env, "win32", |_, _, _| {
            panic!("Windows reads no login shell")
        });
        assert_eq!(env, environment(&[("PATH", "C:\\Tools;C:\\Windows")]));
    }

    #[test]
    fn adds_a_directory_an_installer_wrote_to_the_registry_after_launch() {
        let mut env = environment(&[("Path", "C:\\Tools;C:\\Windows")]);
        let installed = "C:\\Users\\me\\AppData\\Local\\cursor-agent";
        let registry = format!("C:\\Windows;{installed}");
        let read = |_: &[String], _: Option<&WindowsEnvironmentProbeOptions>| {
            environment(&[("PATH", &registry)])
        };
        assert!(refresh_windows_path(&mut env, "win32", read));
        let merged = format!("C:\\Tools;C:\\Windows;{installed}");
        assert_eq!(env, environment(&[("PATH", &merged)]));
        assert!(!refresh_windows_path(&mut env, "win32", read));
        assert!(!refresh_windows_path(&mut env, "linux", read));
    }

    struct Shell {
        stdout: String,
        exit_code: i32,
    }

    impl ChildProcessHandle for Shell {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            let chunk = Ok(self.stdout.clone().into_bytes());
            futures::stream::iter([chunk]).boxed()
        }
        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            futures::stream::empty().boxed()
        }
        fn write_stdin(&self, _: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let exit_code = self.exit_code;
            Box::pin(async move { Ok(exit_code) })
        }
    }

    struct Spawner(Option<(String, i32)>);

    impl ChildProcessSpawner for Spawner {
        fn spawn(
            &self,
            command: String,
            args: Vec<String>,
            _: Option<String>,
            _: Option<HashMap<String, String>>,
            _: bool,
            _: bool,
            _: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            assert_eq!(command, "/bin/zsh");
            let names = login_shell_env_names();
            let capture = build_environment_capture_command("/bin/zsh", &names).unwrap();
            assert_eq!(args, ["-ilc", &capture]);
            let child = self.0.clone();
            Box::pin(async move {
                let (stdout, exit_code) = child.ok_or_else(|| json!("ENOENT"))?;
                let shell: Arc<dyn ChildProcessHandle> = Arc::new(Shell { stdout, exit_code });
                Ok(shell)
            })
        }
    }

    #[tokio::test]
    async fn refreshes_path_from_the_users_own_shell_only_when_it_prints_one() {
        let path = captured(&[("PATH", "/opt/tools/bin")]);
        for (child, expected) in [
            (Some((path.clone(), 0)), "/opt/tools/bin:/usr/bin"),
            (Some((path, 1)), "/usr/bin"),
            (Some((String::new(), 0)), "/usr/bin"),
            (None, "/usr/bin"),
        ] {
            let mut env = environment(&[("SHELL", "/bin/zsh"), ("PATH", "/usr/bin")]);
            let services = RefreshPathServices {
                platform: "linux",
                list_login_shell_candidates: &candidates,
                spawner: &Spawner(child),
            };
            refresh_path_from_login_shell(&mut env, &services).await;
            assert_eq!(env["PATH"], expected);
        }
    }

    #[test]
    fn resolves_the_base_directory() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().to_str().unwrap();
        let inside = |name: &str| directory.path().join(name).to_str().unwrap().to_owned();
        let legacy = inside("legacy");
        assert_eq!(resolve_base_dir(None, None, home), inside(".ortres"));
        assert_eq!(
            resolve_base_dir(Some(" "), Some(" "), home),
            inside(".ortres")
        );
        assert_eq!(resolve_base_dir(None, Some(&legacy), home), legacy);
        assert_eq!(
            resolve_base_dir(Some(" ~/x "), Some(&legacy), home),
            inside("x")
        );
        assert_eq!(resolve_base_dir(Some(&legacy), None, home), legacy);
    }
}
