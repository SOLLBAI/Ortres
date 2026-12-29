// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
// Checks what build-native-installer.ts wrote:
//
//   node scripts/verify-native-installer.ts --output-dir release/native [--expect-signed]
//
// --install also installs, runs, updates and uninstalls it, with its registry entry and its shortcut.
// It does that only on a CI machine, which is thrown away afterwards.
import * as NodeAssert from "node:assert/strict";
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
import * as NodeSqlite from "node:sqlite";
import * as NodeTimersPromises from "node:timers/promises";
import * as NodeUtil from "node:util";

import {
  isListening,
  isSignedIn,
  type Keeper,
  servesWebApp,
  signIn,
  startKeeper,
} from "./lib/native-keeper.ts";
import {
  checkFeed,
  checkPackage,
  NATIVE_APP,
  type NativePackage,
  nativeFeedName,
  nativeInstallerName,
  PACKAGE_FILE,
  signableFiles,
} from "./lib/native-package.ts";
import { parseUpdateManifest } from "./lib/update-manifest.ts";

const INSTALLER_TIMEOUT_MS = 5 * 60_000;
const UNINSTALL_TRIES = 240;
// The server makes its database and reads the machine's providers on the first start.
const SERVER_TIMEOUT_MS = 4 * 60_000;
const STOP_TIMEOUT_MS = 60_000;
/** `HANDED_OVER` in rust/crates/ortres-desktop/src/instance.rs. */
const HANDED_OVER = 75;
const UNINSTALL_KEY = `HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\${NATIVE_APP.id}`;

const readJson = (path: string): unknown => JSON.parse(NodeFS.readFileSync(path, "utf8"));

function checkSignatures(files: ReadonlyArray<string>, publisher: string | undefined) {
  const script =
    "foreach ($file in ($env:ORTRES_SIGNED_FILES -split [char]10)) { " +
    "$signature = Get-AuthenticodeSignature -LiteralPath $file; " +
    "[string]$signature.Status + ' ' + [string]$signature.SignerCertificate.Subject }";
  const lines = powershell(script, { ORTRES_SIGNED_FILES: files.join("\n") }).split(/\r?\n/);
  files.forEach((file, index) => {
    const line = lines[index] ?? "";
    NodeAssert.ok(line.startsWith("Valid "), `${file} has no valid signature: ${line}`);
    if (publisher !== undefined) {
      NodeAssert.ok(line.includes(publisher), `${file} is not signed by ${publisher}: ${line}`);
    }
  });
}

/** Runs an installer or uninstaller; NSIS wants the folder last and without quotes. */
const runNsis = (program: string, args: string) =>
  NodeChildProcess.spawnSync(program, [args], {
    // Verbatim goes for the program's own name too, which has spaces.
    argv0: `"${program}"`,
    windowsVerbatimArguments: true,
    timeout: INSTALLER_TIMEOUT_MS,
  }).status;

/** What a script prints, in UTF-8: the console's own code page has no name for every letter. */
const powershell = (script: string, env: Readonly<Record<string, string>>): string =>
  NodeChildProcess.execFileSync(
    "powershell.exe",
    [
      "-NoLogo",
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      `[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); ${script}`,
    ],
    { encoding: "utf8", env: { ...process.env, ...env } },
  ).trim();

const registryValue = (name: string): string | undefined => {
  const script =
    "$key = Get-Item -LiteralPath $env:ORTRES_KEY -ErrorAction Ignore; " +
    "if ($key) { [string]$key.GetValue($env:ORTRES_NAME) } else { '' }";
  const key = UNINSTALL_KEY.replace("HKCU", "HKCU:");
  return powershell(script, { ORTRES_KEY: key, ORTRES_NAME: name }) || undefined;
};

/** Starts ortresd as `t3` does and checks the version it says; it ends with its stdin. */
async function whileOrtresdRuns(versionFolder: string, check: () => void) {
  const program = NodePath.join(versionFolder, "ortresd/ortresd.exe");
  const child = NodeChildProcess.spawn(program, ["--attach"], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  const exited = new Promise((resolve) => child.once("exit", resolve));
  try {
    for await (const line of NodeReadline.createInterface({ input: child.stdout })) {
      const { version } = JSON.parse(line.replace("ORTRESD_ATTACH ", "")) as { version: string };
      NodeAssert.deepEqual(readJson(NodePath.join(versionFolder, "ortresd/ortresd-version.json")), {
        version,
      });
      check();
      break;
    }
  } finally {
    child.stdin.end();
    await Promise.race([exited, NodeTimersPromises.setTimeout(20_000, undefined, { ref: false })]);
    child.kill();
  }
}

/** Every process whose program is in the installed copy, by its id. */
function runningPrograms(root: string): ReadonlyMap<number, string> {
  const script =
    "Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and " +
    "$_.ExecutablePath.StartsWith($env:ORTRES_ROOT, 'OrdinalIgnoreCase') } | " +
    "ForEach-Object { [string]$_.ProcessId + ' ' + $_.ExecutablePath }";
  return new Map(
    powershell(script, { ORTRES_ROOT: `${root}\\` })
      .split(/\r?\n/)
      .filter((line) => line !== "")
      .map((line) => {
        const [id = "", ...path] = line.split(" ");
        return [Number(id), NodePath.relative(root, path.join(" ")).replaceAll("\\", "/")];
      }),
  );
}

async function until(what: string, timeout: number, done: () => boolean) {
  const deadline = performance.now() + timeout;
  while (!done()) {
    NodeAssert.ok(performance.now() < deadline, `waited too long for ${what}`);
    await NodeTimersPromises.setTimeout(500);
  }
}

/** When a session of the app last connected, from the server's own database; "" for never. */
function lastConnection(home: string): string {
  const file = NodePath.join(home, "userdata/statev2.sqlite");
  if (!NodeFS.existsSync(file)) return "";
  let database: NodeSqlite.DatabaseSync | undefined;
  try {
    database = new NodeSqlite.DatabaseSync(file, { readOnly: true });
    const row = database
      .prepare(
        "SELECT max(last_connected_at) AS latest FROM auth_sessions " +
          "WHERE client_label = 'Ortres Native'",
      )
      .get();
    return String(row?.latest ?? "");
  } catch {
    // The server is still making its tables.
    return "";
  } finally {
    database?.close();
  }
}

/** Runs the installed app with its server in a data folder of its own, ends it and crashes it. */
async function checkApp(root: string, versionFolder: string, home: string, withoutNode: boolean) {
  const launcher = NodePath.join(root, `${NATIVE_APP.productName}.exe`);
  const app = NodePath.join(versionFolder, "ortres-desktop.exe");
  const address = NodePath.join(home, "app.json");
  const names = () => [...runningPrograms(versionFolder).values()].toSorted();
  const rootNames = () => [...runningPrograms(root).values()].toSorted();
  const nothingIsLeft = () => until("every program to end", STOP_TIMEOUT_MS, () => !rootNames().length);

  /** The app's process id once it is connected to its server, or undefined if it ended before. */
  const start = async (options: ReadonlyArray<string>): Promise<number | undefined> => {
    NodeFS.rmSync(address, { force: true });
    NodeChildProcess.execFileSync(launcher, ["--home", home, ...options], { stdio: "ignore" });
    const started = performance.now();
    let pid: number | undefined;
    await until("the app", STOP_TIMEOUT_MS, () => {
      try {
        pid = (readJson(address) as { pid: number }).pid;
      } catch {
        // It is not there yet, or an app that could not go on has removed it again.
      }
      return (
        pid !== undefined || (performance.now() - started > 10_000 && rootNames().length === 0)
      );
    });
    if (pid === undefined) return undefined;
    const app = pid;
    // The app writes this file before it starts its server.
    const from = NodeFS.statSync(address).mtime.toISOString();
    let ended = false;
    await until("the app's session", SERVER_TIMEOUT_MS, () => {
      ended = !runningPrograms(root).has(app);
      return ended || lastConnection(home) >= from;
    });
    return ended ? undefined : app;
  };

  let options: ReadonlyArray<string> = [];
  if ((await start(options)) === undefined) {
    // Its window needs OpenGL 2, which a machine without a graphics driver may not have.
    console.log("::warning::The app could not keep a window here, so it runs without one.");
    await nothingIsLeft();
    options = ["--background"];
    NodeAssert.ok((await start(options)) !== undefined, "the app ended without a window too");
  }
  // ortresd is in front, so the app did not have to go on without it. The launcher and the server
  // run from the version folder inside the install folder, so their paths are relative to it.
  const running = names();
  console.log(`Programs running below ${root}: ${JSON.stringify(rootNames())}`);
  for (const name of ["ortres-launcher.exe", "ortresd/ortresd.exe"]) {
    NodeAssert.ok(
      running.includes(name),
      `${name} does not run; programs below ${root}: ${JSON.stringify(rootNames())}; of this version: ${JSON.stringify(running)}`,
    );
  }
  NodeAssert.equal(running.includes("server/t3.exe"), !withoutNode);

  console.log("A second start hands over to the first");
  const second = NodeChildProcess.spawnSync(app, ["--home", home, ...options]);
  NodeAssert.equal(second.status, HANDED_OVER);
  NodeAssert.equal(names().filter((name) => name === "ortres-desktop.exe").length, 1);

  console.log("Nothing is left after it quits");
  const quit = NodeChildProcess.spawnSync(app, ["--quit", "--home", home], {
    timeout: STOP_TIMEOUT_MS,
  });
  NodeAssert.equal(quit.status, 0);
  await nothingIsLeft();

  console.log("Nothing is left after it crashes, and it starts again");
  const pid = await start(options);
  NodeAssert.ok(pid !== undefined, "the app did not start again");
  NodeAssert.equal(runningPrograms(versionFolder).get(pid), "ortres-desktop.exe");
  process.kill(pid, "SIGKILL");
  await nothingIsLeft();
  NodeAssert.ok((await start(options)) !== undefined, "the app did not start after the crash");
  NodeAssert.equal(NodeChildProcess.spawnSync(app, ["--quit", "--home", home]).status, 0);
  await nothingIsLeft();
}

/**
 * Runs the installed ortresd alone under the app's keeper, twice in one data folder: a lock that
 * stays behind would stop the second start. False when this build signs nobody in without Node.
 */
async function checkKeeper(root: string, versionFolder: string, home: string): Promise<boolean> {
  const names = () => [...runningPrograms(versionFolder).values()].toSorted();
  const start = () =>
    startKeeper({
      command: [NodePath.join(versionFolder, "ortres-launcher.exe"), "--keep-server"],
      folder: versionFolder,
      home,
      startTimeout: SERVER_TIMEOUT_MS,
      stopTimeout: STOP_TIMEOUT_MS,
    });
  const close = async (keeper: Keeper) => {
    NodeAssert.equal(await keeper.close(), 0);
    await until("every program to end", STOP_TIMEOUT_MS, () => runningPrograms(root).size === 0);
  };
  const secrets: Array<string> = [];
  let token: string | undefined;
  for (const round of ["first", "second"]) {
    console.log(`The ${round} start of ortresd without Node`);
    const keeper = await start();
    secrets.push(...Object.values(keeper.secrets));
    try {
      if (keeper.first.event === "failed") {
        const isShut = keeper.first.reason.includes("cannot sign this app in without Node");
        NodeAssert.ok(isShut && token === undefined, keeper.first.reason);
        return false;
      }
      const { address } = keeper.first;
      NodeAssert.deepEqual(names(), ["ortres-launcher.exe", "ortresd/ortresd.exe"]);
      NodeAssert.ok(await servesWebApp(address), "the web app is not served");
      NodeAssert.equal(await isSignedIn(address), false);
      NodeAssert.equal(typeof (await signIn(address, "another secret")), "number");
      // The session of the first start is in the database, and the second one still knows it.
      if (token !== undefined) NodeAssert.ok(await isSignedIn(address, token));
      const answer = await signIn(address, keeper.secrets.bootstrap);
      NodeAssert.ok(typeof answer === "string", `the sign-in was refused with ${String(answer)}`);
      token = answer;
      secrets.push(token);
      NodeAssert.ok(await isSignedIn(address, token));
      await close(keeper);
      NodeAssert.equal(await isListening(address), false);
    } finally {
      await close(keeper);
    }
  }
  const log = NodeFS.readFileSync(NodePath.join(home, "userdata/logs/native-server.log"), "utf8");
  NodeAssert.ok(!secrets.some((secret) => log.includes(secret)), "a secret is in the log");
  return true;
}

function printLog(home: string) {
  const log = NodePath.join(home, "userdata/logs/native-server.log");
  // The app keeps its secrets out of this file.
  if (NodeFS.existsSync(log)) console.log(NodeFS.readFileSync(log, "utf8").slice(-20_000));
}

async function checkInstall(installer: string, version: string, withoutNode: boolean) {
  // oxlint-disable-next-line t3code/no-global-process-runtime -- Standalone Node tooling has no Effect runtime.
  if (process.platform !== "win32" || process.env.GITHUB_ACTIONS !== "true") {
    throw new Error("--install changes the registry and the start menu, so it only runs in CI.");
  }
  // The runner's temp folder is a short name, which the registry would not give back.
  const temp = NodePath.join(
    NodeFS.realpathSync.native(
      NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-native-")),
    ),
    // As in a user's name. No single code page of Windows has all of these letters.
    "Đỗ Zoë Łuk",
  );
  NodeFS.mkdirSync(temp);
  // With a space, as the default folder has.
  const root = NodePath.join(temp, "Ortres Native");
  const versionFolder = NodePath.join(root, "versions", version);
  const state = NodePath.join(root, "state.json");
  const uninstaller = NodePath.join(root, `Uninstall ${NATIVE_APP.productName}.exe`);
  const shortcut = NodePath.join(
    process.env.APPDATA ?? "",
    "Microsoft/Windows/Start Menu/Programs",
    `${NATIVE_APP.productName}.lnk`,
  );
  const installed = { current: version, trial: null, failed: null };
  NodeAssert.equal(registryValue("DisplayName"), undefined, "a copy is installed already");

  console.log("A damaged installer installs nothing");
  const damaged = NodePath.join(temp, "damaged.exe");
  const bytes = NodeFS.readFileSync(installer);
  bytes[Math.floor(bytes.length / 2)]! ^= 0xff;
  NodeFS.writeFileSync(damaged, bytes);
  NodeAssert.notEqual(runNsis(damaged, `/S /D=${root}`), 0);
  NodeAssert.ok(!NodeFS.existsSync(root));

  console.log("An update needs an installed copy");
  NodeAssert.notEqual(runNsis(installer, `/S /UNPACK /D=${root}`), 0);
  NodeAssert.ok(!NodeFS.existsSync(root));

  console.log("Another program's folder is left alone");
  const other = NodePath.join(temp, "Other");
  NodeFS.mkdirSync(other);
  NodeFS.writeFileSync(NodePath.join(other, "Ortres.exe"), "other");
  NodeAssert.notEqual(runNsis(installer, `/S /D=${other}`), 0);
  NodeAssert.deepEqual(NodeFS.readdirSync(other), ["Ortres.exe"]);

  console.log("A first install");
  NodeAssert.equal(runNsis(installer, `/S /D=${root}`), 0);
  NodeAssert.deepEqual(checkPackage(versionFolder), []);
  NodeAssert.deepEqual(readJson(state), installed);
  NodeAssert.ok(NodeFS.existsSync(NodePath.join(root, `${NATIVE_APP.productName}.exe`)));
  NodeAssert.ok(NodeFS.existsSync(shortcut));
  NodeAssert.equal(registryValue("DisplayVersion"), version);
  NodeAssert.equal(registryValue("InstallLocation"), root);

  console.log("The updater's run fills the folder again and changes no state");
  NodeFS.rmSync(versionFolder, { recursive: true });
  NodeAssert.equal(runNsis(installer, `/S /UNPACK /D=${root}`), 0);
  NodeAssert.deepEqual(checkPackage(versionFolder), []);
  NodeAssert.deepEqual(readJson(state), installed);

  console.log("The Node server starts from its folder");
  const server = NodePath.join(versionFolder, "server/t3.exe");
  if (NodeFS.existsSync(server)) {
    NodeChildProcess.execFileSync(server, ["--version"], { stdio: "inherit", timeout: 60_000 });
  }

  console.log("The app's keeper runs ortresd without Node");
  const alone = NodePath.join(temp, "home-without-node");
  try {
    if (!(await checkKeeper(root, versionFolder, alone))) {
      const shut = "sign-in is shut in this ortresd (OPENER in auth/owner.rs)";
      NodeAssert.ok(!withoutNode, `Without Node nobody can use this package: ${shut}`);
      console.log(`::warning::ortresd without Node was NOT tested: ${shut}.`);
    }
  } catch (error) {
    printLog(alone);
    throw error;
  }

  console.log("The app starts its server and signs in");
  const home = NodePath.join(temp, "home");
  try {
    await checkApp(root, versionFolder, home, withoutNode);
  } catch (error) {
    printLog(home);
    throw error;
  }

  console.log("Neither an install nor an uninstall touches a version that runs");
  await whileOrtresdRuns(versionFolder, () => {
    NodeAssert.notEqual(runNsis(installer, `/S /D=${root}`), 0);
    // `_?=` keeps the uninstaller in place, so that its answer can be read.
    NodeAssert.notEqual(runNsis(uninstaller, `/S _?=${root}`), 0);
    NodeAssert.deepEqual(checkPackage(versionFolder), []);
  });

  console.log("An uninstall removes the app and no file it did not make");
  const kept = NodePath.join(root, "mine.txt");
  NodeFS.writeFileSync(kept, "mine");
  runNsis(uninstaller, "/S");
  // Without `_?=` a copy of the uninstaller does the work after this one has ended.
  for (let tries = 0; NodeFS.readdirSync(root).length > 1 && tries < UNINSTALL_TRIES; tries += 1) {
    await NodeTimersPromises.setTimeout(250);
  }
  NodeAssert.deepEqual(NodeFS.readdirSync(root), ["mine.txt"]);
  NodeAssert.ok(!NodeFS.existsSync(shortcut));
  NodeAssert.equal(registryValue("DisplayName"), undefined);
  NodeAssert.deepEqual(runningPrograms(root).size, 0);
  // The user's data stays, and nothing holds a file of it open: Windows would not remove that one.
  for (const folder of [home, alone]) {
    NodeAssert.ok(NodeFS.existsSync(NodePath.join(folder, "userdata/statev2.sqlite")));
    NodeFS.rmSync(folder, { recursive: true });
  }
  NodeFS.rmSync(NodePath.dirname(temp), { recursive: true, force: true });
}

const { values } = NodeUtil.parseArgs({
  options: {
    "output-dir": { type: "string", default: "release/native" },
    "expect-signed": { type: "boolean", default: false },
    install: { type: "boolean", default: false },
  },
});
const outputDir = NodePath.resolve(values["output-dir"]);
const packageDir = NodePath.join(outputDir, "package");
NodeAssert.deepEqual(checkPackage(packageDir), []);
const {
  version,
  arch,
  updates,
  withoutNode = false,
} = readJson(NodePath.join(packageDir, PACKAGE_FILE)) as NativePackage;
for (const program of signableFiles(packageDir)) {
  // The runner has this library, and a fresh Windows does not: the program would not start there.
  const needsRuntime = NodeFS.readFileSync(program).includes("VCRUNTIME140");
  NodeAssert.ok(!needsRuntime, `${program} needs the Visual C++ Redistributable`);
}
const installer = NodePath.join(outputDir, nativeInstallerName(version, arch));
NodeAssert.ok(NodeFS.existsSync(installer), `${installer} is missing`);

const feed = NodePath.join(outputDir, nativeFeedName(version));
NodeAssert.equal(
  NodeFS.existsSync(feed),
  updates !== null,
  "a feed file belongs to a build that updates itself, and to no other",
);
if (updates !== null) {
  const manifest = parseUpdateManifest(NodeFS.readFileSync(feed, "utf8"), feed, "Windows");
  NodeAssert.equal(manifest.version, version);
  NodeAssert.deepEqual(checkFeed(outputDir, manifest.files), []);
}
if (values["expect-signed"] || updates !== null) {
  checkSignatures([...signableFiles(packageDir), installer], updates?.publisher);
}
if (values.install) await checkInstall(installer, version, withoutNode);
console.log(`${installer} passed.`);
