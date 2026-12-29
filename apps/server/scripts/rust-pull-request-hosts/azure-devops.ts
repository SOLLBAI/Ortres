// @effect-diagnostics nodeBuiltinImport:off - `az` hands files over in a folder.
import * as NodeFS from "node:fs";
import * as NodeZlib from "node:zlib";

import { driver } from "@ortres/source-control-azure-devops/server/driver";
import type { SourceControlProcessInput } from "@ortres/source-control-core/server/SourceControlHost";

import { asks, at, base, commonCases, head, later, older, one, sha } from "./common.ts";
import type { Forge, ForgeCase, Json, Reply } from "./forge.ts";

const person = (login: string, name: string) => ({
  uniqueName: `${login}@example.test`,
  displayName: name,
  imageUrl: `https://dev.azure.example.test/${login}`,
});
const ada = person("ada", "Ada");
const bob = person("bob", "Bob");
const site = "https://dev.azure.com/acme/Shop";

const pull = (more: Json = {}): Json => ({
  pullRequestId: 7,
  title: "Add the café page",
  description: "What it does.",
  status: "active",
  isDraft: false,
  mergeStatus: "succeeded",
  createdBy: ada,
  reviewers: [bob, { displayName: "[Shop]\\Team" }, {}],
  labels: null,
  sourceRefName: "refs/heads/feature",
  targetRefName: "refs/heads/main",
  creationDate: at,
  closedDate: null,
  url: `${site}/_apis/git/repositories/web/pullRequests/7`,
  repository: { name: "web", webUrl: `${site}/_git/web`, project: { name: "Shop" } },
  ...more,
});

const BUILD = "0609b952-1397-4640-95ec-e00a01b2c241";
const STATUS = "cbdc66da-9728-4af8-aada-9a5a32e4a226";
const policy = (status: string, id: string, settings: Json, more: Json = {}): Json => ({
  status,
  context: null,
  configuration: {
    url: `${site}/_apis/policy/configurations/1`,
    isBlocking: true,
    isEnabled: true,
    isDeleted: false,
    type: { id, displayName: "Build" },
    settings,
    ...(more.configuration as Json | undefined),
  },
  ...(more.context === undefined ? {} : { context: more.context }),
});
const policies = [
  policy("approved", BUILD, { displayName: "unit" }, { context: { buildId: 90 } }),
  policy("rejected", STATUS, { statusName: "lint" }, { configuration: { isBlocking: false } }),
  policy("running", BUILD, { defaultDisplayName: "deploy" }),
  policy("queued", BUILD, { displayName: "by hand", manualQueueOnly: true }),
  policy("queued", BUILD, { displayName: "old" }, { context: { buildId: 91, isExpired: true } }),
  policy("queued", BUILD, { displayName: "soon" }),
  policy("notApplicable", BUILD, { displayName: "docs" }),
  policy("unheard-of", BUILD, {}, { context: { buildDefinitionName: "named by its build" } }),
  policy("approved", BUILD, { displayName: "off" }, { configuration: { isEnabled: false } }),
  policy("queued", "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd", { displayName: "Reviewers" }),
];

const said = (id: number, author: Json, content: string, more: Json = {}) => ({
  id,
  content,
  author,
  publishedDate: at,
  commentType: "text",
  ...more,
});
const threads = [
  { id: 11, threadContext: null, comments: [said(1, ada, "A remark")] },
  {
    id: 12,
    threadContext: { filePath: "/src/a.ts" },
    comments: [
      said(1, bob, "On a line", { publishedDate: later }),
      said(2, ada, "Gone", { isDeleted: true }),
      said(3, ada, "  "),
    ],
  },
  { id: 13, comments: [said(1, ada, "Ada pushed", { commentType: "system" })] },
  { id: 14, isDeleted: true, comments: [said(1, ada, "Gone")] },
  { id: "not a number" },
];

/** Ids in the case that Azure states them in. */
const blob = (digit: string) => sha(digit).toUpperCase();
const texts: Readonly<Record<string, string | Buffer>> = {
  [sha("1")]: "one\ntwo\n",
  [sha("2")]: "one\ntwo!\nthree\n",
  [sha("3")]: "x\n",
  [sha("4")]: Buffer.from([0x89, 0x50, 0x00, 0x01]),
  [sha("5")]: Buffer.from("caf\u00e9\n", "latin1"),
  [sha("6")]: "the same\n",
};
const changes = [
  {
    changeType: "edit",
    item: { path: "/src/a.ts", objectId: blob("2"), originalObjectId: blob("1") },
  },
  {
    changeType: "delete",
    sourceServerItem: "/gone.ts",
    item: { originalObjectId: blob("3") },
  },
  { changeType: "add", item: { path: "/logo.png", objectId: blob("4") } },
  {
    changeType: "edit",
    item: { path: "/old text.txt", objectId: blob("5"), originalObjectId: blob("5") },
  },
  {
    changeType: "rename",
    sourceServerItem: "/old name.ts",
    item: { path: "/new name.ts", objectId: blob("6"), originalObjectId: blob("6") },
  },
  {
    changeType: "edit, rename",
    originalPath: "/before.ts",
    item: { path: "/after.ts", objectId: blob("2"), originalObjectId: blob("1") },
  },
  { changeType: "edit", item: { path: "/src", isFolder: true } },
  { changeType: "edit", item: { path: "/module", gitObjectType: "commit" } },
];

/** A zip as Azure sends it, with sizes in the central directory; every other entry is deflated. */
const zipOf = (entries: ReadonlyArray<readonly [string, Buffer]>) => {
  const locals: Array<Buffer> = [];
  const central: Array<Buffer> = [];
  let offset = 0;
  for (const [index, [name, bytes]] of entries.entries()) {
    const deflated = index % 2 === 0;
    const data = deflated ? NodeZlib.deflateRawSync(bytes) : bytes;
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(deflated ? 8 : 0, 8);
    local.writeUInt16LE(name.length, 26);
    const entry = Buffer.alloc(46);
    entry.writeUInt32LE(0x02014b50, 0);
    entry.writeUInt16LE(deflated ? 8 : 0, 10);
    entry.writeUInt32LE(data.length, 20);
    entry.writeUInt32LE(bytes.length, 24);
    entry.writeUInt16LE(name.length, 28);
    entry.writeUInt32LE(offset, 42);
    locals.push(local, Buffer.from(name), data);
    central.push(entry, Buffer.from(name));
    offset += local.length + name.length + data.length;
  }
  const directory = Buffer.concat(central);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, directory, end]);
};

const print = (value: unknown): Reply => ({ stdout: `${JSON.stringify(value)}\n` });

const invoke = (args: ReadonlyArray<string>, world: Json): Reply => {
  const after = (option: string) => args[args.indexOf(option) + 1] ?? "";
  const parameter = (name: string) =>
    args.find((arg) => arg.startsWith(`${name}=`))?.slice(name.length + 1);
  switch (after("--resource")) {
    case "pullRequestThreads":
      return print({ value: threads });
    case "pullRequestLabels":
      return print({ value: [{ name: "bug" }, { name: " " }, { name: 3 }] });
    case "pullRequestIterations":
      return print({
        value: [
          { id: 2, sourceRefCommit: { commitId: head }, commonRefCommit: { commitId: base } },
          { id: 1, sourceRefCommit: { commitId: older }, commonRefCommit: { commitId: base } },
          { id: 3, sourceRefCommit: null },
        ],
      });
    case "pullRequestIterationChanges":
      return parameter("$skip") === "0"
        ? print({ changeEntries: changes.slice(0, 3), nextSkip: 3 })
        : print({
            changeEntries: changes.slice(3),
            nextSkip: world.endless === true ? 3 : 0,
          });
    case "blobs": {
      if (world.noBlobs === true) return { failureKind: "command-failed" };
      const ids = JSON.parse(NodeFS.readFileSync(after("--in-file"), "utf8")) as Array<string>;
      const entries = ids.flatMap((id) => {
        const text = texts[id.toLowerCase()];
        return text === undefined ? [] : [[id.toLowerCase(), Buffer.from(text)] as const];
      });
      const archive = zipOf(entries);
      NodeFS.writeFileSync(after("--out-file"), archive);
      return { stdout: "", files: { in: ids, out: archive.toString("base64") } };
    }
    case "items": {
      const path = decodeURIComponent(parameter("path") ?? "");
      if (path === "/logo.png")
        return print({ content: "iVBO", contentMetadata: { isBinary: true } });
      if (path === "/huge.ts") return { failureKind: "not-found" };
      const old = parameter("versionDescriptor.version") === base;
      return print({ content: old ? "one\ntwo\n" : "one\ntwo!\nthree\n" });
    }
    default:
      throw new Error(`No made-up answer for ${args.join(" ")}`);
  }
};

const run = ({ command, args }: SourceControlProcessInput, world: Json): Reply => {
  if (command === "git")
    return {
      stdout:
        world.remote === "ssh"
          ? "origin\tgit@ssh.dev.azure.com:v3/acme/Shop/web (fetch)\n"
          : world.remote === "none"
            ? ""
            : `origin\t${site}/_git/web (fetch)\norigin\t${site}/_git/web (push)\n`,
    };
  if (command !== "az") throw new Error(`Azure DevOps runs no ${command}`);
  const asked = args.join(" ");
  if (typeof world.only !== "string" || asked.includes(world.only)) {
    if (world.missing === true) return { missing: true };
    if (world.garbage === true) return { stdout: "WARNING: not what was asked for" };
    if (typeof world.stderr === "string") return { exitCode: 1, stdout: "", stderr: world.stderr };
  }
  if (asked.startsWith("account show")) return print({ name: "ada@example.test", type: "user" });
  if (asked.startsWith("devops invoke")) return invoke(args, world);
  if (asked.startsWith("repos pr policy list")) {
    if (world.many !== true) return print(policies);
    const skip = Number(args[args.indexOf("--skip") + 1]);
    const top = Number(args[args.indexOf("--top") + 1]);
    return print(
      Array.from({ length: Math.min(top, Math.max(0, top + 1 - skip)) }, (_, index) =>
        policy("approved", BUILD, { displayName: `check ${skip + index}` }),
      ),
    );
  }
  if (asked.startsWith("repos pr list")) {
    const skip = args.includes("--skip") ? Number(args[args.indexOf("--skip") + 1]) : 0;
    const top = Number(args[args.indexOf("--top") + 1]);
    const rows = [
      pull({ labels: [{ name: "bug" }], isDraft: true }),
      { pullRequestId: "not a number" },
      pull({ pullRequestId: 5, status: "completed", closedDate: later, createdBy: null }),
      pull({ pullRequestId: 4, status: "abandoned", mergeStatus: "conflicts" }),
    ];
    return print(rows.slice(skip, skip + top));
  }
  if (asked.startsWith("repos pr reviewer ")) return print([bob]);
  if (asked.startsWith("repos pr update ")) {
    if (world.silent === true) return { stdout: "" };
    const done = args.includes("completed") ? { status: "completed", closedDate: later } : {};
    return print(pull({ ...done, ...(world.pull as Json | undefined) }));
  }
  if (asked.startsWith("repos pr show ")) return print(pull(world.pull as Json | undefined));
  throw new Error(`No made-up answer for ${asked}`);
};

const at7 = { cwd: "/work/web", repository: "web", host: "dev.azure.com" };
const { action, file, listing, seven, step } = asks(at7);
const signedOut = "ERROR: Please run 'az login' to setup account.";
const cases: ReadonlyArray<ForgeCase> = [
  ...commonCases(at7, [
    "getChangeRequestPreview",
    "getChangeRequestSummary",
    "getChangeRequestChecks",
    "getDiffFileContents",
    "getFileRevisions",
  ]),
  one("a viewer whom only a list names", step("getViewer"), { garbage: true, only: "account" }),
  one("a viewer whom nothing names", step("getViewer"), { stderr: signedOut }),
  one("the next page", listing({ limit: 2, cursor: { updatedBefore: at, delivered: 2 } })),
  one("a list around an unreadable row", listing({ limit: 2 })),
  one("a list over SSH", listing(), { remote: "ssh" }),
  one("a list without a remote", listing(), { remote: "none" }),
  one("a completed detail", seven("getChangeRequest"), {
    pull: { status: "completed", closedDate: later, mergeStatus: "rejectedByPolicy" },
  }),
  one("an abandoned detail", seven("getChangeRequest"), {
    pull: { status: "abandoned", closedDate: later },
  }),
  one("a detail that completes itself", seven("getChangeRequest"), {
    pull: { autoCompleteSetBy: ada, completionOptions: { mergeStrategy: "squash" } },
  }),
  one("a detail that completes itself the old way", seven("getChangeRequest"), {
    pull: { autoCompleteSetBy: ada, completionOptions: { squashMerge: true } },
  }),
  one("the checks of a draft", seven("getChangeRequestChecks"), { pull: { isDraft: true } }),
  one("two pages of checks", seven("getChangeRequestChecks"), { many: true }),
  one("a detail with little in it", seven("getChangeRequest"), {
    pull: { repository: null, reviewers: null, createdBy: null, description: null },
  }),
  one("a pull request without branches", seven("getChangeRequest"), {
    pull: { sourceRefName: "refs/heads/" },
  }),
  one("a detail whose parts fail", seven("getChangeRequest"), {
    stderr: "ERROR: made up",
    only: "invoke",
  }),
  one("a summary whose checks fail", seven("getChangeRequestSummary"), {
    garbage: true,
    only: "policy",
  }),
  one("activity without threads", seven("getChangeRequestActivity"), {
    garbage: true,
    only: "pullRequestThreads",
  }),
  one("a diff file by file", seven("getDiff"), { noBlobs: true }),
  one("a diff without its end", seven("getDiff"), { endless: true }),
  one("the rest of a diff", seven("getDiff", { cursor: "2:4" })),
  one("a diff from an odd place", seven("getDiff", { cursor: "zero" })),
  one("a diff that signs out", seven("getDiff"), { stderr: signedOut, only: "blobs" }),
  one("a binary file", file("logo.png", { changeType: "new" })),
  one("a file that is not there", file("huge.ts")),
  one("an action that prints nothing", action("close"), { silent: true }),
  one(
    "a reviewer with an odd name",
    seven("setReviewerRequest", {
      reviewers: [{ kind: "user", id: "--all" }],
      requested: true,
    }),
  ),
  one("two texts from standard input", seven("updateChangeRequest", { title: "@a", body: "@b" })),
  one("a detail while signed out", seven("getChangeRequest"), { stderr: signedOut }),
  one("a detail that is not there", seven("getChangeRequest"), {
    stderr: "ERROR: The requested pull request was not found.",
  }),
  one("a detail over the limit", seven("getChangeRequest"), {
    stderr: "ERROR: TF400733: The request has been canceled: made up.",
  }),
  one("a detail that fails", seven("getChangeRequest"), { stderr: "ERROR: made up" }),
  one("a detail without the CLI", seven("getChangeRequest"), { missing: true }),
  one("a detail that is no JSON", seven("getChangeRequest"), { garbage: true }),
  {
    name: "what is held between reads",
    steps: [seven("getChangeRequest"), seven("getDiff"), seven("getChangeRequestActivity")],
  },
];

export const azureDevOps: Forge = {
  driver,
  run,
  stable: (text) => text.replaceAll(/"[^"]*t3-azure-blobs-[^"/\\]+/gu, '"<blobs>'),
  cases,
};
