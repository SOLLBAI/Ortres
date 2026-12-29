// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real t3 commands print, for those of ortresd.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-command-line-golden.ts <output.json>");
const output = NodePath.resolve(target);
const entry = NodePath.resolve(import.meta.dirname, "../src/bin.ts");
const PARALLEL = 8;

interface Result {
  readonly code: number | null;
  readonly stdout: string;
  readonly stderr: string;
}

const run = (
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

const makeFolder = (name: string): string => {
  const folder = requireGoldenPath(NodePath.join(goldenHome, name));
  for (const made of ["home", "app", "lib", "docs"]) {
    NodeFS.mkdirSync(NodePath.join(folder, made), { recursive: true });
  }
  return folder;
};

/** Node logs the migrations of a new database, which would be in what a command prints. */
const makeDatabase = async (folder: string) => {
  const made = await run(["auth", "session", "list"], folder);
  if (made.code !== 0) throw new Error(made.stdout);
};

/** What differs from run to run. The test does the same to what ortresd prints. */
const plain = (text: string, folder: string): string =>
  text
    .replaceAll("\r\n", "\n")
    .replaceAll(folder, "$")
    .replace(/\$[\\/][^\s'.)]*/gu, (path) => path.replaceAll("\\", "/"))
    .replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/gu, "<time>")
    .replace(/[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}/gu, "<id>")
    .replace(/(Token: |"token": "|"credential": "|#token=)[^\s"]+/gu, "$1<token>")
    .replace(/^[\w.-]{60,}$/gmu, "<token>");

/** The message that Node logs before its stack, or the last one that Effect's frame shows. */
const messageOf = ({ stdout, stderr }: Result): string => {
  const logged = /^\[[\d:.]+\] ERROR \(#\d+\): \w+: ([\s\S]*?)\n\s+at /mu.exec(stdout);
  const message = logged?.[1] ?? /ERROR\n {2}([\s\S]*?)\n*$/u.exec(stderr)?.[1];
  if (message === undefined) throw new Error(`No message in:\n${stdout}\n${stderr}`);
  return message;
};

/** None of these gets as far as doing anything. */
const parsed: ReadonlyArray<ReadonlyArray<string>> = [
  ...[
    ["serve"],
    ["start"],
    ["pair"],
    ["auth"],
    ["auth", "pairing"],
    ["auth", "pairing", "create"],
    ["auth", "pairing", "list"],
    ["auth", "pairing", "revoke"],
    ["auth", "session"],
    ["auth", "session", "issue"],
    ["auth", "session", "list"],
    ["auth", "session", "revoke"],
    ["project"],
    ["project", "add"],
    ["project", "remove"],
    ["project", "rename"],
    ["status"],
    ["triage"],
  ].map((path) => [...path, "--help"]),
  ["auth"],
  ["project"],
  ["auth", "pairing"],
  ["status", "-h"],
  ["status", "--version"],
  ["status", "-v"],
  ["status", "--nope", "--help"],
  ["status", "--nope", "-v"],
  ["status", "--nope"],
  ["status", "--jsn"],
  ["status", "-j"],
  ["status", "-xy=1"],
  ["status", "--json=maybe"],
  ["status", "--json", "extra"],
  ["status", "one", "two"],
  ["status", "--", "--json"],
  ["status", "--no-json=true"],
  ["status", "--no-json", "false"],
  ["status", "--json", "--no-json"],
  ["status", "--base-dir"],
  ["status", "--base-dir", "a", "--base-dir=b"],
  ["status", "--log-level", "loud"],
  ["status", "--log-level"],
  ["status", "--log-level", "--nope"],
  ["auth", "pairng", "list"],
  ["auth", "pairing", "lst"],
  ["auth", "pairing", "create", "--scope"],
  ["auth", "pairing", "create", "--scope", "everything"],
  ["auth", "pairing", "create", "--scope=access:read", "--scope=x"],
  ["auth", "pairing", "create", "--ttl", "soon"],
  ["auth", "pairing", "create", "--ttl="],
  ["auth", "pairing", "create", "--ttl", "-5m"],
  ["auth", "pairing", "create", "--ttl", "5 parsecs"],
  ["auth", "pairing", "create", "--base-url", "nowhere"],
  ["auth", "pairing", "create", "--base-url", "ftp://example.test"],
  ["auth", "pairing", "create", "--lable", "x"],
  ["auth", "pairing", "create", "--dev-url", "nowhere"],
  ["auth", "pairing", "revoke"],
  ["auth", "pairing", "revoke", "  "],
  ["auth", "session", "revoke", ""],
  ["auth", "session", "revoke", "a", "b", "c"],
  ["project", "add"],
  ["project", "rename", "one"],
  ["project", "remove", "one", "--forse"],
  ["triage", "--agent", "other"],
  ["triage", "--agent"],
  ["pair", "--tailscale-serve-port", "0"],
  ["pair", "--tailscale-serve-port", "70000"],
  ["pair", "--tailscale-serve-port", "1.5"],
  ["pair", "--tailscale-serve-port", "x"],
  ["pair", "--tailscale-serve-port"],
  ["serve", "--port", "-1"],
  ["serve", "--port", "65536"],
  ["serve", "--mode", "other"],
  ["serve", "--auto-bootstrap-project-from-cwd"],
  ["serve", "a", "b"],
  ["serve", "--bootstrap-fd", "x"],
  ["start", "--lan=2"],
  ["start", "\u0007bell", "\u001b[31mred"],
];

interface Step {
  readonly args: ReadonlyArray<string>;
  /** Keeps the first id that it prints, for `{name}` in the steps after it. */
  readonly keep?: string;
}

/** Each list has one home without a server. */
const steps: Readonly<Record<string, ReadonlyArray<Step>>> = {
  pairing: [
    { args: ["auth", "pairing", "list"] },
    { args: ["auth", "pairing", "list", "--json"] },
    { args: ["auth", "pairing", "create"], keep: "first" },
    {
      args: [
        "auth",
        "pairing",
        "create",
        "--label",
        "My phone",
        "--ttl",
        "15 minutes",
        "--scope",
        "access:read",
        "--scope=orchestration:read",
        "--scope",
        "access:read",
        "--base-url",
        "https://example.test:8443/deep/path?token=old&x=1#y",
      ],
      keep: "second",
    },
    { args: ["auth", "pairing", "list"] },
    { args: ["auth", "pairing", "revoke", " {first} "] },
    { args: ["auth", "pairing", "revoke", "{first}"] },
    { args: ["auth", "pairing", "list", "--json"] },
    { args: ["auth", "pairing", "create", "--json", "--label", ""] },
    { args: ["auth", "pairing", "create", "--json", "--base-url", "http://127.0.0.1:1"] },
  ],
  session: [
    { args: ["auth", "session", "list"] },
    { args: ["auth", "session", "issue"], keep: "first" },
    {
      args: [
        "auth",
        "session",
        "issue",
        "--json",
        "--label",
        "Bot",
        "--subject",
        "build",
        "--ttl",
        "1h",
        "--scope",
        "orchestration:read",
      ],
    },
    { args: ["auth", "session", "issue", "--token-only", "--json"] },
    { args: ["auth", "session", "revoke", "{first}"] },
    { args: ["auth", "session", "revoke", "{first}"] },
    { args: ["auth", "session", "list"] },
    { args: ["auth", "session", "list", "--json"] },
  ],
  project: [
    { args: ["project", "remove", "app"] },
    { args: ["project", "add", "missing"] },
    { args: ["project", "add", "app", "--title", "  "] },
    { args: ["project", "add", "app"], keep: "app" },
    { args: ["project", "add", "$/app/"] },
    { args: ["project", "rename", "app", " Shop "] },
    { args: ["project", "rename", "{app}", "Shop"] },
    { args: ["project", "rename", "{app}", " "] },
    { args: ["project", "rename", " ", "x"] },
    { args: ["project", "add", "lib", "--title", "Library", "--track", "docs", "--track=docs"] },
    { args: ["project", "remove", "lib"] },
    { args: ["project", "add", "lib", "--track", "docs", "--track=app"] },
    { args: ["project", "remove", "{app}", "--force"] },
    { args: ["project", "remove", "{app}"] },
  ],
};

const recordSteps = async (name: string, list: ReadonlyArray<Step>) => {
  const folder = makeFolder(name);
  await makeDatabase(folder);
  const kept: Record<string, string> = {};
  const recorded = [];
  for (const { args, keep } of list) {
    const given = args.map((arg) =>
      arg.replace(/\{(\w+)\}/u, (_, id: string) => kept[id] ?? id).replace("$", folder),
    );
    const result = await run(given, folder);
    const id = /[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}/u.exec(result.stdout)?.[0];
    if (keep !== undefined && id !== undefined) kept[keep] = id;
    recorded.push({
      args,
      ...(keep === undefined ? {} : { keep }),
      ...(result.code === 0
        ? { stdout: plain(result.stdout, folder) }
        : { message: plain(messageOf(result), folder) }),
    });
  }
  return [name, recorded] as const;
};

/** A server that only says what it is. */
const recordPair = async () => {
  let protocol = 2;
  const server = NodeHttp.createServer((request, response) => {
    if (request.url !== "/.well-known/t3/environment") {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { "content-type": "application/json" }).end(
      JSON.stringify({
        environmentId: "environment-1",
        label: "Test machine",
        platform: { os: "linux", arch: "x64" },
        serverVersion: "9.8.7",
        orchestrationProtocolVersion: protocol,
        capabilities: { repositoryIdentity: true },
      }),
    );
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("No port");
  const folder = makeFolder("pair");
  const base = ["--base-dir", NodePath.join(folder, "home")];
  try {
    const none = messageOf(await run(["pair", ...base], folder));
    await makeDatabase(folder);
    const state = NodePath.join(folder, "home", "userdata", "server-runtime.json");
    NodeFS.mkdirSync(NodePath.dirname(state), { recursive: true });
    NodeFS.writeFileSync(
      state,
      JSON.stringify({
        version: 1,
        pid: process.pid,
        port: address.port,
        origin: `http://127.0.0.1:${address.port}`,
        startedAt: "2026-01-01T00:00:00.000Z",
      }),
    );
    const paired = await run(["pair", ...base], folder);
    if (paired.code !== 0) throw new Error(messageOf(paired));
    protocol = 3;
    const other = messageOf(await run(["pair"], folder));
    return { none: plain(none, folder), paired: paired.stdout.replaceAll("\r\n", "\n"), other };
  } finally {
    server.close();
  }
};

/** No agent can be found, so none is started. */
const recordTriage = async () => {
  const folder = makeFolder("triage");
  const found = await run(["triage"], folder, {
    PATH: "",
    Path: "",
    LOCALAPPDATA: folder,
    APPDATA: folder,
  });
  if (found.code !== 0 || !found.stdout.startsWith("No supported agent CLI")) {
    throw new Error(`An agent was found:\n${found.stdout}`);
  }
  const missing = await run(["triage", "--agent", "antigravity"], folder, {
    PATH: "",
    Path: "",
    LOCALAPPDATA: folder,
    APPDATA: folder,
  });
  return {
    none: plain(found.stdout, folder).replace(/triage\/[^/]+\//gu, "triage/<session>/"),
    missing: messageOf(missing),
  };
};

const recordParsed = async () => {
  const folder = makeFolder("parsed");
  const recorded: Array<unknown> = [];
  const left = [...parsed.entries()];
  const work = async () => {
    for (let next = left.shift(); next !== undefined; next = left.shift()) {
      const [index, args] = next;
      const { code, stdout, stderr } = await run(args, folder);
      if (code !== 0 && !/ERRORS?\n/u.test(stderr)) throw new Error(`${args.join(" ")} ran`);
      recorded[index] = { args, code, stdout, stderr };
    }
  };
  await Promise.all(Array.from({ length: PARALLEL }, work));
  return recorded;
};

const [recordedParsed, pair, triage, ...recordedSteps] = await Promise.all([
  recordParsed(),
  recordPair(),
  recordTriage(),
  ...Object.entries(steps).map(([name, list]) => recordSteps(name, list)),
]);
const golden = { parsed: recordedParsed, steps: Object.fromEntries(recordedSteps), pair, triage };
const text = JSON.stringify(golden, null, 1);
if (text.includes(goldenHome) || text.includes(JSON.stringify(goldenHome).slice(1, -1))) {
  throw new Error("The temporary home is in the recording");
}
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${text}\n`);
console.log(`Recorded ${recordedParsed.length} command lines`);
