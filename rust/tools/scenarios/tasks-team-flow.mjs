/**
 * The task list and the team workspace of a project: every method that changes them, the refusals,
 * and what a subscriber and the other reader then see. Both are records only, so no turn runs.
 */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, makeIds } from "./flows.mjs";
import { sleep, unwrapExit } from "./harness.mjs";
import { expect } from "./thread-flows.mjs";

const WAIT_MS = 30_000;
const TASK_METHODS = [
  "subscribe",
  "create",
  "update",
  "setStatus",
  "claim",
  "confirm",
  "assign",
  "addUpdate",
  "delete",
].map((name) => `tasks.${name}`);
const TEAM_METHODS = ["save", "claimRequest", "releaseRequest", "moveTeam"].map(
  (name) => `teamWorkspace.${name}`,
);

/** The answer, or what the server says is wrong without the stack of a cause. */
function outcome(exit) {
  if (exit._tag === "Success") return exit.value ?? null;
  return exit.cause.map((reason) => {
    const { cause: _cause, ...error } = reason.error ?? {};
    return { [reason._tag]: error };
  });
}

function requireAnsweredByOrtresd(home, methods) {
  const log = NodeFS.readFileSync(NodePath.join(home, "userdata/logs/ortresd-rpc.ndjson"), "utf8");
  const answered = new Set(
    log
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line))
      .filter(({ o }) => o !== "handed_back" && o !== "forwarded")
      .map(({ m }) => m),
  );
  const missing = methods.filter((method) => !answered.has(method));
  expect(missing.length === 0, "Node answered every call of", missing);
}

async function tasksOf(client, projectId, record) {
  let seen;
  const subscription = client.stream("tasks.subscribe", { projectId }, (value) => {
    seen = value;
  });
  const untilSeen = async (what, find) => {
    const deadline = Date.now() + WAIT_MS;
    while (!(seen && find(seen.tasks))) {
      expect(Date.now() < deadline, `Timed out waiting for ${what}`, seen);
      await sleep(50);
    }
    record(`tasks.subscribe: ${what}`, seen);
  };
  const ask = async (name, method, payload) => {
    record(name, outcome(await client.request(`tasks.${method}`, payload)));
  };
  const actor = { type: "agent", id: "agent-1", label: "Ada" };
  await untilSeen("no task yet", (tasks) => tasks.length === 0);

  await ask("create: a backlog item", "create", {
    id: "item",
    projectId,
    title: "Ship it",
    description: "All of it",
    priority: "high",
    phase: "planning",
    requiresConfirmation: true,
    criteria: [{ label: "Tests pass", satisfied: false }],
    expectedOutput: "A release",
    dueAt: "2027-01-02T03:04:05.000Z",
    actor: { type: "user" },
  });
  for (const [id, extra] of [
    ["part-1", { assignedAgent: "Ada" }],
    ["part-2", { dependencies: ["part-1"], status: "in_progress", actor }],
    ["part-3", { sortIndex: 0, needsUser: true }],
  ]) {
    await ask(`create: ${id}`, "create", {
      id,
      projectId,
      title: `Title of ${id}`,
      parentTaskId: "item",
      ...extra,
    });
  }
  await ask("create: an id that is taken", "create", { id: "item", projectId, title: "Again" });
  await ask("create: a parent that is missing", "create", {
    id: "lost",
    projectId,
    title: "Lost",
    parentTaskId: "nothing",
  });
  await untilSeen("an item with three parts", (tasks) => tasks.length === 4);

  await ask("update: some fields", "update", {
    id: "part-1",
    title: "A better title",
    description: "",
    scheduledStart: "2027-01-01T08:00:00.000Z",
    scheduledEnd: "2027-01-01T09:00:00.000Z",
    timezone: "Asia/Ho_Chi_Minh",
    schedulingType: "fixed_window",
    artifacts: [{ label: "Notes", path: "docs/notes.md" }],
    actor,
  });
  await ask("update: a window that is cleared", "update", {
    id: "part-1",
    scheduledStart: null,
    scheduledEnd: null,
    timezone: null,
    schedulingType: "unscheduled",
  });
  await ask("update: a window that ends before it starts", "update", {
    id: "part-1",
    scheduledStart: "2027-01-01T09:00:00.000Z",
    scheduledEnd: "2027-01-01T08:00:00.000Z",
  });
  await ask("update: a loop of parents", "update", { id: "item", parentTaskId: "part-1" });
  await ask("update: a loop of dependencies", "update", {
    id: "part-1",
    dependencies: ["part-2"],
  });
  await ask("update: a task that is gone", "update", {
    id: "gone",
    requireExisting: true,
    title: "Gone",
  });

  await ask("assign", "assign", { id: "part-2", assignedAgent: "Bob", actor });
  await ask("assign: nobody", "assign", { id: "part-2", assignedAgent: null });
  await ask("claim", "claim", { id: "item", teamId: "team-1", actor });
  await ask("claim: by the same team", "claim", { id: "item", teamId: "team-1" });
  await ask("claim: by another team", "claim", { id: "item", teamId: "team-2" });

  await ask("addUpdate: a note", "addUpdate", {
    id: "part-1",
    kind: "note",
    message: "Read the code",
    actor,
  });
  await ask("addUpdate: progress", "addUpdate", {
    id: "part-1",
    kind: "progress",
    message: "Half way",
    progress: 50,
    status: "in_progress",
  });
  await ask("addUpdate: an artifact", "addUpdate", {
    id: "part-1",
    kind: "artifact",
    message: "Wrote it",
    artifact: { label: "Patch", url: "https://example.com/patch" },
    needsUser: true,
  });
  await ask("addUpdate: a task that is gone", "addUpdate", {
    id: "gone",
    kind: "note",
    message: "Hello?",
  });

  await ask("setStatus: blocked for no reason", "setStatus", { id: "part-2", status: "blocked" });
  await ask("setStatus: blocked", "setStatus", {
    id: "part-2",
    status: "blocked",
    blockedReason: "No key",
    actor,
  });
  await ask("confirm: before the parts are done", "confirm", { id: "item" });
  for (const [id, status] of [
    ["part-1", "done"],
    ["part-2", "done"],
    ["part-3", "cancelled"],
  ]) {
    await ask(`setStatus: ${id} is ${status}`, "setStatus", { id, status });
  }
  await ask("setStatus: an item that waits for the user", "setStatus", {
    id: "item",
    status: "done",
    actor,
  });
  await untilSeen("an item that waits for its confirmation", (tasks) =>
    tasks.some(({ rollup }) => rollup?.awaitingConfirmation),
  );
  await ask("confirm", "confirm", { id: "item", actor: { type: "user", label: "Me" } });
  await ask("confirm: twice", "confirm", { id: "item" });
  await untilSeen("a confirmed item", (tasks) => tasks.some(({ confirmedAt }) => confirmedAt));
  await ask("getDetail", "getDetail", { id: "item" });

  await ask("delete: one part", "delete", { id: "part-1" });
  await ask("delete: an item without its parts", "delete", { id: "item" });
  await ask("create: another item", "create", { id: "tree", projectId, title: "Tree" });
  await ask("create: its part", "create", {
    id: "leaf",
    projectId,
    title: "Leaf",
    parentTaskId: "tree",
  });
  await ask("delete: an item with its parts", "delete", { id: "tree", cascade: true });
  await ask("delete: a task that is gone", "delete", { id: "gone" });
  await untilSeen("what is left", (tasks) =>
    tasks.every(({ id }) => !["part-1", "tree", "leaf"].includes(id)),
  );
  subscription.interrupt();
}

const message = (id, text) => ({ id, at: "2027-01-01T00:00:00.000Z", text });

/** A document with one idle team, one team at work and an agent of no team. */
const workspaceDocument = (projectId) => ({
  version: 1,
  projectId,
  extra: { kept: [1, 2.5, null, "ê"] },
  groups: [
    { id: "idle", name: "Idle" },
    { id: "busy", name: "Busy" },
  ],
  agents: [
    {
      id: "a1",
      groupId: "idle",
      status: "planning",
      progress: 40,
      currentTask: "Think",
      threadId: "thread-old",
      worktree: "/old",
      keptWorktree: true,
    },
    { id: "a2", groupId: "busy", status: "idle" },
    { id: "a3", status: "idle" },
  ],
  edges: [
    { id: "e1", source: "a1", target: "a3" },
    { id: "e2", source: "a2", target: "a3" },
  ],
  tasks: [
    { id: "t1", agentId: "a1" },
    { id: "t2", queued: { groupId: "idle" } },
    { id: "t3", agentId: "a3" },
  ],
  proposals: [{ id: "p1", createdBy: "a1" }],
  groupRequests: [
    { id: "r1", groupId: "idle", status: "done" },
    { id: "r2", groupId: "busy", status: "running" },
  ],
  events: [
    { id: "v1", groupId: "idle" },
    { id: "v2", agentId: "a3" },
  ],
  messages: {
    idle: [message("m1", "one"), message("m2", "two"), message("m3", "three")],
    a1: [message("m4", "four")],
    a3: [message("m5", "five")],
  },
  tombstones: { agents: ["a0"] },
  viewport: { x: 1.5, y: -2, zoom: 1 },
});

async function teamsOf(client, [projectId, otherId], record) {
  const ask = async (name, method, payload) => {
    const answer = outcome(await client.request(`teamWorkspace.${method}`, payload));
    record(name, answer);
    return answer;
  };
  await ask("get: nothing yet", "get", { projectId });
  const state = JSON.stringify(workspaceDocument(projectId));
  const first = await ask("save: the first", "save", { projectId, state });
  const second = await ask("save: with its revision", "save", {
    projectId,
    state,
    revision: first.revision,
  });
  expect(second.revision > first.revision, "A save keeps its revision", [first, second]);
  await ask("save: with an old revision", "save", { projectId, state, revision: first.revision });
  await ask("get: all of it", "get", { projectId });
  await ask("get: the last message of each", "get", { projectId, messagesPerConversation: 1 });
  await ask("get: older messages", "get", {
    projectId,
    messagesWindow: { conversationId: "idle", before: "m3", limit: 1 },
  });

  const lease = (clientId, ttlMs) => ({ projectId, requestId: "r1", clientId, ttlMs });
  const { ttlMs: _ttlMs, ...bare } = lease("tab-1");
  await ask("claimRequest", "claimRequest", lease("tab-1", 86_400_000));
  await ask("claimRequest: again", "claimRequest", bare);
  await ask("claimRequest: another tab", "claimRequest", lease("tab-2", 60_000));
  const release = { projectId, requestId: "r1" };
  await ask("releaseRequest: another tab", "releaseRequest", { ...release, clientId: "tab-2" });
  await ask("releaseRequest", "releaseRequest", { ...release, clientId: "tab-1" });
  await ask("claimRequest: once it is free", "claimRequest", lease("tab-2", 60_000));
  const settled = { ...release, clientId: "tab-2", settled: true };
  await ask("releaseRequest: answered", "releaseRequest", settled);
  await ask("claimRequest: once it is answered", "claimRequest", lease("tab-1", 60_000));
  await ask("claimRequest: a lease that ends", "claimRequest", {
    ...lease("tab-1", 1),
    requestId: "r3",
  });
  await sleep(20);
  await ask("claimRequest: after its end", "claimRequest", {
    ...lease("tab-2", 60_000),
    requestId: "r3",
  });

  const move = { fromProjectId: projectId, toProjectId: otherId };
  await ask("moveTeam: a team that is missing", "moveTeam", { ...move, groupId: "nobody" });
  await ask("moveTeam: a team at work", "moveTeam", { ...move, groupId: "busy" });
  await ask("moveTeam: to its own project", "moveTeam", {
    ...move,
    toProjectId: projectId,
    groupId: "idle",
  });
  await ask("moveTeam", "moveTeam", { ...move, groupId: "idle" });
  await ask("get: the project it left", "get", { projectId });
  await ask("get: the project it is in", "get", { projectId: otherId });
  await ask("moveTeam: back", "moveTeam", {
    fromProjectId: otherId,
    toProjectId: projectId,
    groupId: "idle",
  });
  await ask("get: after the way back", "get", { projectId });
}

export const tasksTeamFlow = {
  name: "tasks-and-team-workspace",
  async run({ client, backend }, record) {
    const projects = [];
    for (const name of ["one", "two"]) {
      const ids = makeIds();
      const workspace = NodePath.join(backend.tmp, `workspace-tasks-${name}`);
      NodeFS.mkdirSync(workspace, { recursive: true });
      await createProject(client, ids, workspace, `Tasks ${name}`);
      projects.push(ids.projectId);
    }
    unwrapExit(await client.request("server.getConfig", {}), "server.getConfig");
    await tasksOf(client, projects[0], record);
    await teamsOf(client, projects, record);
    if (backend.backend !== "node") {
      requireAnsweredByOrtresd(backend.home, [...TASK_METHODS, ...TEAM_METHODS]);
    }
  },
};
