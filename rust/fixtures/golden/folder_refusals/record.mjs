// Records what a throwaway Node server says of folders and files it cannot read, on an empty home.
// No case may name a Git host: `gh` still finds the token of whoever runs this in the system's key
// store. Run from the repository root:
// node rust/fixtures/golden/folder_refusals/record.mjs
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createNormalizer, startBackend } from "../../../tools/scenarios/harness.mjs";

const here = import.meta.dirname;
const repoRoot = NodePath.resolve(here, "../../../..");
let tmp;
let user;
let scriptsFolder;
const prepare = (folder) => {
  tmp = folder;
  user = NodePath.join(folder, "user");
  scriptsFolder = NodePath.join(user, ".claude", "projects");
  NodeFS.mkdirSync(NodePath.join(scriptsFolder, "folder.js"), { recursive: true });
  NodeFS.mkdirSync(NodePath.join(folder, "plain"));
  NodeFS.writeFileSync(NodePath.join(folder, "file"), "x");
  NodeFS.writeFileSync(NodePath.join(folder, "outside.js"), "x");
  const project = NodePath.join(folder, "project");
  for (const own of ["own", "src/nested", "left-out"]) {
    NodeFS.mkdirSync(NodePath.join(project, own, ".git"), { recursive: true });
  }
  NodeFS.writeFileSync(
    NodePath.join(project, "x.code-workspace"),
    '{ "folders": [{ "path": "src/nested", "name": " Named " }], } // lenient',
  );
  NodeFS.writeFileSync(
    NodePath.join(project, "t3.json"),
    `{ "ignoreRepositories": ["left-out"], // lenient
       "scripts": [{ "name": "Dev", "command": "vp dev" }],
       "worktreeLayout": { "create": "make layout", "remove": "make clean" }, }`,
  );
  return { env: { HOME: user, USERPROFILE: user } };
};

const server = await startBackend({ backend: "node", repoRoot, prepare });
const recorded = [];
try {
  const { client } = server;
  const normalize = createNormalizer([
    ["user", user],
    ["tmp", tmp],
    ["repo", repoRoot],
  ]);
  const at = (...parts) => NodePath.join(tmp, ...parts);
  const gone = at("gone");
  const file = at("file");
  const plain = at("plain");
  const flags = { caseSensitive: false, wholeWord: false, useRegex: false };
  const listings = [gone, file].flatMap((cwd) => [
    ["projects.listEntries", { cwd }],
    ["projects.listIgnoredFiles", { cwd }],
    ["projects.searchEntries", { cwd, query: "a", limit: 5 }],
    ["projects.searchContents", { cwd, query: "ab ", limit: 5, ...flags }],
  ]);
  const git = [gone, plain].flatMap((cwd) => [
    ["vcs.listRefs", { cwd }],
    ["vcs.refreshStatus", { cwd }],
    ["vcs.refreshBranch", { cwd }],
    ["vcs.pull", { cwd }],
    ["vcs.createRef", { cwd, refName: "b" }],
    ["vcs.createRef", { cwd, refName: "b", switchRef: true }],
    ["vcs.switchRef", { cwd, refName: "b" }],
    ["vcs.createWorktree", { cwd, refName: "main", path: null }],
    ["vcs.removeWorktree", { cwd, path: at("worktree") }],
    ["git.resolvePullRequest", { cwd, reference: "1" }],
    ["git.preparePullRequestThread", { cwd, reference: "1", mode: "local" }],
  ]);
  const created = await client.request("projects.mutate", {
    type: "project.create",
    commandId: "command:folders",
    projectId: "project",
    title: "Folders",
    workspaceRoot: at("project"),
  });
  const scripts = [
    { id: "dev", name: "Dev", command: "vp dev", icon: "play", runOnWorktreeCreate: false },
  ];
  const updated = await client.request("projects.mutate", {
    type: "project.update",
    commandId: "command:scripts",
    projectId: "project",
    scripts,
  });
  if (created._tag !== "Success" || updated._tag !== "Success") {
    throw new Error(JSON.stringify([created, updated]));
  }
  const cases = [
    ["workspace.listFolders", { projectId: "project" }],
    ["workspace.layoutCommands", { projectId: "project" }],
    ["workspace.taskFolder", { worktreePath: "relative" }],
    ["workspace.scanFolders", { workspaceRoot: at("project") }],
    ...listings,
    ["projects.listEntries", { cwd: user }],
    ["projects.searchEntries", { cwd: user, query: "a", limit: 5 }],
    ["projects.searchContents", { cwd: user, query: "a", limit: 5, ...flags }],
    ["filesystem.browse", { partialPath: `${gone}${NodePath.sep}` }],
    ["filesystem.browse", { partialPath: `${file}${NodePath.sep}` }],
    ["filesystem.browse", { partialPath: "./a", cwd: gone }],
    ["filesystem.browse", { partialPath: "./a" }],
    ...[
      "relative.js",
      at("outside.js"),
      NodePath.join(scriptsFolder, "a.txt"),
      NodePath.join(scriptsFolder, "gone.js"),
      NodePath.join(scriptsFolder, "folder.js"),
    ].map((scriptPath) => ["orchestration.getWorkflowScript", { threadId: "t", scriptPath }]),
    ...git,
    ["vcs.init", { cwd: gone }],
    ["workspace.taskFolder", { worktreePath: gone }],
    ["workspace.taskFolder", { worktreePath: file }],
    ["workspace.scanFolders", { workspaceRoot: gone }],
    ["workspace.scanFolders", { workspaceRoot: file }],
    ["workspace.scanFolders", { workspaceRoot: "relative" }],
    ["workspace.listFolders", { projectId: "none" }],
    ["workspace.layoutCommands", { projectId: "none" }],
    ...["a/b.png", "a\\b.png", "a:b.png", "a.PNG"].map((name) => [
      "attachments.createUploadUrl",
      { type: "image", name, mimeType: "image/png", sizeBytes: 3 },
    ]),
    ...[
      ["a/b.txt", "text/plain"],
      ["b.tar.gz", "Ünï/x"],
      [".x", "TEXT/plain; charset=utf-8"],
      ["b.", "x"],
      ["b.toolongextension1", "x"],
      ["b.ö", "x"],
    ].map(([name, mimeType]) => [
      "attachments.createUploadUrl",
      { type: "file", name, mimeType, sizeBytes: 3 },
    ]),
    ["attachments.delete", { attachmentId: "../a b" }],
  ];
  for (const [tag, payload] of cases) {
    const exit = await client.request(tag, payload);
    // The rest of an upload's answer is its signed address.
    if (tag === "attachments.createUploadUrl") {
      exit.value = { attachmentId: exit.value.attachmentId.replace(/^pending-[-0-9a-f]{36}/, "") };
    }
    recorded.push(normalize({ tag, payload, exit }));
  }
  for (const [tag, payload] of [gone, plain].flatMap((cwd) => [
    ["subscribeVcsStatus", { cwd }],
    ["subscribeVcsBranch", { cwd }],
  ])) {
    const first = await new Promise((resolve) => {
      const following = client.stream(
        tag,
        payload,
        (value) => {
          following.interrupt();
          resolve({ value });
        },
        (exit) => resolve({ exit }),
      );
    });
    recorded.push(normalize({ tag, payload, ...first }));
  }
} finally {
  await server.stop();
}
NodeFS.writeFileSync(NodePath.join(here, "node.json"), `${JSON.stringify(recorded, null, 2)}\n`);
