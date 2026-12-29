/**
 * Tasks and the team workspace: every `tasks.*` and `teamWorkspace.*` write with a good call, its
 * refusals and the races it has, what `tasks.subscribe` sends after each of them, and the stored
 * document after each save.
 */
import * as NodePath from "node:path";

import { createProject, makeIds } from "./flows.mjs";
import { deepEqual, makeGitRepository, unwrapExit } from "./harness.mjs";
import { expect, expectEqual } from "./thread-flows.mjs";

const WAIT_MS = 60_000;

/** The latest value of a stream, and a wait for the value that holds. */
function follow(client, tag, payload) {
  let latest;
  let notify = () => {};
  const subscription = client.stream(tag, payload, (value) => {
    latest = value;
    notify();
  });
  const until = (what, holds) =>
    new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        reject(new Error(`Timed out waiting for ${what}: ${JSON.stringify(latest)}`));
      }, WAIT_MS);
      notify = () => {
        if (latest === undefined || !holds(latest)) return;
        clearTimeout(timeout);
        notify = () => {};
        resolve(latest);
      };
      notify();
    });
  return { until, interrupt: subscription.interrupt };
}

const member = (id, groupId, fields = {}) => ({
  id,
  name: id,
  groupId,
  status: "idle",
  x: 0,
  y: 0,
  instructions: `Work as ${id}`,
  ...fields,
});

const teamDocument = (projectId, fields = {}) => ({
  version: 1,
  projectId,
  groups: [{ id: "group-1", name: "Team", leaderId: "lead" }],
  agents: [member("lead", "group-1"), member("hand", "group-1")],
  edges: [],
  tasks: [],
  groupRequests: [],
  proposals: [],
  events: [],
  messages: {
    "group-1": [1, 2, 3].map((n) => ({ id: `m${n}`, text: `message ${n}`, at: n })),
  },
  ...fields,
});

async function tasks(client, projectId, otherProjectId, record) {
  const list = follow(client, "tasks.subscribe", { projectId });
  record("tasks at the start", await list.until("the first list", () => true));

  /** A write that is accepted, and the list that shows it. */
  const write = async (step, method, payload) => {
    const value = unwrapExit(await client.request(method, payload), step);
    record(step, value);
    const shown = (all) => {
      const found = all.tasks.find(({ id }) => id === (value.task?.id ?? value.id));
      return value.task === undefined ? found === undefined : deepEqual(found, value.task);
    };
    record(`the list after ${step}`, await list.until(`the list after ${step}`, shown));
    return value.task;
  };
  const refused = async (step, method, payload) => {
    const exit = await client.request(method, payload);
    expectEqual(exit._tag, "Failure", step);
    record(step, exit);
  };

  const create = (id, fields = {}) =>
    write(`create ${id}`, "tasks.create", { id, projectId, title: `Title of ${id}`, ...fields });
  await create("task:item", {
    description: "A backlog item",
    priority: "high",
    phase: "planning",
    requiresConfirmation: true,
    criteria: [{ label: "it works", satisfied: false }],
    expectedOutput: "a report",
  });
  await create("task:part", { parentTaskId: "task:item", sortIndex: 1 });
  await create("task:after", { dependencies: ["task:part"], assignedAgent: "Ada" });
  await create("task:plain");
  await refused("create under a parent that is not there", "tasks.create", {
    projectId,
    title: "Lost",
    parentTaskId: "task:none",
  });
  await refused("create under a parent of another project", "tasks.create", {
    projectId: otherProjectId,
    title: "Stray",
    parentTaskId: "task:item",
  });
  await refused("create a blocked task without a reason", "tasks.create", {
    projectId,
    title: "Stuck",
    status: "blocked",
  });

  await write("update", "tasks.update", {
    id: "task:plain",
    title: "A new title",
    priority: "low",
    assignedAgent: "Grace",
    artifacts: [{ label: "notes", path: "notes.md" }],
    dueAt: "2030-01-02T03:04:05.000Z",
  });
  await write("update that clears", "tasks.update", {
    id: "task:plain",
    requireExisting: true,
    assignedAgent: null,
    dueAt: null,
  });
  await refused("update a task that is not there", "tasks.update", {
    id: "task:none",
    requireExisting: true,
    title: "Nothing",
  });
  await refused("update into a loop", "tasks.update", {
    id: "task:item",
    parentTaskId: "task:part",
  });

  await write("set in progress", "tasks.setStatus", {
    id: "task:part",
    status: "in_progress",
    progress: 40,
  });
  await write("set blocked", "tasks.setStatus", {
    id: "task:part",
    status: "blocked",
    blockedReason: "waiting for a key",
  });
  await refused("a user sets failed", "tasks.setStatus", { id: "task:part", status: "failed" });
  await refused("blocked without a reason", "tasks.setStatus", {
    id: "task:plain",
    status: "blocked",
  });
  await refused("done with a part left", "tasks.setStatus", { id: "task:item", status: "done" });
  await refused("status of a task that is not there", "tasks.setStatus", {
    id: "task:none",
    status: "done",
  });

  await write("claim", "tasks.claim", { id: "task:item", teamId: "team-a" });
  await write("claim again by the same team", "tasks.claim", {
    id: "task:item",
    teamId: "team-a",
  });
  await refused("claim by another team", "tasks.claim", { id: "task:item", teamId: "team-b" });
  await refused("claim a part", "tasks.claim", { id: "task:part", teamId: "team-a" });
  await refused("claim a task that is not there", "tasks.claim", {
    id: "task:none",
    teamId: "team-a",
  });
  await refused("update takes it for another team", "tasks.update", {
    id: "task:item",
    teamId: "team-b",
  });

  // Either team may win; only one may. The item is deleted again, since its history names the winner.
  await create("task:raced");
  const race = await Promise.all(
    ["team-c", "team-d"].map((teamId) =>
      client.request("tasks.claim", { id: "task:raced", teamId }),
    ),
  );
  const winners = race.filter((exit) => exit._tag === "Success");
  expectEqual(winners.length, 1, "The teams that claimed one item at once");
  const claimed = await list.until("the claim that won", (all) =>
    all.tasks.some((task) => task.id === "task:raced" && task.teamId !== undefined),
  );
  expectEqual(
    claimed.tasks.find(({ id }) => id === "task:raced").teamId,
    winners[0].value.task.teamId,
    "The team that holds the item",
  );
  record(
    "the claim that lost",
    race.find((exit) => exit._tag === "Failure"),
  );
  await write("delete the raced item", "tasks.delete", { id: "task:raced" });

  await write("assign", "tasks.assign", { id: "task:part", assignedAgent: "Ada" });
  await write("unassign", "tasks.assign", { id: "task:part", assignedAgent: null });
  await refused("assign a task that is not there", "tasks.assign", {
    id: "task:none",
    assignedAgent: "Ada",
  });

  await write("a note", "tasks.addUpdate", { id: "task:part", kind: "note", message: "Looking." });
  await write("an artifact and progress", "tasks.addUpdate", {
    id: "task:part",
    kind: "artifact",
    message: "Wrote it down.",
    progress: 80,
    needsUser: true,
    artifact: { label: "draft", url: "https://example.invalid/draft" },
  });
  await write("a blocker", "tasks.addUpdate", {
    id: "task:after",
    kind: "blocker",
    message: "No access.",
    status: "blocked",
  });
  await refused("a user's update to failed", "tasks.addUpdate", {
    id: "task:part",
    kind: "status",
    message: "Broke.",
    status: "failed",
    actor: { type: "user" },
  });
  await refused("an update of a task that is not there", "tasks.addUpdate", {
    id: "task:none",
    kind: "note",
    message: "Hello.",
  });

  await refused("confirm with a part left", "tasks.confirm", { id: "task:item" });
  await write("finish the part", "tasks.setStatus", { id: "task:part", status: "done" });
  await refused("an agent confirms", "tasks.confirm", {
    id: "task:item",
    actor: { type: "agent", label: "Ada" },
  });
  await refused("done before the user confirmed", "tasks.setStatus", {
    id: "task:item",
    status: "done",
  });
  await refused("confirm a task that does not wait", "tasks.confirm", { id: "task:plain" });
  await refused("confirm a task that is not there", "tasks.confirm", { id: "task:none" });
  await write("confirm", "tasks.confirm", { id: "task:item" });
  await write("confirm again", "tasks.confirm", { id: "task:item" });
  record(
    "the detail of the item",
    unwrapExit(await client.request("tasks.getDetail", { id: "task:item" }), "tasks.getDetail"),
  );

  await write("delete a parent and keep its part", "tasks.delete", { id: "task:item" });
  await create("task:root");
  await create("task:leaf", { parentTaskId: "task:root" });
  await write("delete a tree", "tasks.delete", { id: "task:root", cascade: true });
  await refused("delete a task that is not there", "tasks.delete", { id: "task:root" });
  await refused("update a deleted task", "tasks.update", {
    id: "task:root",
    requireExisting: true,
    title: "Back",
  });
  list.interrupt();
}

async function teamWorkspace(client, projectId, otherProjectId, record) {
  const get = async (step, fields = {}, id = projectId) => {
    const value = unwrapExit(
      await client.request("teamWorkspace.get", { projectId: id, ...fields }),
      step,
    );
    record(step, value);
    return value;
  };
  const call = async (step, method, payload) => {
    const exit = await client.request(method, payload);
    record(step, exit);
    return exit;
  };
  const save = async (step, state, revision, id = projectId) => {
    const exit = await call(step, "teamWorkspace.save", {
      projectId: id,
      state: typeof state === "string" ? state : JSON.stringify(state),
      ...(revision === undefined ? {} : { revision }),
    });
    return exit._tag === "Success" ? exit.value.revision : undefined;
  };

  await get("a workspace that is not there");
  const first = await save("the first save", teamDocument(projectId));
  expect(first !== undefined, "The first save is accepted");
  expectEqual((await get("after the first save")).revision, first, "The revision that is read");
  const second = await save("the next save", teamDocument(projectId, { note: "two" }), first);
  expect(second > first, "A later revision", [first, second]);
  const stale = await save("a stale save", teamDocument(projectId, { note: "stale" }), first);
  expectEqual(stale, undefined, "A stale save is refused");
  await get("after the stale save");
  await get("the latest message", { messagesPerConversation: 1 });
  await get("older messages", {
    messagesWindow: { conversationId: "group-1", before: "m3", limit: 1 },
  });

  const exits = await Promise.all(
    ["left", "right"].map((note) =>
      client.request("teamWorkspace.save", {
        projectId,
        state: JSON.stringify(teamDocument(projectId, { note })),
        revision: second,
      }),
    ),
  );
  expectEqual(exits.filter((exit) => exit._tag === "Success").length, 1, "Saves of one revision");
  record(
    "the save that lost",
    exits.find((exit) => exit._tag === "Failure"),
  );

  const working = [member("lead", "group-1"), member("hand", "group-1", { status: "running" })];
  await save("a team at work", teamDocument(projectId, { agents: working }));
  const locked = await save(
    "a workflow edit of a team at work",
    teamDocument(projectId, {
      agents: working,
      edges: [{ id: "e1", source: "lead", target: "hand", kind: "handoff", condition: "" }],
    }),
  );
  expectEqual(locked, undefined, "The edit is refused");
  await get("after the refused edit");

  const claim = (step, clientId, fields = {}) =>
    call(step, "teamWorkspace.claimRequest", { projectId, requestId: "r1", clientId, ...fields });
  const release = (step, clientId, fields = {}) =>
    call(step, "teamWorkspace.releaseRequest", { projectId, requestId: "r1", clientId, ...fields });
  await claim("claim a request", "tab-1");
  await claim("renew the claim", "tab-1");
  await claim("claim of another tab", "tab-2");
  await release("release by another tab", "tab-2");
  await release("release", "tab-1");
  await claim("claim after the release", "tab-2", { ttlMs: 1 });
  // The lease of one millisecond runs out.
  const deadline = Date.now() + WAIT_MS;
  let taken;
  do {
    taken = await client.request("teamWorkspace.claimRequest", {
      projectId,
      requestId: "r1",
      clientId: "tab-3",
    });
    expect(Date.now() < deadline, "Timed out waiting for the lease to run out", taken);
  } while (taken.value?.claimed === false);
  record("claim of a lease that ran out", taken);
  await release("settle", "tab-3", { settled: true });
  await claim("claim of a settled request", "tab-4");
  await release("release of an unknown request", "tab-1", { requestId: "none" });
  const claims = await Promise.all(
    ["tab-5", "tab-6"].map((clientId) =>
      client.request("teamWorkspace.claimRequest", { projectId, requestId: "r2", clientId }),
    ),
  );
  expectEqual(
    claims.map((exit) => exit.value?.claimed).toSorted(),
    [false, true],
    "Two claims of one request at once",
  );

  const move = (step, groupId, to = otherProjectId) =>
    call(step, "teamWorkspace.moveTeam", {
      fromProjectId: projectId,
      toProjectId: to,
      groupId,
    });
  await move("move to the same project", "group-1", projectId);
  await move("move a team that is not there", "group-none");
  await save(
    "a team with a running request",
    teamDocument(projectId, {
      groupRequests: [{ id: "q1", groupId: "group-1", status: "running" }],
    }),
  );
  await move("move a running team", "group-1");
  await save(
    "a team that can move",
    teamDocument(projectId, {
      agents: [member("lead", "group-1", { threadId: "thread-old" }), member("hand", "group-1")],
    }),
  );
  await save("a target that cannot be read", "not a document", undefined, otherProjectId);
  await move("move into a target that cannot be read", "group-1");
  await save(
    "an empty target",
    teamDocument(otherProjectId, { groups: [], agents: [], messages: {} }),
    undefined,
    otherProjectId,
  );
  await move("move", "group-1");
  // The times in the documents differ from run to run; the normalizer evens them.
  await get("the source after the move");
  await get("the target after the move", {}, otherProjectId);
}

export const teamFlow = {
  name: "tasks-and-team",
  threads: true,
  async run({ backend, client }, record) {
    const ids = makeIds();
    const other = makeIds();
    for (const [project, title] of [
      [ids, "Board"],
      [other, "Other board"],
    ]) {
      const workspace = makeGitRepository(
        NodePath.join(backend.tmp, `workspace-${title.replace(" ", "-")}`),
      );
      await createProject(client, project, workspace, title);
    }
    await tasks(client, ids.projectId, other.projectId, record);
    await teamWorkspace(client, ids.projectId, other.projectId, record);
  },
};
