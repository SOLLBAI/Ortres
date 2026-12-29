// @effect-diagnostics nodeBuiltinImport:off - Records what `t3 browser setup` does on made-up machines: its files and programs are all in memory.
import "./rust-golden-home.ts";

import * as NodePath from "@effect/platform-node/NodePath";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as PlatformError from "effect/PlatformError";
import * as Sink from "effect/Sink";
import * as Stream from "effect/Stream";
import * as TestConsole from "effect/testing/TestConsole";
import { Command } from "effect/cli";
import { ChildProcessSpawner } from "effect/process";
import * as NodeFS from "node:fs";

import { browserCommand } from "../src/cli/browser.ts";
import {
  APPARMOR_PROFILE,
  APPARMOR_PROFILE_PATH,
  DEBIAN_PACKAGES,
} from "../src/preview/PreviewBrowserHost.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-browser-setup-golden.ts <output.json>");

const RESTRICTION = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
const APT = "/usr/bin/apt-get";
const FONT = "fc-match --format=%{file} sans-serif";
const LOAD = `apparmor_parser -r ${APPARMOR_PROFILE_PATH}`;
const UPDATE = "apt-get update";
const INSTALL = "apt-get install -y --no-install-recommends";
const INSTALL_FONTS = `${INSTALL} fontconfig fonts-liberation`;
const browserIn = (home: string, version = "154") =>
  `${home}/tools/chrome-headless-shell/linux64/${version}/chrome-headless-shell`;
const BROWSER = browserIn("/home/me/.ortres");
const LOADER_ERROR =
  "chrome-headless-shell: error while loading shared libraries: libnss3.so: cannot open shared object file\n";

interface Given {
  readonly platform: NodeJS.Platform;
  readonly userId: number;
  readonly environment: Readonly<Record<string, string>>;
  readonly baseDir: string | null;
  readonly files: Readonly<Record<string, string>>;
  /** What a program prints, the first time and then after that. */
  readonly outputs: Readonly<Record<string, ReadonlyArray<string>>>;
  readonly exits: Readonly<Record<string, number>>;
  readonly stepErrors: Readonly<Record<string, string>>;
  readonly writeError: string | null;
}

const READY: Given = {
  platform: "linux",
  userId: 1000,
  environment: { PATH: "" },
  baseDir: null,
  files: { [BROWSER]: "", [APT]: "" },
  outputs: { [FONT]: ["/usr/share/fonts/sans.ttf"], [`${BROWSER} --version`]: ["Chrome 154\n"] },
  exits: {},
  stepErrors: {},
  writeError: null,
};
const RESTRICTED = { ...READY.files, [RESTRICTION]: "1\n" };
const SUDO = {
  userId: 0,
  environment: { PATH: "", SUDO_USER: "me" },
  outputs: { ...READY.outputs, "getent passwd me": ["me:x:1000:1000::/home/me:/bin/bash\n"] },
};
const LACKS_LIBRARIES = {
  [`${BROWSER} --version`]: [LOADER_ERROR],
  [`ldd ${BROWSER}`]: [
    "\tlibnss3.so => not found\n\tlibc.so.6 => /lib/libc.so.6\n\tlibX11.so.6 => not found\n",
  ],
};
const NO_FONT = { [FONT]: ["\n"] };
const offered = (names: ReadonlyArray<string>) =>
  Object.fromEntries(
    names.map((name) => [
      `apt-cache policy ${name}`,
      [`${name}:\n  Installed: (none)\n  Candidate: 1.2.3\n`],
    ]),
  );
const NONE_OFFERED = Object.fromEntries(
  DEBIAN_PACKAGES.flat().map((name) => [
    `apt-cache policy ${name}`,
    [`${name}:\n  Installed: (none)\n  Candidate: (none)\n`],
  ]),
);
const newNames = DEBIAN_PACKAGES.map((names) => names[0]!);
const oldNames = DEBIAN_PACKAGES.map((names) => names.at(-1)!);

const cases: Readonly<Record<string, Partial<Given>>> = {
  "another system": { platform: "darwin" },
  "nothing to do": {},
  "nothing to do, and no browser yet": { files: { [APT]: "" } },
  "a browser of a second version": {
    files: {
      [browserIn("/home/me/.ortres", "155")]: "",
      "/home/me/.ortres/tools/chrome-headless-shell/linux64/154/part": "",
    },
  },
  "the restriction is off": { files: { ...READY.files, [RESTRICTION]: "0\n" } },
  "a user with the profile on disk": {
    files: { ...RESTRICTED, [APPARMOR_PROFILE_PATH]: APPARMOR_PROFILE },
  },
  "a user with the profile on disk, and no browser yet": {
    files: { [RESTRICTION]: "1", [APPARMOR_PROFILE_PATH]: "" },
  },
  "a user without the profile": { files: RESTRICTED },
  "a user who lacks all": {
    files: RESTRICTED,
    outputs: { ...LACKS_LIBRARIES, ...NO_FONT },
  },
  "a user with a chosen folder": {
    baseDir: "/srv/my ortres",
    files: { ...RESTRICTED, [browserIn("/srv/my ortres")]: "" },
  },
  "a user with ORTRES_HOME": {
    environment: { PATH: "", ORTRES_HOME: "~/other/" },
    files: { [RESTRICTION]: "1" },
  },
  "a user with an empty ORTRES_HOME": {
    environment: { PATH: "", ORTRES_HOME: "" },
    files: RESTRICTED,
  },
  "sudo, all ready": { ...SUDO },
  "sudo writes the profile": { ...SUDO, files: RESTRICTED },
  "sudo loads an edited profile": {
    ...SUDO,
    files: { ...RESTRICTED, [APPARMOR_PROFILE_PATH]: "# edited\n" },
  },
  "sudo with a chosen folder asks for no user": {
    ...SUDO,
    baseDir: "/home/me/.ortres",
    files: RESTRICTED,
  },
  "sudo from a user that nobody knows": { ...SUDO, outputs: READY.outputs },
  "sudo from a user without a home": {
    ...SUDO,
    outputs: { ...READY.outputs, "getent passwd me": ["me:x:1000:1000:::/bin/sh\n"] },
  },
  "root itself, all ready": { userId: 0 },
  "root through its own sudo": {
    ...SUDO,
    environment: { PATH: "", SUDO_USER: "root" },
    outputs: { ...READY.outputs, "getent passwd root": ["root:x:0:0:root:/root:/bin/bash\n"] },
  },
  "root itself writes the profile": { userId: 0, files: RESTRICTED },
  "root itself without Chrome's sandbox": {
    userId: 0,
    environment: { PATH: "", ORTRES_SERVER_BROWSER_SANDBOX: "0" },
  },
  "the profile cannot be written": { ...SUDO, files: RESTRICTED, writeError: "No space left" },
  "the profile cannot be loaded": { ...SUDO, files: RESTRICTED, exits: { [LOAD]: 1 } },
  "no program to load the profile": {
    ...SUDO,
    files: RESTRICTED,
    stepErrors: { [LOAD]: "apparmor_parser not found" },
  },
  "sudo installs libraries with new names": {
    ...SUDO,
    outputs: { ...SUDO.outputs, ...LACKS_LIBRARIES, ...offered(newNames) },
  },
  "sudo installs libraries with old names": {
    ...SUDO,
    outputs: { ...SUDO.outputs, ...LACKS_LIBRARIES, ...NONE_OFFERED, ...offered(oldNames) },
  },
  "sudo installs libraries that apt does not know": {
    ...SUDO,
    outputs: { ...SUDO.outputs, ...LACKS_LIBRARIES },
  },
  "ldd lists nothing": {
    ...SUDO,
    outputs: { ...SUDO.outputs, [`${BROWSER} --version`]: [LOADER_ERROR] },
  },
  "sudo installs fonts": {
    ...SUDO,
    outputs: { ...SUDO.outputs, [FONT]: ["", "/usr/share/fonts/sans.ttf"] },
  },
  "no font even with the packages": { ...SUDO, outputs: { ...SUDO.outputs, ...NO_FONT } },
  "sudo does all of it": {
    ...SUDO,
    files: RESTRICTED,
    outputs: {
      ...SUDO.outputs,
      ...LACKS_LIBRARIES,
      ...offered(newNames),
      [FONT]: ["", "/usr/share/fonts/sans.ttf"],
    },
  },
  "root itself installs fonts": {
    userId: 0,
    outputs: { ...READY.outputs, [FONT]: ["", "/usr/share/fonts/sans.ttf"] },
  },
  "all is missing, without apt": {
    ...SUDO,
    files: { [BROWSER]: "", [RESTRICTION]: "1" },
    outputs: { ...SUDO.outputs, ...LACKS_LIBRARIES, ...NO_FONT },
  },
  "the package lists do not refresh": {
    ...SUDO,
    outputs: { ...SUDO.outputs, ...NO_FONT },
    exits: { [UPDATE]: 100 },
  },
  "the libraries do not install": {
    ...SUDO,
    outputs: { ...SUDO.outputs, ...LACKS_LIBRARIES, ...offered(newNames) },
    exits: { [`${INSTALL} ${newNames.join(" ")}`]: 100 },
  },
  "the fonts do not install": {
    ...SUDO,
    outputs: { ...SUDO.outputs, ...NO_FONT },
    exits: { [INSTALL_FONTS]: 100 },
  },
};

const HOME = "/home/me";
const EXECUTABLE = "/usr/bin/node";
const ARGUMENTS = [EXECUTABLE, "/opt/ortres/bin.mjs"];

const systemError = (method: string, description: string) =>
  PlatformError.systemError({ _tag: "Unknown", module: "Golden", method, description });

const record = Effect.fn("golden.browserSetup")(function* (name: string, partial: Partial<Given>) {
  const given: Given = { ...READY, ...partial };
  const files = new Map(Object.entries(given.files));
  const events: Array<Record<string, string>> = [];
  const did = (event: Record<string, string>) => {
    const text = JSON.stringify(event);
    const before = events.filter((done) => JSON.stringify(done) === text).length;
    events.push(event);
    return before;
  };
  // Printed lines join the other events in their order.
  let printed = 0;
  const takePrinted = Effect.gen(function* () {
    const lines = yield* TestConsole.logLines;
    for (const text of lines.slice(printed)) did({ print: String(text) });
    printed = lines.length;
  });
  const writeError = systemError("writeFileString", given.writeError ?? "");
  const stepErrors = new Map(
    Object.entries(given.stepErrors).map(([line, text]) => [line, systemError("spawn", text)]),
  );

  const fileSystem = FileSystem.makeNoop({
    exists: (path) => Effect.succeed(files.has(path)),
    readFileString: (path) =>
      files.has(path)
        ? Effect.succeed(files.get(path)!)
        : Effect.fail(systemError("readFileString", path)),
    readDirectory: (folder) => {
      const names = [...files.keys()].flatMap((path) =>
        path.startsWith(`${folder}/`) ? [path.slice(folder.length + 1).split("/")[0]!] : [],
      );
      return names.length === 0
        ? Effect.fail(systemError("readDirectory", folder))
        : Effect.succeed([...new Set(names)].sort());
    },
    writeFileString: Effect.fn("golden.writeFileString")(function* (path, content) {
      yield* takePrinted;
      did({ write: path });
      if (given.writeError !== null) return yield* writeError;
      files.set(path, content);
    }),
  });
  const spawner = ChildProcessSpawner.make((command) =>
    Effect.gen(function* () {
      yield* takePrinted;
      const {
        command: program,
        args,
        options,
      } = command as unknown as {
        readonly command: string;
        readonly args: ReadonlyArray<string>;
        readonly options: { readonly stdin?: unknown; readonly stderr?: unknown };
      };
      const line = [program, ...args].join(" ");
      const what =
        options.stdin === "inherit" ? "step" : options.stderr === "ignore" ? "read" : "readAll";
      const before = did({ [what]: line });
      const error = stepErrors.get(line);
      if (error !== undefined) return yield* error;
      const answers = given.outputs[line] ?? [""];
      const output = Stream.make(new TextEncoder().encode(answers[before] ?? answers.at(-1)!));
      return ChildProcessSpawner.makeHandle({
        pid: ChildProcessSpawner.ProcessId(1),
        exitCode: Effect.succeed(ChildProcessSpawner.ExitCode(given.exits[line] ?? 0)),
        isRunning: Effect.succeed(false),
        kill: () => Effect.void,
        unref: Effect.succeed(Effect.void),
        stdin: Sink.drain,
        stdout: output,
        stderr: Stream.empty,
        all: output,
        getInputFd: () => Sink.drain,
        getOutputFd: () => Stream.empty,
      });
    }),
  );

  const args = given.baseDir === null ? [] : ["--base-dir", given.baseDir];
  const exit = yield* Command.runWith(browserCommand, { version: "0.0.0" })([
    "setup",
    ...args,
  ]).pipe(
    // The command is for Linux, wherever it is recorded.
    Effect.provide(NodePath.layerPosix),
    Effect.provideService(HostProcess.Platform, given.platform),
    Effect.provideService(HostProcess.UserId, given.userId),
    Effect.provideService(HostProcess.Environment, given.environment),
    Effect.provideService(HostProcess.HomeDirectory, HOME),
    Effect.provideService(HostProcess.WorkingDirectory, HOME),
    Effect.provideService(HostProcess.ExecutablePath, EXECUTABLE),
    Effect.provideService(HostProcess.Arguments, ARGUMENTS),
    Effect.provideService(HostProcess.IsExecutable, false),
    Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
    Effect.provideService(FileSystem.FileSystem, fileSystem),
    Effect.exit,
  );
  yield* takePrinted;
  const failure = Exit.isFailure(exit) ? Cause.squash(exit.cause) : null;
  if (failure !== null && !(failure instanceof Error && failure.name === "BrowserSetupStepError")) {
    throw failure;
  }
  return {
    name,
    given: {
      ...given,
      writeError: given.writeError === null ? null : writeError.message,
      stepErrors: Object.fromEntries([...stepErrors].map(([line, error]) => [line, String(error)])),
    },
    events,
    error: failure === null ? null : failure.message,
    profile: files.get(APPARMOR_PROFILE_PATH) ?? null,
  };
});

const recorded = await Effect.runPromise(
  Effect.forEach(Object.entries(cases), ([name, given]) =>
    record(name, given).pipe(
      Effect.provide(Layer.mergeAll(NodeServices.layer, Layer.fresh(TestConsole.layer))),
    ),
  ),
);
const golden = {
  executablePath: EXECUTABLE,
  arguments: ARGUMENTS,
  homeDirectory: HOME,
  cases: recorded,
};
NodeFS.writeFileSync(target, `${JSON.stringify(golden, null, 2)}\n`);
