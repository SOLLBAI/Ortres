#![allow(dead_code)]
//! Ported from `packages/shared/src/shell.ts` lines 305–604.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::process::Command;

use super::{
    CommandAvailabilityChecker, CommandAvailabilityOptions, ExecFileOptions, ExecFileSyncLike,
    WINDOWS_SHELL_CANDIDATES, WINDOWS_SHELL_PROBE_TIMEOUT_MS, WindowsEnvironmentProbeOptions,
    is_valid_shell_env_name,
};

fn env_capture_start(name: &str) -> String {
    format!("__ORTRES_ENV_{name}_START__")
}

fn env_capture_end(name: &str) -> String {
    format!("__ORTRES_ENV_{name}_END__")
}

fn build_environment_capture_command(shell: &str, names: &[String]) -> Result<String, String> {
    let _ = shell;
    let mut parts = Vec::new();
    for name in names {
        if !is_valid_shell_env_name(name) {
            return Err(format!("Unsupported environment variable name: {name}"));
        }
        parts.push(format!("printf '%s\\n' '{}'", env_capture_start(name)));
        parts.push(format!("printenv {name} || true"));
        parts.push(format!("printf '%s\\n' '{}'", env_capture_end(name)));
    }
    Ok(parts.join("; "))
}

pub fn windows_environment_value_command(name: &str) -> String {
    if name == "PATH" {
        return "$value = (@([Environment]::GetEnvironmentVariable('PATH','Process'),[Environment]::GetEnvironmentVariable('PATH','Machine'),[Environment]::GetEnvironmentVariable('PATH','User')) | Where-Object { $_ }) -join ';'".to_owned();
    }
    format!(
        "$value = @([Environment]::GetEnvironmentVariable('{name}','Process'),[Environment]::GetEnvironmentVariable('{name}','User'),[Environment]::GetEnvironmentVariable('{name}','Machine')) | Where-Object {{ $_ }} | Select-Object -First 1"
    )
}

fn build_windows_environment_capture_command(names: &[String]) -> Result<String, String> {
    let mut parts = vec![
        "$ErrorActionPreference = 'Stop'".to_owned(),
        "try { [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false) } catch {}"
            .to_owned(),
    ];
    for name in names {
        if !is_valid_shell_env_name(name) {
            return Err(format!("Unsupported environment variable name: {name}"));
        }
        parts.push(format!("Write-Output '{}'", env_capture_start(name)));
        parts.push(windows_environment_value_command(name));
        parts.push(
            "if ($null -ne $value -and $value.Length -gt 0) { Write-Output $value }".to_owned(),
        );
        parts.push(format!("Write-Output '{}'", env_capture_end(name)));
    }
    Ok(parts.join("; "))
}

fn extract_environment_value(output: &str, name: &str) -> Option<String> {
    let start_marker = env_capture_start(name);
    let end_marker = env_capture_end(name);
    let start_index = output.find(&start_marker)?;
    let value_start_index = start_index + start_marker.len();
    let end_index = output[value_start_index..].find(&end_marker)? + value_start_index;
    let raw = &output[value_start_index..end_index];
    let raw = if let Some(stripped) = raw.strip_prefix("\r\n") {
        stripped
    } else if let Some(stripped) = raw.strip_prefix('\n') {
        stripped
    } else {
        raw
    };
    let raw = if let Some(stripped) = raw.strip_suffix("\r\n") {
        stripped
    } else if let Some(stripped) = raw.strip_suffix('\n') {
        stripped
    } else {
        raw
    };
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_owned())
    }
}

pub fn extract_environment_values(output: &str, names: &[String]) -> HashMap<String, String> {
    let mut environment = HashMap::new();
    for name in names {
        if let Some(value) = extract_environment_value(output, name) {
            environment.insert(name.clone(), value);
        }
    }
    environment
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginShellReadOptions {
    pub interactive: Option<bool>,
}

pub type ShellEnvironmentReader = dyn Fn(
        &str,
        &[String],
        Option<&ExecFileSyncLike>,
        Option<&LoginShellReadOptions>,
    ) -> Result<HashMap<String, String>, String>
    + Send
    + Sync;

fn default_exec_file_sync(
    file: &str,
    args: &[String],
    _options: &ExecFileOptions,
) -> Result<String, io::Error> {
    let output = Command::new(file).args(args).output()?;
    if !output.status.success() {
        return Err(io::Error::other("exec failed"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn read_environment_from_login_shell(
    shell: &str,
    names: &[String],
    exec_file: Option<&ExecFileSyncLike>,
    options: Option<&LoginShellReadOptions>,
) -> Result<HashMap<String, String>, String> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let interactive = options.and_then(|value| value.interactive).unwrap_or(true);
    let command = build_environment_capture_command(shell, names)?;
    let flag = if interactive { "-ilc" } else { "-lc" };
    let args = vec![flag.to_owned(), command];
    let exec_options = ExecFileOptions {
        encoding: "utf8".to_owned(),
        timeout: 5000,
        kill_signal: Some("SIGKILL".to_owned()),
        detached: true,
    };
    let output = match exec_file {
        Some(exec) => exec(shell, &args, &exec_options).map_err(|error| error.to_string())?,
        None => default_exec_file_sync(shell, &args, &exec_options)
            .map_err(|error| error.to_string())?,
    };
    Ok(extract_environment_values(&output, names))
}

pub type WindowsShellEnvironmentReader =
    fn(&[String], Option<&WindowsEnvironmentProbeOptions>) -> HashMap<String, String>;

pub struct WindowsShellEnvironment;

impl WindowsShellEnvironment {
    pub fn default_value() -> WindowsShellEnvironmentReader {
        |names, options| {
            read_environment_from_windows_shell(names, options, None).unwrap_or_default()
        }
    }
}

fn default_is_command_available(
    command: &str,
    options: Option<CommandAvailabilityOptions>,
) -> bool {
    let env = options.and_then(|value| value.env).unwrap_or_default();
    let path_value = env
        .get("PATH")
        .or_else(|| env.get("Path"))
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    for entry in path_value.split(if cfg!(windows) { ';' } else { ':' }) {
        if entry.is_empty() {
            continue;
        }
        if Path::new(entry).join(command).is_file() {
            return true;
        }
    }
    false
}

pub struct CommandAvailability;

impl CommandAvailability {
    pub fn default_value() -> &'static CommandAvailabilityChecker {
        &|command, options| default_is_command_available(command, options)
    }
}

/// `{ encoding: "utf8"; timeout: number }` probe options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowsProbeExecOptions {
    timeout: u64,
}

fn exec_windows_environment_probe(
    file: &str,
    args: &[String],
    options: WindowsProbeExecOptions,
) -> Option<String> {
    let _ = options;
    let output = Command::new(file).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[allow(clippy::type_complexity)]
pub fn read_environment_from_windows_shell(
    names: &[String],
    options: Option<&WindowsEnvironmentProbeOptions>,
    exec_file: Option<&dyn Fn(&str, &[String], u64) -> Option<String>>,
) -> Result<HashMap<String, String>, String> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let command = build_windows_environment_capture_command(names)?;
    let mut args = vec!["-NoLogo".to_owned()];
    if options.and_then(|value| value.load_profile) != Some(true) {
        args.push("-NoProfile".to_owned());
    }
    args.push("-NonInteractive".to_owned());
    args.push("-Command".to_owned());
    args.push(command);
    for shell in WINDOWS_SHELL_CANDIDATES {
        let output = match exec_file {
            Some(exec) => exec(shell, &args, WINDOWS_SHELL_PROBE_TIMEOUT_MS),
            None => exec_windows_environment_probe(
                shell,
                &args,
                WindowsProbeExecOptions {
                    timeout: WINDOWS_SHELL_PROBE_TIMEOUT_MS,
                },
            ),
        };
        let Some(output) = output else {
            continue;
        };
        let mut environment = HashMap::new();
        for name in names {
            if let Some(value) = extract_environment_value(&output, name) {
                environment.insert(name.clone(), value);
            }
        }
        return Ok(environment);
    }
    Ok(HashMap::new())
}

fn trim_path_entry(entry: &str, platform: &str) -> String {
    if platform == "win32" {
        entry.trim().to_owned()
    } else {
        entry.to_owned()
    }
}

fn normalize_path_entry(entry: &str, platform: &str) -> String {
    if platform == "win32" {
        entry.trim().trim_matches('"').to_owned()
    } else {
        entry.to_owned()
    }
}

fn normalize_path_entry_for_comparison(entry: &str, platform: &str) -> String {
    let normalized = normalize_path_entry(entry, platform);
    if platform == "win32" {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

fn sanitize_path_entry(entry: &str, platform: &str) -> String {
    if platform == "win32" {
        entry.replace('"', "")
    } else {
        entry.to_owned()
    }
}

/// `mergePathValues`.
pub fn merge_path_values(
    preferred_path: Option<&str>,
    inherited_path: Option<&str>,
    platform: &str,
) -> Option<String> {
    let delimiter = if platform == "win32" { ";" } else { ":" };
    let mut merged: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for raw_value in [preferred_path, inherited_path] {
        let Some(raw_value) = raw_value.filter(|value| !value.is_empty()) else {
            continue;
        };
        for entry in raw_value.split(delimiter) {
            let sanitized = sanitize_path_entry(&trim_path_entry(entry, platform), platform);
            if sanitized.is_empty() {
                continue;
            }
            let normalized = normalize_path_entry_for_comparison(&sanitized, platform);
            if normalized.is_empty() || seen.contains(&normalized) {
                continue;
            }
            seen.insert(normalized);
            merged.push(sanitized);
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged.join(delimiter))
    }
}

/// `readEnvPath`.
pub(crate) fn read_env_path(env: &HashMap<String, String>) -> Option<String> {
    env.get("PATH")
        .or_else(|| env.get("Path"))
        .or_else(|| env.get("path"))
        .cloned()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[allow(clippy::type_complexity)]
    fn record_login_probe(
        output: String,
    ) -> (
        impl Fn(&str, &[String], &ExecFileOptions) -> Result<String, io::Error> + Send + Sync,
        std::sync::Arc<Mutex<Vec<(String, Vec<String>, ExecFileOptions)>>>,
    ) {
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let probe = move |file: &str, args: &[String], options: &ExecFileOptions| {
            recorded
                .lock()
                .unwrap()
                .push((file.to_owned(), args.to_vec(), options.clone()));
            Ok(output.clone())
        };
        (probe, calls)
    }

    fn marker_output(name: &str, value: &str) -> String {
        format!(
            "{}\n{}\n{}",
            env_capture_start(name),
            value,
            env_capture_end(name)
        )
    }

    #[test]
    fn extracts_multiple_environment_variables_and_interactive_flag() {
        let output = [
            marker_output("PATH", "/a:/b"),
            marker_output("SSH_AUTH_SOCK", "/tmp/secretive.sock"),
        ]
        .join("\n");
        let (probe, calls) = record_login_probe(output);
        let exec_file: &ExecFileSyncLike = &probe;
        let names = vec!["PATH".to_owned(), "SSH_AUTH_SOCK".to_owned()];
        let result = read_environment_from_login_shell("/bin/zsh", &names, Some(exec_file), None)
            .expect("login shell read");
        assert_eq!(
            result,
            HashMap::from([
                ("PATH".to_owned(), "/a:/b".to_owned()),
                ("SSH_AUTH_SOCK".to_owned(), "/tmp/secretive.sock".to_owned()),
            ])
        );
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let (file, args, options) = &calls[0];
            assert_eq!(file, "/bin/zsh");
            assert_eq!(args[0], "-ilc");
            assert_eq!(options.encoding, "utf8");
            assert_eq!(options.timeout, 5000);
            assert_eq!(options.kill_signal.as_deref(), Some("SIGKILL"));
            assert!(options.detached);
        }
        calls.lock().unwrap().clear();
        let (probe, calls) = record_login_probe(marker_output("PATH", "/a:/b"));
        let exec_file: &ExecFileSyncLike = &probe;
        let result = read_environment_from_login_shell(
            "/bin/zsh",
            &["PATH".to_owned()],
            Some(exec_file),
            Some(&LoginShellReadOptions {
                interactive: Some(false),
            }),
        )
        .expect("non-interactive login shell read");
        assert_eq!(
            result,
            HashMap::from([("PATH".to_owned(), "/a:/b".to_owned())])
        );
        assert_eq!(calls.lock().unwrap()[0].1[0], "-lc");
    }

    #[test]
    fn omits_missing_or_empty_variables() {
        let output = [
            marker_output("PATH", "/a:/b"),
            format!(
                "{}\n{}",
                env_capture_start("SSH_AUTH_SOCK"),
                env_capture_end("SSH_AUTH_SOCK")
            ),
        ]
        .join("\n");
        let (probe, _) = record_login_probe(output);
        let exec_file: &ExecFileSyncLike = &probe;
        let result = read_environment_from_login_shell(
            "/bin/zsh",
            &["PATH".to_owned(), "SSH_AUTH_SOCK".to_owned()],
            Some(exec_file),
            None,
        )
        .expect("login shell read");
        assert_eq!(
            result,
            HashMap::from([("PATH".to_owned(), "/a:/b".to_owned())])
        );
    }

    #[test]
    fn preserves_multiline_values_and_surrounding_whitespace() {
        let (probe, _) = record_login_probe(marker_output("CUSTOM_VAR", "  first\nsecond  "));
        let exec_file: &ExecFileSyncLike = &probe;
        let result = read_environment_from_login_shell(
            "/bin/zsh",
            &["CUSTOM_VAR".to_owned()],
            Some(exec_file),
            None,
        )
        .expect("login shell read");
        assert_eq!(
            result,
            HashMap::from([("CUSTOM_VAR".to_owned(), "  first\nsecond  ".to_owned())])
        );
    }

    #[test]
    fn no_names_returns_empty_without_spawning() {
        let calls = std::sync::Arc::new(Mutex::new(0_usize));
        let recorded = calls.clone();
        let probe = move |_: &str, _: &[String], _: &ExecFileOptions| {
            *recorded.lock().unwrap() += 1;
            Ok(String::new())
        };
        let exec_file: &ExecFileSyncLike = &probe;
        assert_eq!(
            read_environment_from_login_shell("/bin/zsh", &[], Some(exec_file), None),
            Ok(HashMap::new())
        );
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[test]
    fn windows_path_command_orders_process_machine_user() {
        let command = windows_environment_value_command("PATH");
        let process_at = command
            .find("[Environment]::GetEnvironmentVariable('PATH','Process')")
            .expect("process");
        let machine_at = command
            .find("[Environment]::GetEnvironmentVariable('PATH','Machine')")
            .expect("machine");
        let user_at = command
            .find("[Environment]::GetEnvironmentVariable('PATH','User')")
            .expect("user");
        assert!(process_at < machine_at);
        assert!(machine_at < user_at);
        let custom = windows_environment_value_command("FNM_DIR");
        assert!(custom.contains("[Environment]::GetEnvironmentVariable('FNM_DIR','Process')"));
        assert!(custom.contains("[Environment]::GetEnvironmentVariable('FNM_DIR','User')"));
        assert!(custom.contains("[Environment]::GetEnvironmentVariable('FNM_DIR','Machine')"));
        assert!(custom.contains("Select-Object -First 1"));
    }

    #[test]
    fn windows_reader_tries_both_shells_then_returns_empty() {
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let probe = move |file: &str, _args: &[String], timeout: u64| {
            recorded.lock().unwrap().push((file.to_owned(), timeout));
            None
        };
        let result = read_environment_from_windows_shell(&["PATH".to_owned()], None, Some(&probe))
            .expect("windows read");
        assert_eq!(result, HashMap::new());
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                ("pwsh.exe".to_owned(), 5000),
                ("powershell.exe".to_owned(), 5000)
            ]
        );
    }

    #[test]
    fn windows_reader_skips_shell_when_no_names() {
        let calls = std::sync::Arc::new(Mutex::new(0_usize));
        let recorded = calls.clone();
        let probe = move |_: &str, _: &[String], _: u64| {
            *recorded.lock().unwrap() += 1;
            None
        };
        let result =
            read_environment_from_windows_shell(&[], None, Some(&probe)).expect("windows read");
        assert_eq!(result, HashMap::new());
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[test]
    fn windows_reader_extracts_from_powershell_command() {
        let output = format!(
            "{}\nC:\\Users\\testuser\\AppData\\Roaming\\npm\n{}\n",
            env_capture_start("PATH"),
            env_capture_end("PATH")
        );
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let probe = move |file: &str, args: &[String], timeout: u64| {
            recorded
                .lock()
                .unwrap()
                .push((file.to_owned(), args.to_vec(), timeout));
            Some(output.clone())
        };
        let result = read_environment_from_windows_shell(&["PATH".to_owned()], None, Some(&probe))
            .expect("windows read");
        assert_eq!(
            result,
            HashMap::from([(
                "PATH".to_owned(),
                "C:\\Users\\testuser\\AppData\\Roaming\\npm".to_owned()
            )])
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0].0, "pwsh.exe");
        assert_eq!(calls[0].2, 5000);
        for required in ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"] {
            assert!(calls[0].1.iter().any(|arg| arg == required));
        }
        assert!(
            calls[0]
                .1
                .last()
                .unwrap()
                .contains("[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)")
        );
    }

    #[test]
    fn windows_reader_strips_crlf_delimiters() {
        let output = format!(
            "{}\r\nC:\\Users\\testuser\\AppData\\Roaming\\fnm\r\n{}\r\n",
            env_capture_start("FNM_DIR"),
            env_capture_end("FNM_DIR")
        );
        let probe = move |_: &str, _: &[String], _: u64| Some(output.clone());
        let result =
            read_environment_from_windows_shell(&["FNM_DIR".to_owned()], None, Some(&probe))
                .expect("windows read");
        assert_eq!(
            result,
            HashMap::from([(
                "FNM_DIR".to_owned(),
                "C:\\Users\\testuser\\AppData\\Roaming\\fnm".to_owned()
            )])
        );
    }

    #[test]
    fn windows_reader_omits_no_profile_when_load_profile_enabled() {
        let output = format!(
            "{}\nC:\\Tools\n{}\n",
            env_capture_start("PATH"),
            env_capture_end("PATH")
        );
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let probe = move |_: &str, args: &[String], _: u64| {
            recorded.lock().unwrap().push(args.to_vec());
            Some(output.clone())
        };
        let result = read_environment_from_windows_shell(
            &["PATH".to_owned()],
            Some(&WindowsEnvironmentProbeOptions {
                load_profile: Some(true),
            }),
            Some(&probe),
        )
        .expect("windows read");
        assert_eq!(
            result,
            HashMap::from([("PATH".to_owned(), "C:\\Tools".to_owned())])
        );
        let args = &calls.lock().unwrap()[0];
        assert!(!args.iter().any(|arg| arg == "-NoProfile"));
        assert!(args.iter().any(|arg| arg == "-NoLogo"));
        assert!(args.iter().any(|arg| arg == "-NonInteractive"));
        assert!(args.iter().any(|arg| arg == "-Command"));
    }

    #[test]
    fn windows_reader_falls_back_to_windows_powershell() {
        let output = format!(
            "{}\nC:\\Tools\n{}\n",
            env_capture_start("PATH"),
            env_capture_end("PATH")
        );
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let probe = move |file: &str, _args: &[String], _timeout: u64| {
            recorded.lock().unwrap().push(file.to_owned());
            if file == "pwsh.exe" {
                None
            } else {
                Some(output.clone())
            }
        };
        let result = read_environment_from_windows_shell(&["PATH".to_owned()], None, Some(&probe))
            .expect("windows read");
        assert_eq!(
            result,
            HashMap::from([("PATH".to_owned(), "C:\\Tools".to_owned())])
        );
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["pwsh.exe".to_owned(), "powershell.exe".to_owned()]
        );
    }

    #[test]
    fn invalid_environment_names_are_rejected() {
        assert_eq!(
            build_windows_environment_capture_command(&["bad-name".to_owned()]),
            Err("Unsupported environment variable name: bad-name".to_owned())
        );
        assert_eq!(
            build_environment_capture_command("/bin/zsh", &["bad-name".to_owned()]),
            Err("Unsupported environment variable name: bad-name".to_owned())
        );
    }

    #[test]
    fn path_entry_trimming_and_normalization_follow_platform() {
        assert_eq!(trim_path_entry("  /opt/bin  ", "linux"), "  /opt/bin  ");
        assert_eq!(trim_path_entry("  C:\\bin  ", "win32"), "C:\\bin");
        assert_eq!(
            normalize_path_entry("\"C:\\Program Files\"", "win32"),
            "C:\\Program Files"
        );
        assert_eq!(normalize_path_entry("/opt/bin\"", "linux"), "/opt/bin\"");
    }

    #[test]
    fn merge_path_values_sanitizes_and_dedupes_windows_entries_while_preserving_preferred_order() {
        assert_eq!(
            merge_path_values(
                Some("C:\\Users\\testuser\\AppData\\Roaming\\npm;\"C:\\Program Files\\nodejs\""),
                Some("c:\\users\\testuser\\appdata\\roaming\\npm;C:\\Windows\\System32"),
                "win32",
            ),
            Some(
                "C:\\Users\\testuser\\AppData\\Roaming\\npm;C:\\Program Files\\nodejs;C:\\Windows\\System32"
                    .to_owned()
            )
        );
    }

    #[test]
    fn merge_path_values_removes_stray_quotes_from_windows_entries() {
        assert_eq!(
            merge_path_values(
                Some("C:\\Windows\\System32;C:\\cloudflared.exe;C:\";C:\\Program Files\\nodejs"),
                None,
                "win32",
            ),
            Some(
                "C:\\Windows\\System32;C:\\cloudflared.exe;C:;C:\\Program Files\\nodejs".to_owned()
            )
        );
    }

    #[test]
    fn merge_path_values_dedupes_case_sensitively_on_posix() {
        assert_eq!(
            merge_path_values(
                Some("/usr/local/bin:/usr/bin"),
                Some("/usr/bin:/USR/BIN"),
                "linux",
            ),
            Some("/usr/local/bin:/usr/bin:/USR/BIN".to_owned())
        );
        assert_eq!(
            merge_path_values(
                Some("/opt/bin :/opt/bin"),
                Some("/opt/bin :/usr/bin"),
                "linux",
            ),
            Some("/opt/bin :/opt/bin:/usr/bin".to_owned())
        );
        assert_eq!(
            merge_path_values(Some("/opt/bin\""), Some("/opt/bin"), "linux"),
            Some("/opt/bin\":/opt/bin".to_owned())
        );
    }
}
