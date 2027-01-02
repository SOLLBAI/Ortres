//! What the adapter reads from Claude Code's own settings: whether bypass and auto mode may be
//! used, the environment its settings files set, the subagent prompt cache's lifetime and the
//! auto-compact window. Also the transcripts Claude Code writes.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use ortres_orchestration::workflow_agent_answers::{
    WorkflowAgentMetadata, merge_workflow_agent_metadata,
};
use ortres_provider::claude_plan_steps::{
    ClaudeTaskList, claude_task_file_entry, claude_task_list_dir_name,
    sorted_claude_task_file_names,
};
use ortres_provider::claude_query_options::ClaudeBypassAvailability;
use ortres_provider::claude_query_runner::{
    parse_lenient_json_object, read_claude_launch_arg_settings,
};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::launch_arg_failure;
use crate::provider::claude_code_model_routes::{ResolveSettingsOptions, ResolvedSettings};
use crate::provider::drivers::claude_driver::{ClaudeDriverSettings, ResolveClaudeSettings};
use crate::provider::drivers::claude_home::{
    claude_local_settings_directory, resolve_claude_home_path, resolve_path,
};

type Settings = Map<String, Value>;

const DISABLE: &str = "disable";

fn environment_value<'a>(environment: &'a [(String, String)], name: &str) -> Option<&'a str> {
    environment
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn join(base: impl AsRef<Path>, parts: &[&str]) -> String {
    let mut path = base.as_ref().to_path_buf();
    path.extend(parts);
    path.to_string_lossy().into_owned()
}

/// Whether an optional `disable…` setting has a value Claude Code knows: `"disable"` or `false`.
fn known_switch(settings: &Settings, name: &str) -> bool {
    settings
        .get(name)
        .is_none_or(|value| value == DISABLE || value == &Value::Bool(false))
}

/// `ClaudeBypassSettings`: whether the settings decode.
fn bypass_settings_decode(settings: &Settings) -> bool {
    known_switch(settings, "disableAutoMode")
        && match settings.get("permissions") {
            None => true,
            Some(Value::Object(permissions)) => {
                known_switch(permissions, "disableBypassPermissionsMode")
                    && known_switch(permissions, "disableAutoMode")
            }
            Some(_) => false,
        }
}

/// `claudeBypassAvailability`.
fn bypass_availability(settings: &Value) -> ClaudeBypassAvailability {
    let permissions = &settings["permissions"];
    ClaudeBypassAvailability {
        bypass_disabled: permissions["disableBypassPermissionsMode"] == DISABLE,
        auto_disabled: settings["disableAutoMode"] == DISABLE
            || permissions["disableAutoMode"] == DISABLE,
    }
}

/// `claudeSdkBypassSettings`: the SDK's types only allow `"disable"`, so `false` is left out.
fn sdk_bypass_settings(settings: &Settings) -> Settings {
    let split = |settings: &Settings, switches: &[&str]| -> Settings {
        let is_switch = |name: &String| switches.contains(&name.as_str());
        let rest = settings.iter().filter(|(name, _)| !is_switch(name));
        let set = switches
            .iter()
            .filter_map(|name| settings.get_key_value(*name))
            .filter(|(_, value)| *value == DISABLE);
        rest.chain(set)
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    };
    let mut result = split(settings, &["disableAutoMode", "permissions"]);
    if let Some(Value::Object(permissions)) = settings.get("permissions") {
        result.insert(
            "permissions".to_owned(),
            Value::Object(split(
                permissions,
                &["disableBypassPermissionsMode", "disableAutoMode"],
            )),
        );
    }
    result
}

/// `claudeSdkLaunchArgSettings`: `--settings` as it travels to the SDK. Shapes the schema rejects
/// pass through; the bypass check already treats them as a failure.
pub(super) fn sdk_launch_arg_settings(settings: &Settings) -> Settings {
    if bypass_settings_decode(settings) {
        sdk_bypass_settings(settings)
    } else {
        settings.clone()
    }
}

fn prompt_cache_ttl(value: Option<&str>) -> Option<&'static str> {
    match value {
        Some("5m") => Some("5m"),
        Some("1h") => Some("1h"),
        _ => None,
    }
}

/// `isClaudeEnvTruthy`.
fn is_env_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            js_trim(value).to_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// `claudeQueryEnvironment`. A delegated child is its own SDK session, so Claude Code gives it the
/// main conversation's cache lifetime; the user's subagent lifetime applies to it instead. A
/// resumed session's first request otherwise goes out before its MCP servers connect.
pub fn claude_query_environment(
    environment: &[(String, String)],
    app_thread: &Value,
    subagent_prompt_cache_ttl: Option<&str>,
    resume: bool,
) -> Vec<(String, String)> {
    let mut environment = environment.to_vec();
    let mut set_default = |name: &str, value: &str| {
        if environment_value(&environment, name).is_none() {
            environment.push((name.to_owned(), value.to_owned()));
        }
    };
    if app_thread["lineage"]["relationshipToParent"] == "subagent"
        && let Some(ttl) = subagent_prompt_cache_ttl
    {
        set_default("CLAUDE_CODE_PROMPT_CACHE_TTL", ttl);
    }
    if resume {
        set_default("MCP_CONNECTION_NONBLOCKING", "0");
    }
    environment
}

/// `claudeToolSearchOverride`: Claude Code's auto tool search sends every MCP schema in full while
/// they fit under a share of the context window. `auto:0` already means on and `auto:100` off.
pub fn claude_tool_search_override(value: Option<&str>) -> Option<&'static str> {
    let value = value?;
    if value == "auto" {
        return Some("true");
    }
    let percent = parse_claude_integer(value.strip_prefix("auto:")?);
    // An unparsable auto:N is auto.
    percent
        .is_none_or(|percent| percent > 0.0 && percent < 100.0)
        .then_some("true")
}

/// `parseClaudeInteger`; `None` is `NaN`.
fn parse_claude_integer(text: &str) -> Option<f64> {
    let value = js_trim(text);
    if value.encode_utf16().count() <= 32 {
        if is_scientific(value) {
            return value
                .parse::<f64>()
                .ok()
                .filter(|number| number.is_finite() && number.fract() == 0.0);
        }
        if let Some(digits) = ungrouped(value) {
            return digits.parse().ok();
        }
    }
    parse_int(value)
}

fn unsigned(value: &str) -> &str {
    value.strip_prefix(['+', '-']).unwrap_or(value)
}

fn is_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// `CLAUDE_SCIENTIFIC_INTEGER`.
fn is_scientific(value: &str) -> bool {
    let Some((mantissa, exponent)) = unsigned(value).split_once(['e', 'E']) else {
        return false;
    };
    let mantissa_is_number = match mantissa.split_once('.') {
        None => is_digits(mantissa),
        Some(("", fraction)) => is_digits(fraction),
        Some((whole, fraction)) => is_digits(whole) && (fraction.is_empty() || is_digits(fraction)),
    };
    mantissa_is_number && is_digits(unsigned(exponent))
}

/// `CLAUDE_GROUPED_INTEGER`: the digits of a number grouped by one repeated separator.
fn ungrouped(value: &str) -> Option<String> {
    let separator = value
        .chars()
        .find(|character| matches!(character, '_' | ',' | ' ' | '\u{00A0}' | '\u{202F}'))?;
    let mut groups = unsigned(value).split(separator);
    let first = groups.next()?;
    let grouped = is_digits(first)
        && first.len() <= 3
        && groups.all(|group| is_digits(group) && group.len() == 3);
    grouped.then(|| value.replace(separator, ""))
}

/// `Number.parseInt(value, 10)` of a trimmed text.
fn parse_int(value: &str) -> Option<f64> {
    let digits: String = unsigned(value)
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let number: f64 = digits.parse().ok()?;
    Some(if value.starts_with('-') {
        -number
    } else {
        number
    })
}

/// Reads Claude Code's settings for one adapter instance.
pub(crate) struct ClaudeSettingsReader {
    pub settings: ClaudeDriverSettings,
    pub environment: Vec<(String, String)>,
    pub home_path: String,
    /// The user source of `resolveSettings` is the host's home, not a custom one.
    pub custom_home: bool,
    pub home_directory: String,
    pub resolve_settings: ResolveClaudeSettings,
}

impl ClaudeSettingsReader {
    /// The settings reader of one driver instance, from its Claude environment.
    pub(crate) fn from_driver(
        settings: ClaudeDriverSettings,
        environment: Vec<(String, String)>,
        host_environment: &[(String, String)],
        home_directory: String,
        resolve_settings: ResolveClaudeSettings,
    ) -> Self {
        let home = settings.home();
        let config_directory = |environment: &[(String, String)]| {
            environment
                .iter()
                .find(|(name, _)| name == "CLAUDE_CONFIG_DIR")
                .map(|(_, value)| value.clone())
        };
        Self {
            home_path: resolve_claude_home_path(&home, Some(&environment)),
            custom_home: !js_trim(&settings.home_path).is_empty()
                || config_directory(&environment) != config_directory(host_environment),
            settings,
            environment,
            home_directory,
            resolve_settings,
        }
    }

    /// Whether Claude's settings turn Auto mode off for `cwd`; unreadable settings leave it on.
    pub(crate) async fn auto_disabled(&self, cwd: Option<&str>) -> bool {
        match self.bypass_availability(cwd).await {
            Ok(availability) => availability.auto_disabled,
            Err(reason) => {
                tracing::warn!(reason, "Could not read Claude settings for Auto mode.");
                false
            }
        }
    }

    /// `readClaudeLaunchArgSettings`.
    pub(super) fn launch_arg_settings(&self, cwd: Option<&str>) -> Result<Option<Settings>, Value> {
        read_claude_launch_arg_settings(
            Some(self.settings.launch_args.as_str()),
            cwd,
            &self.home_directory,
        )
        .map_err(|error| launch_arg_failure(&error))
    }

    async fn resolve(
        &self,
        cwd: Option<&str>,
        server_managed_settings: Option<Value>,
    ) -> Result<ResolvedSettings, String> {
        let sources: &[&str] = if self.custom_home {
            &["project", "local"]
        } else {
            &["user", "project", "local"]
        };
        (self.resolve_settings)(ResolveSettingsOptions {
            cwd: cwd.map(str::to_owned),
            setting_sources: sources.iter().map(|source| (*source).to_owned()).collect(),
            server_managed_settings,
        })
        .await
        .map_err(|error| error.cause)
    }

    /// `resolveBypassAvailability`. An error means the policy could not be confirmed. It says only
    /// what could not be read, as the causes can quote the settings.
    pub(crate) async fn bypass_availability(
        &self,
        cwd: Option<&str>,
    ) -> Result<ClaudeBypassAvailability, &'static str> {
        let remote = read_bypass_settings(&join(&self.home_path, &["remote-settings.json"]))
            .map_err(|_| "remote-settings.json cannot be read")?;
        let home = if self.custom_home {
            read_bypass_settings(&join(&self.home_path, &["settings.json"]))
                .map_err(|_| "settings.json of the custom home cannot be read")?
        } else {
            Settings::new()
        };
        // The payload stays intact so the SDK also honors managedSourcesBehavior.
        let resolved = self
            .resolve(cwd, Some(Value::Object(sdk_bypass_settings(&remote))))
            .await
            .map_err(|_| "Claude's settings cannot be resolved")?;
        let launch = self
            .launch_arg_settings(cwd)
            .map_err(|_| "The --settings launch argument cannot be read")?
            .unwrap_or_default();
        if !bypass_settings_decode(&launch) {
            return Err("The --settings launch argument holds an unknown bypass setting");
        }
        let sources = [
            resolved.effective,
            Value::Object(home),
            Value::Object(remote),
            Value::Object(launch),
        ]
        .map(|source| bypass_availability(&source));
        Ok(ClaudeBypassAvailability {
            bypass_disabled: sources.iter().any(|source| source.bypass_disabled),
            auto_disabled: sources.iter().any(|source| source.auto_disabled),
        })
    }

    /// `resolveSubagentPromptCacheTtl`: unset or unreadable means Anthropic's default applies.
    pub(super) async fn subagent_prompt_cache_ttl(&self, cwd: Option<&str>) -> Option<String> {
        const VARIABLE: &str = "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL";
        const SETTING: &str = "subagentPromptCacheTtl";
        if let Some(ttl) = prompt_cache_ttl(environment_value(&self.environment, VARIABLE)) {
            return Some(ttl.to_owned());
        }
        let resolved = self.resolve(cwd, None).await.ok();
        resolved
            .and_then(|resolved| resolved.effective[SETTING].as_str().map(str::to_owned))
            .or_else(|| {
                let home = self
                    .custom_home
                    .then(|| read_lenient(&join(&self.home_path, &["settings.json"])))??;
                prompt_cache_ttl(home.get(SETTING).and_then(Value::as_str)).map(str::to_owned)
            })
    }

    /// `settingsFilesByPrecedence`. Claude Code reads local settings from the main checkout's
    /// root; a local file an older version left in cwd applies under that one.
    fn settings_files_by_precedence(&self, cwd: Option<&str>) -> Vec<String> {
        const LOCAL: [&str; 2] = [".claude", "settings.local.json"];
        let mut files = Vec::new();
        if let Some(cwd) = cwd {
            let local_directory = claude_local_settings_directory(cwd);
            files.push(join(&local_directory, &LOCAL));
            if local_directory != cwd {
                files.push(join(cwd, &LOCAL));
            }
            files.push(join(cwd, &[".claude", "settings.json"]));
        }
        files.push(join(&self.home_path, &["settings.json"]));
        files
    }

    /// `resolveClaudeEnv`: settings env beats the process env, `--settings` over local over
    /// project over user.
    fn claude_env(
        &self,
        cwd: Option<&str>,
        launch_arg_settings: Option<&Settings>,
        name: &str,
    ) -> Option<String> {
        let from = |settings: &Settings| {
            settings
                .get("env")
                .and_then(|env| env.get(name))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        launch_arg_settings
            .and_then(from)
            .or_else(|| {
                self.settings_files_by_precedence(cwd)
                    .iter()
                    .find_map(|file| from(&read_lenient(file)?))
            })
            .or_else(|| environment_value(&self.environment, name).map(str::to_owned))
    }

    /// `resolveToolSearchOverride`.
    pub(super) fn tool_search_override(
        &self,
        cwd: Option<&str>,
        launch_arg_settings: Option<&Settings>,
    ) -> Option<&'static str> {
        let value = self.claude_env(cwd, launch_arg_settings, "ENABLE_TOOL_SEARCH");
        claude_tool_search_override(value.as_deref())
    }

    /// `resolveAutoCompactWindow`: empty when Claude compacts at no known threshold.
    /// `api_model_id` is the selection's, compiled with the built-in catalog.
    pub(super) fn auto_compact_window(
        &self,
        cwd: Option<&str>,
        api_model_id: &str,
        launch_arg_settings: Option<&Settings>,
    ) -> String {
        let env = |name: &str| self.claude_env(cwd, launch_arg_settings, name);
        if ["DISABLE_COMPACT", "DISABLE_AUTO_COMPACT"]
            .iter()
            .any(|name| is_env_truthy(env(name).as_deref()))
        {
            return String::new();
        }
        let files: Vec<Settings> = self
            .settings_files_by_precedence(cwd)
            .iter()
            .filter_map(|file| {
                let contents = std::fs::read_to_string(file).ok()?;
                serde_json::from_str(&contents).ok()
            })
            .collect();
        let layers = || launch_arg_settings.into_iter().chain(&files);
        let enabled = layers().find_map(|settings| settings.get("autoCompactEnabled")?.as_bool());
        if enabled == Some(false) {
            return String::new();
        }
        if !self.settings.auto_compact_window.is_empty() {
            return self.settings.auto_compact_window.clone();
        }
        // Claude gives CLAUDE_CODE_AUTO_COMPACT_WINDOW precedence over the settings keys.
        let from_env = env("CLAUDE_CODE_AUTO_COMPACT_WINDOW")
            .and_then(|value| js_trim(&value).parse::<f64>().ok())
            .and_then(valid_window);
        if let Some(window) = from_env {
            return window;
        }
        let model = match api_model_id.len().checked_sub("[1m]".len()) {
            Some(end) if api_model_id.is_char_boundary(end) => {
                let (name, suffix) = api_model_id.split_at(end);
                if suffix.eq_ignore_ascii_case("[1m]") {
                    name
                } else {
                    api_model_id
                }
            }
            _ => api_model_id,
        };
        layers()
            .find_map(|settings| {
                let model_window = settings
                    .get("modelSettings")
                    .and_then(|models| models.get(model)?.get("autoCompactWindow"));
                if model_window.is_some_and(|window| window == "auto") {
                    return Some(String::new());
                }
                let window = |value: Option<&Value>| valid_window(value?.as_f64()?);
                window(model_window).or_else(|| window(settings.get("autoCompactWindow")))
            })
            .unwrap_or_default()
    }

    /// `claudeProjectsDir`.
    pub(super) fn projects_directory(&self, session_cwd: &str) -> PathBuf {
        claude_projects_directory(
            environment_value(&self.environment, "CLAUDE_CONFIG_DIR"),
            &self.home_directory,
            session_cwd,
        )
    }

    pub(super) fn environment_map(&self) -> HashMap<String, String> {
        self.environment.iter().cloned().collect()
    }
}

fn valid_window(window: f64) -> Option<String> {
    (window.fract() == 0.0 && (100_000.0..=1_000_000.0).contains(&window))
        .then(|| json!(window as u64).to_string())
}

fn read_lenient(file: &str) -> Option<Settings> {
    parse_lenient_json_object(&std::fs::read_to_string(file).ok()?)
}

/// `readBypassSettings`: a missing file sets nothing; any other failure is one.
fn read_bypass_settings(file: &str) -> Result<Settings, String> {
    let contents = match std::fs::read_to_string(file) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Settings::new()),
        Err(error) => return Err(error.to_string()),
    };
    parse_lenient_json_object(&contents)
        .filter(bypass_settings_decode)
        .ok_or_else(|| format!("{file} holds no readable settings"))
}

fn claude_projects_directory(
    config_directory: Option<&str>,
    home_directory: &str,
    cwd: &str,
) -> PathBuf {
    claude_config_directory(config_directory, home_directory, cwd).join("projects")
}

pub(super) fn claude_config_directory(
    config_directory: Option<&str>,
    home_directory: &str,
    cwd: &str,
) -> PathBuf {
    match config_directory
        .map(js_trim)
        .filter(|path| !path.is_empty())
    {
        Some(configured) => resolve_path(&Path::new(cwd).join(configured).to_string_lossy()).into(),
        None => Path::new(home_directory).join(".claude"),
    }
}

/// `readClaudeTaskList`: Claude Code keeps each task in a file of its own.
pub(super) fn read_claude_task_list(
    config_directory: Option<&str>,
    task_list_id: Option<&str>,
    home_directory: &str,
    cwd: Option<&str>,
    native_thread_id: &str,
) -> Option<ClaudeTaskList> {
    let config = claude_config_directory(config_directory, home_directory, cwd.unwrap_or("."));
    let list_id = task_list_id
        .map(js_trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(native_thread_id);
    let directory = config
        .join("tasks")
        .join(claude_task_list_dir_name(list_id));
    let names: Vec<String> = std::fs::read_dir(&directory)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    let mut tasks = ClaudeTaskList::new();
    for name in sorted_claude_task_file_names(&names) {
        let contents = std::fs::read_to_string(directory.join(name)).unwrap_or_default();
        let Some((id, task)) = claude_task_file_entry(&contents) else {
            continue;
        };
        match tasks.iter_mut().find(|(known, _)| *known == id) {
            Some(known) => known.1 = task,
            None => tasks.push((id, task)),
        }
    }
    Some(tasks)
}

/// `readSubagentTranscriptEffort`: Claude Code records the effort a subagent ran at only in its
/// transcript. `None` when there is none to read.
pub(super) fn subagent_transcript_metadata(
    config_directory: Option<&str>,
    home_directory: &str,
    cwd: &str,
    native_thread_id: &str,
    task_id: &str,
) -> Option<WorkflowAgentMetadata> {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
    if !task_id.bytes().all(is_plain) {
        return None;
    }
    let projects = claude_projects_directory(config_directory, home_directory, cwd);
    let file_name = format!("agent-{task_id}.jsonl");
    // Claude names the project folder after the resolved, possibly hashed, cwd; find the session
    // instead.
    let transcript = std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|project| {
            project
                .path()
                .join(native_thread_id)
                .join("subagents")
                .join(&file_name)
        })
        .find(|transcript| transcript.is_file())?;
    let lines: Vec<Value> = std::fs::read_to_string(transcript)
        .ok()?
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    Some(merge_workflow_agent_metadata(
        &lines,
        WorkflowAgentMetadata::default(),
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "settings_tests.rs"]
mod tests;
