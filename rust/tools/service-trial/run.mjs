/**
 * Proves `trial.rs` with real `ortresd` processes: one build copied under made-up version folders in
 * a temporary home. The launcher is a child of this script and no service manager is used, except
 * for the systemd case when a user manager is available.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

const ROOT = NodePath.resolve(import.meta.dirname, "../../..");
const APP_VERSION = JSON.parse(
  NodeFS.readFileSync(NodePath.join(ROOT, "apps/server/package.json"), "utf8"),
).version;
const [APP_MAJOR, APP_MINOR, APP_PATCH] = APP_VERSION.split(".").map(Number);
const OLD_VERSION = APP_VERSION === "1.0.0" ? "0.9.0" : "1.0.0";
const BAD_VERSION = `${APP_MAJOR}.${APP_MINOR + 1}.${APP_PATCH}`;
// oxlint-disable-next-line t3code/no-global-process-runtime -- This standalone script has no Effect runtime.
const PLATFORM = NodeOS.platform();
const ENTRY = PLATFORM === "win32" ? "t3.exe" : "t3";
const INSTALL_SENTINEL = ".install-complete";

const USAGE = `Usage: node rust/tools/service-trial/run.mjs --ortresd <path> --target <folder>

  --ortresd <path>   A build of ortresd to copy into made-up version folders
  --target <folder>  A new or empty folder for the temporary homes, logs and report
  --keep             Keep the temporary homes after the run`;

const sleep = (milliseconds) => new Promise((resolve) => setTimeout(resolve, milliseconds));

function text(path) {
  try {
    return NodeFS.readFileSync(path, "utf8");
  } catch {
    return "";
  }
}

async function waitFor(check, label, timeoutMs = 60_000, describe = () => "") {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const value = await check();
    if (value) return value;
    if (Date.now() > deadline) {
      throw new Error(`Timed out waiting for ${label}. ${describe()}`);
    }
    await sleep(50);
  }
}

async function freePort() {
  const server = NodeNet.createServer();
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const { port } = server.address();
  await new Promise((resolve) => server.close(resolve));
  return port;
}

function baseEnvironment(base, home, port) {
  const environment = { ...process.env };
  for (const name of Object.keys(environment)) {
    if (/^(ORTRES_|T3_|CODEX_|CLAUDE_|OPENAI_|ANTHROPIC_|GITHUB_TOKEN|GH_TOKEN)/i.test(name)) {
      delete environment[name];
    }
  }
  const userHome = NodePath.join(home, "home");
  const xdg = NodePath.join(home, "xdg");
  for (const folder of [
    userHome,
    xdg,
    NodePath.join(userHome, ".codex"),
    NodePath.join(userHome, ".claude"),
    NodePath.join(home, "run"),
  ]) {
    NodeFS.mkdirSync(folder, { recursive: true, mode: 0o700 });
  }
  if (PLATFORM !== "win32") {
    NodeFS.chmodSync(NodePath.join(home, "run"), 0o700);
  }
  return {
    ...environment,
    HOME: userHome,
    USERPROFILE: userHome,
    CODEX_HOME: NodePath.join(userHome, ".codex"),
    CLAUDE_CONFIG_DIR: NodePath.join(userHome, ".claude"),
    XDG_CONFIG_HOME: NodePath.join(xdg, "config"),
    XDG_DATA_HOME: NodePath.join(xdg, "data"),
    XDG_CACHE_HOME: NodePath.join(xdg, "cache"),
    XDG_RUNTIME_DIR: NodePath.join(home, "run"),
    ORTRES_HOME: base,
    ORTRES_HOST: "127.0.0.1",
    ORTRES_LAN: "false",
    ORTRES_PORT: String(port),
    HTTP_PROXY: "http://127.0.0.1:9",
    HTTPS_PROXY: "http://127.0.0.1:9",
    ALL_PROXY: "http://127.0.0.1:9",
    NO_PROXY: "127.0.0.1,localhost",
  };
}

function writeVersions(base, program, versions) {
  for (const version of versions) {
    const folder = NodePath.join(base, "runtime", "versions", version);
    NodeFS.mkdirSync(folder, { recursive: true });
    const entry = NodePath.join(folder, ENTRY);
    NodeFS.copyFileSync(program, entry);
    if (PLATFORM !== "win32") NodeFS.chmodSync(entry, 0o755);
    NodeFS.writeFileSync(NodePath.join(folder, INSTALL_SENTINEL), `${version}\n`);
  }
}

function versionEntry(base, version) {
  return NodePath.join(base, "runtime", "versions", version, ENTRY);
}

function databasePath(base) {
  return NodePath.join(base, "userdata", "statev2.sqlite");
}

function statePath(base) {
  return NodePath.join(base, "runtime", "service-state.json");
}

function readState(base) {
  try {
    return JSON.parse(NodeFS.readFileSync(statePath(base), "utf8"));
  } catch {
    return undefined;
  }
}

function writeState(base, state) {
  NodeFS.mkdirSync(NodePath.dirname(statePath(base)), { recursive: true });
  NodeFS.writeFileSync(statePath(base), `${JSON.stringify(state, null, 2)}\n`);
}

function pendingState(updateId, base, fromVersion, targetVersion) {
  return {
    protocol: 4,
    activeVersion: fromVersion,
    update: {
      id: updateId,
      fromVersion,
      targetVersion,
      dbPath: databasePath(base),
      status: "pending",
    },
  };
}

function backupDir(base, updateId) {
  return NodePath.join(base, "runtime", "db-backup", updateId);
}

function preparedPath(base) {
  return NodePath.join(base, "runtime", ".service-update-prepared");
}

function snapshotDatabase(base) {
  const database = databasePath(base);
  const files = {};
  for (const suffix of ["", "-wal", "-shm"]) {
    const path = database + suffix;
    if (NodeFS.existsSync(path)) files[suffix || "main"] = NodeFS.readFileSync(path);
  }
  return files;
}

function databaseDifferences(before, after) {
  const differences = [];
  for (const key of new Set([...Object.keys(before), ...Object.keys(after)])) {
    const left = before[key];
    const right = after[key];
    if (left === undefined || right === undefined) {
      differences.push(`${key}: ${left === undefined ? "missing before" : "missing after"}`);
    } else if (!left.equals(right)) {
      differences.push(`${key}: ${left.length} -> ${right.length} bytes`);
    }
  }
  return differences;
}

function startChild(program, args, options) {
  const child = NodeChildProcess.spawn(program, args, {
    ...options,
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
  });
  let output = "";
  let spawnError;
  child.on("error", (error) => {
    spawnError = error;
    output += `${error?.stack ?? error}\n`;
  });
  child.stdout?.on("data", (chunk) => {
    output += chunk.toString();
  });
  child.stderr?.on("data", (chunk) => {
    output += chunk.toString();
  });
  child.output = () => output;
  child.spawnError = () => spawnError;
  return child;
}

async function stopChild(child, timeoutMs = 10_000) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  try {
    child.kill("SIGKILL");
  } catch {}
  await Promise.race([new Promise((resolve) => child.once("exit", resolve)), sleep(timeoutMs)]);
}

function hardKill(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return;
  try {
    process.kill(pid, "SIGKILL");
  } catch {}
  if (PLATFORM === "win32") {
    NodeChildProcess.spawnSync("taskkill", ["/PID", String(pid), "/T", "/F"], { stdio: "ignore" });
  }
}

function startedPids(...logs) {
  const pids = [];
  for (const log of logs) {
    for (const match of text(log).matchAll(/Started t3@[^\s]+ \(pid (\d+)\)/g)) {
      pids.push(Number(match[1]));
    }
  }
  return pids;
}

async function cleanupCase(children, ...logs) {
  for (const child of children) await stopChild(child);
  for (const pid of startedPids(...logs)) hardKill(pid);
  await sleep(300);
}

async function initializeHome(base, home, program) {
  writeVersions(base, program, [OLD_VERSION, APP_VERSION, BAD_VERSION]);
  const port = await freePort();
  const environment = baseEnvironment(base, home, port);
  const entry = versionEntry(base, OLD_VERSION);
  const child = startChild(
    entry,
    [
      "--without-node",
      "--base-dir",
      base,
      "--auto-bootstrap-project-from-cwd=false",
      "--no-browser=true",
    ],
    { cwd: home, env: environment },
  );
  try {
    await waitFor(
      () =>
        child.output().includes("Serving the web app at") ||
        child.exitCode !== null ||
        child.spawnError() !== undefined,
      "the database to be made",
      60_000,
      () => `Exit ${child.exitCode}. Output:\n${child.output()}`,
    );
    if (child.exitCode !== null || child.spawnError() !== undefined) {
      throw new Error(`The initial server ended (${child.exitCode}). Output:\n${child.output()}`);
    }
    await waitFor(() => NodeFS.existsSync(databasePath(base)), "the database file", 10_000);
  } finally {
    await stopChild(child);
  }
  NodeFS.rmSync(NodePath.join(base, "userdata", "server-runtime.json"), { force: true });
  NodeFS.rmSync(preparedPath(base), { force: true });
}

function startLauncher(program, base, home, log, port) {
  return startChild(program, ["__service-launcher", "--base-dir", base, "--log-file", log], {
    cwd: home,
    env: baseEnvironment(base, home, port),
  });
}

async function waitLog(log, check, label, timeoutMs, child) {
  return waitFor(
    () => {
      const contents = text(log);
      if (check(contents)) return contents;
      if (child?.spawnError()) {
        throw new Error(
          `The program could not start: ${child.spawnError()?.message ?? child.spawnError()}`,
        );
      }
      if (child && child.exitCode !== null) {
        throw new Error(
          `The launcher exited (${child.exitCode}) before ${label}. Log:\n${contents}`,
        );
      }
      return false;
    },
    label,
    timeoutMs,
    () => `Log:\n${text(log)}`,
  );
}

function check(result, name, condition, details = "") {
  result.checks[name] = Boolean(condition);
  if (!condition) throw new Error(`${name} failed${details ? `: ${details}` : ""}`);
}

async function caseGoodUpdate(program, target) {
  const result = { name: "1-good-update", ok: false, checks: {} };
  const directory = NodePath.join(target, "cases", result.name);
  const base = NodePath.join(directory, "base");
  const home = NodePath.join(directory, "home");
  const log = NodePath.join(directory, "launcher.log");
  const children = [];
  const updateId = "trial-good-1";
  try {
    NodeFS.mkdirSync(NodePath.join(directory, "runtime"), { recursive: true });
    await initializeHome(base, home, program);
    writeState(base, pendingState(updateId, base, OLD_VERSION, APP_VERSION));
    const launcher = startLauncher(program, base, home, log, await freePort());
    children.push(launcher);
    await waitLog(
      log,
      (contents) =>
        contents.includes(`Trying t3@${APP_VERSION} for the update.`) &&
        contents.includes(`Updated to t3@${APP_VERSION}.`) &&
        contents.includes(`Started t3@${APP_VERSION} (pid `),
      "the good update to commit",
      90_000,
      launcher,
    );
    await waitLog(
      log,
      (contents) => contents.includes("Serving the web app at"),
      "the new server",
      30_000,
      launcher,
    );
    check(result, "server_served", text(log).includes("Serving the web app at"));
    const state = await waitFor(
      () => {
        const state = readState(base);
        return state?.activeVersion === APP_VERSION && state?.update?.status === "committed"
          ? state
          : undefined;
      },
      "the committed state",
      10_000,
      () => `State: ${JSON.stringify(readState(base))}`,
    );
    check(result, "protocol_is_4", state.protocol === 4, JSON.stringify(state));
    check(result, "update_id", state.update.id === updateId);
    check(result, "backup_removed", !NodeFS.existsSync(backupDir(base, updateId)));
    check(result, "prepared_removed", !NodeFS.existsSync(preparedPath(base)));
    check(result, "launcher_alive", launcher.exitCode === null);
    result.ok = true;
  } catch (error) {
    result.error = String(error?.message ?? error);
  } finally {
    await cleanupCase(children, log);
  }
  return result;
}

async function caseBadUpdate(program, target) {
  const result = { name: "2-bad-update-rolls-back", ok: false, checks: {} };
  const directory = NodePath.join(target, "cases", result.name);
  const base = NodePath.join(directory, "base");
  const home = NodePath.join(directory, "home");
  const log = NodePath.join(directory, "launcher.log");
  const children = [];
  const updateId = "trial-bad-2";
  try {
    NodeFS.mkdirSync(NodePath.join(directory, "runtime"), { recursive: true });
    await initializeHome(base, home, program);
    const before = snapshotDatabase(base);
    writeState(base, pendingState(updateId, base, OLD_VERSION, BAD_VERSION));
    const launcher = startLauncher(program, base, home, log, await freePort());
    children.push(launcher);
    const logText = await waitLog(
      log,
      (contents) =>
        contents.includes(`Trying t3@${BAD_VERSION} for the update.`) &&
        contents.includes(`did not work (candidate-exited:`) &&
        contents.includes(`Started t3@${OLD_VERSION} (pid `) &&
        contents.includes("Serving the web app at"),
      "the rollback and old server",
      90_000,
      launcher,
    );
    const state = await waitFor(
      () => {
        const state = readState(base);
        return state?.activeVersion === OLD_VERSION && state?.update?.status === "rolled-back"
          ? state
          : undefined;
      },
      "the rolled-back state",
      10_000,
      () => `State: ${JSON.stringify(readState(base))}`,
    );
    check(result, "protocol_is_4", state.protocol === 4, JSON.stringify(state));
    check(result, "update_id", state.update.id === updateId);
    check(result, "reason", String(state.update.reason ?? "").startsWith("candidate-exited:"));
    check(result, "backup_removed", !NodeFS.existsSync(backupDir(base, updateId)));
    const startedAt = logText.indexOf(`Started t3@${OLD_VERSION} (pid `);
    const servedBeforeOld = logText.slice(0, startedAt).includes("Serving the web app at");
    check(result, "new_version_did_not_serve", !servedBeforeOld);
    const differences = databaseDifferences(before, snapshotDatabase(base));
    check(result, "database_identical", differences.length === 0, differences.join("; "));
    result.ok = true;
  } catch (error) {
    result.error = String(error?.message ?? error);
  } finally {
    await cleanupCase(children, log);
  }
  return result;
}

async function caseKilledLauncher(program, target) {
  const result = { name: "3-killed-launcher-finishes", ok: false, checks: {} };
  const directory = NodePath.join(target, "cases", result.name);
  const base = NodePath.join(directory, "base");
  const home = NodePath.join(directory, "home");
  const firstLog = NodePath.join(directory, "launcher-1.log");
  const secondLog = NodePath.join(directory, "launcher-2.log");
  const children = [];
  const updateId = "trial-killed-3";
  let first;
  try {
    NodeFS.mkdirSync(NodePath.join(directory, "runtime"), { recursive: true });
    await initializeHome(base, home, program);
    writeState(base, pendingState(updateId, base, OLD_VERSION, APP_VERSION));
    first = startLauncher(program, base, home, firstLog, await freePort());
    children.push(first);
    await waitLog(
      firstLog,
      (contents) => contents.includes(`Trying t3@${APP_VERSION} for the update.`),
      "the trial to start",
      60_000,
      first,
    );
    first.kill("SIGKILL");
    await Promise.race([new Promise((resolve) => first.once("exit", resolve)), sleep(10_000)]);
    const stateAfterKill = readState(base);
    check(
      result,
      "still_pending_after_kill",
      stateAfterKill?.update?.status === "pending" &&
        !text(firstLog).includes(`Updated to t3@${APP_VERSION}.`),
      JSON.stringify(stateAfterKill),
    );
    const second = startLauncher(program, base, home, secondLog, await freePort());
    children.push(second);
    await waitLog(
      secondLog,
      (contents) =>
        contents.includes(`Trying t3@${APP_VERSION} for the update.`) &&
        contents.includes(`Updated to t3@${APP_VERSION}.`) &&
        contents.includes(`Started t3@${APP_VERSION} (pid `) &&
        contents.includes("Serving the web app at"),
      "the new launcher to finish the trial",
      150_000,
      second,
    );
    const state = await waitFor(
      () => {
        const state = readState(base);
        return state?.activeVersion === APP_VERSION && state?.update?.status === "committed"
          ? state
          : undefined;
      },
      "the committed state",
      10_000,
      () => `State: ${JSON.stringify(readState(base))}`,
    );
    check(result, "update_id", state.update.id === updateId);
    check(result, "backup_removed", !NodeFS.existsSync(backupDir(base, updateId)));
    check(result, "new_launcher_alive", second.exitCode === null);
    result.ok = true;
  } catch (error) {
    result.error = String(error?.message ?? error);
  } finally {
    await cleanupCase(children, firstLog, secondLog);
  }
  return result;
}

function systemdProbe() {
  if (PLATFORM !== "linux") {
    return { available: false, reason: `not Linux (${PLATFORM})` };
  }
  const probe = NodeChildProcess.spawnSync("systemctl", ["--user", "is-system-running"], {
    encoding: "utf8",
  });
  if (probe.error) return { available: false, reason: String(probe.error.message ?? probe.error) };
  const status = String(probe.stdout ?? "").trim();
  if (status === "running" || status === "degraded") return { available: true, reason: status };
  const reason = String(probe.stderr || probe.stdout || `exit ${probe.status}`)
    .trim()
    .split("\n")[0];
  return { available: false, reason };
}

function systemdUnitDirectory() {
  const busctl = NodeChildProcess.spawnSync(
    "busctl",
    [
      "--user",
      "--json=short",
      "get-property",
      "org.freedesktop.systemd1",
      "/org/freedesktop/systemd1",
      "org.freedesktop.systemd1.Manager",
      "UnitPath",
    ],
    { encoding: "utf8" },
  );
  if (busctl.status === 0) {
    try {
      const parsed = JSON.parse(busctl.stdout);
      const paths = parsed?.data?.[0] ?? parsed?.data ?? parsed;
      if (Array.isArray(paths) && typeof paths[0] === "string") return paths[0];
    } catch {}
  }
  return NodePath.join(process.env.HOME || "", ".config", "systemd", "user");
}

function runSystemctl(args) {
  const result = NodeChildProcess.spawnSync("systemctl", ["--user", ...args], {
    encoding: "utf8",
    env: process.env,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(
      `systemctl --user ${args.join(" ")} exited ${result.status}: ${String(result.stderr || result.stdout).trim()}`,
    );
  }
  return result.stdout;
}

async function caseSystemd(program, target) {
  const result = { name: "4-systemd-update", ok: false, checks: {} };
  const directory = NodePath.join(target, "cases", result.name);
  const base = NodePath.join(directory, "base");
  const home = NodePath.join(directory, "home");
  const log = NodePath.join(directory, "launcher.log");
  const unitDirectory = systemdUnitDirectory();
  const unitPath = NodePath.join(unitDirectory, "ortres.service");
  const unit = "ortres.service";
  const updateId = "trial-systemd-4";
  try {
    NodeFS.mkdirSync(unitDirectory, { recursive: true });
    await initializeHome(base, home, program);
    writeState(base, pendingState(updateId, base, OLD_VERSION, APP_VERSION));
    const port = await freePort();
    const uid = typeof process.getuid === "function" ? process.getuid() : 1000;
    const userHome = NodePath.join(home, "home");
    const realHome = process.env.HOME || userHome;
    const realConfig = process.env.XDG_CONFIG_HOME || NodePath.join(realHome, ".config");
    const contents = `[Unit]
Description=Ortres service update trial
[Service]
Type=simple
ExecStart="${versionEntry(base, OLD_VERSION)}" __service-launcher --base-dir "${base}" --log-file "${log}" --service-unit ${unit}
Environment=ORTRES_HOME=${base}
Environment=ORTRES_HOST=127.0.0.1
Environment=ORTRES_LAN=false
Environment=ORTRES_PORT=${port}
Environment=HOME=${realHome}
Environment=XDG_CONFIG_HOME=${realConfig}
Environment=CODEX_HOME=${NodePath.join(userHome, ".codex")}
Environment=CLAUDE_CONFIG_DIR=${NodePath.join(userHome, ".claude")}
Environment=XDG_RUNTIME_DIR=/run/user/${uid}
Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${uid}/bus
Environment=HTTP_PROXY=http://127.0.0.1:9
Environment=HTTPS_PROXY=http://127.0.0.1:9
Environment=ALL_PROXY=http://127.0.0.1:9
Environment=NO_PROXY=127.0.0.1,localhost
Restart=no
`;
    if (NodeFS.existsSync(unitPath)) {
      throw new Error(`Refusing to replace the existing ${unitPath}`);
    }
    NodeFS.writeFileSync(unitPath, contents);
    try {
      runSystemctl(["daemon-reload"]);
      runSystemctl(["start", unit]);
      await waitLog(
        log,
        (text) =>
          text.includes(`Trying t3@${APP_VERSION} for the update.`) &&
          text.includes(`Updated to t3@${APP_VERSION}.`) &&
          text.includes(`Started t3@${APP_VERSION} (pid `) &&
          text.includes("Serving the web app at"),
        "the systemd update to commit",
        90_000,
      );
      const state = await waitFor(
        () => {
          const state = readState(base);
          return state?.activeVersion === APP_VERSION && state?.update?.status === "committed"
            ? state
            : undefined;
        },
        "the committed state",
        10_000,
        () => `State: ${JSON.stringify(readState(base))}`,
      );
      const unitNow = text(unitPath);
      check(result, "protocol_is_4", state.protocol === 4, JSON.stringify(state));
      check(result, "update_id", state.update.id === updateId);
      check(
        result,
        "unit_points_at_commit",
        unitNow.includes(`runtime/versions/${APP_VERSION}/t3`) &&
          !unitNow.includes(`runtime/versions/${OLD_VERSION}/t3`),
        unitNow,
      );
      check(result, "unit_active", runSystemctl(["is-active", unit]).trim() === "active");
      result.ok = true;
    } finally {
      try {
        runSystemctl(["stop", unit]);
      } catch {}
      NodeFS.rmSync(unitPath, { force: true });
      try {
        runSystemctl(["daemon-reload"]);
      } catch {}
    }
  } catch (error) {
    result.error = String(error?.message ?? error);
  } finally {
    await cleanupCase([], log);
  }
  return result;
}

async function main() {
  const { values } = NodeUtil.parseArgs({
    options: {
      ortresd: { type: "string" },
      target: { type: "string" },
      keep: { type: "boolean" },
      help: { type: "boolean" },
    },
  });
  if (values.help || values.ortresd === undefined || values.target === undefined) {
    console.log(USAGE);
    return values.help ? 0 : 2;
  }
  const program = NodePath.resolve(values.ortresd);
  if (!NodeFS.existsSync(program)) throw new Error(`No ortresd at ${program}`);
  const target = NodePath.resolve(values.target);
  NodeFS.mkdirSync(target, { recursive: true });
  if (NodeFS.readdirSync(target).length > 0) throw new Error(`${target} is not empty`);

  const report = {
    platform: PLATFORM,
    appVersion: APP_VERSION,
    oldVersion: OLD_VERSION,
    badVersion: BAD_VERSION,
    cases: [],
    systemd: systemdProbe(),
  };
  for (const run of [caseGoodUpdate, caseBadUpdate, caseKilledLauncher]) {
    const result = await run(program, target);
    report.cases.push(result);
    console.log(
      `${result.ok ? "PASS" : "FAIL"} ${result.name}${result.error ? `: ${result.error}` : ""}`,
    );
  }
  if (report.systemd.available) {
    const result = await caseSystemd(program, target);
    report.cases.push(result);
    console.log(
      `${result.ok ? "PASS" : "FAIL"} ${result.name}${result.error ? `: ${result.error}` : ""}`,
    );
    report.systemd.result = result.ok ? "passed" : `failed: ${result.error ?? ""}`;
  } else {
    report.systemd.result = `skipped: ${report.systemd.reason}`;
  }
  report.ok = report.cases.every(({ ok }) => ok);
  NodeFS.writeFileSync(
    NodePath.join(target, "report.json"),
    `${JSON.stringify(report, null, 2)}\n`,
  );
  await sleep(100);
  return report;
}

if (import.meta.main) {
  const report = await main();
  console.log(JSON.stringify(report, null, 2));
  process.exitCode = report.ok ? 0 : 1;
}
