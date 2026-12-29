/**
 * A home that nobody uses, with a little of all that a real one holds, for trying the trial:
 * `node rust/tools/trial/make-home.mjs <new folder> [migration]` makes it in `<new folder>/home`.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeURL from "node:url";

import { createProject, launchThread, waitForRun } from "../scenarios/flows.mjs";
import { makeGitRepository, startBackend, unwrapExit } from "../scenarios/harness.mjs";
import { makeOldDatabase } from "../scenarios/old-database.mjs";

const MODEL = { instanceId: "devReplay", model: "multi-turn" };
const id = () => NodeCrypto.randomUUID();

/** Notes each start of the agent, which has to find it with `--import`. */
const noteTo = (starts) => `import * as NodeFS from "node:fs";
NodeFS.appendFileSync(${JSON.stringify(starts)}, "started\\n");
`;

/** What makes a copy act by itself if nothing holds it back. */
function leaveWorkUndone(home, threadId) {
  const userdata = NodePath.join(home, "userdata");
  const database = new NodeSqlite.DatabaseSync(NodePath.join(userdata, "statev2.sqlite"));
  const past = new Date(Date.now() - 60_000).toISOString();
  try {
    database.prepare("UPDATE scheduled_tasks SET next_run_at = ?").run(past);
    database
      .prepare(
        `UPDATE orchestration_v2_projection_runs SET status = 'running', payload_json =
           json_set(payload_json, '$.status', 'running', '$.completedAt', NULL)
         WHERE thread_id = ?`,
      )
      .run(threadId);
    const started = database
      .prepare(
        `SELECT * FROM orchestration_v2_effect_outbox
         WHERE thread_id = ? AND effect_type = 'provider-turn.start'`,
      )
      .get(threadId);
    const effect = {
      ...started,
      effect_id: "effect:left",
      command_id: "command:left",
      status: "pending",
      available_at: past,
      completed_at: null,
    };
    const names = Object.keys(effect);
    database
      .prepare(
        `INSERT INTO orchestration_v2_effect_outbox (${names.join()})
         VALUES (${names.map(() => "?").join()})`,
      )
      .run(...Object.values(effect));
    database
      .prepare(
        `INSERT INTO peer_environment_links
           (environment_id, secret_name, label, urls_json, access, linked_at, expires_at)
         VALUES ('trial-peer', 'peer-link-00', 'Secret peer', '["http://127.0.0.1:9"]', 'full', ?, ?)`,
      )
      .run(past, "2099-01-01T00:00:00.000Z");
  } finally {
    database.close();
  }
  for (const name of ["peer-link-00", "cloud-relay-url", "cloud-linked-user-id"]) {
    NodeFS.writeFileSync(NodePath.join(userdata, "secrets", `${name}.bin`), "made up");
  }
}

/**
 * Fills `<folder>/home` through a Node server and stops it. A thread is left in the middle of a
 * turn, a schedule is due, and a linked environment and the credentials of Ortres Connect are
 * there, so that a copy which acts by itself shows. `head` gives the database of an older version.
 */
export async function makeHome({ repoRoot, folder, head }) {
  const starts = NodePath.join(folder, "agent-starts.txt");
  const note = NodePath.join(folder, "note-start.mjs");
  const replay = NodePath.join(repoRoot, "apps/server/scripts/dev-replay-agent.ts");
  NodeFS.mkdirSync(folder, { recursive: true });
  NodeFS.writeFileSync(note, noteTo(starts));
  const settings = {
    projectSettingsFolded: true,
    defaultModelSelection: MODEL,
    defaultAutoPull: true,
    linkedEnvironmentsEnabled: true,
    continueThreadsAfterServerUpdate: true,
    providerInstances: {
      devReplay: {
        driver: "acpRegistry",
        displayName: "Replay (dev)",
        config: {
          source: "local",
          commandPath: process.execPath,
          commandArgs: ["--import", NodeURL.pathToFileURL(note).href, replay],
        },
      },
    },
  };
  const backend = await startBackend({
    backend: "node",
    repoRoot,
    tmp: folder,
    keep: true,
    prepare: () => ({ settings }),
  });
  const { client, home } = backend;
  const call = async (tag, payload) => unwrapExit(await client.request(tag, payload), tag);
  const made = { home, starts, projects: [], threads: [], tasks: 0, schedules: 0 };
  try {
    for (const name of ["first", "second"]) {
      const ids = { projectId: id(), projectCommandId: id() };
      const workspace = makeGitRepository(NodePath.join(folder, `project-${name}`));
      await createProject(client, ids, workspace, `Secret project ${name}`);
      made.projects.push({ id: ids.projectId, workspace });
    }
    for (let nth = 0; nth < 5; nth += 1) {
      const threadId = id();
      await launchThread(client, {
        commandId: id(),
        threadId,
        projectId: made.projects[nth % 2].id,
        title: `Secret thread ${nth}`,
        modelSelection: MODEL,
        workspaceStrategy:
          nth === 1
            ? { type: "worktree", baseRef: "main", branch: `trial-${nth}`, startFromOrigin: false }
            : { type: "root" },
        initialMessage: { messageId: id(), text: `Secret message ${nth}`, attachments: [] },
      });
      await waitForRun(client, threadId, 1);
      made.threads.push(threadId);
    }
    const [archived] = made.threads.slice(-1);
    await call("orchestration.dispatchCommand", {
      type: "thread.archive",
      commandId: id(),
      threadId: archived,
    });
    for (const project of made.projects) {
      for (let nth = 0; nth < 3; nth += 1) {
        await call("tasks.create", { id: id(), projectId: project.id, title: `Task ${nth}` });
        made.tasks += 1;
      }
    }
    await call("scheduledTasks.upsert", {
      title: "Secret schedule",
      prompt: "Secret prompt",
      enabled: true,
      schedule: { type: "interval", everyMs: 86_400_000 },
      projectId: made.projects[0].id,
      workspaceStrategy: { type: "root" },
      modelSelection: MODEL,
      runtimeMode: "full-access",
      interactionMode: "default",
    });
    made.schedules = 1;
  } finally {
    await backend.stop();
  }
  leaveWorkUndone(home, made.threads[0]);
  if (head !== undefined) {
    const database = NodePath.join(home, "userdata", "statev2.sqlite");
    const newer = NodePath.join(folder, "newer.sqlite");
    for (const suffix of ["", "-wal", "-shm"]) {
      if (NodeFS.existsSync(database + suffix))
        NodeFS.renameSync(database + suffix, newer + suffix);
    }
    await makeOldDatabase({ repoRoot, source: newer, file: database, head });
  }
  return made;
}

if (import.meta.main) {
  const [folder, head] = process.argv.slice(2);
  if (folder === undefined || NodeFS.existsSync(folder) || !/^\d*$/.test(head ?? "")) {
    throw new Error("Usage: node rust/tools/trial/make-home.mjs <new folder> [migration]");
  }
  const made = await makeHome({
    repoRoot: NodePath.resolve(import.meta.dirname, "../../.."),
    folder: NodePath.resolve(folder),
    ...(head === undefined ? {} : { head: Number(head) }),
  });
  console.log(made.home);
}
