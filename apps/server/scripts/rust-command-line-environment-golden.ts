// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real t3 environment commands print, with made-up environments on this machine.
import "./rust-golden-home.ts";
import {
  makeDatabase,
  makeFolder,
  messageOf,
  plain,
  recordParsed,
  run,
  writeGolden,
} from "./rust-command-line-recorder.ts";

import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

const [target] = process.argv.slice(2);
if (target === undefined) {
  throw new Error("Usage: rust-command-line-environment-golden.ts <output.json>");
}
const output = NodePath.resolve(target);

const linkable = { repositoryIdentity: true, mcpModeLimitHeader: true, linkFence: true };
/** What answers at each address. Nothing does at `gone`, and `page` is some other server. */
const machines = {
  one: { environmentId: "environment-1", label: "VM 1", capabilities: linkable },
  moved: { environmentId: "environment-1", label: "VM 1", capabilities: linkable },
  two: { environmentId: "environment-2", label: "VM 2", capabilities: linkable },
  own: { environmentId: "environment-own", label: "Here", capabilities: linkable },
  old: { environmentId: "environment-old", label: "Old", capabilities: {} },
  page: null,
  gone: undefined,
};
type Machine = keyof typeof machines;
const names = Object.keys(machines) as ReadonlyArray<Machine>;
/** The only pairing code that these take, any number of times. */
const CODE = "GOOD-CODE";
const LINK_LIFE_SECONDS = 2_592_000;

interface Step {
  /** Written before the command. */
  readonly files?: Readonly<Record<string, string>>;
  /** Machines that no longer answer. */
  readonly stop?: ReadonlyArray<Machine>;
  readonly args: ReadonlyArray<string>;
}

const link = (...rest: ReadonlyArray<string>) => ["environment", "link", ...rest];
const settings = "home/userdata/settings.json";
const flows: Readonly<Record<string, ReadonlyArray<Step>>> = {
  off: [
    { args: ["environment", "list"] },
    { args: ["environment", "list", "--json"] },
    { args: ["environment", "unlink", "environment-1"] },
    {
      files: { [settings]: '{"linkedEnvironmentsEnabled":false}' },
      args: link("{one}", "--pairing-code", CODE),
    },
    { files: { "fleet.txt": `{one} ${CODE}\n` }, args: link("--from", "fleet.txt") },
    { args: ["environment", "list"] },
  ],
  usage: [
    { args: link() },
    { args: link("{one}") },
    { args: link("--pairing-code", CODE) },
    { files: { "fleet.txt": "# none\n\n" }, args: link("--from", "fleet.txt") },
    { args: link("--from", "-") },
    { args: link("--from", "none.txt") },
    { args: link("--from", "fleet.txt", "{one}") },
    { args: link("--from", "fleet.txt", "--url", "{one}") },
    { args: link("--from", "fleet.txt", "--pairing-code", CODE) },
  ],
  one: [
    {
      files: {
        [settings]: '{"linkedEnvironmentsEnabled":true}',
        "home/userdata/environment-id": "environment-own\n",
      },
      args: link("{one}", "--pairing-code", "BAD-CODE"),
    },
    { args: link("{one}/pair?x=1", "--pairing-code", CODE) },
    { args: ["environment", "list"] },
    { args: ["environment", "list", "--json"] },
    { args: link("{one}", "--url", "{moved}", "--access", "full-access", "--pairing-code", CODE) },
    { args: ["environment", "list"] },
    { args: link("{two}", "--pairing-code", CODE, "--access=read-only") },
    { args: ["environment", "list", "--json"] },
    { args: link("{own}", "--pairing-code", CODE) },
    { args: link("{old}", "--pairing-code", CODE) },
    { args: link("{page}", "--pairing-code", CODE) },
    { args: link("{gone}", "--pairing-code", CODE) },
    { args: link("", "--pairing-code", CODE) },
    { args: link("ftp://a:b@files.example", "--pairing-code", CODE) },
    { args: link("http://a:b@192.168.1.20:3773", "--pairing-code", CODE) },
    { args: ["environment", "unlink", "environment-1"] },
    { args: ["environment", "unlink", "environment-1"] },
    { stop: ["two"], args: ["environment", "list"] },
    { args: ["environment", "unlink", "environment-2"] },
    { args: ["environment", "list"] },
  ],
  moved: [
    {
      files: { [settings]: '{"linkedEnvironmentsEnabled":true}' },
      args: link("{one}", "--pairing-code", CODE),
    },
    { args: link("{moved}", "--pairing-code", CODE) },
  ],
  batch: [
    {
      files: {
        [settings]: '{"linkedEnvironmentsEnabled":true}',
        "fleet.txt": `\uFEFF# fleet\r\n{one} ${CODE}\r\n\r\n{two}\tBAD-CODE\n  {page}   ${CODE}  \n{gone} ${CODE}\n{old} ${CODE}\n{two}\n{two} a b\nftp://alice:hunter2@files.example/?token=s3cret some-code\n`,
      },
      args: link("--from", "$/fleet.txt", "--access", "auto"),
    },
    {
      files: { "user/again.txt": `{moved} never-asked\n{two}/?token=s3cret ${CODE}` },
      args: link("--from", "~/again.txt"),
    },
    { args: ["environment", "list"] },
  ],
};

const descriptorOf = (machine: object) => ({
  ...machine,
  platform: { os: "linux", arch: "x64" },
  serverVersion: "0.0.0-test",
});

const answerOf = (name: Machine, path: string, body: string): readonly [number, unknown] => {
  const machine = machines[name];
  if (!machine) return [200, "a page"];
  switch (path) {
    case "/.well-known/t3/environment":
      return [200, descriptorOf(machine)];
    case "/oauth/mcp/register":
      return [
        201,
        {
          client_id: "client",
          client_name: "A",
          redirect_uris: [],
          grant_types: ["authorization_code"],
          response_types: ["code"],
          token_endpoint_auth_method: "none",
        },
      ];
    case "/oauth/mcp/decision": {
      const { authorization, decision } = JSON.parse(body);
      if (decision.code !== CODE) {
        return [400, { _tag: "AuthMcpApprovalError", message: "That code is not valid." }];
      }
      const { redirect_uri, state } = authorization;
      return [200, { redirectTo: `${redirect_uri}?code=c&state=${state}` }];
    }
    case "/oauth/mcp/token":
      return [
        200,
        { access_token: "t", token_type: "Bearer", expires_in: LINK_LIFE_SECONDS, scope: "" },
      ];
    case "/oauth/mcp/revoke":
      return [200, null];
    default:
      return [404, null];
  }
};

const start = async (name: Machine) => {
  const server = NodeHttp.createServer((request, response) => {
    let body = "";
    request.setEncoding("utf8").on("data", (text: string) => (body += text));
    request.on("end", () => {
      const [status, value] = answerOf(name, request.url ?? "", body);
      response.writeHead(status, { "content-type": "application/json", connection: "close" });
      response.end(value === null ? undefined : JSON.stringify(value));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("No port");
  const stop = () => new Promise((resolve) => server.close(resolve));
  if (machines[name] === undefined) await stop();
  return { name, origin: `http://127.0.0.1:${address.port}`, stop };
};

const recordFlow = async (name: string, steps: ReadonlyArray<Step>) => {
  const folder = makeFolder(name);
  const user = NodePath.join(folder, "user");
  NodeFS.mkdirSync(user);
  const running = await Promise.all(names.map(start));
  const at = (text: string) =>
    running.reduce((all, { name, origin }) => all.replaceAll(`{${name}}`, origin), text);
  const shown = (text: string) =>
    running.reduce((all, { name, origin }) => all.replaceAll(origin, `{${name}}`), text);
  await makeDatabase(folder);
  const recorded = [];
  for (const { files = {}, stop = [], args } of steps) {
    for (const [path, text] of Object.entries(files)) {
      NodeFS.writeFileSync(NodePath.join(folder, path), at(text));
    }
    for (const machine of running) if (stop.includes(machine.name)) await machine.stop();
    const given = args.map((arg) => at(arg).replace("$", folder));
    const result = await run(given, folder, { HOME: user, USERPROFILE: user });
    const report = shown(plain(result.stdout, folder));
    recorded.push({
      files,
      stop,
      args,
      ...(result.code === 0
        ? { stdout: report }
        : {
            // A batch says what became of each line before it fails.
            ...(/\d+ of \d+ linked\.\n\n/u.test(report)
              ? { stdout: report.slice(0, report.indexOf(" linked.\n\n") + 10) }
              : {}),
            message: shown(plain(messageOf(result), folder)),
          }),
    });
  }
  for (const machine of running) await machine.stop();
  return [name, recorded] as const;
};

const [parsed, ...recordedFlows] = await Promise.all([
  recordParsed([
    ["environment", "--help"],
    ["environment", "link", "--help"],
    ["environment", "list", "--help"],
    ["environment", "unlink", "--help"],
    ["environment"],
    ["environment", "unlnk"],
    ["environment", "link", "--access", "all"],
    ["environment", "link", "a", "b"],
    ["environment", "link", "--url"],
    ["environment", "list", "--jsn"],
    ["environment", "unlink"],
  ]),
  ...Object.entries(flows).map(([name, steps]) => recordFlow(name, steps)),
]);
writeGolden(output, {
  parsed,
  machines: { ...machines, gone: "nothing" },
  code: CODE,
  flows: Object.fromEntries(recordedFlows),
});
console.log(`Recorded ${recordedFlows.length} flows`);
