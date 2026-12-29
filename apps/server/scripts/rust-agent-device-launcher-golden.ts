// @effect-diagnostics nodeBuiltinImport:off processEnv:off globalConsole:off - A recorder: it runs the real launcher with a made-up program.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";

interface Case {
  readonly name: string;
  readonly args: ReadonlyArray<string>;
  /** Without it, the platform, the device, the config file and the session. */
  readonly bound?: ReadonlyArray<string>;
  /** `daemonBaseUrl` in the config file. */
  readonly url?: string;
  /** The program is not there. */
  readonly missing?: boolean;
}

const rust = NodePath.resolve(import.meta.dirname, "../../../rust");
const folder = NodePath.join(rust, "fixtures/golden/agent-device-launcher");
const cases = JSON.parse(
  NodeFS.readFileSync(NodePath.join(folder, "cases.json"), "utf8"),
) as ReadonlyArray<Case>;

// ortresd writes the launcher that Node runs, so its template is the only copy.
const shim = NodeFS.readFileSync(
  NodePath.join(rust, "crates/ortresd/src/device/agent_device_shim.rs"),
  "utf8",
).replaceAll("\r\n", "\n");
const between = (start: string, end: string) => {
  const from = shim.indexOf(start);
  const to = shim.indexOf(end, from + start.length);
  if (from < 0 || to < 0) throw new Error(`Not in the launcher's source: ${start}`);
  return shim.slice(from + start.length, to);
};
const template = between('r#"', '"#,');
const flags = between("VALUE_FLAGS: [&str; 141] = [", "];").match(/"[^"]+"/g) ?? [];
const stale = between("STALE_RUNTIME: &str = ", ";\n");

const config = NodePath.join(goldenHome, "config.json");
const entry = NodePath.join(goldenHome, "entry.mjs");
const launcher = NodePath.join(goldenHome, "launcher.mjs");
NodeFS.writeFileSync(entry, "console.log(JSON.stringify(process.argv.slice(2)));\n");

const listen = async () => {
  const server = NodeNet.createServer((socket) => socket.destroy());
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { server, port: String((server.address() as NodeNet.AddressInfo).port) };
};
const open = await listen();
const gone = await listen();
await new Promise((resolve) => gone.server.close(resolve));

const fill = (text: string) =>
  text
    .replaceAll("$open", open.port)
    .replaceAll("$closed", gone.port)
    .replaceAll("$config", config);
const mask = (text: string) =>
  text
    .replaceAll(config, "$config")
    .replaceAll(`:${open.port}`, ":$open")
    .replaceAll(`:${gone.port}`, ":$closed");

const BOUND = ["--platform", "ios", "--udid", "phone", "--config", "$config", "--session", "s"];

const record = async (one: Case) => {
  const values: Readonly<Record<string, string>> = {
    entry: JSON.stringify(one.missing ? NodePath.join(goldenHome, "gone.mjs") : entry),
    bound: JSON.stringify((one.bound ?? BOUND).map(fill)),
    valued: `[${flags.join(",")}]`,
    stale,
    node: JSON.stringify(process.execPath),
  };
  const source = template.replace(/\{\{|\}\}|\{(\w+)\}/g, (found, name?: string) =>
    name === undefined ? found.charAt(0) : (values[name] ?? found),
  );
  NodeFS.writeFileSync(launcher, source);
  NodeFS.writeFileSync(config, JSON.stringify({ daemonBaseUrl: fill(one.url ?? "") }));
  const child = NodeChildProcess.spawn(process.execPath, [launcher, ...one.args.map(fill)], {
    cwd: goldenHome,
    stdio: ["ignore", "pipe", "pipe"],
  });
  let [stdout, stderr] = ["", ""];
  child.stdout.on("data", (chunk) => (stdout += String(chunk)));
  child.stderr.on("data", (chunk) => (stderr += String(chunk)));
  const code = await new Promise((resolve) => child.on("close", resolve));
  const started = stdout === "" ? undefined : (JSON.parse(stdout) as ReadonlyArray<string>);
  return { name: one.name, code, started: started?.map(mask), refused: mask(stderr.trimEnd()) };
};

const recorded: Array<unknown> = [];
for (const one of cases) recorded.push(await record(one));
open.server.close();
NodeFS.writeFileSync(
  NodePath.join(folder, "node.json"),
  `${JSON.stringify(recorded, undefined, 2)}\n`,
);
console.log(`Recorded ${recorded.length} cases.`);
