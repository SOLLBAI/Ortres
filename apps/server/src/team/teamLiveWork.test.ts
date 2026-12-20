import { ProjectId, RuntimeRequestId, ThreadId } from "@ortres/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as McpToolAccessTestkit from "../mcp/McpToolAccess.testkit.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import { runMigrations } from "../persistence/Migrations.ts";
import * as TeamWorkspace from "./TeamWorkspaceService.ts";
import {
  changedWorkflowGroupIds,
  liveWorkingMemberIds,
  workflowWriteRefusal,
} from "./teamLiveWork.ts";
import type { TeamDocument, TeamDocumentAgent } from "./teamDocument.ts";

const PROJECT_ID = ProjectId.make("project:live-work");
const MANAGER_THREAD = ThreadId.make("manager-thread");
const WORKER_THREAD = ThreadId.make("worker-thread");
const at = "2026-12-05T00:00:00.000Z";

const member = (id: string, name: string, threadId?: string): TeamDocumentAgent => ({
  id,
  name,
  role: id === "m" ? "Manager" : "Member",
  providerInstanceId: "codex",
  harness: "Codex",
  model: "gpt-5",
  skills: [],
  status: "idle",
  currentTask: "",
  progress: 0,
  parentId: id === "m" ? null : "m",
  groupId: "team-1",
  ...(threadId === undefined ? {} : { threadId }),
  instructions: "",
  maxDelegationDepth: 3,
  executionMode: "manual",
  x: 0,
  y: 0,
});

const base = (): TeamDocument => ({
  version: 1,
  projectId: PROJECT_ID,
  agents: [member("m", "Manager", MANAGER_THREAD), member("w", "Worker", WORKER_THREAD)],
  edges: [{ id: "e1", source: "m", target: "w", kind: "delegation", condition: "always" }],
  groups: [{ id: "team-1", name: "Delivery", leaderId: "m", deputyId: "m" }],
  tasks: [],
  updatedAt: at,
});

const idleShell = (threadId: ThreadId) => ({
  ...McpToolAccessTestkit.liveThreadShell(threadId, { activeRunId: null }),
  status: "idle" as const,
  activityRunStatus: null,
});

const threadsLayer = (liveThreadIds: ReadonlySet<string>) =>
  Layer.mock(ThreadManagementService.ThreadManagementService)({
    getThreadShell: (threadId: ThreadId) =>
      Effect.succeed(
        liveThreadIds.has(threadId)
          ? McpToolAccessTestkit.liveThreadShell(threadId)
          : idleShell(threadId),
      ),
  });

const refusal = Effect.fn("teamLiveWorkTest.refusal")(function* (
  before: TeamDocument,
  after: TeamDocument,
  live: ReadonlySet<string>,
) {
  return yield* workflowWriteRefusal(JSON.stringify(before), JSON.stringify(after)).pipe(
    Effect.provide(threadsLayer(live)),
  );
});

describe("changedWorkflowGroupIds", () => {
  it("reports a changed link, position or prompt, and ignores status edits", () => {
    const before = base();
    expect(changedWorkflowGroupIds(before, before)).toEqual([]);

    const moved = {
      ...before,
      agents: before.agents.map((agent) => (agent.id === "w" ? { ...agent, x: 120 } : agent)),
    };
    expect(changedWorkflowGroupIds(before, moved)).toEqual(["team-1"]);

    const prompt = {
      ...before,
      agents: before.agents.map((agent) =>
        agent.id === "w" ? { ...agent, instructions: "Ship it." } : agent,
      ),
    };
    expect(changedWorkflowGroupIds(before, prompt)).toEqual(["team-1"]);

    const relinked = {
      ...before,
      edges: [{ id: "e1", source: "w", target: "m", kind: "delegation", condition: "always" }],
    } as TeamDocument;
    expect(changedWorkflowGroupIds(before, relinked)).toEqual(["team-1"]);

    const statusOnly = {
      ...before,
      agents: before.agents.map((agent) => ({ ...agent, status: "completed" as const })),
      tasks: [
        {
          id: "task-1",
          agentId: "w",
          title: "Work",
          status: "completed" as const,
          progress: 100,
          startedAt: at,
          finishedAt: at,
          result: "Done.",
        },
      ],
    };
    expect(changedWorkflowGroupIds(before, statusOnly)).toEqual([]);
  });
});

describe("workflowWriteRefusal", () => {
  it.effect("refuses a workflow edit while a member's live session runs", () =>
    Effect.gen(function* () {
      const before = base();
      const after = {
        ...before,
        edges: [{ id: "e1", source: "w", target: "m", kind: "delegation", condition: "always" }],
      } as TeamDocument;
      const reason = yield* refusal(before, after, new Set([WORKER_THREAD]));
      expect(reason).toContain("The team is running");
      expect(reason).toContain("Worker is working");
    }),
  );

  it.effect("allows the same edit once every live session is idle", () =>
    Effect.gen(function* () {
      const before = base();
      const after = {
        ...before,
        edges: [{ id: "e1", source: "w", target: "m", kind: "delegation", condition: "always" }],
      } as TeamDocument;
      expect(yield* refusal(before, after, new Set())).toBeNull();
    }),
  );

  it.effect("reads who works from the stored copy, not the incoming document", () =>
    Effect.gen(function* () {
      const stored = {
        ...base(),
        agents: base().agents.map((agent) =>
          agent.id === "w" ? { ...agent, status: "running" as const } : agent,
        ),
      };
      // The client claims everyone is idle while it moves a node.
      const incoming = {
        ...base(),
        agents: base().agents.map((agent) => (agent.id === "w" ? { ...agent, x: 300 } : agent)),
      };
      const reason = yield* refusal(stored, incoming, new Set());
      expect(reason).toContain("Worker is working");
    }),
  );

  it.effect("lets the manager's finished turn apply the workflow its answer drew", () =>
    Effect.gen(function* () {
      // Stored: the manager's run is still marked running, its answer not yet saved.
      const stored = {
        ...base(),
        agents: base().agents.map((agent) =>
          agent.id === "m" ? { ...agent, status: "running" as const } : agent,
        ),
        groupRequests: [{ messageId: "ask-1", agentId: "m", groupId: "team-1", status: "running" }],
        messages: { "team-1": [{ id: "ask-1", role: "user", text: "set prompts" }] },
      } as TeamDocument;
      // Incoming: the run ended, its answer is marked applied and the prompt it drew is set.
      const finished = {
        ...stored,
        agents: base().agents.map((agent) =>
          agent.id === "w" ? { ...agent, instructions: "Fix your issue." } : agent,
        ),
        groupRequests: [{ messageId: "ask-1", agentId: "m", groupId: "team-1", status: "done" }],
        messages: {
          "team-1": [
            { id: "ask-1", role: "user", text: "set prompts" },
            {
              id: "answer-1",
              role: "agent",
              senderId: "m",
              requestId: "ask-1",
              text: "```mermaid ...```",
              final: true,
              workflowApplied: true,
            },
          ],
        },
      } as TeamDocument;
      expect(yield* refusal(stored, finished, new Set([MANAGER_THREAD]))).toBeNull();
      // Another member still working keeps the lock.
      expect(yield* refusal(stored, finished, new Set([MANAGER_THREAD, WORKER_THREAD]))).toContain(
        "Worker is working",
      );
      // A run still going may not apply anything yet.
      const midRun = {
        ...finished,
        groupRequests: [{ messageId: "ask-1", agentId: "m", groupId: "team-1", status: "running" }],
      } as TeamDocument;
      expect(yield* refusal(stored, midRun, new Set([MANAGER_THREAD]))).toContain(
        "Manager is working",
      );
    }),
  );

  it.effect("allows a save that only changes statuses while a session runs", () =>
    Effect.gen(function* () {
      const before = base();
      const after = {
        ...before,
        agents: before.agents.map((agent) => ({ ...agent, status: "running" as const })),
      };
      expect(yield* refusal(before, after, new Set([MANAGER_THREAD]))).toBeNull();
    }),
  );
});

describe("liveWorkingMemberIds", () => {
  it.effect(
    "adds a member whose session waits on an approval, even when idle in the document",
    () =>
      Effect.gen(function* () {
        const doc = base();
        const layer = Layer.mock(ThreadManagementService.ThreadManagementService)({
          getThreadShell: (threadId: ThreadId) =>
            Effect.succeed(
              threadId === WORKER_THREAD
                ? {
                    ...McpToolAccessTestkit.liveThreadShell(threadId, { activeRunId: null }),
                    status: "waiting" as const,
                    pendingRuntimeRequest: {
                      id: RuntimeRequestId.make("request-1"),
                      kind: "user_input" as const,
                      createdAt: McpToolAccessTestkit.liveThreadShell(threadId).createdAt,
                    },
                  }
                : idleShell(threadId),
            ),
        });
        const ids = yield* liveWorkingMemberIds(doc, "team-1").pipe(Effect.provide(layer));
        expect([...ids]).toEqual(["w"]);
      }),
  );
});

describe("TeamWorkspaceService save with the workflow lock", () => {
  const storeLayer = TeamWorkspace.layer.pipe(
    Layer.provideMerge(NodeSqliteClient.layer({ filename: ":memory:" })),
    Layer.provideMerge(threadsLayer(new Set([WORKER_THREAD]))),
  );
  const refuseWorkflowEdit = (stored: string, merged: string) =>
    workflowWriteRefusal(stored, merged).pipe(
      Effect.provide(threadsLayer(new Set([WORKER_THREAD]))),
    );

  it.effect(
    "refuses a workflow edit, then accepts the next save that carries no workflow diff",
    () =>
      Effect.gen(function* () {
        yield* runMigrations();
        const teams = yield* TeamWorkspace.TeamWorkspaceService;
        const first = yield* teams.save({ projectId: PROJECT_ID, state: JSON.stringify(base()) });

        const moved = {
          ...base(),
          agents: base().agents.map((agent) => (agent.id === "w" ? { ...agent, x: 300 } : agent)),
        };
        const refused = yield* teams
          .save(
            { projectId: PROJECT_ID, revision: first.revision, state: JSON.stringify(moved) },
            { refuseWorkflowEdit },
          )
          .pipe(Effect.flip);
        expect(refused.reason).toBe("workflowLocked");
        expect(refused.message).toContain("Worker is working");
        const afterRefusal = JSON.parse(
          (yield* teams.get({ projectId: PROJECT_ID })).state ?? "{}",
        );
        expect(afterRefusal).toEqual(base());

        // The client rolled its workflow back; a status and task update now goes through.
        const statusOnly = {
          ...base(),
          agents: base().agents.map((agent) => ({ ...agent, status: "running" as const })),
          updatedAt: "2026-12-05T00:01:00.000Z",
        };
        yield* teams.save(
          { projectId: PROJECT_ID, revision: first.revision, state: JSON.stringify(statusOnly) },
          { refuseWorkflowEdit },
        );
        const saved = JSON.parse((yield* teams.get({ projectId: PROJECT_ID })).state ?? "{}");
        expect(saved).toEqual(statusOnly);
      }).pipe(Effect.provide(storeLayer)),
  );

  it.effect("checks the revision before the workflow lock", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      yield* teams.save({ projectId: PROJECT_ID, state: JSON.stringify(base()) });
      const moved = {
        ...base(),
        agents: base().agents.map((agent) => (agent.id === "w" ? { ...agent, x: 300 } : agent)),
      };
      const stale = yield* teams
        .save(
          {
            projectId: PROJECT_ID,
            revision: "1999-01-01T00:00:00.000Z",
            state: JSON.stringify(moved),
          },
          { refuseWorkflowEdit },
        )
        .pipe(Effect.flip);
      expect(stale.reason).toBeUndefined();
      expect(stale.message).toContain("revision");
    }).pipe(Effect.provide(storeLayer)),
  );
});
