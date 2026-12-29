#![allow(dead_code, clippy::type_complexity)]
//! Shared launcher constants, types and helpers, ported from
//! `apps/server/src/serviceLauncher.ts` lines 1–303.

pub(crate) mod launcher;
mod owned;
mod resolved_database_path;
pub(crate) mod restore_marker_path;
pub(crate) mod service_log_path;
pub(crate) mod trial;
pub(crate) mod trial_server;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::cloud::service_protocol::{
    decode_service_unit, disabled_service_task, encode_service_task, service_task_is_disabled,
};

pub const HANDOFF_DELAY_MS: u64 = 2_000;
pub const PREPARED_TIMEOUT_MS: u64 = 30 * 60_000;
pub const TERMINATE_GRACE_MS: u64 = 5_000;
pub const MIN_SERVICE_START_FREE_BYTES: u64 = 64 * 1024 * 1024;
pub const DISK_SPACE_RETRY_MS: u64 = 30_000;
pub const LOCK_RETRY_MS: u64 = 500;
pub const LOCK_ATTEMPTS: u64 = 240;
pub const STATE_DIR_OWNED_EXIT_CODE: i32 = 78;
pub const STATE_DIR_OWNER_POLL_MS: u64 = 30_000;

/// `TerminalStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalStatus {
    Committed,
    RolledBack,
    Failed,
}

/// `ChildRole`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildRole {
    Active,
    Trial,
}

/// `ManagedChild`.
pub struct ManagedChild {
    pub version: String,
    pub role: ChildRole,
    pub process: std::process::Child,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimePaths {
    version_dir: String,
    entry_path: String,
    sentinel_path: String,
}

/// `executableName`.
fn executable_name() -> &'static str {
    if cfg!(windows) { "t3.exe" } else { "t3" }
}

fn join_path(parts: &[&str]) -> String {
    let mut path = std::path::PathBuf::new();
    for part in parts {
        path.push(part);
    }
    path.to_string_lossy().into_owned()
}

/// `versionDir`.
fn version_dir(base_dir: &str, version: &str) -> String {
    join_path(&[base_dir, "runtime", "versions", version])
}

/// `runtimePaths`.
fn runtime_paths(base_dir: &str, version: &str) -> RuntimePaths {
    let version_dir = version_dir(base_dir, version);
    let executable_name = executable_name();
    RuntimePaths {
        entry_path: join_path(&[&version_dir, executable_name]),
        sentinel_path: join_path(&[&version_dir, ".install-complete"]),
        version_dir,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeSpawnArguments {
    command: String,
    args: Vec<String>,
}

/// `runtimeSpawnArguments`.
fn runtime_spawn_arguments(paths: &RuntimePaths) -> RuntimeSpawnArguments {
    RuntimeSpawnArguments {
        command: paths.entry_path.clone(),
        args: vec!["serve".to_owned()],
    }
}

/// `isRegularFile`: `try { fstatSync(fd).isFile() } catch { false }`.
fn is_regular_file(metadata: std::io::Result<std::fs::Metadata>) -> bool {
    metadata.is_ok_and(|metadata| metadata.is_file())
}

pub const MAX_PENDING_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// `appendOutput`: drains chunks without backpressure and drops output past the pending cap.
fn append_output<I, W>(source: I, mut write: W)
where
    I: IntoIterator<Item = Vec<u8>>,
    W: FnMut(&[u8]),
{
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let mut pending_bytes: usize = 0;
    let mut writing = false;
    let mut flush = |pending: &mut Vec<Vec<u8>>, pending_bytes: &mut usize, writing: &mut bool| {
        *writing = !pending.is_empty();
        if !*writing {
            return;
        }
        let chunk: Vec<u8> = pending
            .iter()
            .flat_map(|part| part.iter().copied())
            .collect();
        pending.clear();
        *pending_bytes = 0;
        write(&chunk);
        *writing = false;
    };
    for chunk in source {
        if pending_bytes + chunk.len() > MAX_PENDING_OUTPUT_BYTES {
            continue;
        }
        pending_bytes += chunk.len();
        pending.push(chunk);
        if !writing {
            flush(&mut pending, &mut pending_bytes, &mut writing);
        }
    }
}

/// `ServiceUnit`.
#[derive(Clone)]
pub struct ServiceUnit {
    pub path: String,
    pub reload: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
}

/// `SCHTASKS`.
fn schtasks() -> String {
    ortres_shared::windows_system::windows_system32_path(
        &|key| std::env::var(key).ok(),
        "schtasks.exe",
    )
}

/// `runSchtasks`.
pub async fn run_schtasks(args: &[String]) -> Result<String, String> {
    let mut command = tokio::process::Command::new(schtasks());
    command.args(args);
    command.kill_on_drop(true);
    #[cfg(windows)]
    {
        command.creation_flags(0x0800_0000);
    }
    match tokio::time::timeout(std::time::Duration::from_millis(30_000), command.output()).await {
        Err(_) => Err("schtasks timed out".to_owned()),
        Ok(Err(error)) => Err(error.to_string()),
        Ok(Ok(output)) => {
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            }
        }
    }
}

/// `registerServiceTask`.
pub async fn register_service_task<F, Fut>(
    unit_path: &str,
    task_name: &str,
    mut schtasks: F,
) -> Result<(), String>
where
    F: FnMut(Vec<String>) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    let registered = schtasks(vec![
        "/Query".to_owned(),
        "/TN".to_owned(),
        task_name.to_owned(),
        "/XML".to_owned(),
    ])
    .await?;
    let register = |xml_path: &str| {
        vec![
            "/Create".to_owned(),
            "/XML".to_owned(),
            xml_path.to_owned(),
            "/TN".to_owned(),
            task_name.to_owned(),
            "/F".to_owned(),
        ]
    };
    if !service_task_is_disabled(&registered) {
        schtasks(register(unit_path)).await?;
        return Ok(());
    }
    let disabled_path = format!("{unit_path}.{}.disabled", std::process::id());
    let result = async {
        let bytes = std::fs::read(unit_path).map_err(|error| error.to_string())?;
        let unit = decode_service_unit(&bytes);
        let encoded = encode_service_task(&disabled_service_task(&unit));
        std::fs::write(&disabled_path, encoded).map_err(|error| error.to_string())?;
        schtasks(register(&disabled_path)).await?;
        Ok::<(), String>(())
    }
    .await;
    if let Err(error) = std::fs::remove_file(&disabled_path)
        && error.kind() != std::io::ErrorKind::NotFound
        && result.is_ok()
    {
        return Err(error.to_string());
    }
    result
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::sync::Mutex;

    fn temp_path(name: &str) -> String {
        let directory = std::env::temp_dir().join(format!(
            "ortres-service-launcher-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("temp dir");
        directory
            .join("ortres-task.xml")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn runtime_paths_and_spawn_arguments_are_shared_across_the_launcher() {
        let paths = runtime_paths("/base", "1.2.3");
        assert_eq!(
            paths.version_dir,
            join_path(&["/base", "runtime", "versions", "1.2.3"])
        );
        assert_eq!(
            paths.entry_path,
            join_path(&[&paths.version_dir, executable_name()])
        );
        assert_eq!(
            paths.sentinel_path,
            join_path(&[&paths.version_dir, ".install-complete"])
        );
        assert_eq!(
            runtime_spawn_arguments(&paths),
            RuntimeSpawnArguments {
                command: paths.entry_path,
                args: vec!["serve".to_owned()],
            }
        );
    }

    #[test]
    fn regular_file_check_returns_false_on_errors_and_directories() {
        let directory = std::env::temp_dir();
        let file = temp_path("regular");
        std::fs::write(&file, "x").expect("write file");
        assert!(is_regular_file(std::fs::metadata(&file)));
        assert!(!is_regular_file(std::fs::metadata(&directory)));
        assert!(!is_regular_file(std::fs::metadata(
            directory.join("definitely-missing-ortres-file")
        )));
    }

    #[test]
    fn append_output_concatenates_and_drops_pending_chunks_over_the_cap() {
        let mut written: Vec<Vec<u8>> = Vec::new();
        append_output(vec![b"one\n".to_vec(), b"two\n".to_vec()], |chunk| {
            written.push(chunk.to_vec())
        });
        assert_eq!(written, vec![b"one\n".to_vec(), b"two\n".to_vec()]);

        let mut calls = 0usize;
        append_output(vec![vec![b'x'; MAX_PENDING_OUTPUT_BYTES + 1]], |_| {
            calls += 1
        });
        assert_eq!(calls, 0);
    }

    #[test]
    fn constants_match_the_launcher_values() {
        assert_eq!(HANDOFF_DELAY_MS, 2_000);
        assert_eq!(PREPARED_TIMEOUT_MS, 1_800_000);
        assert_eq!(TERMINATE_GRACE_MS, 5_000);
        assert_eq!(MIN_SERVICE_START_FREE_BYTES, 67_108_864);
        assert_eq!(DISK_SPACE_RETRY_MS, 30_000);
        assert_eq!(LOCK_RETRY_MS, 500);
        assert_eq!(LOCK_ATTEMPTS, 240);
        assert_eq!(STATE_DIR_OWNED_EXIT_CODE, 78);
        assert_eq!(STATE_DIR_OWNER_POLL_MS, 30_000);
    }

    #[tokio::test]
    async fn registers_a_disabled_task_disabled_and_an_enabled_task_as_is() {
        let unit_path = temp_path("disabled");
        let unit = "<?xml version=\"1.0\"?><Task><Settings>\n  </Settings><Actions><Exec><Arguments>1.1.0</Arguments></Exec></Actions></Task>".to_owned();
        let task_xml = Arc::new(Mutex::new(disabled_service_task(
            &unit.replace("1.1.0", "1.0.0"),
        )));
        let task_xml_for_task = Arc::clone(&task_xml);
        let calls = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let calls_for_task = Arc::clone(&calls);
        std::fs::write(&unit_path, &unit).expect("write unit");
        let mut register = move |args: Vec<String>| {
            let task_xml = Arc::clone(&task_xml_for_task);
            let calls = Arc::clone(&calls_for_task);
            async move {
                calls
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(args.clone());
                if args.first().map(String::as_str) == Some("/Create") {
                    let path = args.get(2).cloned().unwrap_or_default();
                    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
                    *task_xml.lock().unwrap_or_else(|error| error.into_inner()) =
                        decode_service_unit(&bytes);
                }
                Ok(task_xml
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone())
            }
        };
        std::fs::write(&unit_path, &unit).expect("write unit");
        assert_eq!(
            register_service_task(&unit_path, "ortres-PC-theo", &mut register).await,
            Ok(())
        );
        assert_eq!(
            *task_xml.lock().unwrap_or_else(|error| error.into_inner()),
            disabled_service_task(&unit)
        );
        assert_eq!(
            std::fs::read_dir(std::path::Path::new(&unit_path).parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        assert_eq!(calls.lock().unwrap().len(), 2);

        *task_xml.lock().unwrap_or_else(|error| error.into_inner()) =
            unit.replace("1.1.0", "1.0.0");
        assert_eq!(
            register_service_task(&unit_path, "ortres-PC-theo", &mut register).await,
            Ok(())
        );
        assert_eq!(
            *task_xml.lock().unwrap_or_else(|error| error.into_inner()),
            unit
        );
    }
}
