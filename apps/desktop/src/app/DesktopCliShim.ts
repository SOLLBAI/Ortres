import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Random from "effect/Random";

import * as DesktopOrtresd from "../backend/DesktopOrtresd.ts";
import * as DesktopEnvironment from "./DesktopEnvironment.ts";
import { makeComponentLogger } from "./DesktopObservability.ts";

// AppImage mounts change each run; the launcher must mount the image itself.
const { logInfo, logWarning } = makeComponentLogger("desktop-cli-shim");

export const MARKER = "Written by Ortres: runs the desktop app's bundled t3 CLI.";

const shellWord = (value: string) => `'${value.replaceAll("'", `'"'"'`)}'`;
/** cmd.exe expands `%` even inside quotes; Windows paths cannot contain `"`. */
const cmdText = (value: string) => value.replaceAll("%", "%%");
const cmdWord = (value: string) => `"${cmdText(value)}"`;

const MOVED = "Ortres has moved or been removed. Open the app once to update this command.";

/** `runtime` is the app's Electron, which ortresd falls back to when the user has no Node.js. */
export type CliShimTarget =
  | { readonly kind: "appimage"; readonly appImage: string; readonly executableName: string }
  | { readonly kind: "direct" | "windows"; readonly executable: string; readonly runtime: string };

/** Embed this install's home and executable path so `sudo`, which clears the environment, uses the same install. */
export const renderCliShim = (input: {
  readonly target: CliShimTarget;
  readonly shimPath: string;
  readonly t3Home: string;
}) => {
  const { target } = input;
  if (target.kind === "windows") {
    const utf8 = [target.executable, target.runtime, input.shimPath, input.t3Home].some((value) =>
      [...value].some((character) => character.codePointAt(0)! > 0x7f),
    );
    const restore = utf8 ? ["chcp %t3_codepage% >nul"] : [];
    return [
      "@echo off",
      `rem ${MARKER}`,
      // Delayed expansion would rewrite `!name!` in paths and arguments.
      "setlocal EnableExtensions DisableDelayedExpansion",
      // Ctrl-C skips codepage restoration, so switch to UTF-8 only for non-ASCII install paths.
      ...(utf8
        ? [
            `for /f "tokens=2 delims=:." %%c in ('chcp') do set "t3_codepage=%%c"`,
            "chcp 65001 >nul",
          ]
        : []),
      `set "ORTRES_CLI_PATH=${cmdText(input.shimPath)}"`,
      `set "ORTRES_FALLBACK_NODE_PATH=${cmdText(target.runtime)}"`,
      `if not defined ORTRES_HOME if not defined T3CODE_HOME set "ORTRES_HOME=${cmdText(input.t3Home)}"`,
      // A goto, not a parenthesized block: "Program Files (x86)" would close the block early.
      `if exist ${cmdWord(target.executable)} goto run`,
      ...restore,
      `echo ${MOVED} 1>&2`,
      "exit /b 127",
      ":run",
      // After `--without-node` ortresd needs a command; an option or a folder means `start`.
      'set "t3_command="',
      'set "t3_first=%~1"',
      'if not defined t3_first set "t3_command=start" & goto start',
      'if "%t3_first:~0,1%"=="-" set "t3_command=start"',
      'if "%t3_first:~0,1%"=="." set "t3_command=start"',
      'if "%t3_first:~0,1%"=="\\" set "t3_command=start"',
      'if "%t3_first:~1,1%"==":" set "t3_command=start"',
      ":start",
      `${cmdWord(target.executable)} --without-node %t3_command% %*`,
      'set "t3_exit=%ERRORLEVEL%"',
      ...restore,
      "exit /b %t3_exit%",
      "",
    ].join("\r\n");
  }
  const header = [
    "#!/bin/sh",
    `# ${MARKER}`,
    `export ORTRES_CLI_PATH=${shellWord(input.shimPath)}`,
    `home=${shellWord(input.t3Home)}`,
    'export ORTRES_HOME="${ORTRES_HOME:-${T3CODE_HOME:-$home}}"',
    `app=${shellWord(target.kind === "appimage" ? target.appImage : target.executable)}`,
    'if [ ! -x "$app" ]; then',
    `  echo "${MOVED}" >&2`,
    "  exit 127",
    "fi",
    // After `--without-node` ortresd needs a command; an option or a folder means `start`.
    'case "${1-}" in ""|-*|.|..|"~"|*/*) set -- start "$@" ;; esac',
  ];
  if (target.kind !== "appimage") {
    return [
      ...header,
      `export ORTRES_FALLBACK_NODE_PATH=${shellWord(target.runtime)}`,
      'exec "$app" --without-node "$@"',
      "",
    ].join("\n");
  }
  return [
    ...header,
    // Extract-and-run would make the runtime start the app instead of mounting it.
    "unset APPIMAGE_EXTRACT_AND_RUN",
    // Its own session keeps a group signal (Ctrl-C, SSH hangup) from unmounting it under the
    // running server, and ignoring TERM survives a stop sent to every process (systemd's default).
    // Without setsid the extract fallback runs.
    "work=$(mktemp -d) || exit 1",
    "trap '' TERM",
    'setsid "$app" --appimage-mount >"$work/mount" 2>/dev/null &',
    "mounter=$!",
    // It unmounts itself on TERM, which it now ignores, so the trap unmounts it. Lazily, like the
    // runtime: the server's own children may still be exiting.
    `trap '[ -z "$mount" ] || fusermount3 -uz "$mount" 2>/dev/null || fusermount -uz "$mount" 2>/dev/null; kill -HUP "$mounter" 2>/dev/null; rm -rf "$work"' EXIT`,
    "trap 'exit 130' INT TERM HUP",
    "mount=",
    'while kill -0 "$mounter" 2>/dev/null; do',
    '  mount=$(head -n 1 "$work/mount")',
    '  [ -d "$mount" ] && break',
    "  mount=",
    "  sleep 0.05",
    "done",
    // Without FUSE the runtime cannot mount (it prints why and exits); extracting the image still works.
    'if [ -z "$mount" ]; then',
    '  (cd "$work" && "$app" --appimage-extract >/dev/null) || { echo "Could not open $app." >&2; exit 1; }',
    '  mount="$work/squashfs-root"',
    "fi",
    // The runtime sets this when it launches the app.
    'export APPIMAGE="$app"',
    // The shell must outlive the CLI to unmount, so it forwards TERM and HUP; the terminal sends
    // Ctrl-C to the CLI directly. A background child would read /dev/null, so pass stdin on fd 9.
    // With stdin closed, `exec 9<&0` would end the shell; `command` makes it a normal error.
    "{ command exec 9<&0; } 2>/dev/null || exec 9</dev/null",
    // The mount is new each run, so the runtime is named from it.
    `ORTRES_FALLBACK_NODE_PATH="$mount"/${shellWord(target.executableName)} "$mount/resources/ortresd/ortresd" --without-node "$@" <&9 9<&- &`,
    "cli=$!",
    "exec 9<&-",
    `trap 'kill -TERM "$cli" 2>/dev/null' TERM`,
    `trap 'kill -HUP "$cli" 2>/dev/null' HUP`,
    "trap '' INT",
    "status=0",
    'wait "$cli" || status=$?',
    // A trapped signal interrupts wait; wait again for the CLI's own exit status.
    'while kill -0 "$cli" 2>/dev/null; do',
    "  status=0",
    '  wait "$cli" || status=$?',
    "done",
    'exit "$status"',
    "",
  ].join("\n");
};

export const launcherPath = (environment: DesktopEnvironment.DesktopEnvironment["Service"]) =>
  environment.path.join(
    environment.baseDir,
    "bin",
    environment.platform === "win32" ? "t3.cmd" : "t3",
  );

/** The renamed launcher beside `t3.cmd`: `ortres` is the main command, `t3` stays as its alias. */
const aliasLauncherPath = (environment: DesktopEnvironment.DesktopEnvironment["Service"]) =>
  environment.path.join(
    environment.baseDir,
    "bin",
    environment.platform === "win32" ? "ortres.cmd" : "ortres",
  );

export const install = Effect.gen(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  if (!environment.isPackaged) return Option.none<string>();
  const fs = yield* FileSystem.FileSystem;
  const path = environment.path;
  const windows = environment.platform === "win32";
  const shimPath = launcherPath(environment);
  const executable = DesktopOrtresd.packagedBinaryPath(environment);
  const runtime = yield* HostProcess.ExecutablePath;
  const target: CliShimTarget = windows
    ? { kind: "windows", executable, runtime }
    : Option.match(environment.appImagePath, {
        onSome: (appImage) => ({
          kind: "appimage" as const,
          appImage,
          executableName: path.basename(runtime),
        }),
        onNone: () => ({ kind: "direct" as const, executable, runtime }),
      });
  const content = renderCliShim({ target, shimPath, t3Home: environment.baseDir });

  return yield* Effect.gen(function* () {
    const existing = yield* fs.readFileString(shimPath).pipe(Effect.option);
    if (Option.isSome(existing) && !existing.value.includes(MARKER)) {
      yield* logWarning("leaving a t3 launcher the app did not write", { shimPath });
      return Option.none<string>();
    }
    if (Option.getOrUndefined(existing) !== content) {
      yield* fs.makeDirectory(path.dirname(shimPath), { recursive: true });
      // Unique per call: backend startup and the first-launch command install can race here.
      const staging = `${shimPath}.${process.pid}.${yield* Random.nextIntBetween(0, 0xffffff)}.tmp`;
      yield* fs.writeFileString(staging, content, { mode: 0o755 });
      yield* fs.rename(staging, shimPath);
      yield* logInfo("installed t3 launcher", { shimPath });
    }
    // The same launcher under the new name, so `ortres` works wherever `t3` does; the legacy
    // file is left alone when it is not ours, exactly like the main launcher above.
    const aliasPath = aliasLauncherPath(environment);
    const aliasExisting = yield* fs.readFileString(aliasPath).pipe(Effect.option);
    if (Option.isNone(aliasExisting) || aliasExisting.value.includes(MARKER)) {
      if (Option.getOrUndefined(aliasExisting) !== content) {
        const aliasStaging = `${aliasPath}.${process.pid}.${yield* Random.nextIntBetween(0, 0xffffff)}.tmp`;
        yield* fs.writeFileString(aliasStaging, content, { mode: 0o755 });
        yield* fs
          .rename(aliasStaging, aliasPath)
          .pipe(Effect.tapError(() => fs.remove(aliasStaging).pipe(Effect.ignore)));
      }
    }
    return Option.some(shimPath);
  }).pipe(
    Effect.catchCause((cause) =>
      logWarning("could not install t3 launcher", { shimPath, cause: Cause.pretty(cause) }).pipe(
        Effect.as(Option.none<string>()),
      ),
    ),
    Effect.withSpan("desktop.cliShim.install"),
  );
});
