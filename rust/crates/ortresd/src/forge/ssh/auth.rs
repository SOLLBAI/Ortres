#![allow(dead_code)]

//! Port of `packages/ssh/src/auth.ts`.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use ortres_shared::host_process;
use regex::Regex;

use super::errors::SshPasswordPromptError;

pub struct SshPasswordRequest {
    pub destination: String,
    pub username: Option<String>,
    pub prompt: String,
    pub attempt: i64,
}

pub struct SshAskpassFile {
    pub path: String,
    pub contents: String,
    pub mode: Option<u32>,
}

pub struct SshAskpassHelperDescriptor {
    pub helper_path: String,
    pub files: Vec<SshAskpassFile>,
}

pub struct SshAuthOptions {
    pub auth_secret: Option<Option<String>>,
    pub batch_mode: Option<String>,
    pub interactive_auth: Option<bool>,
}

pub type SshPasswordRequestFn = Box<
    dyn Fn(&SshPasswordRequest) -> Result<Option<String>, SshPasswordPromptError> + Send + Sync,
>;

pub struct SshPasswordPromptShape {
    pub is_available: bool,
    pub request: SshPasswordRequestFn,
}

pub struct SshPasswordPrompt {
    pub shape: SshPasswordPromptShape,
}

impl SshPasswordPrompt {
    pub fn disabled_layer() -> Self {
        Self {
            shape: SshPasswordPromptShape {
                is_available: false,
                request: Box::new(|_| Ok(None)),
            },
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SshChildEnvironmentOptions {
    pub interactive_auth: Option<bool>,
    pub base_env: Option<BTreeMap<String, String>>,
    pub askpass_directory: Option<String>,
    pub auth_secret: Option<Option<String>>,
}

pub const SSH_ASKPASS_DIR_NAME: &str = "t3code-ssh-askpass";

pub const ASKPASS_POSIX_SCRIPT: &str = r#"#!/bin/sh
# Invoked by ssh via SSH_ASKPASS when Ortres re-runs ssh with a cached password
# from the renderer's in-app prompt. We never expose a native dialog here - if
# T3_SSH_AUTH_SECRET is missing, that's a caller bug and we fail loudly.
if [ "${T3_SSH_AUTH_SECRET+x}" = "x" ]; then
  printf "%s\n" "$T3_SSH_AUTH_SECRET"
  exit 0
fi
printf 'Ortres ssh-askpass invoked without T3_SSH_AUTH_SECRET.\n' >&2
exit 1
"#;

// Windows has no helper form every ssh can start. Win32-OpenSSH starts `"<node>" "<this file>"` directly;
// Cygwin/MSYS ssh (Git for Windows) execs ssh-askpass.sh through its own sh. Either way ssh appends the
// prompt as a plain trailing argument, which the helpers never read.
pub const ASKPASS_WINDOWS_NODE_SCRIPT: &str = r#"// Invoked by ssh via SSH_ASKPASS when Ortres re-runs ssh with a cached password
// from the renderer's in-app prompt. Answers from T3_SSH_AUTH_SECRET only and
// never reads its arguments; if the secret is missing, that's a caller bug and
// we fail loudly.
if ("T3_SSH_AUTH_SECRET" in process.env) {
  process.stdout.write((process.env.T3_SSH_AUTH_SECRET || "") + "\n");
  process.exit(0);
}
process.stderr.write("Ortres ssh-askpass invoked without T3_SSH_AUTH_SECRET.\n");
process.exit(1);
"#;

pub fn join_ssh_askpass_path(directory: &str, file_name: &str, platform: &str) -> String {
    let trimmed = directory.trim_end_matches(['\\', '/']);
    if platform == "win32" {
        format!("{trimmed}\\{file_name}")
    } else {
        format!("{trimmed}/{file_name}")
    }
}

pub fn build_ssh_askpass_helper_descriptor(
    directory: &str,
    platform: &str,
) -> SshAskpassHelperDescriptor {
    if platform == "win32" {
        let helper_path = join_ssh_askpass_path(directory, "ssh-askpass.cjs", platform);
        SshAskpassHelperDescriptor {
            helper_path: helper_path.clone(),
            files: vec![
                SshAskpassFile {
                    path: helper_path,
                    contents: ASKPASS_WINDOWS_NODE_SCRIPT.to_owned(),
                    mode: None,
                },
                SshAskpassFile {
                    path: join_ssh_askpass_path(directory, "ssh-askpass.sh", platform),
                    contents: ASKPASS_POSIX_SCRIPT.to_owned(),
                    mode: None,
                },
            ],
        }
    } else {
        let helper_path = join_ssh_askpass_path(directory, "ssh-askpass.sh", platform);
        SshAskpassHelperDescriptor {
            helper_path: helper_path.clone(),
            files: vec![SshAskpassFile {
                path: helper_path,
                contents: ASKPASS_POSIX_SCRIPT.to_owned(),
                mode: Some(0o700),
            }],
        }
    }
}

pub fn ensure_ssh_askpass_helpers(directory: &str, platform: &str) -> io::Result<String> {
    let descriptor = build_ssh_askpass_helper_descriptor(directory, platform);
    if let Some(parent) = Path::new(&descriptor.helper_path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    for file in &descriptor.files {
        let existing = match std::fs::read_to_string(&file.path) {
            Ok(current) => Some(current),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if existing.as_deref() != Some(file.contents.as_str()) {
            std::fs::write(&file.path, &file.contents)?;
        }
        #[cfg(unix)]
        if let Some(mode) = file.mode {
            if platform != "win32" {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file.path, std::fs::Permissions::from_mode(mode))?;
            }
        }
        #[cfg(not(unix))]
        let _ = file.mode;
    }
    Ok(descriptor.helper_path)
}

static DEFAULT_RUNTIME_DIRECTORY: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static DEFAULT_SSH_ASKPASS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn runtime_directory_slot() -> &'static Mutex<Option<String>> {
    DEFAULT_RUNTIME_DIRECTORY.get_or_init(|| Mutex::new(None))
}

fn askpass_lock() -> &'static Mutex<()> {
    DEFAULT_SSH_ASKPASS_LOCK.get_or_init(|| Mutex::new(()))
}

fn create_runtime_temp_directory() -> io::Result<String> {
    let base = std::env::temp_dir();
    for _ in 0..100 {
        let candidate = base.join(format!(
            "ortres-ssh-runtime-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&candidate) {
            Ok(()) => {
                let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
                return Ok(resolved.to_string_lossy().into_owned());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a temporary ssh runtime directory",
    ))
}

fn runtime_directory_is_reusable(runtime_directory: &str, user_id: Option<u32>) -> bool {
    let Ok(resolved) = std::fs::canonicalize(runtime_directory) else {
        return false;
    };
    if resolved.to_string_lossy() != runtime_directory {
        return false;
    }
    let Ok(metadata) = std::fs::metadata(runtime_directory) else {
        return false;
    };
    if !metadata.is_dir() {
        return false;
    }
    #[cfg(unix)]
    if let Some(user_id) = user_id {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != user_id {
            return false;
        }
    }
    #[cfg(not(unix))]
    let _ = user_id;
    true
}

pub fn ensure_default_ssh_askpass_helpers() -> io::Result<String> {
    ensure_default_ssh_askpass_helpers_for_user(host_process::user_id())
}

fn ensure_default_ssh_askpass_helpers_for_user(user_id: Option<u32>) -> io::Result<String> {
    let Ok(_guard) = askpass_lock().lock() else {
        return Err(io::Error::other("ssh askpass lock poisoned"));
    };
    let mut slot = runtime_directory_slot()
        .lock()
        .map_err(|_| io::Error::other("ssh askpass state lock poisoned"))?;
    let mut runtime_directory = slot.clone();
    if let Some(cached) = runtime_directory.as_deref()
        && !runtime_directory_is_reusable(cached, user_id)
    {
        runtime_directory = None;
    }
    let runtime_directory = match runtime_directory {
        Some(directory) => directory,
        None => create_runtime_temp_directory()?,
    };
    let platform = host_process::platform();
    let helper_directory =
        join_ssh_askpass_path(&runtime_directory, SSH_ASKPASS_DIR_NAME, platform);
    let helper_path = ensure_ssh_askpass_helpers(&helper_directory, platform)?;
    *slot = Some(runtime_directory);
    Ok(helper_path)
}

pub fn is_win32_open_ssh() -> bool {
    match Command::new("ssh.exe").arg("-V").output() {
        Ok(output) => is_win32_open_ssh_banner(&String::from_utf8_lossy(&output.stderr)),
        Err(_) => false,
    }
}

fn is_win32_open_ssh_banner(banner: &str) -> bool {
    banner.contains("OpenSSH_for_Windows")
}

pub fn build_ssh_child_environment(
    input: SshChildEnvironmentOptions,
) -> io::Result<BTreeMap<String, String>> {
    let platform = host_process::platform().to_owned();
    let host_display = if input.base_env.is_some() {
        None
    } else {
        std::env::var("DISPLAY").ok()
    };
    build_ssh_child_environment_for(
        input,
        &platform,
        host_display,
        &host_process::executable_path(),
        host_process::is_executable(),
        is_win32_open_ssh(),
    )
}

fn build_ssh_child_environment_for(
    input: SshChildEnvironmentOptions,
    platform: &str,
    host_display: Option<String>,
    executable_path: &str,
    is_executable: bool,
    win32_open_ssh: bool,
) -> io::Result<BTreeMap<String, String>> {
    let mut env = input.base_env.clone().unwrap_or_default();
    if input.interactive_auth != Some(true) {
        return Ok(env);
    }
    let base_display = input
        .base_env
        .as_ref()
        .and_then(|base| base.get("DISPLAY").cloned())
        .or_else(|| host_display.filter(|_| input.base_env.is_none()));
    let helper_path = match &input.askpass_directory {
        Some(directory) => ensure_ssh_askpass_helpers(directory, platform)?,
        None => ensure_default_ssh_askpass_helpers()?,
    };
    if let Some(secret) = &input.auth_secret {
        env.insert(
            "T3_SSH_AUTH_SECRET".to_owned(),
            secret.clone().unwrap_or_default(),
        );
    }
    if platform == "win32" {
        if !win32_open_ssh {
            env.insert(
                "SSH_ASKPASS".to_owned(),
                helper_path
                    .strip_suffix(".cjs")
                    .map(|stem| format!("{stem}.sh"))
                    .unwrap_or_else(|| helper_path.clone()),
            );
            env.insert("SSH_ASKPASS_REQUIRE".to_owned(), "force".to_owned());
            return Ok(env);
        }
        let preload = if is_executable {
            Some(format!("--require \"{}\"", helper_path.replace('\\', "/")))
        } else {
            None
        };
        env.insert(
            "SSH_ASKPASS".to_owned(),
            format!("\"{executable_path}\" \"{helper_path}\""),
        );
        env.insert("SSH_ASKPASS_REQUIRE".to_owned(), "force".to_owned());
        env.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
        if let Some(preload) = preload {
            env.insert("NODE_OPTIONS".to_owned(), preload);
        }
        return Ok(env);
    }
    env.insert("SSH_ASKPASS".to_owned(), helper_path);
    env.insert("SSH_ASKPASS_REQUIRE".to_owned(), "force".to_owned());
    if base_display.is_none() {
        env.insert("DISPLAY".to_owned(), "t3code".to_owned());
    }
    Ok(env)
}

pub fn is_ssh_auth_failure(message: &str) -> bool {
    let normalized = message.to_lowercase();
    let permission_denied = Regex::new(
        r"permission denied \((?:publickey|password|keyboard-interactive|hostbased|gssapi-with-mic)[^)]*\)",
    )
    .ok();
    permission_denied.is_some_and(|pattern| pattern.is_match(&normalized))
        || normalized.contains("authentication failed")
        || normalized.contains("too many authentication failures")
}

// A local agent signing failure cannot be remedied by the remote account password.
pub fn is_ssh_agent_signing_failure(message: &str) -> bool {
    Regex::new(
        r"sign_and_send_pubkey: signing failed(?: for [^\n]* from agent:|: (?:agent refused operation|communication with agent failed))",
    )
    .is_ok_and(|pattern| pattern.is_match(message))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    static DEFAULT_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(name: &str) -> String {
        let directory = std::env::temp_dir().join(format!(
            "ortres-ssh-auth-test-{name}-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        directory.to_string_lossy().into_owned()
    }

    #[test]
    fn detects_ssh_auth_failures_from_common_permission_denied_messages() {
        assert!(is_ssh_auth_failure(
            "julius@100.65.180.100: Permission denied (publickey,password,keyboard-interactive)."
        ));
        assert!(is_ssh_auth_failure("Permission denied (publickey)."));
        assert!(!is_ssh_auth_failure("Connection timed out"));
        assert!(!is_ssh_auth_failure("mkdir: Permission denied"));
    }

    #[test]
    fn detects_agent_signing_failures_from_current_and_pre_8_2_openssh() {
        let denied = "julius@devbox: Permission denied (publickey,password).";
        assert!(is_ssh_agent_signing_failure(&format!(
            "sign_and_send_pubkey: signing failed for ED25519 \"/home/julius/.ssh/id_ed25519\" from agent: communication with agent failed\r\n{denied}"
        )));
        assert!(is_ssh_agent_signing_failure(&format!(
            "sign_and_send_pubkey: signing failed: agent refused operation\n{denied}"
        )));
        assert!(is_ssh_agent_signing_failure(&format!(
            "sign_and_send_pubkey: signing failed: communication with agent failed\n{denied}"
        )));
        assert!(!is_ssh_agent_signing_failure(&format!(
            "sign_and_send_pubkey: signing failed for ED25519-SK \"/home/julius/.ssh/id_ed25519_sk\": device not found\n{denied}"
        )));
        assert!(!is_ssh_agent_signing_failure(denied));
    }

    #[test]
    fn creates_askpass_env_for_cached_password_prompts() {
        let directory = temp_dir("linux");
        let env = build_ssh_child_environment_for(
            SshChildEnvironmentOptions {
                interactive_auth: Some(true),
                auth_secret: Some(Some("super-secret".to_owned())),
                askpass_directory: Some(directory.clone()),
                base_env: Some(BTreeMap::new()),
            },
            "linux",
            None,
            "",
            false,
            false,
        )
        .expect("environment");
        let askpass_path = join_ssh_askpass_path(&directory, "ssh-askpass.sh", "linux");
        assert_eq!(env.get("SSH_ASKPASS"), Some(&askpass_path));
        assert_eq!(
            env.get("SSH_ASKPASS_REQUIRE").map(String::as_str),
            Some("force")
        );
        assert_eq!(
            env.get("T3_SSH_AUTH_SECRET").map(String::as_str),
            Some("super-secret")
        );
        assert_eq!(env.get("DISPLAY").map(String::as_str), Some("t3code"));
        assert!(Path::new(&askpass_path).exists());
        let contents = std::fs::read_to_string(&askpass_path).expect("askpass script");
        assert!(contents.contains("printf \"%s\\n\" \"$T3_SSH_AUTH_SECRET\""));
        std::fs::remove_dir_all(directory).ok();
    }

    #[test]
    fn picks_the_windows_askpass_helper_that_the_installed_ssh_client_can_start() {
        let temp = temp_dir("windows");
        let dir = join_ssh_askpass_path(&temp, "askpass", "win32");
        let cases = [
            (
                "OpenSSH_for_Windows_9.5p2, LibreSSL 3.8.2",
                "C:\\fake\\node.exe",
                false,
                format!("\"C:\\fake\\node.exe\" \"{dir}\\ssh-askpass.cjs\""),
                None,
                Some("1"),
            ),
            (
                "OpenSSH_for_Windows_8.1p1, LibreSSL 2.9.2",
                "C:\\a.exe b\\node.EXE",
                false,
                format!("\"C:\\a.exe b\\node.EXE\" \"{dir}\\ssh-askpass.cjs\""),
                None,
                Some("1"),
            ),
            (
                "OpenSSH_for_Windows_9.5p2, LibreSSL 3.8.2",
                "C:\\fake\\node.exe",
                true,
                format!("\"C:\\fake\\node.exe\" \"{dir}\\ssh-askpass.cjs\""),
                Some(format!(
                    "--require \"{}/ssh-askpass.cjs\"",
                    dir.replace('\\', "/")
                )),
                Some("1"),
            ),
            (
                "OpenSSH_10.6p1, OpenSSL 3.5.9 29 Sep 2026",
                "C:\\fake\\node.exe",
                false,
                format!("{dir}\\ssh-askpass.sh"),
                None,
                None,
            ),
        ];
        for (banner, exec_path, is_executable, askpass, node_options, run_as_node) in cases {
            let win32_open_ssh = is_win32_open_ssh_banner(banner);
            assert_eq!(win32_open_ssh, banner.contains("OpenSSH_for_Windows"));
            let env = build_ssh_child_environment_for(
                SshChildEnvironmentOptions {
                    interactive_auth: Some(true),
                    auth_secret: Some(Some("super-secret".to_owned())),
                    askpass_directory: Some(dir.clone()),
                    base_env: Some(BTreeMap::new()),
                },
                "win32",
                None,
                exec_path,
                is_executable,
                win32_open_ssh,
            )
            .expect("environment");
            assert_eq!(env.get("SSH_ASKPASS"), Some(&askpass));
            assert_eq!(env.get("NODE_OPTIONS"), node_options.as_ref());
            assert_eq!(
                env.get("ELECTRON_RUN_AS_NODE").map(String::as_str),
                run_as_node
            );
            assert_eq!(
                env.get("SSH_ASKPASS_REQUIRE").map(String::as_str),
                Some("force")
            );
            assert_eq!(
                env.get("T3_SSH_AUTH_SECRET").map(String::as_str),
                Some("super-secret")
            );
        }
        assert!(!Path::new(&format!("{dir}\\ssh-askpass.cmd")).exists());
        let cjs = std::fs::read_to_string(format!("{dir}\\ssh-askpass.cjs")).expect("cjs helper");
        assert!(!cjs.contains("process.argv"));
        let sh = std::fs::read_to_string(format!("{dir}\\ssh-askpass.sh")).expect("sh helper");
        assert!(sh.contains("printf \"%s\\n\" \"$T3_SSH_AUTH_SECRET\""));
        std::fs::remove_dir_all(temp).ok();
    }

    #[test]
    fn reuses_the_default_askpass_directory_across_interactive_commands() {
        let _guard = DEFAULT_TEST_LOCK.lock().expect("test lock");
        let first = ensure_default_ssh_askpass_helpers().expect("first");
        let second = ensure_default_ssh_askpass_helpers().expect("second");
        assert_eq!(first, second);
        let runtime_directory = Path::new(&first)
            .parent()
            .and_then(Path::parent)
            .expect("runtime directory")
            .to_path_buf();
        std::fs::remove_dir_all(&runtime_directory).ok();
        let recreated = ensure_default_ssh_askpass_helpers().expect("recreated");
        assert_ne!(recreated, first);
        assert!(Path::new(&recreated).exists());
        #[cfg(unix)]
        {
            let other_user = ensure_default_ssh_askpass_helpers_for_user(Some(
                host_process::user_id().unwrap_or(0) + 1,
            ))
            .expect("other user");
            assert_ne!(other_user, recreated);
            if let Some(path) = Path::new(&other_user).parent().and_then(Path::parent) {
                std::fs::remove_dir_all(path).ok();
            }
        }
        if let Some(path) = Path::new(&recreated).parent().and_then(Path::parent) {
            std::fs::remove_dir_all(path).ok();
        }
        if let Some(slot) = runtime_directory_slot().lock().ok().as_mut() {
            **slot = None;
        }
    }

    #[test]
    fn writes_the_default_askpass_helper_once_when_interactive_commands_overlap() {
        let _guard = DEFAULT_TEST_LOCK.lock().expect("test lock");
        let first = ensure_default_ssh_askpass_helpers().expect("first");
        let second = ensure_default_ssh_askpass_helpers().expect("second");
        assert_eq!(first, second);
        let runtime_directory = Path::new(&first)
            .parent()
            .and_then(Path::parent)
            .expect("runtime directory")
            .to_path_buf();
        std::fs::remove_dir_all(&runtime_directory).ok();
        let recreated = ensure_default_ssh_askpass_helpers().expect("recreated");
        assert!(Path::new(&recreated).exists());
        let contents = std::fs::read_to_string(&recreated).expect("helper");
        if host_process::platform() == "win32" {
            assert!(contents.contains("process.env.T3_SSH_AUTH_SECRET"));
        } else {
            assert!(contents.contains("printf \"%s\\n\" \"$T3_SSH_AUTH_SECRET\""));
        }
        if let Some(path) = Path::new(&recreated).parent().and_then(Path::parent) {
            std::fs::remove_dir_all(path).ok();
        }
        if let Some(slot) = runtime_directory_slot().lock().ok().as_mut() {
            **slot = None;
        }
    }
}
