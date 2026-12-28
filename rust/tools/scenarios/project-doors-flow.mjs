import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { makeIds } from "./flows.mjs";
import { sleep } from "./harness.mjs";

const ICON = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>';
const ICON_WAIT_MS = 30_000;
const ROUNDS = 8;

/** The door of the command line and of other servers. The other one is the client's connection. */
async function http({ origin, token }, path, body) {
  const response = await fetch(`${origin}${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  return { ok: response.ok, value: await response.json() };
}

async function projectsIn(backend, folder) {
  const { ok, value } = await http(backend, "/api/projects");
  if (!ok) throw new Error(`No projects: ${JSON.stringify(value)}`);
  return value.projects.filter(
    ({ deletedAt, workspaceRoot }) =>
      deletedAt === null && NodePath.basename(workspaceRoot) === folder,
  );
}

async function waitForIcon(backend, folder, icon) {
  const deadline = Date.now() + ICON_WAIT_MS;
  for (;;) {
    const [project] = await projectsIn(backend, folder);
    if (project?.faviconPath?.endsWith(icon)) return icon;
    if (Date.now() > deadline) return project?.faviconPath ?? null;
    await sleep(200);
  }
}

export const projectDoorsFlow = {
  name: "project-doors",
  threads: true,
  async run({ backend, client }, record) {
    const make = (folder) => {
      const workspaceRoot = NodePath.join(backend.tmp, folder);
      NodeFS.mkdirSync(workspaceRoot);
      const { projectId, projectCommandId: commandId } = makeIds();
      return { type: "project.create", commandId, projectId, title: folder, workspaceRoot };
    };
    const connection = async (payload) => {
      const exit = await client.request("projects.mutate", payload);
      return exit._tag === "Success";
    };

    const rounds = [];
    for (let round = 0; round < ROUNDS; round += 1) {
      const folder = `doors-${round}`;
      const first = make(folder);
      const { projectId, projectCommandId: commandId } = makeIds();
      const created = await Promise.all([
        http(backend, "/api/projects/mutate", first).then(({ ok }) => ok),
        connection({ ...first, commandId, projectId }),
      ]);
      const projects = await projectsIn(backend, folder);
      rounds.push({ created: created.filter(Boolean).length, projects: projects.length });
    }
    record("two creates of a folder at once", rounds);

    const icons = make("doors-icon");
    NodeFS.writeFileSync(NodePath.join(icons.workspaceRoot, "favicon.svg"), ICON);
    record("create", await connection(icons));
    record("the first icon", await waitForIcon(backend, "doors-icon", "favicon.svg"));
    NodeFS.mkdirSync(NodePath.join(icons.workspaceRoot, "public"));
    NodeFS.renameSync(
      NodePath.join(icons.workspaceRoot, "favicon.svg"),
      NodePath.join(icons.workspaceRoot, "public", "favicon.svg"),
    );
    const { projectCommandId } = makeIds();
    const { projectId } = icons;
    // Asks for the project's icon to be found again.
    const update = { type: "project.update", commandId: projectCommandId, projectId };
    record("update", await connection({ ...update, faviconPath: null }));
    const moved = NodePath.join("public", "favicon.svg");
    const found = await waitForIcon(backend, "doors-icon", moved);
    record("the moved icon", found?.replaceAll("\\", "/") ?? null);
    const remove = { type: "project.delete", commandId: makeIds().projectCommandId, projectId };
    const { ok } = await http(backend, "/api/projects/mutate", remove);
    record("delete", ok);
    record("a deleted project", (await projectsIn(backend, "doors-icon")).length);
  },
};
