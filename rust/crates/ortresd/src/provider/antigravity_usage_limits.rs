#![allow(dead_code)]
#![allow(clippy::collapsible_if, clippy::manual_clamp)]

//! Port of `apps/server/src/provider/antigravityUsageLimits.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

#[allow(clippy::duplicate_mod)]
#[path = "../../../ortres-provider/src/provider_core/server_collect_stream_text.rs"]
mod server_collect_stream_text;
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "../../../ortres-provider/src/provider_core/server_usage_limits.rs"]
mod server_usage_limits;

use server_collect_stream_text::collect_uint8_stream_text_from_iter;
use server_usage_limits::{
    MakeUnavailableUsageLimitsInput, MakeUsageLimitsInput, ServerProviderUsageLimits,
    ServerProviderUsageWindow, make_unavailable_usage_limits, make_usage_limits,
};

pub const SUMMARY_WINDOW_MINS: [(&str, u64); 2] = [("5h", 5 * 60), ("weekly", 7 * 24 * 60)];
pub const MAX_USAGE_STDOUT_BYTES: usize = 256 * 1024;
pub const MAX_USAGE_STDERR_BYTES: usize = 32 * 1024;
pub const CLI_PRINT_TIMEOUT: &str = "15s";
pub const PROBE_TIMEOUT: &str = "25 seconds";
pub const STRIPPED_ENV_KEYS: [&str; 8] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "BROWSER",
    "GEMINI_HOME",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
    "ELECTRON_RUN_AS_NODE",
    "CHROME_CRASHPAD_PIPE_NAME",
];

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CliUsageBucket {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub window: Option<String>,
    #[serde(default)]
    pub remaining_fraction: Option<f64>,
    #[serde(default)]
    pub reset_time: Option<String>,
    #[serde(default)]
    pub disabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CliUsageGroup {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub buckets: Option<Vec<CliUsageBucket>>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CliUsageData {
    #[serde(default)]
    pub groups: Option<Vec<CliUsageGroup>>,
    #[serde(default)]
    pub buckets: Option<Vec<CliUsageBucket>>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CliUsageCommand {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub data: Option<CliUsageData>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CliUsageOutput {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub command: Option<CliUsageCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityUsageProbeError {
    pub cause: String,
}

impl AntigravityUsageProbeError {
    pub fn message(&self) -> String {
        "Could not prepare the Antigravity usage probe environment.".to_owned()
    }
}

impl std::fmt::Display for AntigravityUsageProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for AntigravityUsageProbeError {}

pub fn decode_cli_usage_json(raw: &str) -> Result<CliUsageOutput, serde_json::Error> {
    serde_json::from_str::<CliUsageOutput>(raw)
}

fn now_iso() -> String {
    let millis = jiff::Timestamp::now().as_millisecond() as f64;
    crate::iso::format(millis).unwrap_or_default()
}

fn window_duration_mins(window: Option<&str>) -> Option<u64> {
    SUMMARY_WINDOW_MINS
        .iter()
        .find(|(name, _)| Some(*name) == window)
        .map(|(_, mins)| *mins)
}

pub fn parse_reset_time(
    bucket: &CliUsageBucket,
    window_duration_mins: Option<u64>,
    requested_at: f64,
) -> Option<String> {
    let reset_time = bucket.reset_time.as_deref()?;
    if reset_time.is_empty() {
        return None;
    }
    let parsed = reset_time.parse::<jiff::Timestamp>().ok()?;
    let epoch_millis = parsed.as_millisecond();
    if epoch_millis <= 0 {
        return None;
    }
    let untouched = bucket.remaining_fraction == Some(1.0)
        && bucket.description.is_none()
        && window_duration_mins.is_some_and(|minutes| {
            ((epoch_millis as f64) - requested_at - (minutes as f64) * 60_000.0).abs() <= 60_000.0
        });
    if untouched {
        None
    } else {
        crate::iso::format(epoch_millis as f64)
    }
}

fn family_for(bucket: &CliUsageBucket, group: Option<&CliUsageGroup>) -> String {
    let group_name = group
        .and_then(|group| group.name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    if bucket.id.starts_with("gemini-argon-") {
        group_name.unwrap_or("Gemini Argon").to_owned()
    } else if bucket.id.starts_with("gemini-carbon-") {
        group_name.unwrap_or("Gemini Carbon").to_owned()
    } else if bucket.id.starts_with("gemini-") {
        "Gemini".to_owned()
    } else if bucket.id.starts_with("3p-") {
        "Claude & GPT (shared)".to_owned()
    } else {
        group_name
            .map(str::to_owned)
            .unwrap_or_else(|| bucket.id.clone())
    }
}

pub fn cli_usage_windows(
    output: &CliUsageOutput,
    requested_at: f64,
) -> Vec<ServerProviderUsageWindow> {
    if output
        .status
        .as_deref()
        .is_some_and(|status| status != "SUCCESS")
    {
        return Vec::new();
    }
    let Some(data) = output
        .command
        .as_ref()
        .and_then(|command| command.data.as_ref())
    else {
        return Vec::new();
    };
    let groups_are_useful = data.groups.as_ref().is_some_and(|groups| {
        groups.iter().any(|group| {
            group
                .buckets
                .as_ref()
                .is_some_and(|buckets| !buckets.is_empty())
        })
    });
    let fallback_group = CliUsageGroup {
        name: None,
        description: None,
        buckets: data.buckets.clone(),
    };
    let groups: &[CliUsageGroup] = if groups_are_useful {
        data.groups.as_deref().unwrap_or(&[])
    } else {
        std::slice::from_ref(&fallback_group)
    };
    let mut windows: Vec<ServerProviderUsageWindow> = Vec::new();
    for group in groups {
        for bucket in group.buckets.as_deref().unwrap_or(&[]) {
            if bucket.disabled == Some(true) {
                continue;
            }
            let Some(remaining_fraction) = bucket.remaining_fraction else {
                continue;
            };
            if !remaining_fraction.is_finite() {
                continue;
            }
            let family = family_for(bucket, Some(group));
            let weekly = bucket.window.as_deref() == Some("weekly");
            let session = bucket.window.as_deref() == Some("5h");
            let window_duration = window_duration_mins(bucket.window.as_deref());
            let resets_at = parse_reset_time(bucket, window_duration, requested_at);
            let label_suffix = if weekly {
                "Weekly"
            } else if session {
                "5-hour"
            } else {
                bucket
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or("Quota")
            };
            let window = ServerProviderUsageWindow {
                id: bucket.id.clone(),
                kind: if weekly {
                    "weekly"
                } else if session {
                    "session"
                } else {
                    "other"
                }
                .to_owned(),
                label: format!("{family} · {label_suffix}"),
                model_ids: None,
                provider_ids: None,
                used_percent: (1.0 - remaining_fraction.max(0.0).min(1.0)) * 100.0,
                resets_at,
                window_duration_mins: window_duration,
            };
            if let Some(existing) = windows.iter_mut().find(|entry| entry.id == window.id) {
                *existing = window;
            } else {
                windows.push(window);
            }
        }
    }
    windows
}

pub fn extract_json_payload(stdout: &str) -> String {
    let trimmed = stdout.trim();
    if trimmed.starts_with('{') {
        return trimmed.to_owned();
    }
    let lines: Vec<&str> = trimmed
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    for line in lines.iter().rev() {
        let line = line.trim();
        if !line.is_empty() && line.starts_with('{') {
            return line.to_owned();
        }
    }
    trimmed.to_owned()
}

pub fn parse_antigravity_cli_usage_output(
    stdout: &str,
    requested_at: f64,
) -> Result<Vec<ServerProviderUsageWindow>, serde_json::Error> {
    let output = decode_cli_usage_json(&extract_json_payload(stdout))?;
    Ok(cli_usage_windows(&output, requested_at))
}

pub fn build_cli_usage_environment(
    base_env: &HashMap<String, String>,
    home_dir: &str,
    platform: &str,
    auth_method: &str,
) -> HashMap<String, String> {
    let stripped: Vec<String> = STRIPPED_ENV_KEYS
        .iter()
        .map(|key| (*key).to_owned())
        .collect();
    let mut environment: HashMap<String, String> = HashMap::new();
    for (key, value) in base_env {
        if !stripped.contains(&key.to_uppercase()) {
            environment.insert(key.clone(), value.clone());
        }
    }
    environment.insert("HOME".to_owned(), home_dir.to_owned());
    if platform == "win32" {
        environment.insert("USERPROFILE".to_owned(), home_dir.to_owned());
    }
    if auth_method == "oauth-personal" {
        let connection = base_env
            .get("SSH_CONNECTION")
            .filter(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_owned());
        environment.insert("SSH_CONNECTION".to_owned(), connection);
    }
    environment.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "1".to_owned());
    environment
}

#[derive(Debug, Clone)]
pub struct AntigravityUsageCommand {
    pub executable: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct AntigravityUsageCommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
}

pub struct AntigravityUsageProbe {
    run: Arc<
        dyn Fn() -> Pin<Box<dyn Future<Output = ServerProviderUsageLimits> + Send>> + Send + Sync,
    >,
}

impl AntigravityUsageProbe {
    pub async fn probe(&self) -> ServerProviderUsageLimits {
        (self.run)().await
    }

    pub async fn clear(&self) {}
}

#[derive(Debug, Clone)]
pub struct AntigravityUsageProbeInput {
    pub profile_directory: String,
    pub auth_method: String,
    pub resolve_executable: Option<String>,
    pub base_env: Option<HashMap<String, String>>,
}

fn create_directory_symlink(target: &str, link: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", link, target])
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other("mklink junction failed"))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "directory symlinks are not supported",
        ))
    }
}

fn unavailable(
    checked_at: String,
    reason: &str,
    message: Option<&str>,
) -> ServerProviderUsageLimits {
    make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
        checked_at,
        reason: reason.to_owned(),
        message: message.map(str::to_owned),
    })
}

pub fn make_antigravity_usage_probe<R, Fut>(
    input: AntigravityUsageProbeInput,
    run: R,
) -> AntigravityUsageProbe
where
    R: Fn(AntigravityUsageCommand) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<AntigravityUsageCommandOutput, AntigravityUsageProbeError>>
        + Send
        + 'static,
{
    let run = Arc::new(run);
    let inner = Arc::new(input);
    let runner = move || {
        let run = Arc::clone(&run);
        let input = Arc::clone(&inner);
        let future: Pin<Box<dyn Future<Output = ServerProviderUsageLimits> + Send>> = Box::pin(
            async move {
                let read = async move {
                    let checked_at = now_iso();
                    if input.auth_method != "oauth-personal"
                        && input.auth_method != "oauth-business"
                    {
                        return unavailable(checked_at, "unsupported", None);
                    }
                    let acp_directory = std::path::Path::new(&input.profile_directory)
                        .join("antigravity-acp")
                        .to_string_lossy()
                        .into_owned();
                    if !tokio::fs::try_exists(&acp_directory).await.unwrap_or(false) {
                        return unavailable(
                            checked_at,
                            "unsupported",
                            Some("Sign in with Google to see Antigravity limits."),
                        );
                    }
                    if input.auth_method == "oauth-personal" {
                        let has_saved_token = tokio::fs::try_exists(
                            std::path::Path::new(&acp_directory).join("antigravity-oauth-token"),
                        )
                        .await
                        .unwrap_or(false)
                            || tokio::fs::try_exists(
                                std::path::Path::new(&acp_directory).join("acp_token.json"),
                            )
                            .await
                            .unwrap_or(false);
                        if !has_saved_token {
                            return unavailable(
                                checked_at,
                                "unsupported",
                                Some("Sign in with Google to see Antigravity limits."),
                            );
                        }
                    }
                    let Some(executable_path) = input.resolve_executable.clone() else {
                        return unavailable(
                            checked_at,
                            "probeFailed",
                            Some("Antigravity CLI executable could not be resolved."),
                        );
                    };

                    let requested_at = jiff::Timestamp::now().as_millisecond() as f64;
                    let temp = match tempfile::Builder::new()
                        .prefix("t3-antigravity-usage-")
                        .tempdir()
                    {
                        Ok(temp) => temp,
                        Err(_) => return unavailable(checked_at, "probeFailed", None),
                    };
                    let home_dir = temp.path().to_string_lossy().into_owned();
                    let gemini_dir = temp.path().join(".gemini");
                    if tokio::fs::create_dir_all(&gemini_dir).await.is_err() {
                        return unavailable(checked_at, "probeFailed", None);
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = tokio::fs::set_permissions(
                            &gemini_dir,
                            std::fs::Permissions::from_mode(0o700),
                        )
                        .await;
                    }
                    let link = gemini_dir.join("antigravity-cli");
                    if create_directory_symlink(&acp_directory, &link.to_string_lossy()).is_err() {
                        return unavailable(checked_at, "probeFailed", None);
                    }

                    let platform = ortres_shared::host_process::platform();
                    let base_env = input
                        .base_env
                        .clone()
                        .unwrap_or_else(|| std::env::vars().collect::<HashMap<String, String>>());
                    let environment = build_cli_usage_environment(
                        &base_env,
                        &home_dir,
                        platform,
                        &input.auth_method,
                    );
                    let command = AntigravityUsageCommand {
                        executable: executable_path,
                        args: vec![
                            "--print".to_owned(),
                            "/usage".to_owned(),
                            "--output-format".to_owned(),
                            "json".to_owned(),
                            "--print-timeout".to_owned(),
                            CLI_PRINT_TIMEOUT.to_owned(),
                        ],
                        cwd: home_dir,
                        env: environment,
                    };
                    let result =
                        match tokio::time::timeout(Duration::from_secs(25), run(command)).await {
                            Ok(Ok(result)) => result,
                            _ => return unavailable(checked_at, "probeFailed", None),
                        };
                    let stdout = collect_uint8_stream_text_from_iter(
                        vec![result.stdout],
                        Some(MAX_USAGE_STDOUT_BYTES),
                        None,
                    )
                    .text;
                    let stderr = collect_uint8_stream_text_from_iter(
                        vec![result.stderr],
                        Some(MAX_USAGE_STDERR_BYTES),
                        None,
                    )
                    .text;
                    let combined = format!("{stdout}\n{stderr}");
                    if combined.to_lowercase().contains("authentication required") {
                        return unavailable(
                            checked_at,
                            "probeFailed",
                            Some(
                                "Antigravity's saved sign-in has expired. Start an Antigravity turn to renew it, then refresh limits.",
                            ),
                        );
                    }
                    if result.exit_code != 0 {
                        return unavailable(
                            checked_at,
                            "probeFailed",
                            Some("Could not read Antigravity usage limits from the agy CLI."),
                        );
                    }
                    let windows = match parse_antigravity_cli_usage_output(&stdout, requested_at) {
                        Ok(windows) => windows,
                        Err(_) => {
                            return unavailable(
                                checked_at,
                                "probeFailed",
                                Some("Could not read Antigravity usage limits from the agy CLI."),
                            );
                        }
                    };
                    if windows.is_empty() {
                        return unavailable(
                            checked_at,
                            "probeFailed",
                            Some("Antigravity CLI did not return any usage limit windows."),
                        );
                    }
                    make_usage_limits(MakeUsageLimitsInput {
                        checked_at,
                        windows,
                    })
                };
                read.await
            },
        );
        future
    };
    AntigravityUsageProbe {
        run: Arc::new(runner),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    const SAMPLE_CLI_OUTPUT: &str = r#"{"conversation_id":"","status":"SUCCESS","response":"","duration_seconds":0,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","description":"You have used some of your weekly limit.","window":"weekly","remaining_fraction":0.72,"reset_time":"2026-12-01T05:26:46Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","description":"You have used some of your 5-hour limit.","window":"5h","remaining_fraction":0.8,"reset_time":"2026-11-25T14:45:52Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#;

    fn requested_at() -> f64 {
        "2026-11-25T10:50:00Z"
            .parse::<jiff::Timestamp>()
            .expect("timestamp")
            .as_millisecond() as f64
    }

    #[test]
    fn parses_cli_json_buckets_and_omits_unix_epoch_reset_times() {
        let windows =
            parse_antigravity_cli_usage_output(SAMPLE_CLI_OUTPUT, requested_at()).expect("parse");
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0].id, "gemini-weekly");
        assert_eq!(windows[0].label, "Gemini · Weekly");
        assert_eq!(windows[0].kind, "weekly");
        assert!((windows[0].used_percent - 28.0).abs() < 0.00001);
        assert_eq!(
            windows[0].resets_at.as_deref(),
            Some("2026-12-01T05:26:46.000Z")
        );
        assert_eq!(windows[0].window_duration_mins, Some(7 * 24 * 60));
        assert_eq!(windows[1].id, "gemini-5h");
        assert_eq!(windows[1].label, "Gemini · 5-hour");
        assert_eq!(windows[1].kind, "session");
        assert!((windows[1].used_percent - 20.0).abs() < 0.00001);
        assert_eq!(
            windows[1].resets_at.as_deref(),
            Some("2026-11-25T14:45:52.000Z")
        );
        assert_eq!(windows[1].window_duration_mins, Some(5 * 60));
        assert_eq!(windows[2].id, "3p-weekly");
        assert_eq!(windows[2].label, "Claude & GPT (shared) · Weekly");
        assert_eq!(windows[2].used_percent, 0.0);
        assert_eq!(windows[2].resets_at, None);
        assert_eq!(windows[2].window_duration_mins, Some(7 * 24 * 60));
        assert_eq!(windows[3].id, "3p-5h");
        assert_eq!(windows[3].label, "Claude & GPT (shared) · 5-hour");
        assert_eq!(windows[3].kind, "session");
        assert_eq!(windows[3].used_percent, 0.0);
        assert_eq!(windows[3].window_duration_mins, Some(5 * 60));
    }

    #[test]
    fn extracts_json_even_when_log_lines_precede_stdout() {
        let stdout = format!("I1125 Starting language server\n{SAMPLE_CLI_OUTPUT}\n");
        let windows = parse_antigravity_cli_usage_output(&stdout, requested_at()).expect("parse");
        assert_eq!(windows.len(), 4);
    }

    #[test]
    fn build_environment_strips_host_display_keys_and_sets_auth_defaults() {
        let base_env = HashMap::from([
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("DISPLAY".to_owned(), ":0".to_owned()),
            ("ssh_connection".to_owned(), "".to_owned()),
        ]);
        let env = build_cli_usage_environment(&base_env, "/tmp/home", "linux", "oauth-personal");
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert!(!env.contains_key("DISPLAY"));
        assert_eq!(env.get("HOME").map(String::as_str), Some("/tmp/home"));
        assert_eq!(
            env.get("SSH_CONNECTION").map(String::as_str),
            Some("127.0.0.1 0 127.0.0.1 0")
        );
        assert_eq!(
            env.get("AGY_CLI_DISABLE_AUTO_UPDATE").map(String::as_str),
            Some("1")
        );
        assert!(!env.contains_key("USERPROFILE"));
        let windows_env =
            build_cli_usage_environment(&base_env, "C:\\home", "win32", "oauth-business");
        assert_eq!(
            windows_env.get("USERPROFILE").map(String::as_str),
            Some("C:\\home")
        );
        assert!(!windows_env.contains_key("SSH_CONNECTION"));
    }

    fn fake_runner(
        stdout: &'static str,
        stderr: &'static str,
        exit_code: i32,
        captured: Arc<Mutex<Vec<AntigravityUsageCommand>>>,
    ) -> impl Fn(
        AntigravityUsageCommand,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<AntigravityUsageCommandOutput, AntigravityUsageProbeError>>
                + Send,
        >,
    > + Send
    + Sync
    + 'static {
        move |command: AntigravityUsageCommand| {
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.lock().expect("lock").push(command);
                Ok(AntigravityUsageCommandOutput {
                    stdout: stdout.as_bytes().to_vec(),
                    stderr: stderr.as_bytes().to_vec(),
                    exit_code,
                })
            })
        }
    }

    #[tokio::test]
    async fn returns_unsupported_for_api_key_auth_without_spawning_the_cli() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = make_antigravity_usage_probe(
            AntigravityUsageProbeInput {
                profile_directory: "/tmp/nonexistent-antigravity-profile".to_owned(),
                auth_method: "gemini-api-key".to_owned(),
                resolve_executable: Some("/usr/local/bin/agy".to_owned()),
                base_env: None,
            },
            fake_runner(SAMPLE_CLI_OUTPUT, "", 0, Arc::clone(&captured)),
        );
        let result = probe.probe().await;
        assert!(captured.lock().expect("lock").is_empty());
        assert_eq!(
            result
                .unavailable
                .as_ref()
                .map(|entry| entry.reason.as_str()),
            Some("unsupported")
        );
        assert!(result.windows.is_empty());
        probe.clear().await;
    }

    #[tokio::test]
    async fn returns_unsupported_when_profile_has_no_saved_oauth_token() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(temp.path().join("antigravity-acp")).expect("create dir");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = make_antigravity_usage_probe(
            AntigravityUsageProbeInput {
                profile_directory: temp.path().to_string_lossy().into_owned(),
                auth_method: "oauth-personal".to_owned(),
                resolve_executable: Some("/usr/local/bin/agy".to_owned()),
                base_env: None,
            },
            fake_runner(SAMPLE_CLI_OUTPUT, "", 0, Arc::clone(&captured)),
        );
        let result = probe.probe().await;
        assert!(captured.lock().expect("lock").is_empty());
        assert_eq!(
            result
                .unavailable
                .as_ref()
                .map(|entry| entry.reason.as_str()),
            Some("unsupported")
        );
        assert!(result.windows.is_empty());
    }

    #[tokio::test]
    async fn spawns_agy_print_usage_output_format_json_and_returns_parsed_windows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let acp_dir = temp.path().join("antigravity-acp");
        std::fs::create_dir_all(&acp_dir).expect("create dir");
        std::fs::write(acp_dir.join("antigravity-oauth-token"), "{}").expect("write token");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = make_antigravity_usage_probe(
            AntigravityUsageProbeInput {
                profile_directory: temp.path().to_string_lossy().into_owned(),
                auth_method: "oauth-personal".to_owned(),
                resolve_executable: Some("/usr/local/bin/agy".to_owned()),
                base_env: Some(HashMap::from([
                    ("PATH".to_owned(), "/usr/bin".to_owned()),
                    ("DISPLAY".to_owned(), ":0".to_owned()),
                ])),
            },
            fake_runner(SAMPLE_CLI_OUTPUT, "", 0, Arc::clone(&captured)),
        );
        let result = probe.probe().await;
        let commands = captured.lock().expect("lock").clone();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].executable, "/usr/local/bin/agy");
        assert_eq!(
            commands[0].args,
            vec![
                "--print".to_owned(),
                "/usage".to_owned(),
                "--output-format".to_owned(),
                "json".to_owned(),
                "--print-timeout".to_owned(),
                CLI_PRINT_TIMEOUT.to_owned()
            ]
        );
        assert!(result.unavailable.is_none(), "{:?}", result.unavailable);
        assert_eq!(
            result
                .windows
                .iter()
                .map(|window| window.id.as_str())
                .collect::<Vec<_>>(),
            vec!["3p-5h", "gemini-5h", "3p-weekly", "gemini-weekly"]
        );
        let gemini_5h = result
            .windows
            .iter()
            .find(|window| window.id == "gemini-5h")
            .expect("gemini-5h");
        assert!((gemini_5h.used_percent - 20.0).abs() < 0.00001);
    }

    #[tokio::test]
    async fn reports_expired_sign_in_when_agy_prompts_for_authentication() {
        let temp = tempfile::tempdir().expect("tempdir");
        let acp_dir = temp.path().join("antigravity-acp");
        std::fs::create_dir_all(&acp_dir).expect("create dir");
        std::fs::write(acp_dir.join("antigravity-oauth-token"), "{}").expect("write token");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let probe = make_antigravity_usage_probe(
            AntigravityUsageProbeInput {
                profile_directory: temp.path().to_string_lossy().into_owned(),
                auth_method: "oauth-personal".to_owned(),
                resolve_executable: Some("/usr/local/bin/agy".to_owned()),
                base_env: None,
            },
            fake_runner(
                "Authentication required. Please visit the URL to log in:\n",
                "",
                1,
                Arc::clone(&captured),
            ),
        );
        let result = probe.probe().await;
        let unavailable = result.unavailable.expect("unavailable");
        assert_eq!(unavailable.reason, "probeFailed");
        assert!(
            unavailable
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("expired")
        );
    }
}
