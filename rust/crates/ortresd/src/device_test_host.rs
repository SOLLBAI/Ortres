//! `device.testHost`: `DeviceService.testHost` in `apps/server/src/device/DeviceService.ts`
//! (lines 1402–1426).

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use crate::device::local_ssh_device_host::is_local_ssh_device_host;
use crate::device::ssh_device_host::{
    SshDeviceHostConfig, SshServices, forward_spawner, identity_args, spawn_command, target_for,
};
use crate::forge::ssh::command::{RunSshCommandOptions, run_ssh_command};
use crate::methods::is_untrimmed;

pub const DEVICE_TEST_HOST: &str = "device.testHost";

/// What a connection test takes from its environment.
pub struct DeviceTestHost {
    pub ssh: SshServices,
    /// The addresses of this machine's network interfaces.
    pub local_addresses: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
}

impl DeviceTestHost {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            ssh: SshServices {
                platform: ortres_shared::host_process::platform().to_owned(),
                environment_id_path: state_dir.join("environment-id"),
                state_dir: state_dir.to_string_lossy().into_owned(),
                spawner: Arc::new(forward_spawner()),
            },
            local_addresses: Arc::new(ortres_shared::host_process::interface_addresses),
        }
    }

    pub(crate) async fn addresses(&self) -> HashSet<String> {
        let addresses = Arc::clone(&self.local_addresses);
        let addresses = tokio::task::spawn_blocking(move || addresses()).await;
        addresses.unwrap_or_default().into_iter().collect()
    }
}

/// `SshDeviceHostConfig`, when `payload` decodes to itself.
fn parse_input(payload: &Value) -> Option<SshDeviceHostConfig> {
    let known = ["kind", "id", "label", "target", "identityFile", "port"];
    let fields = payload.as_object()?;
    if fields.keys().any(|key| !known.contains(&key.as_str()))
        || fields.get("kind").is_some_and(|kind| kind != "ssh")
    {
        return None;
    }
    let config: SshDeviceHostConfig = serde_json::from_value(payload.clone()).ok()?;
    let trimmed = |text: &str| !text.is_empty() && is_untrimmed(text);
    let id = config.id.as_str();
    let is_id = id.len() <= 128
        && id != "local"
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    let is_target = trimmed(&config.target)
        && !config.target.starts_with('-')
        && !config
            .target
            .contains(|c: char| c.is_whitespace() || c == '\u{feff}');
    let valid = is_id
        && is_target
        && trimmed(&config.label)
        && config.identity_file.as_deref().is_none_or(trimmed)
        && config.port != Some(0);
    valid.then_some(config)
}

/// Whether `payload` is one the method takes.
pub fn is_valid_input(payload: &Value) -> bool {
    parse_input(payload).is_some()
}

/// `isLocalSshDeviceHost` with the real `ssh -G` and DNS lookup.
pub(crate) async fn is_this_machine(
    ssh: &SshServices,
    addresses: &HashSet<String>,
    config: &SshDeviceHostConfig,
) -> bool {
    let ssh_config = || async {
        let mut pre_host_args = vec!["-G".to_owned()];
        pre_host_args.extend(identity_args(config));
        let options = RunSshCommandOptions {
            pre_host_args: Some(pre_host_args),
            timeout_ms: Some(5_000),
            ..RunSshCommandOptions::default()
        };
        let spawn = spawn_command(&ssh.spawner);
        let result = run_ssh_command(&spawn, &ssh.platform, &target_for(config), &options).await;
        result.ok().map(|result| result.stdout)
    };
    let lookup = |hostname: String| async move {
        let found = tokio::net::lookup_host((hostname.as_str(), 0)).await.ok()?;
        Some(found.map(|address| address.ip().to_string()).collect())
    };
    is_local_ssh_device_host(ssh_config, lookup, addresses).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::StreamExt as _;
    use futures::future::BoxFuture;
    use futures::stream::BoxStream;
    use serde_json::json;

    use super::*;
    use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

    struct Finished {
        stdout: String,
        stderr: String,
        exit_code: i32,
    }

    impl ChildProcessHandle for Finished {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            let text = self.stdout.clone().into_bytes();
            futures::stream::iter([Ok(text)]).boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            let text = self.stderr.clone().into_bytes();
            futures::stream::iter([Ok(text)]).boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let exit_code = self.exit_code;
            Box::pin(async move { Ok(exit_code) })
        }
    }

    /// Answers like the recording script: `-G`, the Windows question, then the case's `ssh`.
    pub(crate) struct FakeSsh {
        config: &'static str,
        ssh: Value,
        commands: Mutex<Vec<Vec<String>>>,
    }

    impl ChildProcessSpawner for FakeSsh {
        fn spawn(
            &self,
            _command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let has = |text: &str| args.iter().any(|arg| arg == text);
            let field = |key: &str| self.ssh[key].as_str().unwrap_or_default().to_owned();
            let is_windows = self.ssh["windows"] == true;
            let finished = if has("-G") {
                Finished {
                    stdout: self.config.to_owned(),
                    stderr: String::new(),
                    exit_code: 0,
                }
            } else if has("echo %OS% $env:OS") {
                Finished {
                    stdout: if is_windows {
                        "Windows_NT\r\n"
                    } else {
                        "%OS%\n"
                    }
                    .to_owned(),
                    stderr: String::new(),
                    exit_code: 0,
                }
            } else if self.ssh.is_null() {
                return Box::pin(async { Err(json!({ "message": "spawn ssh ENOENT" })) });
            } else {
                Finished {
                    stdout: field("stdout"),
                    stderr: field("stderr"),
                    exit_code: i32::try_from(self.ssh["exitCode"].as_i64().unwrap()).unwrap(),
                }
            };
            let short = args.into_iter().filter(|arg| arg.len() < 60).collect();
            self.commands.lock().unwrap().push(short);
            Box::pin(async move { Ok(Arc::new(finished) as Arc<dyn ChildProcessHandle>) })
        }
    }

    pub(crate) const REMOTE: &str = "hostname 192.0.2.1\nport 22\n";
    pub(crate) const THIS_MACHINE: &str = "hostname 192.0.2.9\nport 22\n";

    pub(crate) fn host(
        config: &'static str,
        ssh: Value,
        state_dir: &Path,
    ) -> (DeviceTestHost, Arc<FakeSsh>) {
        let spawner = Arc::new(FakeSsh {
            config,
            ssh,
            commands: Mutex::default(),
        });
        let mut host = DeviceTestHost::new(state_dir);
        host.ssh.platform = "linux".to_owned();
        host.ssh.spawner = Arc::clone(&spawner) as Arc<dyn ChildProcessSpawner>;
        host.local_addresses = Arc::new(|| vec!["127.0.0.1".to_owned(), "192.0.2.9".to_owned()]);
        (host, spawner)
    }

    #[test]
    fn forwards_what_does_not_decode_to_itself() {
        let valid = json!({ "id": "a", "label": "A", "target": "me@host", "port": 65535 });
        assert!(is_valid_input(&valid));
        for (key, value) in [
            ("kind", json!("eas")),
            ("id", json!("local")),
            ("id", json!("-a")),
            ("id", json!("a.b")),
            ("id", json!("a".repeat(129))),
            ("label", json!(" A")),
            ("label", json!("")),
            ("target", json!("-oProxyCommand=x")),
            ("target", json!("a b")),
            ("identityFile", json!("")),
            ("identityFile", Value::Null),
            ("port", json!(0)),
            ("port", json!(65536)),
            ("port", json!(22.5)),
            ("other", json!(1)),
        ] {
            let mut payload = valid.clone();
            payload[key] = value;
            assert!(!is_valid_input(&payload), "{payload}");
        }
    }
}
