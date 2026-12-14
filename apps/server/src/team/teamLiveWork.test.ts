import { ProjectId, RuntimeRequestId, ThreadId } from "@ortres/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as McpToolAccessTestkit from "../mcp/McpToolAccess.testkit.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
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
