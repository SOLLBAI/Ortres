// Records `orchestration.getArchivedShellSnapshot` with projects from a running server; README.md
// says how to run it.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import {
  sanitizedEnv,
  sleep,
  startBackend,
  unwrapExit,
} from "../../../tools/scenarios/harness.mjs";

const here = import.meta.dirname;
const repoRoot = NodePath.resolve(here, "../../../..");
const [ortresdPath] = process.argv.slice(2);
const { repositories, projects } = JSON.parse(
  NodeFS.readFileSync(NodePath.join(here, "cases.json"), "utf8"),
);

process.env.GIT_CONFIG_GLOBAL = NodePath.join(here, "no-such-file");
process.env.GIT_CONFIG_NOSYSTEM = "1";
const backend = await startBackend({
  backend: ortresdPath === undefined ? "node" : "ortresd",
  repoRoot,
  ortresdPath,
});
try {
  const { client } = backend;
  const root = NodePath.join(NodeFS.realpathSync.native(backend.tmp), "repos");
  const git = (cwd, args) =>
    NodeChildProcess.execFileSync("git", ["-C", cwd, ...args], { env: sanitizedEnv() });
  for (const { folder, git: isGit, remotes, folders = [] } of repositories) {
    const path = NodePath.join(root, folder);
    NodeFS.mkdirSync(path, { recursive: true });
    for (const inner of folders) NodeFS.mkdirSync(NodePath.join(path, inner));
    if (!isGit) continue;
    git(path, ["init", "-q"]);
    for (const [name, url] of remotes) git(path, ["remote", "add", name, url]);
  }
  for (const [index, { folder, update, ...project }] of projects.entries()) {
    unwrapExit(
      await client.request("projects.mutate", {
        type: "project.create",
        commandId: `create-${index}`,
        workspaceRoot: NodePath.join(root, folder),
        ...project,
      }),
      "projects.mutate",
    );
    if (update === undefined) continue;
    unwrapExit(
      await client.request("projects.mutate", {
        type: "project.update",
        commandId: `update-${index}`,
        projectId: project.projectId,
        ...update,
      }),
      "projects.mutate",
    );
  }
  const dispatch = async (command) =>
    unwrapExit(await client.request("orchestration.dispatchCommand", command), command.type);
  await dispatch({
    type: "thread.create",
    createdBy: "user",
    creationSource: "web",
    commandId: "thread-create",
    threadId: "archived-thread",
    projectId: projects[0].projectId,
    title: "Archived thread",
    modelSelection: { instanceId: "devReplay", model: "multi-turn" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
  });
  await dispatch({ type: "thread.archive", commandId: "archive", threadId: "archived-thread" });

  const read = async () =>
    unwrapExit(await client.request("orchestration.getArchivedShellSnapshot", {}), "archived");
  const started = performance.now();
  let answer = await read();
  const firstMs = Math.round(performance.now() - started);
  const identified = (snapshot) =>
    snapshot.projects.filter((project) => project.repositoryIdentity !== null).length;
  const firstIdentities = identified(answer);
  // Node answers before its lookups end.
  await sleep(3000);
  answer = await read();

  const redact = (text) =>
    text
      .replaceAll(JSON.stringify(root).slice(1, -1), "<repos>")
      .replaceAll(root, "<repos>")
      .replaceAll(root.replaceAll("\\", "/"), "<repos>")
      .replaceAll(/<repos>[^"',]*/g, (path) => path.replaceAll(/\\+/g, "/"));
  const output = redact(JSON.stringify(answer));
  if (ortresdPath !== undefined) {
    console.log(JSON.stringify({ firstMs, firstIdentities, projects: answer.projects.length }));
    console.log(
      JSON.stringify(JSON.parse(output).projects.map((project) => project.repositoryIdentity)),
    );
  } else {
    const database = new NodeSqlite.DatabaseSync(
      NodePath.join(backend.home, "userdata", "statev2.sqlite"),
      { readOnly: true },
    );
    const schema = NodeFS.readFileSync(NodePath.join(here, "../shell_snapshot/schema.sql"), "utf8");
    const tables = [...schema.matchAll(/CREATE TABLE "?(\w+)"?/g)].map((match) => match[1]);
    const quote = (value) =>
      value === null
        ? "NULL"
        : typeof value === "string"
          ? `'${value.replaceAll("'", "''")}'`
          : String(value);
    const rows = tables.flatMap((table) =>
      database
        .prepare(`SELECT * FROM ${table}`)
        .all()
        .map(
          (row) =>
            `INSERT INTO ${table} (${Object.keys(row).join(", ")}) VALUES (${Object.values(row)
              .map(quote)
              .join(", ")});`,
        ),
    );
    database.close();
    const sql = redact(rows.join("\n"));
    NodeFS.writeFileSync(NodePath.join(here, "world.sql"), `${sql}\n`);
    NodeFS.writeFileSync(NodePath.join(here, "node.json"), `${output}\n`);
    console.log(JSON.stringify({ firstMs, firstIdentities, identities: identified(answer) }));
  }
} finally {
  await backend.stop();
}
