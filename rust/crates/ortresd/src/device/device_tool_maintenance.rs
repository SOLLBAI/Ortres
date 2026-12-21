#![allow(dead_code)]

//! Port of `apps/server/src/device/deviceToolMaintenance.ts` (150 lines) — the final part.
//!
//! Declarations: `deviceToolMaintenanceScript`, `DeviceToolMaintenanceError`,
//! `runMaintenance`, `pruneLocalDeviceTools`. Depends on the `processRunner`
//! (#2244) and `DeviceToolchain` (#2307) ports. The embedded maintenance
//! script is carried verbatim; `runMaintenance` becomes a future over an
//! injected process runner.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use crate::device::device_toolchain::{AGENT_DEVICE_VERSION, DEVICE_HUB_VERSION};

/// `deviceToolMaintenanceScript` (`String.raw` template, lines 8–96): verbatim.
pub const DEVICE_TOOL_MAINTENANCE_SCRIPT: &str = r#"
const maintenanceFs = require('node:fs');
const maintenancePath = require('node:path');
const maintenanceAlive = pid => {
  try { process.kill(pid, 0); return true; }
  catch (error) { return error.code !== 'ESRCH'; }
};
async function withToolMaintenance(root, operation) {
  maintenanceFs.mkdirSync(root, { recursive: true });
  const lock = maintenancePath.join(root, '.maintenance-lock');
  const nonce = require('node:crypto').randomUUID();
  const ownerFile = process.pid + '.' + nonce + '.json';
  const candidate = lock + '.' + nonce;
  const holder = { pid: process.pid };
  const deadline = Date.now() + 30000;
  const removeEmptyLock = () => {
    try { maintenanceFs.rmdirSync(lock); }
    catch (error) { if (!['ENOENT', 'ENOTEMPTY', 'EEXIST', 'EPERM'].includes(error.code)) throw error; }
  };
  maintenanceFs.mkdirSync(candidate);
  try {
    maintenanceFs.writeFileSync(maintenancePath.join(candidate, ownerFile), JSON.stringify(holder));
    while (true) {
      try {
        // Publish a populated directory atomically; rename cannot replace another populated lock.
        maintenanceFs.renameSync(candidate, lock);
        break;
      }
      catch (error) {
        if (!['EEXIST', 'ENOTEMPTY', 'EPERM', 'EACCES'].includes(error.code)) throw error;
        let files = [];
        try { files = maintenanceFs.readdirSync(lock); } catch (error) { if (error.code !== 'ENOENT') throw error; }
        if (files.length === 1) {
          const previousFile = maintenancePath.join(lock, files[0]);
          let previous;
          try { previous = JSON.parse(maintenanceFs.readFileSync(previousFile, 'utf8')); } catch {}
          if (Number.isSafeInteger(previous?.pid) && previous.pid > 0 && !maintenanceAlive(previous.pid)) {
            // The unique filename belongs only to that owner. Never unlink a replacement owner's file.
            try { maintenanceFs.unlinkSync(previousFile); } catch (error) { if (error.code !== 'ENOENT') throw error; }
          }
        }
        // A concurrent acquirer publishes its owner file with the directory, so this cannot remove it.
        removeEmptyLock();
        if (Date.now() >= deadline) throw Error('Device tool maintenance is locked. Retry when the other operation finishes.');
        await new Promise(resolve => setTimeout(resolve, 50));
      }
    }
    try { return operation(); }
    finally {
      maintenanceFs.unlinkSync(maintenancePath.join(lock, ownerFile));
      removeEmptyLock();
    }
  } finally {
    maintenanceFs.rmSync(candidate, { recursive: true, force: true });
  }
}
function pruneTools(root, specs, flat) {
  return withToolMaintenance(root, () => {
    // Keep installs used by any running helper, including older T3 releases.
    const scan = process.platform === 'win32'
      ? require('node:child_process').spawnSync((process.env.SystemRoot || process.env.windir || 'C:\\Windows') + '\\System32\\WindowsPowerShell\\v1.0\\powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', '[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Get-CimInstance Win32_Process | Select-Object -ExpandProperty CommandLine'], { encoding: 'utf8', timeout: 10000 })
      : require('node:child_process').spawnSync('ps', ['-ax', '-o', 'command='], { encoding: 'utf8', timeout: 10000 });
    if (scan.status !== 0 || !scan.stdout) return;
    for (const [name, required] of specs) {
      const parent = flat ? root : maintenancePath.join(root, name);
      let names;
      try { names = maintenanceFs.readdirSync(parent); } catch { continue; }
      const completed = [];
      for (const item of names) {
        const version = flat ? (item.startsWith(name + '@') ? item.slice(name.length + 1) : '') : item;
        if (!/^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?$/.test(version)) continue;
        const directory = maintenancePath.join(parent, item);
        try {
          if (!maintenanceFs.lstatSync(directory).isDirectory()) continue;
          if (maintenanceFs.readFileSync(maintenancePath.join(directory, '.install-complete'), 'utf8').trim() !== version) continue;
          completed.push({ version, directory, modified: maintenanceFs.statSync(maintenancePath.join(directory, '.install-complete')).mtimeMs });
        } catch {}
      }
      // Never prune until the required install has completed. Retain the last other successful install.
      if (!completed.some(value => value.version === required)) continue;
      const previous = completed.filter(value => value.version !== required).sort((a, b) => b.modified - a.modified || b.version.localeCompare(a.version, 'en', { numeric: true }))[0]?.version;
      for (const { version, directory } of completed) {
        if (version === required || version === previous || scan.stdout.includes(directory + maintenancePath.sep)) continue;
        maintenanceFs.rmSync(directory, { recursive: true, force: true });
      }
    }
  });
}
"#;

/// `DeviceToolMaintenanceError` (`Schema.TaggedError`, lines 98–110).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceToolMaintenanceError {
    pub operation: &'static str,
    pub tool: &'static str,
    pub exit_code: Option<i64>,
    pub cause: String,
}

impl DeviceToolMaintenanceError {
    pub fn new(
        operation: &'static str,
        tool: &'static str,
        exit_code: i64,
        cause: impl Into<String>,
    ) -> Self {
        Self {
            operation,
            tool,
            exit_code: Some(exit_code),
            cause: cause.into(),
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Device tool {} failed for {} (exit code {}).",
            self.operation,
            self.tool,
            self.exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".to_string())
        )
    }

    pub fn tag(&self) -> &'static str {
        "DeviceToolMaintenanceError"
    }
}

impl std::fmt::Display for DeviceToolMaintenanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for DeviceToolMaintenanceError {}

/// `ProcessRunner.run` equivalent: returns the exit code.
pub type RunProcessFn =
    Arc<dyn Fn(String, Vec<String>) -> Pin<Box<dyn Future<Output = i64> + Send>> + Send + Sync>;

/// `runMaintenance` (lines 112–136).
pub async fn run_maintenance(
    runner: &RunProcessFn,
    node_path: &str,
    script: &str,
    operation: &'static str,
    tool: &'static str,
) -> Result<(), DeviceToolMaintenanceError> {
    let program = format!(
        "{DEVICE_TOOL_MAINTENANCE_SCRIPT}\n{script}.catch(error => {{ console.error(error.message); process.exitCode = 1; }});"
    );
    let exit_code = runner(node_path.to_string(), vec!["-e".to_string(), program]).await;
    if exit_code != 0 {
        return Err(DeviceToolMaintenanceError::new(
            operation,
            tool,
            exit_code,
            format!("exit code {exit_code}"),
        ));
    }
    Ok(())
}

/// `pruneLocalDeviceTools` (lines 138–150).
pub async fn prune_local_device_tools(
    runner: &RunProcessFn,
    base_dir: &str,
    node_path: &str,
    tool: &'static str,
) -> Result<(), DeviceToolMaintenanceError> {
    let tools_dir = PathBuf::from(base_dir).join("tools");
    let specs = if tool == "hub" {
        format!("[\"expo-device-hub\",\"{DEVICE_HUB_VERSION}\"]")
    } else {
        format!("[\"agent-device\",\"{AGENT_DEVICE_VERSION}\"]")
    };
    let script = format!(
        "pruneTools({}, [{}], false)",
        json_string(&tools_dir.to_string_lossy()),
        specs
    );
    run_maintenance(runner, node_path, &script, "prune", tool).await
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: deviceToolMaintenance.test.ts branches (single file, final part)
    #[test]
    fn maintenance_script_is_verbatim() {
        assert!(
            DEVICE_TOOL_MAINTENANCE_SCRIPT
                .contains("async function withToolMaintenance(root, operation)")
        );
        assert!(DEVICE_TOOL_MAINTENANCE_SCRIPT.contains(".maintenance-lock"));
        assert!(DEVICE_TOOL_MAINTENANCE_SCRIPT.contains(
            "Device tool maintenance is locked. Retry when the other operation finishes."
        ));
        assert!(DEVICE_TOOL_MAINTENANCE_SCRIPT.contains("function pruneTools(root, specs, flat)"));
        assert!(DEVICE_TOOL_MAINTENANCE_SCRIPT.contains(".install-complete"));
        assert!(DEVICE_TOOL_MAINTENANCE_SCRIPT.contains("Get-CimInstance Win32_Process"));
        assert!(DEVICE_TOOL_MAINTENANCE_SCRIPT.contains("'ps', ['-ax', '-o', 'command=']"));
        assert!(DEVICE_TOOL_MAINTENANCE_SCRIPT.starts_with('\n'));
        assert!(!DEVICE_TOOL_MAINTENANCE_SCRIPT.ends_with("};\n}\n`"));
        assert_eq!(DEVICE_HUB_VERSION, "0.26.1");
        assert_eq!(AGENT_DEVICE_VERSION, "0.21.41");
    }

    #[tokio::test]
    async fn run_maintenance_wraps_program_and_reports_exit() {
        let seen: Arc<std::sync::Mutex<Vec<Vec<String>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let runner: RunProcessFn = Arc::new(move |command, args| {
            let seen = Arc::clone(&seen_clone);
            Box::pin(async move {
                assert_eq!(command, "/node");
                assert_eq!(args[0], "-e");
                assert!(args[1].contains(".catch(error =>"));
                seen.lock().expect("lock").push(args);
                0
            })
        });
        run_maintenance(&runner, "/node", "pruneTools(\"/x\")", "prune", "hub")
            .await
            .expect("ok");
        assert_eq!(seen.lock().expect("lock").len(), 1);

        let failing: RunProcessFn = Arc::new(|_, _| Box::pin(async { 3 }));
        let error = run_maintenance(&failing, "/node", "pruneTools(\"/x\")", "prune", "agent")
            .await
            .expect_err("exit 3");
        assert_eq!(error.operation, "prune");
        assert_eq!(error.tool, "agent");
        assert_eq!(error.exit_code, Some(3));
        assert_eq!(
            error.message(),
            "Device tool prune failed for agent (exit code 3)."
        );
        assert_eq!(error.tag(), "DeviceToolMaintenanceError");
        let unknown = DeviceToolMaintenanceError {
            operation: "prune",
            tool: "hub",
            exit_code: None,
            cause: "x".to_string(),
        };
        assert_eq!(
            unknown.message(),
            "Device tool prune failed for hub (exit code unknown)."
        );
    }

    #[tokio::test]
    async fn prune_local_device_tools_builds_tool_specs() {
        let runner: RunProcessFn = Arc::new(|_command, args| {
            Box::pin(async move {
                let program = &args[1];
                assert!(program.contains("pruneTools("), "{program}");
                assert!(program.contains("\"expo-device-hub\""), "{program}");
                assert!(program.contains(DEVICE_HUB_VERSION), "{program}");
                assert!(program.contains(", false)"), "{program}");
                0
            })
        });
        prune_local_device_tools(&runner, "/base", "/node", "hub")
            .await
            .expect("hub prune");

        let runner: RunProcessFn = Arc::new(|_command, args| {
            Box::pin(async move {
                let program = &args[1];
                assert!(program.contains("\"agent-device\""), "{program}");
                assert!(program.contains(AGENT_DEVICE_VERSION), "{program}");
                let expected = json_string(&PathBuf::from("/base").join("tools").to_string_lossy());
                assert!(program.contains(&expected), "{program}");
                0
            })
        });
        prune_local_device_tools(&runner, "/base", "/node", "agent")
            .await
            .expect("agent prune");
    }
}
