// @effect-diagnostics nodeBuiltinImport:off - Records `t3 __ssh-helper` for rust/crates/ortresd/src/command_line/ssh_helper.rs.
import "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { makeFolder, run, writeGolden } from "./rust-command-line-recorder.ts";

const [path] = process.argv.slice(2);
if (path === undefined) throw new Error("Name the file to write");

const running = { pid: "<self>", port: 3773, origin: "http://127.0.0.1:3773" };
const runtimePort: ReadonlyArray<unknown> = [
  running,
  { ...running, origin: "http://localhost:3773" },
  { ...running, origin: "https://127.0.0.1:3773" },
  { ...running, origin: "http://192.0.2.1:3773" },
  { ...running, origin: "nowhere" },
  { ...running, origin: undefined },
  { ...running, port: 37.5 },
  { ...running, port: undefined },
  { ...running, pid: 0 },
  { ...running, pid: -1 },
  { ...running, pid: 2 ** 31 - 2 },
  [],
];
const keepServer: ReadonlyArray<unknown> = [
  { pid: 4242, serverVersion: "999.0.0" },
  { pid: 4242, serverVersion: "0.0.1" },
  { pid: 4243, serverVersion: "999.0.0" },
  { pid: 4242, serverVersion: "latest" },
  { pid: 4242 },
  { pid: "4242", serverVersion: "999.0.0" },
];

const folder = makeFolder("ssh-helper");
const cases = [
  ...runtimePort.map((runtime) => ({ words: ["runtime-port"], runtime, after: [] })),
  ...keepServer.map((runtime) => ({ words: ["keep-server"], runtime, after: ["4242"] })),
  { words: ["update-remaining"], runtime: { startedAt: 0, expiresAt: 1 }, after: [] },
];
const recorded: Array<unknown> = [];
for (const [index, { words, runtime, after }] of cases.entries()) {
  const file = NodePath.join(folder, `${index}.json`);
  const text = JSON.stringify(runtime);
  NodeFS.writeFileSync(file, text.replace('"<self>"', String(process.pid)));
  const { code, stdout } = await run(["__ssh-helper", ...words, file, ...after], folder);
  recorded.push({
    args: [...words, "<file>", ...after],
    file: text,
    code,
    stdout: stdout.replace(new RegExp(`^${process.pid} `, "u"), "<self> "),
  });
}
writeGolden(path, { cases: recorded });
