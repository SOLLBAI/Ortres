# shell.openInEditor

What Node's `ExternalLauncher.launchEditor` starts and answers in 25 cases: editors, positions,
file managers on macOS, Linux, Windows and WSL, and the errors. `golden_tests::launches_what_node_launches`
in `ortresd/src/process/external_launcher` repeats them through the method's route.

A case has the `platform`, the environment (`env`), the `commands` on `PATH`, the `files` and
`folders` that exist, what the started programs answer (`answers`), and the `input`. Node's side is
`spawned`, `verbatim` (Windows command lines started without quoting) and `ok` or `error`.

No program runs and nothing installed is looked at. The folder with the commands is `/bin` or
`C:\bin`, Windows' own is `C:\Windows`, and the home folder is made up. Record on Windows.

To record again, save this as `apps/server/src/process/golden.record.test.ts`, run it from
`apps/server` with `GOLDEN_OUT` naming the output file, and delete it afterwards:

```ts
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NodePath from "@effect/platform-node/NodePath";
import { it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as PlatformError from "effect/PlatformError";
import * as Schema from "effect/Schema";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import { ChildProcessSpawner } from "effect/process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as Path from "node:path";
import { ExternalLauncherError } from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import { CommandResolutionCache, SpawnExecutableResolution } from "@ortres/shared/shell";
import * as ExternalLauncher from "./externalLauncher.ts";
import { WindowsVerbatimSpawn } from "./windowsVerbatimSpawn.ts";

type Answer = { stdout?: string; exitCode?: number; error?: string };
type Case = {
  name: string;
  platform: "darwin" | "linux" | "win32";
  env?: Record<string, string>;
  commands: string[];
  folders?: string[];
  files?: string[];
  answers?: Record<string, Answer>;
  input: any;
};

const display = { DISPLAY: ":0" };
const desktopFiles = { "xdg-mime": { stdout: "org.kde.dolphin.desktop\n" } };
const wsl = { WSL_DISTRO_NAME: "Ubuntu-24.04", WSL_INTEROP: "/run/WSL/1_interop" };
const stock = {
  stdout: "\r\nHKEY_CLASSES_ROOT\\Directory\\shell\r\n    (Default)    REG_SZ    none\r\n\r\n",
};
const reveal = (cwd: string) => ({ editor: "file-manager", cwd, reveal: true });
const linux = { platform: "linux", env: display } as const;

const cases: Case[] = [
  {
    name: "home folder",
    platform: "darwin",
    commands: ["open"],
    input: { editor: "file-manager", cwd: "~/My App.app" },
  },
  {
    name: "position in the path",
    ...linux,
    commands: ["code"],
    input: { editor: "vscode", cwd: "/p/file.ts:3:7" },
  },
  {
    name: "folder with a position's name",
    ...linux,
    commands: ["code"],
    folders: ["/p/build:2026"],
    input: { editor: "vscode", cwd: "/p/build:2026" },
  },
  {
    name: "exact path",
    ...linux,
    commands: ["code"],
    input: { editor: "vscode", cwd: "/p/a:12", position: { line: 5 } },
  },
  {
    name: "position",
    ...linux,
    commands: ["code"],
    input: { editor: "vscode", cwd: "/p/file.ts", position: { line: 5, column: 3 } },
  },
  {
    name: "zed position",
    ...linux,
    commands: ["zeditor"],
    input: { editor: "zed", cwd: "/p/file.ts", position: { line: 5, column: 3 } },
  },
  {
    name: "zed position that is a file",
    ...linux,
    commands: ["zeditor"],
    files: ["/p/file.ts:7"],
    input: { editor: "zed", cwd: "/p/file.ts", position: { line: 7 } },
  },
  {
    name: "JetBrains project",
    ...linux,
    commands: ["idea"],
    input: {
      editor: "idea",
      cwd: "/p/file.ts",
      projectRoot: "/p",
      position: { line: 5, column: 3 },
    },
  },
  {
    name: "Kiro",
    ...linux,
    commands: ["kiro"],
    folders: ["/p"],
    input: { editor: "kiro", cwd: "/p" },
  },
  {
    name: "display of the desktop session",
    platform: "linux",
    commands: ["codium"],
    answers: {
      busctl: {
        stdout: JSON.stringify({
          type: "as",
          data: ["DISPLAY=:1", "XAUTHORITY=/run/a b", "HOME=/home/x"],
        }),
      },
    },
    input: { editor: "vscodium", cwd: "/p" },
  },
  {
    name: "ELECTRON_RUN_AS_NODE",
    platform: "linux",
    env: { ...display, ELECTRON_RUN_AS_NODE: "1" },
    commands: ["code"],
    input: { editor: "vscode", cwd: "/p" },
  },
  { name: "missing editor", ...linux, commands: [], input: { editor: "webstorm", cwd: "/p" } },
  {
    name: "file manager without a display",
    platform: "linux",
    commands: ["xdg-open", "xdg-mime"],
    input: { editor: "file-manager", cwd: "/p" },
  },
  {
    name: "editor that does not start",
    ...linux,
    commands: ["code"],
    answers: { code: { error: "spawn code EACCES" } },
    input: { editor: "vscode", cwd: "/p" },
  },
  {
    name: "Finder",
    platform: "darwin",
    commands: ["open"],
    files: ["/p/a b.txt"],
    input: reveal("/p/a b.txt"),
  },
  {
    name: "Finder refuses",
    platform: "darwin",
    commands: ["open"],
    files: ["/p/a.txt"],
    answers: { open: { exitCode: 1 } },
    input: reveal("/p/a.txt"),
  },
  { name: "nothing to reveal", platform: "darwin", commands: ["open"], input: reveal("/p/gone") },
  {
    name: "Linux file manager over D-Bus",
    ...linux,
    commands: ["xdg-open", "xdg-mime", "gdbus"],
    files: ["/p/a b.txt"],
    answers: desktopFiles,
    input: reveal("/p/a b.txt"),
  },
  {
    name: "Linux file manager without D-Bus",
    ...linux,
    commands: ["xdg-open", "xdg-mime"],
    files: ["/p/a.txt"],
    answers: desktopFiles,
    input: reveal("/p/a.txt"),
  },
  {
    name: "Windows folder",
    platform: "win32",
    commands: ["explorer", "powershell"],
    input: { editor: "file-manager", cwd: "C:/work/it's" },
  },
  {
    name: "Explorer",
    platform: "win32",
    commands: ["explorer", "powershell"],
    files: ["C:\\work\\a b.txt"],
    answers: { reg: stock },
    input: reveal("C:\\work\\a b.txt"),
  },
  {
    name: "another Windows file manager",
    platform: "win32",
    commands: ["explorer", "powershell"],
    files: ["C:\\a.txt"],
    answers: { reg: { stdout: "    (Default)    REG_SZ    opendirectory\r\n" } },
    input: reveal("C:\\a.txt"),
  },
  {
    name: "WSL folder",
    platform: "linux",
    env: wsl,
    commands: ["explorer.exe"],
    answers: { wslpath: { stdout: "E:\\project\n" } },
    input: { editor: "file-manager", cwd: "/mnt/d/project" },
  },
  {
    name: "WSL without wslpath",
    platform: "linux",
    env: wsl,
    commands: ["explorer.exe"],
    answers: { wslpath: { exitCode: 1 } },
    input: { editor: "file-manager", cwd: "/home/user/repo" },
  },
  {
    name: "WSL reveal",
    platform: "linux",
    env: wsl,
    commands: ["explorer.exe", "powershell.exe"],
    files: ["/home/user/a.txt"],
    answers: { wslpath: { exitCode: 1 } },
    input: reveal("/home/user/a.txt"),
  },
];

const root = NodeFS.mkdtempSync(Path.join(NodeOS.tmpdir(), "golden-"));

const record = (testCase: Case, index: number) =>
  Effect.gen(function* () {
    const windows = testCase.platform === "win32";
    const bin = Path.join(root, String(index));
    NodeFS.mkdirSync(bin);
    const systemRoot = Path.join(bin, "windows");
    const powershell = Path.join(systemRoot, "System32", "WindowsPowerShell", "v1.0");
    NodeFS.mkdirSync(powershell, { recursive: true });
    for (const command of testCase.commands) {
      const folder = windows && command === "powershell" ? powershell : bin;
      NodeFS.writeFileSync(Path.join(folder, windows ? `${command}.exe` : command), "", {
        mode: 0o755,
      });
    }
    // A POSIX PATH cannot hold a drive; the same folder is found without it.
    const env: Record<string, string> = {
      ...testCase.env,
      PATH: windows ? bin : bin.slice(2).replaceAll("\\", "/"),
      ...(windows ? { PATHEXT: ".COM;.EXE;.BAT;.CMD", SYSTEMROOT: systemRoot } : {}),
    };
    const spawned: any[] = [];
    const verbatim: any[] = [];
    const spawner = ChildProcessSpawner.make((command: any) =>
      Effect.gen(function* () {
        spawned.push({
          command: command.command,
          args: command.args,
          detached: command.options.detached ?? null,
          env: command.options.env ?? null,
        });
        const name = command.command
          .split(/[\\/]/)
          .at(-1)
          .replace(/\.exe$/, "");
        const answer = testCase.answers?.[name] ?? {};
        if (answer.error !== undefined) {
          return yield* PlatformError.systemError({
            _tag: "PermissionDenied",
            module: "ChildProcess",
            method: "spawn",
            pathOrDescriptor: [command.command, ...command.args].join(" "),
            cause: new Error(answer.error),
          });
        }
        return ChildProcessSpawner.makeHandle({
          pid: ChildProcessSpawner.ProcessId(1),
          exitCode: Effect.succeed(ChildProcessSpawner.ExitCode(answer.exitCode ?? 0)),
          isRunning: Effect.succeed(true),
          kill: () => Effect.void,
          unref: Effect.sync(() => Effect.void),
          stdin: Sink.drain,
          stdout:
            answer.stdout === undefined
              ? Stream.empty
              : Stream.make(new TextEncoder().encode(answer.stdout)),
          stderr: Stream.empty,
          all: Stream.empty,
          getInputFd: () => Sink.drain,
          getOutputFd: () => Stream.empty,
        });
      }),
    );
    const fileSystem = Layer.effect(
      FileSystem.FileSystem,
      Effect.map(FileSystem.FileSystem, (real) => ({
        ...real,
        exists: (path: string) =>
          Effect.succeed([...(testCase.files ?? []), ...(testCase.folders ?? [])].includes(path)),
        stat: (path: string) =>
          testCase.folders?.includes(path)
            ? Effect.succeed({ type: "Directory" } as any)
            : real.stat(path),
        // Nothing installed on this computer may answer.
        readDirectory: (path: string) =>
          path.startsWith(root) ? real.readDirectory(path) : Effect.succeed([]),
      })),
    ).pipe(Layer.provide(NodeServices.layer));
    const exit = yield* Effect.gen(function* () {
      const launcher = yield* ExternalLauncher.ExternalLauncher;
      return yield* launcher.launchEditor(testCase.input);
    }).pipe(
      Effect.provide(
        ExternalLauncher.layer.pipe(
          Layer.provide(
            Layer.mergeAll(
              NodeServices.layer,
              Layer.succeed(ChildProcessSpawner.ChildProcessSpawner, spawner),
              windows ? NodePath.layerWin32 : NodePath.layerPosix,
              fileSystem,
            ),
          ),
        ),
      ),
      Effect.provideService(CommandResolutionCache, new Map()),
      Effect.provideService(HostProcess.Platform, testCase.platform),
      Effect.provideService(HostProcess.Environment, env),
      Effect.provideService(HostProcess.HomeDirectory, "/Users/server"),
      Effect.provideService(SpawnExecutableResolution, (command) => command),
      Effect.provideService(WindowsVerbatimSpawn, (command, args) =>
        Effect.sync(() => void verbatim.push({ command, args })),
      ),
      Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env }))),
      Effect.exit,
    );
    const answer = Exit.isSuccess(exit)
      ? { ok: exit.value ?? null }
      : {
          error: yield* Schema.encodeUnknownEffect(ExternalLauncherError)(
            Cause.squash(exit.cause),
          ).pipe(Effect.orDie),
        };
    const text = JSON.stringify({ ...testCase, env, spawned, verbatim, ...answer })
      .replaceAll(JSON.stringify(systemRoot).slice(1, -1), "C:\\\\Windows")
      .replaceAll(JSON.stringify(bin).slice(1, -1), "C:\\\\bin")
      .replaceAll(bin.slice(2).replaceAll("\\", "/"), "/bin")
      // `~` is joined with this computer's separator.
      .replaceAll("\\\\Users\\\\server\\\\", "/Users/server/");
    return JSON.parse(text);
  });

it.live(
  "records",
  () =>
    Effect.gen(function* () {
      const recorded = [];
      for (const [index, testCase] of cases.entries())
        recorded.push(yield* record(testCase, index));
      NodeFS.writeFileSync(process.env.GOLDEN_OUT!, `${JSON.stringify(recorded, null, 1)}\n`);
      NodeFS.rmSync(root, { recursive: true });
    }) as any,
);
```
