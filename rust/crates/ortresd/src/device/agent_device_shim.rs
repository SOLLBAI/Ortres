#![allow(dead_code)]

//! Port of `apps/server/src/device/AgentDeviceShim.ts` (317 lines).
//!
//! Declarations: `SHIM_DIR`, `TARGETS_DIR`, `STALE_RUNTIME`, `quoteShell`,
//! `VALUE_FLAGS`, `launcherSource`, `writeLauncher`, `ensureAgentDeviceShim`,
//! `bindAgentDeviceLauncher`, `pruneAgentDeviceLaunchers`,
//! `AgentDeviceCloseOutcome`, `agentDeviceCloseOutcome`. Depends on the
//! `HostProcess` (#1944) and `nodeRuntime` (#2279) ports; `resolveNodeExecutable`
//! is injected. The launcher template is carried verbatim.

use std::collections::HashSet;
use std::path::PathBuf;

/// `SHIM_DIR`.
pub const SHIM_DIR: &str = "device/bin";
/// `TARGETS_DIR`.
pub const TARGETS_DIR: &str = "device/targets";
/// `STALE_RUNTIME`.
pub const STALE_RUNTIME: &str = "This agent-device command is out of date because Ortres moved or updated its runtime. Call device_open again for a fresh one.";

pub fn quote_shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// agent-device 0.21.41's flags that take a value, so the launcher can find the command past them.
pub const VALUE_FLAGS: [&str; 141] = [
    "--activity",
    "--all",
    "--android-device-allowlist",
    "--app",
    "--appium-version",
    "--artifact",
    "--artifacts-dir",
    "--aws-app-arn",
    "--aws-device-arn",
    "--aws-interaction-mode",
    "--aws-project-arn",
    "--aws-region",
    "-b",
    "--baseline",
    "--bearer-token",
    "--bundle-url",
    "--button",
    "--config",
    "--count",
    "--crop-on",
    "--custom-network",
    "-d",
    "--daemon-auth-token",
    "--daemon-base-url",
    "--daemon-server-mode",
    "--daemon-transport",
    "--delay-ms",
    "--depth",
    "--device",
    "--device-baseline",
    "--device-mode",
    "--device-orientation",
    "--dsym",
    "--duration-ms",
    "-e",
    "--env",
    "--fps",
    "--from",
    "--geo-location",
    "--github-actions-artifact",
    "--header",
    "--hold-ms",
    "--host",
    "--image-tag",
    "--in-app",
    "--include",
    "--interval-ms",
    "--ios-simulator-device-set",
    "--ios-xctest-derived-data-path",
    "--ios-xctest-env-dir",
    "--ios-xctestrun-file",
    "--jitter-px",
    "--keyframes",
    "--kind",
    "--language",
    "--launch-args",
    "--launch-console",
    "--launch-url",
    "--lease-backend",
    "--lease-id",
    "--level",
    "--listen-host",
    "--locale",
    "--max-passes",
    "--max-steps",
    "--metro-host",
    "--metro-kind",
    "--metro-port",
    "--network-profile",
    "--on-error",
    "--os",
    "--os-version",
    "--out",
    "--pattern",
    "--pause-ms",
    "--pick",
    "--pixel-density",
    "--pixels",
    "--plan-digest",
    "--platform",
    "--pointer-count",
    "--port",
    "--probe-timeout-ms",
    "--project-root",
    "--provider",
    "--provider-app",
    "--provider-appium-version",
    "--provider-build",
    "--provider-custom-network",
    "--provider-device-orientation",
    "--provider-device-type",
    "--provider-geo-location",
    "--provider-language",
    "--provider-locale",
    "--provider-network-hosts",
    "--provider-network-profile",
    "--provider-os-version",
    "--provider-project",
    "--provider-session",
    "--provider-session-name",
    "--provider-timezone",
    "--proxy-base-url",
    "--public-base-url",
    "--public-origin",
    "--quality",
    "--record-as",
    "--remote-config",
    "--reporter",
    "--report-junit",
    "--retention-ms",
    "--retries",
    "--run-id",
    "--runtime-file",
    "-s",
    "--scale",
    "--scope",
    "--search-path",
    "--serial",
    "--session",
    "--session-isolation",
    "--session-lock",
    "--settle-quiet",
    "--shard-all",
    "--shard-split",
    "--startup-timeout-ms",
    "--state-dir",
    "--status-host",
    "--steps",
    "--steps-file",
    "--surface",
    "--system",
    "--target",
    "--target-app",
    "--template",
    "--tenant",
    "--threshold",
    "--timeout",
    "--timezone",
    "--udid",
    "--until",
    "--wait",
];

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn json_string_array(values: &[&str]) -> String {
    let items: Vec<serde_json::Value> = values
        .iter()
        .map(|value| serde_json::Value::String((*value).to_string()))
        .collect();
    serde_json::to_string(&items).unwrap_or_default()
}

/// `launcherSource` (lines 164–230): the generated launcher script, verbatim.
pub fn launcher_source(node: &str, entry_path: &str, bound_args: &[&str]) -> String {
    format!(
        r#"import {{ spawn }} from "node:child_process";
import {{ existsSync, readFileSync }} from "node:fs";
import {{ connect }} from "node:net";
const entry = {entry};
const bound = {bound};
const refused = new Map([["cdp", ["--platform", "--udid", "--config", "--session"]], ["connection", ["--platform", "--udid"]]]);
const managed = ["connect", "disconnect", "auth", "daemon"];
const args = process.argv.slice(2);
const end = args.indexOf("--");
const options = end < 0 ? args : args.slice(0, end);
const valued = new Set({valued});
let name = "";
for (let index = 0; index < args.length; index++) {{
  const arg = args[index];
  if (arg === "--") {{ name = args[index + 1] ?? ""; break; }}
  if (!arg.startsWith("-")) {{ name = arg; break; }}
  if (!arg.includes("=") && valued.has(arg)) index++;
}}
const informational = args.length === 0 || ["help", "--help", "-h", "--version", "version"].includes(args[0]) || options.includes("--help") || options.includes("-h");
if (!informational && managed.includes(name)) {{
  console.error("Ortres manages this command's connection to the device, so `" + name + "` is not available through it.");
  process.exit(1);
}}
if (!informational && name === "device") {{
  console.error("`device status` reads this machine's device claims, not those on the device's host, so it is not available through this command. Quote the DEVICE_IN_USE error instead.");
  process.exit(1);
}}
const skip = refused.get(name) ?? [];
if (!informational) for (let index = 0; index + 1 < bound.length; index += 2) if (!skip.includes(bound[index]) && !options.some(arg => arg === bound[index] || arg.startsWith(bound[index] + "="))) options.push(bound[index], bound[index + 1]);
const command = end < 0 ? options : [...options, ...args.slice(end)];
const hasValue = flag => {{ const index = options.indexOf(flag); return options.some(arg => arg.startsWith(flag + "=") && arg.length > flag.length + 1) || (index >= 0 && !!options[index + 1] && !options[index + 1].startsWith("--")); }};
if (!informational && !skip.includes("--session") && !(hasValue("--config") && hasValue("--session"))) {{
  console.error("Call device_open first and run the agent-device command it returns.");
  process.exit(1);
}}
if (!existsSync(entry)) {{
  console.error({stale});
  process.exit(1);
}}
const valueOf = flag => {{ const inline = options.find(arg => arg.startsWith(flag + "=")); if (inline) return inline.slice(flag.length + 1); const index = options.indexOf(flag); return index >= 0 ? options[index + 1] : undefined; }};
const endpoint = () => {{ try {{ const url = new URL(valueOf("--daemon-base-url") ?? JSON.parse(readFileSync(valueOf("--config"), "utf8")).daemonBaseUrl); return ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname) && url.port ? url : undefined; }} catch {{ return undefined; }} }};
const local = informational || refused.has(name) ? undefined : endpoint();
if (local) {{
  const failure = await new Promise(resolve => {{
    const socket = connect({{ host: local.hostname.replace(/^\[|\]$/g, ""), port: Number(local.port) }});
    socket.setTimeout(3000, () => {{ socket.destroy(); resolve("ETIMEDOUT"); }});
    socket.once("connect", () => {{ socket.destroy(); resolve(undefined); }});
    socket.once("error", error => resolve(error.code ?? "ERROR"));
  }});
  if (failure === "EPERM" || failure === "EACCES") {{
    console.error("This shell cannot reach Ortres's device connection at " + local.host + " (connect " + failure + "): a network sandbox is blocking localhost. Run this command again with network access, outside the sandbox.");
    process.exit(1);
  }}
  if (failure) {{
    console.error("Ortres's device connection at " + local.host + " is not reachable from this shell (connect " + failure + "). Call device_open again to reconnect; if that succeeds and this repeats, this shell runs in a network sandbox, so run the command with network access, outside the sandbox.");
    process.exit(1);
  }}
}}
const env = {{ ...process.env, ELECTRON_RUN_AS_NODE: "1" }};
delete env.AGENT_DEVICE_DAEMON_BASE_URL;
delete env.AGENT_DEVICE_DAEMON_AUTH_TOKEN;
delete env.AGENT_DEVICE_CONFIG;
const child = spawn({node}, [entry, ...command], {{ stdio: "inherit", env }});
child.on("error", error => {{ console.error(error.message); process.exitCode = 1; }});
child.on("exit", code => {{ process.exitCode = code ?? 1; }});
"#,
        entry = json_string(entry_path),
        bound = json_string_array(bound_args),
        valued = json_string_array(&VALUE_FLAGS),
        stale = json_string(STALE_RUNTIME),
        node = json_string(node),
    )
}

/// Writes a launcher into `dir` and returns the executable agents run.
pub fn write_launcher(
    dir: &str,
    entry_path: &str,
    bound_args: &[&str],
    platform: &str,
    node: &str,
) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let dir_path = PathBuf::from(dir);
    let launcher_path = dir_path
        .join("agent-device-launcher.mjs")
        .to_string_lossy()
        .into_owned();
    std::fs::write(
        &launcher_path,
        launcher_source(node, entry_path, bound_args),
    )
    .map_err(|error| error.to_string())?;
    if platform == "win32" {
        let script = format!(
            "@echo off\r\nsetlocal EnableExtensions DisableDelayedExpansion\r\nif not exist \"{node}\" (echo {STALE_RUNTIME} 1>&2 & exit /b 1)\r\nset \"ELECTRON_RUN_AS_NODE=1\"\r\n\"{node}\" \"{launcher_path}\" %*\r\n"
        );
        let script_path = dir_path
            .join("agent-device.cmd")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&script_path, script).map_err(|error| error.to_string())?;
        return Ok(script_path);
    }
    let script_path = dir_path.join("agent-device").to_string_lossy().into_owned();
    let script = format!(
        "#!/bin/sh\n[ -x {} ] || {{ echo {} >&2; exit 1; }}\nexport ELECTRON_RUN_AS_NODE=1\nexec {} {} \"$@\"\n",
        quote_shell(node),
        quote_shell(STALE_RUNTIME),
        quote_shell(node),
        quote_shell(&launcher_path),
    );
    std::fs::write(&script_path, script).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
    }
    Ok(script_path)
}

/// The unbound launcher: every call needs the device's target flags.
pub fn ensure_agent_device_shim(
    entry_path: &str,
    state_dir: &str,
    platform: &str,
    node: &str,
) -> Result<String, String> {
    let shim_dir = PathBuf::from(state_dir)
        .join(SHIM_DIR)
        .to_string_lossy()
        .into_owned();
    write_launcher(&shim_dir, entry_path, &[], platform, node)?;
    Ok(shim_dir)
}

/**
 * A launcher for one agent-device session with its target flags built in, so
 * agents pass none, and a shell that does not word-split a variable cannot mangle them.
 */
pub fn bind_agent_device_launcher(
    entry_path: &str,
    state_dir: &str,
    session: &str,
    target_args: &[&str],
    platform: &str,
    node: &str,
) -> Result<String, String> {
    let dir = PathBuf::from(state_dir)
        .join(TARGETS_DIR)
        .join(session)
        .to_string_lossy()
        .into_owned();
    write_launcher(&dir, entry_path, target_args, platform, node)
}

/// Removes the bound launchers of agent-device sessions not in `live`.
pub fn prune_agent_device_launchers(state_dir: &str, live: &HashSet<String>) {
    let dir = PathBuf::from(state_dir).join(TARGETS_DIR);
    let sessions: Vec<String> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    for session in sessions.iter().filter(|session| !live.contains(*session)) {
        let _ = std::fs::remove_dir_all(dir.join(session));
    }
}

/// `AgentDeviceCloseOutcome`.
pub type AgentDeviceCloseOutcome = &'static str;

/// What a launcher's `close` did; only a failure or timeout can leave the device claimed.
pub fn agent_device_close_outcome(
    code: Option<i64>,
    stderr: &str,
    timed_out: bool,
) -> AgentDeviceCloseOutcome {
    if timed_out {
        "timed-out"
    } else if code == Some(0) {
        "closed"
    } else if stderr.contains("SESSION_NOT_FOUND") {
        "no-session"
    } else {
        "failed"
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS branches (no TS test exists): shell quoting, launcher source, shim writes, close outcomes
    #[test]
    fn shell_quoting_escapes_single_quotes() {
        assert_eq!(quote_shell("plain"), "'plain'");
        assert_eq!(quote_shell("a'b"), "'a'\"'\"'b'");
        assert_eq!(quote_shell(""), "''");
        assert_eq!(SHIM_DIR, "device/bin");
        assert_eq!(TARGETS_DIR, "device/targets");
        assert_eq!(
            STALE_RUNTIME,
            "This agent-device command is out of date because Ortres moved or updated its runtime. Call device_open again for a fresh one."
        );
    }

    #[test]
    fn launcher_source_embeds_entry_bound_and_stale_runtime() {
        let source = launcher_source("/opt/node", "/entry.mjs", &["--udid", "booted"]);
        assert!(
            source.contains(r#"const entry = "/entry.mjs";"#),
            "{source}"
        );
        assert!(
            source.contains(r#"const bound = ["--udid","booted"];"#),
            "{source}"
        );
        assert!(source.contains(r#"const refused = new Map([["cdp""#));
        assert!(source.contains(r#"const managed = ["connect", "disconnect", "auth", "daemon"];"#));
        assert!(source.contains(r#"--daemon-base-url"#));
        assert!(
            source.contains("Call device_open first and run the agent-device command it returns.")
        );
        assert!(source.contains("Ortres manages this command's connection to the device"));
        assert!(source.contains("DEVICE_IN_USE"));
        assert!(source.contains("network sandbox is blocking localhost"));
        assert!(source.contains(
            r#"const child = spawn("/opt/node", [entry, ...command], { stdio: "inherit", env });"#
        ));
        assert!(source.contains("\"--activity\""));
        assert!(source.contains("\"--wait\""));
        assert!(!source.contains("{entry}"));
        assert!(!source.contains("{node}"));
    }

    #[test]
    fn write_launcher_unix_and_windows_shapes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dir = directory.path().join("bin");
        let script = write_launcher(
            &dir.to_string_lossy(),
            "/entry.mjs",
            &["--udid", "booted"],
            "linux",
            "/opt/node",
        )
        .expect("write");
        assert!(script.ends_with("agent-device"), "{script}");
        let body = std::fs::read_to_string(&script).expect("read");
        assert!(body.starts_with("#!/bin/sh\n"), "{body}");
        assert!(body.contains("export ELECTRON_RUN_AS_NODE=1"), "{body}");
        assert!(body.contains("exec '/opt/node'"), "{body}");
        let launcher =
            std::fs::read_to_string(dir.join("agent-device-launcher.mjs")).expect("launcher");
        assert!(launcher.contains(r#"const bound = ["--udid","booted"];"#));

        let windows_dir = directory.path().join("win");
        let cmd = write_launcher(
            &windows_dir.to_string_lossy(),
            "/entry.mjs",
            &[],
            "win32",
            r"C:\node.exe",
        )
        .expect("write cmd");
        assert!(cmd.ends_with("agent-device.cmd"), "{cmd}");
        let batch = std::fs::read_to_string(&cmd).expect("read cmd");
        assert!(batch.starts_with("@echo off\r\n"), "{batch:?}");
        assert!(batch.contains("ELECTRON_RUN_AS_NODE=1"), "{batch}");
        assert!(batch.contains(r#""C:\node.exe""#), "{batch}");
    }

    #[test]
    fn ensure_bind_and_prune_launchers() {
        let directory = tempfile::tempdir().expect("tempdir");
        let state_dir = directory.path().to_string_lossy().into_owned();
        let shim_dir = ensure_agent_device_shim("/entry.mjs", &state_dir, "linux", "/opt/node")
            .expect("ensure");
        assert!(shim_dir.ends_with("device/bin"), "{shim_dir}");
        assert!(
            std::path::Path::new(&shim_dir)
                .join("agent-device")
                .exists()
        );

        let bound = bind_agent_device_launcher(
            "/entry.mjs",
            &state_dir,
            "sess-1",
            &["--udid", "booted"],
            "linux",
            "/opt/node",
        )
        .expect("bind");
        assert!(bound.ends_with("agent-device"), "{bound}");
        let dead = directory.path().join("device/targets/sess-dead");
        std::fs::create_dir_all(&dead).expect("mkdir");
        std::fs::write(dead.join("agent-device"), "stale").expect("write");

        let live: HashSet<String> = ["sess-1".to_string()].into_iter().collect();
        prune_agent_device_launchers(&state_dir, &live);
        assert!(std::path::Path::new(&bound).exists());
        assert!(!dead.exists());
        // The unbound shim survives pruning.
        assert!(
            std::path::Path::new(&shim_dir)
                .join("agent-device")
                .exists()
        );
    }

    #[test]
    fn close_outcomes_follow_the_ts_rules() {
        assert_eq!(agent_device_close_outcome(Some(3), "", true), "timed-out");
        assert_eq!(agent_device_close_outcome(Some(0), "", false), "closed");
        assert_eq!(
            agent_device_close_outcome(Some(1), "SESSION_NOT_FOUND: nope", false),
            "no-session"
        );
        assert_eq!(agent_device_close_outcome(Some(1), "boom", false), "failed");
        assert_eq!(agent_device_close_outcome(None, "boom", false), "failed");
        assert_eq!(VALUE_FLAGS.len(), 141);
        assert!(VALUE_FLAGS.contains(&"--daemon-base-url"));
        assert!(VALUE_FLAGS.contains(&"-b"));
        assert!(!VALUE_FLAGS.contains(&"--help"));
    }
}
