//! Port of `apps/server/src/device/sshDeviceScript.ts`.
#![allow(dead_code)]

use crate::device::device_tool_maintenance::DEVICE_TOOL_MAINTENANCE_SCRIPT;
use crate::device::device_toolchain::{AGENT_DEVICE_VERSION, DEVICE_HUB_VERSION};

pub fn quote_remote_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

pub const REMOTE_DEVICE_ENVIRONMENT: &str = r##"export PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
if [ -z "$ANDROID_HOME" ]; then
  if [ -n "$ANDROID_SDK_ROOT" ]; then export ANDROID_HOME="$ANDROID_SDK_ROOT";
  elif [ -d "$HOME/Library/Android/sdk" ]; then export ANDROID_HOME="$HOME/Library/Android/sdk";
  elif [ -d "$HOME/Android/Sdk" ]; then export ANDROID_HOME="$HOME/Android/Sdk"; fi
fi
if [ -n "$ANDROID_HOME" ]; then export PATH="$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$PATH"; fi
if [ -z "$JAVA_HOME" ] && ! command -v java >/dev/null 2>&1; then
  for device_java_home in "$HOME/.local/opt/android-studio/jbr" /opt/android-studio/jbr /Applications/Android\ Studio.app/Contents/jbr "$HOME/Applications/Android Studio.app/Contents/jbr"; do
    if [ -x "$device_java_home/bin/java" ]; then export JAVA_HOME="$device_java_home"; break; fi
  done
fi
if [ -n "$JAVA_HOME" ]; then export PATH="$JAVA_HOME/bin:$PATH"; fi
"##;

/// The script after the maintenance helpers, byte for byte.
const REMOTE_DEVICE_SCRIPT_BODY: &str = r##"
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const net = require('node:net');
const { spawn, spawnSync } = require('node:child_process');
const root = path.join(os.homedir(), '.t3', 'device');
const state = path.join(root, 'hosts', owner);
const run = (command, args, options = {}) => spawnSync(command, args, { encoding: 'utf8', timeout: 30000, ...options });
const read = (file) => { try { return JSON.parse(fs.readFileSync(file, 'utf8')); } catch { return null; } };
const write = (file, value) => { const tmp = file + '.' + process.pid; fs.writeFileSync(tmp, JSON.stringify(value), { mode: 0o600 }); fs.renameSync(tmp, file); };
const toolVersions = (name, requiredVersion, entry, record) => {
  const directory = path.join(root, 'tools');
  const prefix = name + '@';
  let names = [];
  try { names = fs.readdirSync(directory); } catch (error) { if (error.code !== 'ENOENT') return null; }
  let unreadable = false;
  const installedVersions = names.filter(name => name.startsWith(prefix)).map(name => name.slice(prefix.length)).filter(version => {
    if (!/^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?$/.test(version)) return false;
    const dir = path.join(directory, prefix + version);
    try { return fs.readFileSync(path.join(dir, '.install-complete'), 'utf8').trim() === version && fs.existsSync(path.join(dir, 'node_modules', name, entry)); } catch (error) { if (error.code !== 'ENOENT') unreadable = true; return false; }
  }).sort();
  if (unreadable) return null;
  let runningVersion = null;
  if (record?.entryPath && record?.pid) {
    const command = run('ps', ['-p', String(record.pid), '-o', 'command=']).stdout || '';
    runningVersion = installedVersions.find(version => {
      const install = path.join(directory, prefix + version);
      return record.entryPath === path.join(install, 'node_modules', name, entry) && command.includes(install + path.sep);
    }) ?? null;
  }
  return { requiredVersion, installedVersions, runningVersion };
};
const versions = () => {
  const result = {
  hub: toolVersions('expo-device-hub', hubVersion, 'dist/server/cli.mjs', read(path.join(state, 'hub.json'))),
  agent: toolVersions('agent-device', agentVersion, 'bin/agent-device.mjs', { ...read(path.join(state, 'agent.json')), ...read(path.join(state, 'daemon.json')) }),
  };
  return result.hub && result.agent ? result : undefined;
};
const stopHub = hub => {
  if (!hub || hub.owner !== owner) return;
  const command = run('ps', ['-p', String(hub.pid), '-o', 'command=']).stdout || '';
  if (command.includes(hub.entryPath) && command.includes(String(hub.port))) {
    try { process.kill(hub.pid, 'SIGTERM'); } catch {}
  }
};
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const healthy = async (port, route) => { try { return (await fetch('http://127.0.0.1:' + port + route, { signal: AbortSignal.timeout(2000) })).ok; } catch { return false; } };
const port = () => new Promise((resolve, reject) => { const server = net.createServer(); server.once('error', reject); server.listen(0, '127.0.0.1', () => { const value = server.address().port; server.close(() => resolve(value)); }); });
async function acquireLock(lock, complete = () => false) {
  const deadline = Date.now() + 600000;
  const token = process.pid + ':' + require('node:crypto').randomUUID();
  const owner = () => { try { return fs.readlinkSync(lock); } catch (error) { if (error.code === 'ENOENT') return null; throw error; } };
  while (true) {
    try {
      // Publishing the PID and token is atomic; suspension cannot leave an incomplete owner.
      fs.symlinkSync(token, lock);
      return () => { if (owner() === token) fs.unlinkSync(lock); };
    } catch (error) {
      if (error.code !== 'EEXIST') throw error;
      if (complete()) return null;
      const previous = owner();
      if (previous === null) continue;
      const pid = Number(previous.split(':')[0]);
      if (!Number.isSafeInteger(pid) || pid <= 0) throw Error('Invalid device lock at ' + lock);
      try { process.kill(pid, 0); } catch (error) {
        if (error.code === 'ESRCH' && owner() === previous) {
          try { fs.unlinkSync(lock); } catch (error) { if (error.code !== 'ENOENT') throw error; }
          continue;
        }
      }
      if (Date.now() > deadline) throw Error('Device operation is locked at ' + lock + '. Check the other installer before removing the lock.');
      await sleep(500);
    }
  }
}
async function install(name, version, entry) {
  const dir = path.join(root, 'tools', name + '@' + version);
  const file = path.join(dir, 'node_modules', name, entry);
  const complete = () => fs.existsSync(file) && fs.existsSync(path.join(dir, '.install-complete')) && fs.readFileSync(path.join(dir, '.install-complete'), 'utf8').trim() === version;
  if (complete()) return file;
  fs.mkdirSync(path.dirname(dir), { recursive: true });
  const lock = dir + '.lock';
  const release = await acquireLock(lock, complete);
  if (!release) return file;
  let staging;
  try {
    if (complete()) return file;
    staging = fs.mkdtempSync(path.join(path.dirname(dir), '.install-'));
    const result = run('npm', ['install', '--prefix', staging, '--no-fund', '--no-audit', name + '@' + version], { timeout: 600000, maxBuffer: 8 * 1024 * 1024 });
    if (result.status !== 0) throw Error('Installing ' + name + ': ' + (result.error?.message || result.stderr?.slice(-2000)));
    if (!fs.existsSync(path.join(staging, 'node_modules', name, entry))) throw Error('Missing installed entry for ' + name);
    fs.writeFileSync(path.join(staging, '.install-complete'), version);
    fs.rmSync(dir, { recursive: true, force: true });
    fs.renameSync(staging, dir);
    return file;
  } finally {
    if (staging) fs.rmSync(staging, { recursive: true, force: true });
    release();
  }
}
(async () => {
  const ios = process.platform === 'darwin' && run('xcrun', ['simctl', 'help']).status === 0;
  // The SSH shell setup chose ANDROID_HOME, so later commands use the SDK accepted here.
  const sdk = process.env.ANDROID_HOME;
  const executable = (relative) => {
    try {
      const file = path.join(sdk, relative);
      fs.accessSync(file, fs.constants.X_OK);
      return fs.statSync(file).isFile();
    } catch {
      return false;
    }
  };
  const androidReason = !sdk ? 'Android SDK was not found. Install it with Android Studio or set ANDROID_HOME on the SSH host.'
    : !executable('platform-tools/adb') ? 'Android SDK Platform-Tools are missing from ' + sdk + '. Install them in Android Studio SDK Manager.'
    : !executable('emulator/emulator') ? 'Android Emulator is missing from ' + sdk + '. Install it in Android Studio SDK Manager.'
    : !executable('cmdline-tools/latest/bin/avdmanager') ? 'Android SDK Command-line Tools (latest) are missing from ' + sdk + '. Install them in Android Studio SDK Manager.'
    : run(path.join(sdk, 'platform-tools', 'adb'), ['version']).status !== 0 ? 'adb in ' + sdk + ' failed to run. Reinstall Android SDK Platform-Tools.'
    : null;
  const android = androidReason === null;
  const platforms = [
    { platform: 'ios', available: ios, ...(!ios ? { reason: 'iOS needs macOS with Xcode and working xcrun simctl.' } : {}) },
    { platform: 'android', available: android, ...(!android ? { reason: androidReason } : {}) },
  ];
  if (mode === 'probe') {
    const [nodeMajor, nodeMinor] = process.versions.node.split('.').map(Number);
    if (nodeMajor < 22 || (nodeMajor === 22 && nodeMinor < 12)) throw Error('Node 22.12 or newer is required on the device host.');
    if (run('npm', ['--version']).status !== 0) throw Error('npm is missing from the non-interactive SSH PATH.');
    console.log(JSON.stringify({ nodePath: process.execPath, platforms, tools: versions() })); return;
  }
  fs.mkdirSync(state, { recursive: true, mode: 0o700 });
  // Serialize starts and stops for this environment/host owner, including agent startup.
  const hostLock = path.join(state, 'runtime.lock');
  const releaseHost = await acquireLock(hostLock);
  try {
  const hubFile = path.join(state, 'hub.json');
  const daemonFile = path.join(state, 'daemon.json');
  const agentFile = path.join(state, 'agent.json');
  const stopAgent = () => {
    const entry = read(agentFile)?.entryPath || path.join(root, 'tools', 'agent-device@' + agentVersion, 'node_modules', 'agent-device', 'bin', 'agent-device.mjs');
    if (fs.existsSync(entry)) return run(process.execPath, [entry, 'daemon', 'stop', '--state-dir', state]).status === 0;
    // A running daemon outlives its deleted CLI, so without one only a recorded pid that is gone counts as stopped.
    const pid = read(daemonFile)?.pid;
    return Number.isSafeInteger(pid) && pid > 0 && !maintenanceAlive(pid);
  };
  if (mode === 'stop' || mode === 'stop-agent') {
    const hub = read(hubFile);
    if (mode === 'stop' && hub && hub.owner === owner) {
      stopHub(hub);
      fs.rmSync(hubFile, { force: true });
    }
    stopAgent();
    return;
  }
  // A start without agent tools means the server holds no claims, so a daemon still here is
  // orphaned. Agent access was turned off while the tunnel was down, or a server crashed.
  // Close skips the release when start returns no endpoint, so the claims must end here.
  if (mode === 'start' && read(daemonFile)) {
    if (!stopAgent()) throw Error('Could not stop the agent-device daemon in ' + state);
    fs.rmSync(daemonFile, { force: true });
  }
  if (!ios && !android) throw Error(platforms.map(p => p.reason).join(' '));
  fs.mkdirSync(state, { recursive: true, mode: 0o700 });
  const hubEntry = await install('expo-device-hub', hubVersion, 'dist/server/cli.mjs');
  // Only a Mac can list Apple simulators. Recording the filter replaces hubs started without it.
  const hubPlatform = process.platform === 'darwin' ? undefined : 'android';
  const cameraArgs = android ? ['front', 'back'].flatMap(facing => {
    const emulator = process.env.ANDROID_HOME ? path.join(process.env.ANDROID_HOME, 'emulator', 'emulator') : 'emulator';
    const help = run(emulator, ['-help-camera-' + facing], { timeout: 5000 });
    const text = (help.stdout || '') + '\n' + (help.stderr || '');
    // The hub's imagefile camera mode is not supported by every installed SDK emulator.
    return help.status === 0 && /\bemulated\b/.test(text) && !/\bimagefile\b/.test(text) ? ['-camera-' + facing, 'emulated'] : [];
  }) : [];
  const emulatorExtraArgs = [cameraArgs.join(' '), process.env.EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS].filter(Boolean).join(' ');
  let hub = read(hubFile);
  // A hub recorded without a token predates --require-token and is replaced.
  if (!hub || hub.owner !== owner || !hub.token || hub.entryPath !== hubEntry || hub.platform !== hubPlatform || hub.emulatorExtraArgs !== emulatorExtraArgs || !await healthy(hub.port, '/readyz')) {
    stopHub(hub);
    for (let attempt = 0; attempt < 5; attempt++) {
      const hubPort = await port();
      // The hub prints the session token it generates, so its log is private and read from here on.
      // It also records the token in its state folder, kept in this host's private folder.
      const logFile = path.join(state, 'hub.log');
      const log = fs.openSync(logFile, 'a', 0o600);
      fs.fchmodSync(log, 0o600);
      const logStart = fs.fstatSync(log).size;
      const announcedToken = () => /\btoken=([\w.~-]+)/.exec(fs.readFileSync(logFile, 'utf8').slice(logStart))?.[1];
      const child = spawn(process.execPath, [hubEntry, '--port', String(hubPort), '--host', '127.0.0.1', '--require-token', '--hide-sidebar', '--hide-boot-device', ...(hubPlatform ? ['--platform', hubPlatform] : [])], {
        cwd: state, detached: true, stdio: ['ignore', log, log], env: { ...process.env, EXPO_DEVICE_HUB_STATE_DIR: state, EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS: emulatorExtraArgs, FORCE_COLOR: '0', NO_COLOR: '1' },
      });
      try { await new Promise((resolve, reject) => { child.once('spawn', resolve); child.once('error', reject); }); }
      finally { fs.closeSync(log); }
      child.unref();
      hub = { owner, pid: child.pid, port: hubPort, entryPath: hubEntry, platform: hubPlatform, emulatorExtraArgs };
      write(hubFile, hub);
      const deadline = Date.now() + 30000;
      let listening = false;
      while (child.exitCode === null && child.signalCode === null) {
        if (await healthy(hub.port, '/readyz') && (hub.token = announcedToken())) { write(hubFile, hub); listening = true; break; }
        if (Date.now() > deadline) { stopHub(hub); throw Error('Device hub did not become ready. See ' + path.join(state, 'hub.log')); }
        await sleep(200);
      }
      if (listening) break;
      // Port reservation and binding happen in different processes. Retry an early exit with a fresh port.
      fs.rmSync(hubFile, { force: true });
      if (attempt === 4) throw Error('Device hub exited before becoming ready. See ' + path.join(state, 'hub.log'));
    }
  }
  let agentResult = {};
  if (mode === 'agent-start') {
  const agentEntry = await install('agent-device', agentVersion, 'bin/agent-device.mjs');
  const previousAgent = read(agentFile)?.entryPath;
  let daemon = read(daemonFile);
  if (daemon && (previousAgent !== agentEntry || !await healthy(daemon.httpPort, '/health'))) {
    const stopped = run(process.execPath, [previousAgent || agentEntry, 'daemon', 'stop', '--state-dir', state]);
    if (stopped.status !== 0) throw Error('Could not stop the previous agent-device version.');
    fs.rmSync(daemonFile, { force: true });
    daemon = null;
  }
  if (!daemon) {
    fs.rmSync(daemonFile, { force: true });
    const env = { ...process.env, AGENT_DEVICE_STATE_DIR: state, AGENT_DEVICE_DAEMON_SERVER_MODE: 'http', AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS: '0', AGENT_DEVICE_NO_UPDATE_NOTIFIER: '1' };
    delete env.AGENT_DEVICE_DAEMON_BASE_URL; delete env.AGENT_DEVICE_DAEMON_AUTH_TOKEN; delete env.AGENT_DEVICE_CONFIG;
    run(process.execPath, [agentEntry, 'devices', '--json'], { env });
    daemon = read(daemonFile);
  }
  if (!daemon || !await healthy(daemon.httpPort, '/health')) throw Error('agent-device daemon did not become ready in ' + state);
  write(agentFile, { entryPath: agentEntry });
  agentResult = { daemonPort: daemon.httpPort, token: daemon.token, entryPath: agentEntry };
  }
  const vendor = path.resolve(path.dirname(hubEntry), '../../vendor/serve-sim/dist');
  const optional = file => fs.existsSync(file) ? file : null;
  await pruneTools(path.join(root, 'tools'), [['expo-device-hub', hubVersion], ...(mode === 'agent-start' ? [['agent-device', agentVersion]] : [])], true).catch(() => {});
  console.log(JSON.stringify({ nodePath: process.execPath, platforms, tools: versions(), hubPort: hub.port, hubToken: hub.token, ...agentResult,
    helpers: { serveSimAxSettings: optional(path.join(vendor, 'simax/serve-sim-ax-settings')), serveSimCli: optional(path.join(vendor, 'serve-sim.js')) } }));
  } finally { releaseHost(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
"##;

/// The `mode` of `remoteDeviceScript`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDeviceScriptMode {
    Probe,
    Start,
    AgentStart,
    StopAgent,
    Stop,
}

impl RemoteDeviceScriptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Start => "start",
            Self::AgentStart => "agent-start",
            Self::StopAgent => "stop-agent",
            Self::Stop => "stop",
        }
    }
}

/// `JSON.stringify` of a string.
fn json_string(value: &str) -> String {
    serde_json::Value::from(value).to_string()
}

/// Runs on the host and returns host-local paths.
pub fn remote_device_script(owner: &str, mode: RemoteDeviceScriptMode) -> String {
    format!(
        "\nconst owner = {};\nconst mode = {};\nconst hubVersion = {};\nconst agentVersion = {};\n{DEVICE_TOOL_MAINTENANCE_SCRIPT}{REMOTE_DEVICE_SCRIPT_BODY}",
        json_string(owner),
        json_string(mode.as_str()),
        json_string(DEVICE_HUB_VERSION),
        json_string(AGENT_DEVICE_VERSION),
    )
}

/// The TypeScript cases drive `/bin/sh` and Node, and return early on Windows.
#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};

    fn node() -> PathBuf {
        let output = Command::new("node")
            .args(["-p", "process.execPath"])
            .output()
            .unwrap();
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
    }

    fn executable(file: &Path, body: &str) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn complete_sdk(sdk: &Path, adb: &str) {
        executable(&sdk.join("platform-tools/adb"), adb);
        executable(&sdk.join("emulator/emulator"), "exit 0");
        executable(&sdk.join("cmdline-tools/latest/bin/avdmanager"), "exit 0");
    }

    fn run_script(script: &str, env: &[(&str, &str)]) -> Output {
        let mut child = Command::new(node())
            .env_clear()
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Runs the probe through the SSH shell setup, then `after` in that same shell.
    fn probe_android(
        setup: impl Fn(&Path) -> Vec<(&'static str, PathBuf)>,
        after: &str,
    ) -> (Value, String) {
        let home = tempfile::tempdir().unwrap();
        let env = setup(home.path());
        executable(&home.path().join("bin/npm"), "echo 10.0.0");
        let probe = home.path().join("probe.cjs");
        fs::write(
            &probe,
            remote_device_script("fixture", RemoteDeviceScriptMode::Probe),
        )
        .unwrap();
        let output = Command::new("/bin/sh")
            .args([
                "-c",
                &format!("{REMOTE_DEVICE_ENVIRONMENT}\n\"$NODE\" \"$PROBE\" && {after}"),
            ])
            .env_clear()
            .env("HOME", home.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", home.path().join("bin").display()),
            )
            .env("NODE", node())
            .env("PROBE", &probe)
            .envs(env)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        let stdout = text(&output.stdout);
        let (inventory, rest) = stdout
            .trim()
            .split_once('\n')
            .unwrap_or((stdout.trim(), ""));
        let inventory: Value = serde_json::from_str(inventory).unwrap();
        let android = inventory["platforms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["platform"] == "android")
            .unwrap()
            .clone();
        (android, rest.to_string())
    }

    #[test]
    fn does_not_offer_android_when_adb_cannot_run() {
        let (android, _) = probe_android(
            |home| {
                complete_sdk(&home.join("sdk"), "exit 1");
                vec![("ANDROID_HOME", home.join("sdk"))]
            },
            "true",
        );
        assert_eq!(android["available"], false);
        assert!(android["reason"].is_string());
    }

    #[test]
    fn does_not_offer_android_when_sdk_tools_are_directories() {
        let (android, _) = probe_android(
            |home| {
                let sdk = home.join("sdk");
                executable(&sdk.join("platform-tools/adb"), "echo Android Debug Bridge");
                fs::create_dir_all(sdk.join("emulator/emulator")).unwrap();
                fs::create_dir_all(sdk.join("cmdline-tools/latest/bin/avdmanager")).unwrap();
                vec![("ANDROID_HOME", sdk)]
            },
            "true",
        );
        assert_eq!(android["available"], false);
        assert!(
            android["reason"]
                .as_str()
                .unwrap()
                .contains("Android Emulator")
        );
    }

    #[test]
    fn uses_the_accepted_sdk_for_later_commands() {
        let sdk = std::cell::RefCell::new(PathBuf::new());
        let (android, after) = probe_android(
            |home| {
                // Incomplete default locations must not shadow the configured SDK.
                fs::create_dir_all(home.join("Library/Android/sdk")).unwrap();
                fs::create_dir_all(home.join("Android/Sdk")).unwrap();
                *sdk.borrow_mut() = home.join("custom-sdk");
                complete_sdk(&sdk.borrow(), "echo Android Debug Bridge");
                vec![("ANDROID_SDK_ROOT", sdk.borrow().clone())]
            },
            "command -v emulator",
        );
        assert_eq!(android, json!({ "platform": "android", "available": true }));
        assert_eq!(PathBuf::from(after), sdk.borrow().join("emulator/emulator"));
    }

    #[test]
    fn finds_android_studio_java() {
        let home = tempfile::tempdir().unwrap();
        executable(
            &home.path().join(".local/opt/android-studio/jbr/bin/java"),
            "echo test-java",
        );
        let output = Command::new("/bin/sh")
            .args(["-c", &format!("{REMOTE_DEVICE_ENVIRONMENT}\njava")])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", "/nonexistent")
            .env("JAVA_HOME", "")
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout).trim(), "test-java");
    }

    #[test]
    fn preserves_shell_metacharacters_and_newlines() {
        let value = "quotes ' \" ; $(echo expanded) $HOME\nnext line";
        let output = Command::new("sh")
            .args(["-c", &format!("printf %s {}", quote_remote_arg(value))])
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout), value);
    }

    #[test]
    fn rejects_a_node_release_below_the_engine_floor() {
        let node_dir = node().parent().unwrap().to_path_buf();
        let tmp = std::env::temp_dir();
        let script = format!(
            "Object.defineProperty(process.versions, \"node\", {{ value: \"22.11.0\" }});\n{}",
            remote_device_script("owner", RemoteDeviceScriptMode::Probe)
        );
        let probe = run_script(
            &script,
            &[
                ("HOME", tmp.to_str().unwrap()),
                ("PATH", node_dir.to_str().unwrap()),
            ],
        );
        assert!(!probe.status.success());
        assert!(text(&probe.stderr).contains("Node 22.12 or newer"));
    }

    fn start(home: &Path) -> Output {
        run_script(
            &remote_device_script("owner", RemoteDeviceScriptMode::Start),
            &[
                ("HOME", home.to_str().unwrap()),
                ("PATH", home.join("bin").to_str().unwrap()),
            ],
        )
    }

    #[test]
    fn stops_a_daemon_left_for_its_owner() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let state = home.join(".t3/device/hosts/owner");
        let daemon_file = state.join("daemon.json");
        let calls = home.join("calls");
        let fail_marker = home.join("fail-stop");
        let entry = home.join("agent-device.mjs");
        fs::create_dir(home.join("bin")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::write(
            &entry,
            format!(
                "import * as fs from \"node:fs\";\nfs.appendFileSync({}, process.argv.slice(2).join(\" \") + \"\\n\");\nif (fs.existsSync({})) process.exitCode = 1;",
                json!(calls),
                json!(fail_marker)
            ),
        )
        .unwrap();
        fs::write(
            state.join("agent.json"),
            json!({ "entryPath": entry }).to_string(),
        )
        .unwrap();
        fs::write(
            &daemon_file,
            json!({ "httpPort": 1, "token": "claims" }).to_string(),
        )
        .unwrap();
        // An empty PATH leaves no platforms, so the script ends right after the daemon check.
        fs::write(&fail_marker, "").unwrap();
        assert!(text(&start(home).stderr).contains("Could not stop the agent-device daemon"));
        assert!(fs::read_to_string(&daemon_file).unwrap().contains("claims"));
        fs::remove_file(&fail_marker).unwrap();
        assert!(text(&start(home).stderr).contains("Android SDK was not found"));
        assert!(!daemon_file.exists());
        let line = format!("daemon stop --state-dir {}\n", state.display());
        assert_eq!(fs::read_to_string(&calls).unwrap(), line.repeat(2));
    }

    #[test]
    fn keeps_a_daemon_record_its_missing_cli_cannot_stop() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let state = home.join(".t3/device/hosts/owner");
        let daemon_file = state.join("daemon.json");
        fs::create_dir(home.join("bin")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::write(
            state.join("agent.json"),
            json!({ "entryPath": home.join("missing/agent-device.mjs") }).to_string(),
        )
        .unwrap();
        let start_with = |pid: u32| {
            fs::write(
                &daemon_file,
                json!({ "pid": pid, "httpPort": 1, "token": "claims" }).to_string(),
            )
            .unwrap();
            start(home)
        };
        // This test process stands in for a daemon that is still running.
        let running = start_with(std::process::id());
        assert!(text(&running.stderr).contains("Could not stop the agent-device daemon"));
        assert!(fs::read_to_string(&daemon_file).unwrap().contains("claims"));
        let mut exited = Command::new(node()).args(["-e", ""]).spawn().unwrap();
        exited.wait().unwrap();
        let stopped = start_with(exited.id());
        assert!(text(&stopped.stderr).contains("Android SDK was not found"));
        assert!(!daemon_file.exists());
    }

    /// Stops the hub the test started, also when an assertion fails.
    struct StopHub(PathBuf);

    impl StopHub {
        fn run(&self, mode: RemoteDeviceScriptMode) -> Output {
            let home = &self.0;
            run_script(
                &remote_device_script("owner", mode),
                &[
                    ("HOME", home.to_str().unwrap()),
                    (
                        "PATH",
                        &format!("{}:/usr/bin:/bin", home.join("bin").display()),
                    ),
                    ("ANDROID_HOME", home.join("sdk").to_str().unwrap()),
                ],
            )
        }
    }

    impl Drop for StopHub {
        fn drop(&mut self) {
            self.run(RemoteDeviceScriptMode::Stop);
        }
    }

    #[test]
    fn starts_the_hub_requiring_a_session_token() {
        let home = tempfile::tempdir().unwrap();
        let hub = StopHub(home.path().to_path_buf());
        let home = home.path();
        let state = home.join(".t3/device/hosts/owner");
        let install = home
            .join(".t3/device/tools")
            .join(format!("expo-device-hub@{DEVICE_HUB_VERSION}"));
        let entry = install.join("node_modules/expo-device-hub/dist/server/cli.mjs");
        complete_sdk(&home.join("sdk"), "echo Android Debug Bridge");
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        fs::write(install.join(".install-complete"), DEVICE_HUB_VERSION).unwrap();
        // Stands in for the hub: it serves /readyz and prints its startup link.
        fs::write(
            &entry,
            r#"import * as http from "node:http";
const args = process.argv.slice(2);
const token = args.includes("--require-token") ? "printed-token" : undefined;
http.createServer((_request, response) => response.end("ok")).listen(Number(args[args.indexOf("--port") + 1]), "127.0.0.1", () => {
  console.log("  Local:   http://localhost/" + (token ? "?token=" + token : ""));
  console.log("state-dir=" + process.env.EXPO_DEVICE_HUB_STATE_DIR);
});"#,
        )
        .unwrap();
        let started = hub.run(RemoteDeviceScriptMode::Start);
        assert_eq!(text(&started.stderr), "");
        let result: Value = serde_json::from_slice(&started.stdout).unwrap();
        assert_eq!(result["hubToken"], "printed-token");
        let record: Value =
            serde_json::from_str(&fs::read_to_string(state.join("hub.json")).unwrap()).unwrap();
        assert_eq!(record["token"], "printed-token");
        let log = state.join("hub.log");
        assert_eq!(fs::metadata(&log).unwrap().permissions().mode() & 0o077, 0);
        assert!(
            fs::read_to_string(&log)
                .unwrap()
                .contains(&format!("state-dir={}\n", state.display()))
        );
    }
}
