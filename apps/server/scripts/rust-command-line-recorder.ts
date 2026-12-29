// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - What the recorders of the t3 commands share.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const entry = NodePath.resolve(import.meta.dirname, "../src/bin.ts");
const PARALLEL = 8;

export interface Result {
  readonly code: number | null;
  readonly stdout: string;
  readonly stderr: string;
}

export const run = (
  args: ReadonlyArray<string>,
  folder: string,
  env: Readonly<Record<string, string>> = {},
): Promise<Result> =>
  new Promise((resolve, reject) => {
    const child = NodeChildProcess.spawn(process.execPath, ["--no-warnings", entry, ...args], {
      cwd: requireGoldenPath(folder),
      env: { ...process.env, ORTRES_HOME: NodePath.join(folder, "home"), NO_COLOR: "1", ...env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    const texts = { stdout: "", stderr: "" };
    child.stdout.setEncoding("utf8").on("data", (text: string) => (texts.stdout += text));
    child.stderr.setEncoding("utf8").on("data", (text: string) => (texts.stderr += text));
    child.once("error", reject);
    child.once("close", (code) => resolve({ code, ...texts }));
  });

export const makeFolder = (name: string): string => {
  const folder = requireGoldenPath(NodePath.join(goldenHome, name));
  for (const made of ["home", "app", "lib", "docs"]) {
    NodeFS.mkdirSync(NodePath.join(folder, made), { recursive: true });
  }
  return folder;
};

/** Node logs the migrations of a new database, which would be in what a command prints. */
export const makeDatabase = async (folder: string) => {
  const made = await run(["auth", "session", "list"], folder);
  if (made.code !== 0) throw new Error(made.stdout);
};

/** What differs from run to run. The test does the same to what ortresd prints. */
export const plain = (text: string, folder: string): string =>
  text
    .replaceAll("\r\n", "\n")
    .replaceAll(folder, "$")
    .replaceAll(JSON.stringify(folder).slice(1, -1), "$")
    .replace(/\$[\\/][^\s'.)]*/gu, (path) => path.replace(/\\+/gu, "/"))
    .replace(/(?:[\dA-F]{2}:){31}[\dA-F]{2}/gu, "<sha256>")
    .replace(/mtls-[\da-f]{12}/gu, "<client>")
    .replace(/(Serial: +|"serialNumber":")[\dA-F]+/gu, "$1<serial>")
    // The names and addresses of this machine.
    .replace(/(Server SANs: +|"sans":\[)[^\n\]]+/gu, "$1<sans>")
    .replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/gu, "<time>")
    .replace(/[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}/gu, "<id>")
    .replace(/(Token: |"token": "|"credential": "|#token=)[^\s"]+/gu, "$1<token>")
    .replace(/^[\w.-]{60,}$/gmu, "<token>");

/** The message that Node logs before its stack, or the last one that Effect's frame shows. */
export const messageOf = ({ stdout, stderr }: Result): string => {
  const logged = /^\[[\d:.]+\] ERROR \(#\d+\): \w+: ([\s\S]*?)\n\s+at /mu.exec(stdout);
  const message = logged?.[1] ?? /ERROR\n {2}([\s\S]*?)\n*$/u.exec(stderr)?.[1];
  if (message === undefined) throw new Error(`No message in:\n${stdout}\n${stderr}`);
  return message;
};

/** Help and refusals. It fails for a command line that gets as far as running. */
export const recordParsed = async (
  parsed: ReadonlyArray<ReadonlyArray<string>>,
  env: Readonly<Record<string, string>> = {},
) => {
  const folder = makeFolder("parsed");
  const recorded: Array<unknown> = [];
  const left = [...parsed.entries()];
  const work = async () => {
    for (let next = left.shift(); next !== undefined; next = left.shift()) {
      const [index, args] = next;
      const { code, stdout, stderr } = await run(args, folder, env);
      if (code !== 0 && !/ERRORS?\n/u.test(stderr)) throw new Error(`${args.join(" ")} ran`);
      recorded[index] = { args, code, stdout, stderr };
    }
  };
  await Promise.all(Array.from({ length: PARALLEL }, work));
  return recorded;
};

/** Refuses a recording that names the temporary home. */
export const writeGolden = (path: string, golden: unknown) => {
  const text = JSON.stringify(golden, null, 1);
  if (text.includes(goldenHome) || text.includes(JSON.stringify(goldenHome).slice(1, -1))) {
    throw new Error("The temporary home is in the recording");
  }
  NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
  NodeFS.writeFileSync(path, `${text}\n`);
};
