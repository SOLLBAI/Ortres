// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real `t3 connect` and `t3 up` print while they ask nobody.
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

import { renderLoopbackAuthorizationCompleteHtml } from "../src/cloud/cliAuthHtml.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-command-line-connect-golden.ts <output>");
const output = NodePath.resolve(target);

/** Made up, for hosts that do not exist: without them the commands refuse to run. */
const publicConfig = {
  ORTRES_RELAY_URL: "https://relay.example.test",
  ORTRES_CLERK_PUBLISHABLE_KEY: "pk_test_Y2xlcmsuZXhhbXBsZS50ZXN0JA==",
  ORTRES_CLERK_CLI_OAUTH_CLIENT_ID: "oauth_client_test",
};

const parsed: ReadonlyArray<ReadonlyArray<string>> = [
  ...[
    ["up"],
    ["connect"],
    ["connect", "login"],
    ["connect", "link"],
    ["connect", "publish"],
    ["connect", "status"],
    ["connect", "unlink"],
    ["connect", "logout"],
  ].map((path) => [...path, "--help"]),
  ["up", "--conect"],
  ["up", "extra"],
  ["up", "--lan=maybe"],
  ["connect", "lgin"],
  ["connect", "link", "--publish"],
  ["connect", "status", "extra"],
  ["connect", "login", "--json"],
];

interface Step {
  /** Written to the secret store before the command. */
  readonly secrets?: Readonly<Record<string, string>>;
  readonly args: ReadonlyArray<string>;
}

/** Each list has one home, where nobody is signed in and no server runs. */
const steps: ReadonlyArray<ReadonlyArray<Step>> = [
  [
    { args: ["connect", "status"] },
    { args: ["connect", "status", "--json"] },
    { args: ["connect", "publish"] },
    { args: ["connect", "status"] },
    { args: ["connect", "publish", "--disable"] },
    { args: ["connect", "unlink"] },
    { args: ["connect", "logout"] },
  ],
  [
    { secrets: { "cloud-cli-desired-link": "publish_only" }, args: ["connect", "status"] },
    { args: ["connect", "status", "--json"] },
    { args: ["connect", "publish", "--disable"] },
    { args: ["connect", "status"] },
  ],
  [
    { secrets: { "cloud-cli-desired-link": "managed" }, args: ["connect", "status"] },
    { args: ["connect", "publish", "--disable"] },
    { args: ["connect", "status", "--json"] },
    { args: ["connect", "unlink"] },
    { args: ["connect", "status"] },
  ],
  [
    {
      secrets: {
        "cloud-cli-desired-link": "managed",
        "cloud-linked-user-id": "user-1",
        "cloud-link-revoked": "true",
        "cloud-relay-url": "https://relay.example.test",
        "cloud-relay-environment-credential": "made-up",
      },
      args: ["connect", "status"],
    },
    { args: ["connect", "status", "--json"] },
    { args: ["connect", "logout"] },
    { args: ["connect", "status"] },
  ],
];

const recordSteps = async (list: ReadonlyArray<Step>, index: number) => {
  const folder = makeFolder(`connect-${index}`);
  await makeDatabase(folder);
  const secretsFolder = NodePath.join(folder, "home", "userdata", "secrets");
  const recorded = [];
  for (const { args, secrets } of list) {
    for (const [name, value] of Object.entries(secrets ?? {})) {
      NodeFS.mkdirSync(secretsFolder, { recursive: true });
      NodeFS.writeFileSync(NodePath.join(secretsFolder, `${name}.bin`), value);
    }
    const result = await run(args, folder, publicConfig);
    if (result.code !== 0) throw new Error(messageOf(result));
    const printed = plain(result.stdout + result.stderr, folder);
    if (args[1] === "status" && !/not installed|"missing"/u.test(printed)) {
      throw new Error("This machine has a cloudflared of its own");
    }
    recorded.push({
      args,
      ...(secrets === undefined ? {} : { secrets }),
      // The release that this version would download.
      printed: printed.replace(/("version": ")[\d.]+/u, "$12026.1.0"),
    });
  }
  return recorded;
};

const root = await run(["--help"], makeFolder("root"), publicConfig);
const golden = {
  parsed: await recordParsed(parsed, publicConfig),
  rootHelp: root.stdout,
  steps: await Promise.all(steps.map(recordSteps)),
  signedInPage: {
    latest: renderLoopbackAuthorizationCompleteHtml("latest"),
    nightly: renderLoopbackAuthorizationCompleteHtml("nightly"),
  },
};
writeGolden(output, golden);
console.log(`Recorded ${golden.parsed.length} command lines`);
