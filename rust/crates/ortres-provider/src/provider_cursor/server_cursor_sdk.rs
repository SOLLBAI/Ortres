#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/CursorSdk.ts`.
//!
//! The TS service registers a process `unhandledRejection` listener and calls
//! `Cursor.configure({ local: { useHttp1ForAgent } })` on the JavaScript SDK. In Rust the
//! guard decision is a pure function over a serialized rejection value, and the SDK setting is
//! an injectable configure callback (the process-wide default state lives in this module).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI8, AtomicUsize, Ordering};

use serde_json::{Map, Value};

use crate::provider_cursor::server_sdk::{CursorSdkError, load_cursor_sdk, load_cursor_sqlite};

/// `CURSOR_SHELL_SPAWN_MARKERS`.
pub const CURSOR_SHELL_SPAWN_MARKERS: [&str; 3] = [
    "dump_zsh_state",
    "dump_bash_state",
    "__CURSOR_SANDBOX_ENV_RESTORE",
];

const WARNING_MESSAGE: &str =
    "Cursor CLI config could not be read; using the default agent transport";
const SHELL_SPAWN_MESSAGE: &str = "Cursor shell spawn failed. The server will keep running.";
const CLOSED_STREAM_MESSAGE: &str =
    "Cursor SDK wrote to a closed stream. The server will keep running.";
const STALL_ABORT_MESSAGE: &str =
    "Cursor SDK aborted a stalled request. The server will keep running.";

static UNHANDLED_REJECTION_LISTENERS: AtomicUsize = AtomicUsize::new(0);
/// The SDK's process-wide local setting: -1 is undefined/unset, 0 false, 1 true.
static SDK_DEFAULTS_USE_HTTP1_FOR_AGENT: AtomicI8 = AtomicI8::new(-1);

fn is_error_like(reason: &Value) -> bool {
    reason
        .as_object()
        .is_some_and(|object| object.get("name").is_some_and(Value::is_string))
}

/// `isCursorShellSpawnFailure`.
pub fn is_cursor_shell_spawn_failure(reason: &Value) -> bool {
    let Some(object) = reason.as_object() else {
        return false;
    };
    let Some(syscall) = object.get("syscall").and_then(Value::as_str) else {
        return false;
    };
    if !syscall.starts_with("spawn") || !object.get("code").is_some_and(Value::is_string) {
        return false;
    }
    let Some(spawnargs) = object.get("spawnargs").and_then(Value::as_array) else {
        return false;
    };
    spawnargs.iter().any(|argument| {
        argument.as_str().is_some_and(|argument| {
            CURSOR_SHELL_SPAWN_MARKERS
                .iter()
                .any(|marker| argument.contains(marker))
        })
    })
}

/// `isCursorClosedStreamWrite`.
pub fn is_cursor_closed_stream_write(reason: &Value) -> bool {
    if !is_error_like(reason) {
        return false;
    }
    let Some(object) = reason.as_object() else {
        return false;
    };
    let name = object.get("name").and_then(Value::as_str);
    if name == Some("WriteIterableClosedError") {
        return true;
    }
    if name != Some("ConnectError") {
        return false;
    }
    let Some(cause) = object.get("cause") else {
        return false;
    };
    is_error_like(cause)
        && cause
            .as_object()
            .and_then(|cause| cause.get("code"))
            .and_then(Value::as_str)
            == Some("ERR_STREAM_WRITE_AFTER_END")
}

/// `isCursorStallAbort`.
pub fn is_cursor_stall_abort(reason: &Value) -> bool {
    if !is_error_like(reason) {
        return false;
    }
    let Some(object) = reason.as_object() else {
        return false;
    };
    if object.get("name").and_then(Value::as_str) != Some("AbortError") {
        return false;
    }
    let Some(stack) = object.get("stack").and_then(Value::as_str) else {
        return false;
    };
    stack.lines().any(|line| {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let leading = line.len() - trimmed.len();
        if leading == 0 {
            return false;
        }
        let Some(rest) = trimmed.strip_prefix("at ") else {
            return false;
        };
        let is_word = |character: char| character.is_alphanumeric() || character == '_';
        if let Some(tail) = rest.strip_prefix("onStall") {
            return tail
                .chars()
                .next()
                .is_none_or(|character| !is_word(character));
        }
        rest.char_indices().any(|(index, _)| {
            let Some(tail) = rest[index..].strip_prefix(".onStall") else {
                return false;
            };
            index > 0
                && !rest[..index].chars().any(char::is_whitespace)
                && tail
                    .chars()
                    .next()
                    .is_none_or(|character| !is_word(character))
        })
    })
}

/// `onUnhandledRejection`. The two side effects are callbacks: `log` is `console.error` and
/// `exit` is `process.exit`. `listener_count` is `process.listenerCount("unhandledRejection")`.
pub fn on_unhandled_rejection<Log, Exit>(
    reason: &Value,
    listener_count: usize,
    mut log: Log,
    mut exit: Exit,
) where
    Log: FnMut(&str),
    Exit: FnMut(i32),
{
    if is_cursor_shell_spawn_failure(reason) {
        log(SHELL_SPAWN_MESSAGE);
        return;
    }
    if is_cursor_closed_stream_write(reason) {
        log(CLOSED_STREAM_MESSAGE);
        return;
    }
    if is_cursor_stall_abort(reason) {
        log(STALL_ABORT_MESSAGE);
        return;
    }
    if listener_count > 1 {
        return;
    }
    log(&reason.to_string());
    exit(1);
}

/// `decodeCursorCliConfig`: `Schema.Struct({ network?: { useHttp1ForAgent?: boolean } })`
/// decoded from a JSON string. Unknown keys are stripped as the Effect schema does.
pub fn decode_cursor_cli_config(input: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(input).ok()?;
    let object = parsed.as_object()?;
    let mut decoded = Map::new();
    if let Some(network) = object.get("network") {
        let network = network.as_object()?;
        let mut decoded_network = Map::new();
        if let Some(use_http1) = network.get("useHttp1ForAgent") {
            if !use_http1.is_boolean() {
                return None;
            }
            decoded_network.insert("useHttp1ForAgent".to_owned(), use_http1.clone());
        }
        decoded.insert("network".to_owned(), Value::Object(decoded_network));
    }
    Some(Value::Object(decoded))
}

fn env_value<'a>(environment: &'a [(String, Option<String>)], key: &str) -> Option<&'a str> {
    environment
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| value.as_deref())
}

fn is_js_blank(value: &str) -> bool {
    value
        .trim_matches(ortres_shared::js_text::is_js_space)
        .is_empty()
}

/// `readCursorCliUseHttp1ForAgent`: returns `(useHttp1ForAgent, warning)` where `warning` is the
/// warning message Node logs for a damaged or unreadable config.
pub fn read_cursor_cli_use_http1_for_agent(
    environment: &[(String, Option<String>)],
    home_directory: &str,
) -> (bool, Option<String>) {
    let config_directory = match env_value(environment, "CURSOR_CONFIG_DIR") {
        Some(value) if !is_js_blank(value) => PathBuf::from(value),
        _ => match env_value(environment, "XDG_CONFIG_HOME") {
            Some(value) if !is_js_blank(value) => PathBuf::from(value).join("cursor"),
            _ => PathBuf::from(home_directory).join(".cursor"),
        },
    };
    let config_path = config_directory.join("cli-config.json");
    let text = match std::fs::read_to_string(&config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (false, None),
        Err(_) => return (false, Some(WARNING_MESSAGE.to_owned())),
    };
    match decode_cursor_cli_config(&text) {
        Some(config) => {
            let enabled = config
                .get("network")
                .and_then(|network| network.get("useHttp1ForAgent"))
                .and_then(Value::as_bool)
                == Some(true);
            (enabled, None)
        }
        None => (false, Some(WARNING_MESSAGE.to_owned())),
    }
}

/// `CursorSdk`: keeps the shell spawn guard armed while in-process agents run, and exposes the
/// SDK and SQLite loaders.
pub struct CursorSdk {
    use_http1_for_agent: bool,
    configured: bool,
    configure: Box<dyn Fn(Option<bool>) + Send + Sync>,
    load_sdk: Arc<dyn Fn() -> Result<Arc<Value>, CursorSdkError> + Send + Sync>,
    load_sqlite_fn: Arc<dyn Fn() -> Result<Arc<Value>, CursorSdkError> + Send + Sync>,
    guard_installed: bool,
}

impl CursorSdk {
    fn from_parts(
        use_http1_for_agent: bool,
        configure: impl Fn(Option<bool>) + Send + Sync + 'static,
    ) -> Self {
        Self::from_parts_with_loaders(
            use_http1_for_agent,
            configure,
            load_cursor_sdk,
            load_cursor_sqlite,
        )
    }

    fn from_parts_with_loaders(
        use_http1_for_agent: bool,
        configure: impl Fn(Option<bool>) + Send + Sync + 'static,
        load_sdk: fn() -> Result<Arc<Value>, CursorSdkError>,
        load_sqlite_fn: fn() -> Result<Arc<Value>, CursorSdkError>,
    ) -> Self {
        UNHANDLED_REJECTION_LISTENERS.fetch_add(1, Ordering::SeqCst);
        Self {
            use_http1_for_agent,
            configured: false,
            configure: Box::new(configure),
            load_sdk: Arc::new(load_sdk),
            load_sqlite_fn: Arc::new(load_sqlite_fn),
            guard_installed: true,
        }
    }

    /// The TS service's `load` member.
    pub fn load(&mut self) -> Result<Arc<Value>, CursorSdkError> {
        let sdk = (self.load_sdk)()?;
        if self.use_http1_for_agent && !self.configured {
            (self.configure)(Some(true));
            self.configured = true;
        }
        Ok(sdk)
    }

    /// The TS service's `loadSqlite` member.
    pub fn load_sqlite(&self) -> Result<Arc<Value>, CursorSdkError> {
        (self.load_sqlite_fn)()
    }
}

impl Drop for CursorSdk {
    fn drop(&mut self) {
        if self.configured {
            (self.configure)(None);
        }
        if self.guard_installed {
            UNHANDLED_REJECTION_LISTENERS.fetch_sub(1, Ordering::SeqCst);
            self.guard_installed = false;
        }
    }
}

fn store_sdk_default(value: Option<bool>) {
    SDK_DEFAULTS_USE_HTTP1_FOR_AGENT.store(
        match value {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        },
        Ordering::SeqCst,
    );
}

/// `layer`: provide once per process. A second guard would defer to the first and swallow real
/// rejections. Reading the process environment and home directory happens at construction, as
/// the Effect layer's `readCursorCliUseHttp1ForAgent` does.
pub fn layer() -> CursorSdk {
    let environment = ortres_shared::host_process::environment();
    let home = ortres_shared::host_process::home_directory();
    let (use_http1_for_agent, _warning) = read_cursor_cli_use_http1_for_agent(&environment, &home);
    CursorSdk::from_parts(use_http1_for_agent, store_sdk_default)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    fn invoke_guard(reason: &Value, listener_count: usize) -> (Vec<i32>, Vec<String>) {
        let mut exits = Vec::new();
        let mut logs = Vec::new();
        on_unhandled_rejection(
            reason,
            listener_count,
            |message| logs.push(message.to_owned()),
            |code| exits.push(code),
        );
        (exits, logs)
    }

    fn closed_stream_error() -> Value {
        json!({"name": "WriteIterableClosedError", "message": "WritableIterable is closed"})
    }

    fn stall_abort() -> Value {
        json!({
            "name": "AbortError",
            "message": "This operation was aborted",
            "stack": "AbortError: This operation was aborted\n    at Is.onStall (689.js:1:111536)"
        })
    }

    fn connect_error(cause_code: &str) -> Value {
        json!({
            "name": "ConnectError",
            "message": "[aborted] write after end",
            "code": 10,
            "rawMessage": "write after end",
            "cause": {
                "name": "Error",
                "message": if cause_code == "ERR_STREAM_WRITE_AFTER_END" {
                    "write after end"
                } else {
                    "socket hang up"
                },
                "code": cause_code
            }
        })
    }

    #[test]
    fn keeps_the_server_running_when_the_sdk_writes_to_a_closed_stream() {
        assert_eq!(invoke_guard(&closed_stream_error(), 1).0, Vec::<i32>::new());
    }

    #[test]
    fn keeps_the_server_running_when_the_sdk_aborts_a_stalled_request() {
        assert_eq!(invoke_guard(&stall_abort(), 1).0, Vec::<i32>::new());
    }

    #[test]
    fn still_exits_on_an_abort_that_was_not_raised_from_onstall() {
        let abort = json!({
            "name": "AbortError",
            "message": "onStall was aborted",
            "stack": "AbortError: onStall was aborted\n    at somewhereElse (app.js:1:1)"
        });
        assert_eq!(invoke_guard(&abort, 1).0, vec![1]);
    }

    #[test]
    fn keeps_the_server_running_when_the_sdk_writes_after_its_request_stream_ended() {
        assert_eq!(
            invoke_guard(&connect_error("ERR_STREAM_WRITE_AFTER_END"), 1).0,
            Vec::<i32>::new()
        );
    }

    #[test]
    fn still_exits_on_other_rejections() {
        assert_eq!(
            invoke_guard(
                &json!({"name": "Error", "message": "WritableIterable is closed"}),
                1
            )
            .0,
            vec![1]
        );
    }

    #[test]
    fn still_exits_on_aborted_requests_other_than_a_write_after_end() {
        assert_eq!(invoke_guard(&connect_error("ECONNRESET"), 1).0, vec![1]);
    }

    #[test]
    fn keeps_the_server_running_on_a_cursor_shell_spawn_failure() {
        let reason = json!({
            "syscall": "spawn /bin/bash",
            "code": "ENOENT",
            "spawnargs": ["/bin/bash", "-lc", "dump_bash_state"]
        });
        assert!(is_cursor_shell_spawn_failure(&reason));
        let (exits, logs) = invoke_guard(&reason, 1);
        assert!(exits.is_empty());
        assert_eq!(logs, vec![SHELL_SPAWN_MESSAGE.to_owned()]);
        assert!(!is_cursor_shell_spawn_failure(&json!({
            "syscall": "exec",
            "code": "ENOENT",
            "spawnargs": ["dump_bash_state"]
        })));
    }

    #[test]
    fn defers_to_another_unhandled_rejection_listener() {
        let (exits, logs) = invoke_guard(&json!({"name": "Error", "message": "boom"}), 2);
        assert!(exits.is_empty());
        assert!(logs.is_empty());
    }

    struct GuardFixture {
        _root: TempDir,
        environment: Vec<(String, Option<String>)>,
        home: String,
    }

    fn guard_fixture(
        case: &str,
        env: &[(&str, &str)],
        file: Option<&str>,
        text: &str,
    ) -> GuardFixture {
        let root = tempfile::tempdir().expect("tempdir");
        let root_path = root.path();
        if let Some(file) = file {
            let path = root_path.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
        let _ = case;
        let environment = env
            .iter()
            .map(|(key, directory)| {
                (
                    (*key).to_owned(),
                    Some(root_path.join(directory).to_string_lossy().into_owned()),
                )
            })
            .collect();
        let home = root_path.join("home").to_string_lossy().into_owned();
        GuardFixture {
            _root: root,
            environment,
            home,
        }
    }

    #[derive(Default)]
    struct ConfiguredState {
        current: Option<bool>,
        calls: usize,
    }

    type ConfigureFn = Arc<dyn Fn(Option<bool>) + Send + Sync>;

    fn configured_state() -> (Arc<Mutex<ConfiguredState>>, ConfigureFn) {
        let state = Arc::new(Mutex::new(ConfiguredState::default()));
        let captured = Arc::clone(&state);
        let configure = Arc::new(move |value: Option<bool>| {
            let mut state = captured.lock().unwrap();
            state.calls += 1;
            state.current = value;
        });
        (state, configure)
    }

    struct SdkFixture {
        sdk: Option<CursorSdk>,
        state: Arc<Mutex<ConfiguredState>>,
    }

    impl SdkFixture {
        fn build(environment: &[(String, Option<String>)], home: &str) -> (Self, bool, bool) {
            let (use_http1, warning) = read_cursor_cli_use_http1_for_agent(environment, home);
            let (state, configure) = configured_state();
            fn fake_sdk() -> Result<Arc<Value>, CursorSdkError> {
                Ok(Arc::new(json!({})))
            }
            let sdk = CursorSdk::from_parts_with_loaders(
                use_http1,
                move |value| configure(value),
                fake_sdk,
                fake_sdk,
            );
            (
                Self {
                    sdk: Some(sdk),
                    state,
                },
                use_http1,
                warning.is_some(),
            )
        }

        fn current(&self) -> Option<bool> {
            self.state.lock().unwrap().current
        }

        fn calls(&self) -> usize {
            self.state.lock().unwrap().calls
        }

        fn drop_sdk(&mut self) {
            self.sdk = None;
        }
    }

    fn run_agent_transport_case(
        env: &[(&str, &str)],
        file: Option<&str>,
        text: &str,
        expected: Option<bool>,
        warns: bool,
    ) {
        let fixture = guard_fixture("case", env, file, text);
        let (mut sdk, _, warned) = SdkFixture::build(&fixture.environment, &fixture.home);
        assert_eq!(warned, warns);
        assert_eq!(sdk.current(), None);
        sdk.sdk.as_mut().expect("sdk").load().expect("load");
        assert_eq!(sdk.current(), expected);
        assert_eq!(sdk.calls(), usize::from(expected == Some(true)));
        sdk.sdk.as_mut().expect("sdk").load().expect("load again");
        assert_eq!(sdk.calls(), usize::from(expected == Some(true)));
        sdk.drop_sdk();
        assert_eq!(sdk.current(), None);
    }

    #[test]
    fn follows_the_cursor_cli_http11_setting_when_set_in_cursor_config_dir_over_xdg_config_home() {
        let http1 = r#"{"network":{"useHttp1ForAgent":true}}"#;
        run_agent_transport_case(
            &[("CURSOR_CONFIG_DIR", "config"), ("XDG_CONFIG_HOME", "xdg")],
            Some("config/cli-config.json"),
            http1,
            Some(true),
            false,
        );
    }

    #[test]
    fn follows_the_cursor_cli_http11_setting_when_set_in_xdg_config_home() {
        let http1 = r#"{"network":{"useHttp1ForAgent":true}}"#;
        run_agent_transport_case(
            &[("XDG_CONFIG_HOME", "xdg")],
            Some("xdg/cursor/cli-config.json"),
            http1,
            Some(true),
            false,
        );
    }

    #[test]
    fn follows_the_cursor_cli_http11_setting_when_set_in_the_home_directory() {
        let http1 = r#"{"network":{"useHttp1ForAgent":true}}"#;
        run_agent_transport_case(
            &[],
            Some("home/.cursor/cli-config.json"),
            http1,
            Some(true),
            false,
        );
    }

    #[test]
    fn follows_the_cursor_cli_http11_setting_when_it_is_off() {
        run_agent_transport_case(
            &[],
            Some("home/.cursor/cli-config.json"),
            r#"{"network":{"useHttp1ForAgent":false}}"#,
            None,
            false,
        );
    }

    #[test]
    fn follows_the_cursor_cli_http11_setting_when_the_file_is_damaged() {
        run_agent_transport_case(&[], Some("home/.cursor/cli-config.json"), "{", None, true);
    }

    #[test]
    fn follows_the_cursor_cli_http11_setting_when_there_is_no_file() {
        run_agent_transport_case(&[], None, "", None, false);
    }
}
