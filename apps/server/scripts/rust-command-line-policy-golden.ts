// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real t3 policy commands print and write.
import "./rust-golden-home.ts";
import {
  makeFolder,
  messageOf,
  plain,
  recordParsed,
  run,
  writeGolden,
} from "./rust-command-line-recorder.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const [target] = process.argv.slice(2);
if (target === undefined)
  throw new Error("Usage: rust-command-line-policy-golden.ts <output.json>");
const output = NodePath.resolve(target);

interface Case {
  /** Written to `user/policy.json` before the command. */
  readonly policy?: unknown;
  /** The record of a server in this home. `{pid}` is a process that runs. */
  readonly server?: Readonly<Record<string, unknown>>;
  readonly args: ReadonlyArray<string>;
}

const full = {
  limits: {
    updates: { mode: "off", allowNightly: false },
    providers: {
      allowedDrivers: ["codex", "claudeAgent"],
      instances: { claudeAgent: { locked: true, environment: [{ name: "A", value: "<1> & 2" }] } },
    },
    clients: ["desktop", "local-browser"],
    maxRuntimeMode: "auto-accept-edits",
    connect: false,
  },
  settings: {
    enableAgentBrowserAccess: { value: false, locked: true },
    enableProviderUpdateChecks: { value: true, locked: false },
  },
  supportUrl: "https://help.example.com/ortres?a=1&b=2",
  organization: ' Example "Corp" ',
  schemaVersion: 1,
};
const small = { schemaVersion: 1, organization: "Small Corp" };
const server = {
  version: 1,
  pid: "{pid}",
  port: 4888,
  origin: "http://127.0.0.1:4888",
  startedAt: "2026-01-01T00:00:00.000Z",
};
const loaded = { source: "/etc/policy.json", organization: "Other Corp", fingerprint: "abc" };
const check = ["policy", "check", "~/policy.json"];
const templates = ["policy", "templates", "$/app/made"];

const cases: ReadonlyArray<Case> = [
  { args: check },
  { policy: small, args: check },
  { policy: full, args: check },
  { policy: full, args: ["policy", "check", "$/user/policy.json"] },
  { policy: { ...small, limits: {}, settings: {} }, args: check },
  { policy: { ...small, more: 1 }, args: check },
  { policy: { ...small, settings: { nothing: { value: 1, locked: true } } }, args: check },
  { policy: "{", args: check },
  { args: ["policy", "settings"] },
  { args: templates },
  { policy: full, args: [...templates, "--policy", "~/policy.json"] },
  { args: [...templates, "--policy", "~/policy.json"] },
  {
    policy: { ...small, settings: { defaultModelSelection: { value: null, locked: true } } },
    args: [...templates, "--policy", "~/policy.json"],
  },
  { args: ["policy", "show"] },
  { server: { ...server, pid: 2 ** 30 }, args: ["policy", "show"] },
  { server, args: ["policy", "show"] },
  { server: { ...server, managedPolicy: null }, args: ["policy", "show"] },
  { server: { ...server, managedPolicy: loaded }, args: ["policy", "show"] },
];

const record = async ({ policy, server: running, args }: Case, index: number) => {
  const folder = makeFolder(`case-${index}`);
  const user = NodePath.join(folder, "user");
  NodeFS.mkdirSync(user);
  if (policy !== undefined) {
    const text = typeof policy === "string" ? policy : JSON.stringify(policy);
    NodeFS.writeFileSync(NodePath.join(user, "policy.json"), text);
  }
  if (running !== undefined) {
    const state = NodePath.join(folder, "home", "userdata");
    NodeFS.mkdirSync(state, { recursive: true });
    const text = JSON.stringify(running).replace('"{pid}"', String(process.pid));
    NodeFS.writeFileSync(NodePath.join(state, "server-runtime.json"), text);
  }
  const given = args.map((arg) => arg.replace("$", folder));
  const result = await run(given, folder, { HOME: user, USERPROFILE: user });
  const made: Record<string, string> = {};
  for (const name of [
    "windows/t3code.admx",
    "windows/en-US/t3code.adml",
    "macos/t3code.mobileconfig",
  ]) {
    const path = NodePath.join(folder, "app", "made", name);
    if (NodeFS.existsSync(path)) made[name] = plain(NodeFS.readFileSync(path, "utf8"), folder);
  }
  const shown = (text: string) => plain(text, folder).replaceAll(`pid ${process.pid}`, "pid {pid}");
  return {
    ...(policy === undefined ? {} : { policy }),
    ...(running === undefined ? {} : { server: running }),
    args,
    ...(result.code === 0
      ? { stdout: shown(result.stdout) }
      : { message: shown(messageOf(result)) }),
    made,
  };
};

const parsed = await recordParsed([
  ["policy", "--help"],
  ["policy", "show", "--help"],
  ["policy", "check", "--help"],
  ["policy", "settings", "--help"],
  ["policy", "templates", "--help"],
  ["policy"],
  ["policy", "shows"],
  ["policy", "check"],
  ["policy", "templates"],
  ["policy", "settings", "x"],
]);
const recorded = [];
for (const [index, one] of cases.entries()) recorded.push(await record(one, index));
writeGolden(output, { parsed, cases: recorded });
console.log(`Recorded ${recorded.length} cases`);
