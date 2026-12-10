// @effect-diagnostics nodeBuiltinImport:off -- The service launcher starts before the CLI runtime.
// @effect-diagnostics nodeBuiltinImport:off -- The data folder and env names are settled before the CLI runtime exists.
import * as NodeModule from "node:module";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSea from "node:sea";
import * as NodeURL from "node:url";

import { migrateLegacyHomeAtStartup } from "@ortres/shared/legacyHomeMigration";
import { applyOrtresEnvAliases, readConfiguredHome } from "@ortres/shared/ortresEnv";

import { isEntrypoint } from "./entrypoint.ts";

applyOrtresEnvAliases(process.env);

const hasExplicitBaseDir = (): boolean =>
  process.argv.some((arg) => arg === "--base-dir" || arg.startsWith("--base-dir="));

/** A development server keeps its isolated state; only a real install migrates the user's home. */
function migrateHomeBeforeCli(): void {
  if (readConfiguredHome(process.env) !== undefined) return;
  if (hasExplicitBaseDir() || (process.env.VITE_DEV_SERVER_URL ?? "").trim().length > 0) return;
  const migration = migrateLegacyHomeAtStartup({ homeDirectory: NodeOS.homedir() });
  if (migration.message !== null) process.stderr.write(`[server] ${migration.message}\n`);
  if (migration.keepLegacyHome) {
    process.env.ORTRES_LEGACY_HOME = NodePath.join(NodeOS.homedir(), ".t3");
  }
}

// Loads the CLI outside the launcher's module graph. Packaged builds embed it as a raw asset.
async function loadCliMain(): Promise<typeof import("./binMain.ts")> {
  if (!NodeSea.isSea()) return import("./binMain.ts");

  // Keep the executable's module URL so the CLI finds the web client and native packages beside it.
  const require = NodeModule.createRequire(import.meta.url);
  // require() resolves links in the executable path, such as a Windows junction.
  const cliUrl = NodeURL.pathToFileURL(require.resolve(process.execPath)).href;
  const hook = NodeModule.registerHooks({
    load(url, context, next) {
      if (url !== cliUrl) return next(url, context);
      return {
        format: "module",
        source: new Uint8Array(NodeSea.getRawAsset("binMain.mjs")),
        shortCircuit: true,
      };
    },
  });
  try {
    return require(process.execPath) as typeof import("./binMain.ts");
  } finally {
    hook.deregister();
  }
}

function ignoreOutputError(): void {}

if (
  isEntrypoint({
    moduleUrl: import.meta.url,
    entryPath: process.argv[1],
    runtimeMain: import.meta.main,
  })
) {
  // Logs go to stdout and stderr, which may be a closed desktop launcher pipe or a log file on
  // a full disk. Node emits a failed write as an unhandled stream error that crashes the process
  // and skips shutdown, so drop the line instead.
  process.stdout.on("error", ignoreOutputError);
  process.stderr.on("error", ignoreOutputError);

  // The old command name still works, with one line saying so.
  if (/\bt3(?:\.cmd|\.exe)?$/.test(process.argv[1] ?? "")) {
    process.stderr.write("t3 is deprecated; use ortres instead.\n");
  }

  // The launcher owns shutdown until its child exits, so it bypasses the Effect CLI runtime.
  // A service unit passes nothing, or on Windows the launcher's own flags; help and anything
  // else go through the full CLI.
  const launcher =
    process.argv[2] === "__service-launcher" ? await import("./cli/serviceLauncher.ts") : undefined;
  const launcherOptions = launcher?.parseServiceLauncherArgs(process.argv.slice(3));
  if (launcher !== undefined && launcherOptions !== undefined) {
    await launcher.runServiceLauncherCli(launcherOptions);
  } else if (process.argv[2] === "__process-launcher") {
    // Single executables host the launcher here; other builds start process-launcher.mjs directly.
    const { runProcessLauncher } = await import("./process/processLauncherWorker.ts");
    runProcessLauncher();
  } else {
    migrateHomeBeforeCli();
    const { runCliCommand } = await loadCliMain();
    await runCliCommand();
  }
}
