import {
  EnvironmentId,
  ProjectId,
  ProviderInstanceId,
  ThreadId,
  type TeamWorkspaceGetInput,
  type TeamWorkspaceResult,
  type TeamWorkspaceSaveInput,
  type TeamWorkspaceSaveResult,
} from "@ortres/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import type { Tool } from "effect/ai";

import * as IssueService from "../../../issue/IssueService.ts";
import * as ThreadManagementService from "../../../orchestration-v2/ThreadManagementService.ts";
import * as TaskService from "../../../tasks/TaskService.ts";
import * as TeamWorkspaceService from "../../../team/TeamWorkspaceService.ts";
import { type TeamDocument, type TeamDocumentAgent } from "../../../team/teamDocument.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";
import * as McpToolAccess from "../../McpToolAccess.ts";
import * as McpToolAccessTestkit from "../../McpToolAccess.testkit.ts";
import * as TeamHandlers from "./handlers.ts";
import { TeamToolkit } from "./tools.ts";

const PROJECT_ID = ProjectId.make("project:mcp-test");
const THREAD_ID = ThreadId.make("team-manager-thread");
const WORKER_THREAD_ID = ThreadId.make("team-worker-thread");
const at = "2026-12-05T00:00:00.000Z";

const invocation = (threadId: ThreadId): McpInvocationContext.McpInvocationScope => ({
  environmentId: EnvironmentId.make("environment-1"),
  requestNamespace: `session-${threadId}`,
  thread: {
    threadId,
    providerSessionId: `session-${threadId}`,
    providerInstanceId: ProviderInstanceId.make("codex"),
  },
  client: undefined,
  capabilities: new Set(["orchestration"]),
  issuedAt: 1,
});

const agent = (id: string, name: string, threadId: string | undefined): TeamDocumentAgent => ({
  id,
  name,
  role: id === "m" ? "Manager" : "Member",
  providerInstanceId: "codex",
  providerLabel: "Codex",
  harness: "Codex",
  model: "gpt-5",
  skills: id === "m" ? ["planning"] : ["coding"],
  status: "idle",
  currentTask: "",
  progress: 0,
  parentId: id === "m" ? null : "m",
  groupId: "team-1",
  ...(threadId === undefined ? {} : { threadId }),
  instructions: id === "m" ? "Manage the team." : id === "w" ? "Build the backend." : "",
  maxDelegationDepth: 3,
  executionMode: "manual",
  x: 0,
  y: 0,
});

const doc = (): TeamDocument => ({
  version: 1,
  projectId: PROJECT_ID,
  agents: [
    agent("m", "Manager", THREAD_ID),
    agent("w", "Worker", WORKER_THREAD_ID),
    agent("o", "Other", undefined),
  ],
  edges: [{ id: "e1", source: "m", target: "w", kind: "delegation", condition: "always" }],
  groups: [
    {
      id: "team-1",
      name: "Delivery",
      leaderId: "m",
      deputyId: "m",
      ownerIsUser: false,
    },
  ],
  tasks: [],
  proposals: [],
  updatedAt: at,
});

const makeHarness = Effect.fn("makeTeamMcpHarness")(function* (
  initial: TeamDocument = doc(),
  liveThreadIds: ReadonlySet<string> = new Set(),
) {
  const state = yield* Ref.make(JSON.stringify(initial));
  const callerThread = yield* Ref.make<ThreadId | null>(null);
  const promised = new Map();
  const store = Layer.succeed(TeamWorkspaceService.TeamWorkspaceService, {
    get: (_input: TeamWorkspaceGetInput) =>
      Ref.get(state).pipe(
        Effect.map((value): TeamWorkspaceResult => ({ state: value, updatedAt: at })),
      ),
    save: (input: TeamWorkspaceSaveInput) =>
      Ref.set(state, input.state).pipe(
        Effect.as({ updatedAt: at, revision: at } satisfies TeamWorkspaceSaveResult),
      ),
    claimRequest: () => Effect.succeed({ claimed: true }),
    releaseRequest: () => Effect.succeed({ released: true }),
    moveTeam: () => Effect.succeed({ moved: true }),
  });
  // A member's real session, which the team document may not mark running yet. The caller's own
  // thread must look live for `assertLiveCaller`, but the lock excludes the calling turn itself.
  const threads = Layer.mock(ThreadManagementService.ThreadManagementService)({
    getThreadShell: (threadId: ThreadId) =>
      Effect.gen(function* () {
        const caller = yield* Ref.get(callerThread);
        const live = threadId === caller || liveThreadIds.has(threadId);
        return live
          ? McpToolAccessTestkit.liveThreadShell(threadId)
          : {
              ...McpToolAccessTestkit.liveThreadShell(threadId, { activeRunId: null }),
              status: "idle" as const,
              activityRunStatus: null,
            };
      }),
  });
  const dependencies = Layer.mergeAll(
    store,
    threads,
    Layer.mock(TaskService.TaskService)({
      list: () => Effect.succeed({ tasks: [] }),
    }),
    Layer.mock(IssueService.IssueService)({}),
  );
  const toolkit = yield* TeamToolkit.pipe(
    Effect.provide(
      McpToolAccess.HandlersLayer.layer(TeamHandlers.layer).pipe(Layer.provide(dependencies)),
    ),
  );
  const call = <Name extends keyof typeof TeamToolkit.tools>(
    name: Name,
    params: Parameters<typeof toolkit.handle<Name>>[1],
    threadId: ThreadId = THREAD_ID,
  ) =>
    Ref.set(callerThread, threadId).pipe(
      Effect.andThen(
        toolkit.handle(name, params).pipe(
          Stream.unwrap,
          Stream.runCollect,
          Effect.map(
            (chunk) => chunk.at(-1)!.result as Tool.Success<(typeof TeamToolkit.tools)[Name]>,
          ),
          Effect.provideService(McpInvocationContext.McpInvocationContext, invocation(threadId)),
          Effect.provideService(TeamHandlers.PromisedTeamCards, promised),
          Effect.provide(dependencies),
        ),
      ),
    );
  const read = () => Ref.get(state).pipe(Effect.map((value) => JSON.parse(value) as TeamDocument));
  return { call, read };
});

describe("team MCP tools", () => {
  it.effect("a manager gets the full brief, scoped to its team", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const result = yield* harness.call("t3_team_context", {});
      expect(result).toMatchObject({
        role: "manager",
        team: { id: "team-1", managerId: "m" },
        allowedContacts: { m: ["w", "o"], w: ["m"], o: [] },
      });
      expect(result.members?.map((member: { id: string }) => member.id)).toEqual(["m", "w", "o"]);
      expect(result.workflowMermaid).toContain("Manager");
      expect(
        result.members?.find((member: { id: string }) => member.id === "m")?.instructions,
      ).toBe("Manage the team.");
      expect(
        result.members?.find((member: { id: string }) => member.id === "w")?.instructions,
      ).toBe("Build the backend.");
      expect(result.workflowNodeIds).toEqual({ m: "manager", w: "worker", o: "other" });
    }),
  );

  it.effect("a member only sees its own context and allowed contacts", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const result = yield* harness.call("t3_team_context", {}, WORKER_THREAD_ID);
      expect(result).toMatchObject({
        role: "member",
        member: { id: "w", instructions: "Build the backend." },
        allowedContacts: { w: ["m"] },
        managerId: "m",
      });
      expect(result).not.toHaveProperty("members");
      expect(result).not.toHaveProperty("workflowMermaid");
      expect(result).not.toHaveProperty("workflowNodeIds");
    }),
  );

  it.effect("a member cannot plan tasks or change the workflow", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const plan = yield* harness.call(
        "t3_team_plan_tasks",
        {
          goal: "Ship",
          tasks: [{ key: "a", title: "A", assigneeId: "m", priority: "medium" }],
        },
        WORKER_THREAD_ID,
      );
      expect(plan).toMatchObject({ code: "capability_denied" });
      const workflow = yield* harness.call(
        "t3_team_workflow_apply",
        { mermaid: "flowchart LR\n m -->|delegates| w" },
        WORKER_THREAD_ID,
      );
      expect(workflow).toMatchObject({ code: "capability_denied" });
    }),
  );

  it.effect("any member may add a rule, unless the user turned that off or it exists", () =>
    Effect.gen(function* () {
      const withGroup = (patch: Partial<TeamDocument["groups"][number]>) => {
        const initial = doc();
        return { ...initial, groups: initial.groups.map((group) => ({ ...group, ...patch })) };
      };
      const open = yield* makeHarness(withGroup({ rules: [{ text: "Run the tests" }] }));
      expect(
        yield* open.call("team_rule_add", { rule: "Reply in Vietnamese" }, WORKER_THREAD_ID),
      ).toHaveProperty("message", expect.stringContaining("Added"));
      expect(yield* open.call("team_rule_add", { rule: "run the  tests" })).toMatchObject({
        code: "invalid_request",
      });
      const off = yield* makeHarness(withGroup({ rulesFromChat: false }));
      expect(yield* off.call("team_rule_add", { rule: "Reply in Vietnamese" })).toMatchObject({
        code: "invalid_request",
      });
    }),
  );

  it.effect("a member changes and removes only rules the team has", () =>
    Effect.gen(function* () {
      const initial = doc();
      const harness = yield* makeHarness({
        ...initial,
        groups: initial.groups.map((group) => ({
          ...group,
          rules: [{ text: "Run the tests" }, { text: "Reply in Vietnamese" }],
        })),
      });
      const refused = { code: "invalid_request" };
      expect(
        yield* harness.call("team_rule_update", {
          rule: "run the tests",
          newRule: "Run the changed tests",
        }),
      ).toHaveProperty("message");
      expect(
        yield* harness.call("team_rule_update", {
          rule: "Run the tests",
          newRule: "Reply in Vietnamese",
        }),
      ).toMatchObject(refused);
      expect(
        yield* harness.call("team_rule_remove", { rules: ["Reply in Vietnamese"] }),
      ).toHaveProperty("message");
      expect(
        yield* harness.call("team_rule_remove", { rules: ["Run the tests", "Rule 2"] }),
      ).toMatchObject(refused);
    }),
  );

  it.effect("the manager removes any card nobody is working on", () =>
    Effect.gen(function* () {
      const task = (card: number, status: TeamDocument["tasks"][number]["status"]) => ({
        id: `t${card}`,
        agentId: "w",
        title: `Task ${card}`,
        status,
        progress: 0,
        startedAt: at,
        finishedAt: null,
        result: "",
        assignedBy: "m",
        card,
      });
      const harness = yield* makeHarness({
        ...doc(),
        tasks: [task(1, "completed"), task(2, "failed"), task(3, "running")],
      });
      expect(
        yield* harness.call("team_queue_remove", { keys: ["card #1", "card #2"] }),
      ).toHaveProperty("message", expect.stringContaining("2 card(s)"));
      expect(
        yield* harness.call("team_queue_remove", { keys: ["card #1", "card #3"] }),
      ).toMatchObject({ message: expect.stringContaining("team_cancel") });
      expect(yield* harness.call("team_queue_remove", { keys: ["card #9"] })).toMatchObject({
        message: expect.stringContaining("Not on the team's board"),
      });
    }),
  );

  it.effect("a member reads a rule file by name and is told the names otherwise", () =>
    Effect.gen(function* () {
      const initial = doc();
      const harness = yield* makeHarness({
        ...initial,
        groups: initial.groups.map((group) => ({
          ...group,
          ruleFiles: [{ name: "release.md", content: "Tag first." }],
        })),
      });
      expect(
        yield* harness.call("team_rule_read", { file: "Release.md" }, WORKER_THREAD_ID),
      ).toEqual({ name: "release.md", content: "Tag first." });
      expect(yield* harness.call("team_rule_read", { file: "other.md" })).toMatchObject({
        message: expect.stringContaining("release.md"),
      });
    }),
  );

  it.effect("a valid plan is written once and a retry duplicates nothing", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const input = {
        goal: "Ship",
        tasks: [
          { key: "api", title: "Build API", assigneeId: "w", priority: "high" as const },
          {
            key: "ui",
            title: "Build UI",
            assigneeId: "w",
            priority: "medium" as const,
            dependsOn: ["api"],
          },
        ],
      };
      const first = yield* harness.call("t3_team_plan_tasks", input);
      expect(first).toMatchObject({ status: "created" });
      expect(first.taskIds).toHaveLength(2);
      const second = yield* harness.call("t3_team_plan_tasks", input);
      expect(second).toMatchObject({ status: "unchanged", taskIds: [] });
      const stored = yield* harness.read();
      expect(stored.tasks).toHaveLength(2);
      expect(stored.tasks[1]?.dependsOn).toEqual([stored.tasks[0]?.id]);
    }),
  );

  it.effect("an invalid plan creates nothing", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const error = yield* harness.call("t3_team_plan_tasks", {
        goal: "Ship",
        tasks: [{ key: "a", title: "A", assigneeId: "nobody", priority: "low" }],
      });
      expect(error).toMatchObject({ code: "invalid_request" });
      expect((yield* harness.read()).tasks).toEqual([]);
    }),
  );

  it.effect("a plan is a proposal when the team requires approval", () =>
    Effect.gen(function* () {
      const initial = doc();
      const harness = yield* makeHarness({
        ...initial,
        groups: initial.groups.map((group) => ({ ...group, requireApproval: true })),
      });
      const result = yield* harness.call("t3_team_plan_tasks", {
        goal: "Ship",
        tasks: [{ key: "a", title: "A", assigneeId: "w", priority: "medium" }],
      });
      expect(result).toMatchObject({ status: "pending_approval" });
      const stored = yield* harness.read();
      expect(stored.tasks).toEqual([]);
      expect(stored.proposals).toHaveLength(1);
    }),
  );

  it.effect("a valid workflow is applied; an invalid one changes nothing", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const invalid = yield* harness.call("t3_team_workflow_apply", {
        mermaid: `flowchart LR
          m -->|delegates| w
          m -->|delegates| ghost`,
      });
      expect(invalid).toMatchObject({ code: "invalid_request" });
      expect((yield* harness.read()).edges).toHaveLength(1);

      const applied = yield* harness.call("t3_team_workflow_apply", {
        mermaid: `flowchart LR
          m["Manager"] -->|delegates| w["Worker"]
          m -->|delegates| o["Other"]`,
      });
      expect(applied).toMatchObject({ status: "applied" });
      const stored = yield* harness.read();
      expect(stored.edges.map((edge) => `${edge.source}>${edge.target}`)).toEqual(["m>w", "m>o"]);
    }),
  );

  it.effect("a link's changed cap or condition is applied, not reported unchanged", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const baseline = `flowchart LR
        m["Manager"] -->|delegates| w["Worker"]`;
      expect(yield* harness.call("t3_team_workflow_apply", { mermaid: baseline })).toMatchObject({
        status: "applied",
      });

      // Only the cap changes, so the old source>target>kind key called this "already matches".
      const capped = yield* harness.call("t3_team_workflow_apply", {
        mermaid: `flowchart LR
          m["Manager"] -->|delegates max 3| w["Worker"]`,
      });
      expect(capped).toMatchObject({ status: "applied" });
      expect((yield* harness.read()).edges).toMatchObject([
        { source: "m", target: "w", condition: "always", maxLoops: 3 },
      ]);

      // Only the condition changes.
      const conditional = yield* harness.call("t3_team_workflow_apply", {
        mermaid: `flowchart LR
          m["Manager"] -->|delegates on failure, max 3| w["Worker"]`,
      });
      expect(conditional).toMatchObject({ status: "applied" });
      expect((yield* harness.read()).edges).toMatchObject([
        { source: "m", target: "w", condition: "failure", maxLoops: 3 },
      ]);

      // Applying the same code again is unchanged now.
      const again = yield* harness.call("t3_team_workflow_apply", {
        mermaid: `flowchart LR
          m["Manager"] -->|delegates on failure, max 3| w["Worker"]`,
      });
      expect(again).toMatchObject({ status: "unchanged" });
    }),
  );

  it.effect(
    "refuses a workflow apply while a member's live session runs, then applies once idle",
    () =>
      Effect.gen(function* () {
        // The document says Worker is idle; only its real session says it is running.
        const live = yield* makeHarness(doc(), new Set([WORKER_THREAD_ID]));
        const refused = (yield* live.call("t3_team_workflow_apply", {
          mermaid: `flowchart LR
          m["Manager"] -->|delegates| w["Worker"]
          m -->|delegates| o["Other"]`,
        })) as unknown as { readonly code: string; readonly message: string };
        expect(refused).toMatchObject({ code: "invalid_request" });
        expect(refused.message).toContain("The team is running");
        expect(refused.message).toContain("Worker is working");
        expect((yield* live.read()).edges).toHaveLength(1);

        // The manager calls the tool inside its own turn, so its own run and task do not lock it.
        const ownTurnDoc = doc();
        const ownTurn = yield* makeHarness({
          ...ownTurnDoc,
          agents: ownTurnDoc.agents.map((agent) =>
            agent.id === "m" ? { ...agent, status: "running" as const } : agent,
          ),
          tasks: [
            {
              id: "task-own",
              agentId: "m",
              title: "Design the workflow",
              status: "running",
              progress: 0,
              startedAt: at,
              finishedAt: null,
              result: "",
            },
          ],
        });
        expect(
          yield* ownTurn.call("t3_team_workflow_apply", {
            mermaid: `flowchart LR
          m["Manager"] -->|delegates| w["Worker"]
          m -->|delegates| o["Other"]`,
          }),
        ).toMatchObject({ status: "applied" });
        // Another member marked working in the document still locks it.
        const busyDoc = doc();
        const busy = yield* makeHarness({
          ...busyDoc,
          agents: busyDoc.agents.map((agent) =>
            agent.id === "w" ? { ...agent, status: "running" as const } : agent,
          ),
        });
        const busyRefused = (yield* busy.call("t3_team_workflow_apply", {
          mermaid: `flowchart LR
          m["Manager"] -->|delegates| w["Worker"]
          m -->|delegates| o["Other"]`,
        })) as unknown as { readonly code: string; readonly message: string };
        expect(busyRefused).toMatchObject({ code: "invalid_request" });
        expect(busyRefused.message).toContain("Worker is working");

        // With every member idle the same edit succeeds.
        const idle = yield* makeHarness();
        const applied = yield* idle.call("t3_team_workflow_apply", {
          mermaid: `flowchart LR
          m["Manager"] -->|delegates| w["Worker"]
          m -->|delegates| o["Other"]`,
        });
        expect(applied).toMatchObject({ status: "applied" });
        expect((yield* idle.read()).edges.map((edge) => `${edge.source}>${edge.target}`)).toEqual([
          "m>w",
          "m>o",
        ]);
      }),
  );

  it.effect("a non-member thread cannot read a team", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const error = (yield* harness.call(
        "t3_team_context",
        {},
        ThreadId.make("outsider"),
      )) as unknown as { readonly code: string; readonly message: string };
      expect(error).toMatchObject({ code: "invalid_request" });
      expect(error.message).toContain("not a member of a team");
    }),
  );

  it.effect("team_send refuses @name: lines from a non-member thread", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const error = (yield* harness.call(
        "team_send",
        { message: "@Worker: do the work." },
        ThreadId.make("outsider"),
      )) as unknown as { readonly code: string; readonly message: string };
      expect(error).toMatchObject({ code: "invalid_request" });
      expect(error.message).toContain("did nothing");
    }),
  );

  it.effect("a new card's number is known at once and works in the same turn", () =>
    Effect.gen(function* () {
      const initial = doc();
      const task = (id: string, extra: object) => ({
        id,
        agentId: "m",
        title: id,
        status: "queued" as const,
        progress: 0,
        startedAt: at,
        finishedAt: null,
        result: "",
        ...extra,
      });
      const harness = yield* makeHarness({
        ...initial,
        groups: initial.groups.map((group) => ({ ...group, cardCount: 71 })),
        tasks: [
          task("waits", { card: 70, queue: { groupId: "team-1", key: "waits" } }),
          task("held", { agentId: "w", status: "running", card: 71 }),
        ],
      });
      const add = (key: string) =>
        harness.call("team_queue_add", { tasks: [{ key, task: `Do ${key}` }] });
      expect(
        yield* harness.call("team_send", { message: "go", tasks: [{ card: 72, to: "Other" }] }),
      ).toMatchObject({
        message: expect.stringContaining("card #72 is not on"),
      });
      // The first number of the answer is what the team chat reads.
      expect(yield* add("one")).toHaveProperty("message", expect.stringMatching(/^Card #72\./));
      expect(yield* add("two")).toHaveProperty("message", expect.stringMatching(/^Card #73\./));
      expect(yield* add("ONE")).toMatchObject({ code: "invalid_request" });
      expect(
        yield* harness.call("team_send", { message: "go", tasks: [{ card: 72, to: "Other" }] }),
      ).not.toHaveProperty("code");
      expect(yield* harness.call("team_queue_move", { cards: [73, 70] })).not.toHaveProperty(
        "code",
      );
      expect(yield* harness.call("team_queue_move", { cards: [71] })).toMatchObject({
        message: expect.stringContaining("card #71 is not waiting in To do"),
      });
      const context = yield* harness.call("t3_team_context", {});
      expect(context.tasks.map((entry: { card?: number }) => entry.card)).toEqual([70, 71]);
    }),
  );

  it.effect("a card is taken back with new text and a next member in one call", () =>
    Effect.gen(function* () {
      const initial = doc();
      const harness = yield* makeHarness({
        ...initial,
        tasks: [4, 5].map((card) => ({
          id: `t${card}`,
          agentId: "w",
          title: "Fix it",
          status: "running" as const,
          progress: 0,
          startedAt: at,
          finishedAt: null,
          result: "",
          card,
        })),
      });
      const back = { cards: [4], reason: "wrong text", task: "Fix that", position: 1 };
      expect(yield* harness.call("team_task_return", { ...back, to: ["Other"] })).toHaveProperty(
        "message",
        expect.stringContaining("stays in Working until its run has really ended"),
      );
      expect(yield* harness.call("team_task_return", { ...back, to: ["Nobody"] })).toMatchObject({
        code: "invalid_request",
      });
      expect(yield* harness.call("team_task_return", { ...back, cards: [4, 5] })).toMatchObject({
        code: "invalid_request",
      });
    }),
  );

  it.effect("team_queue_add refuses a member who is not the manager", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const error = (yield* harness.call(
        "team_queue_add",
        { tasks: [{ key: "next", task: "Do the work." }] },
        WORKER_THREAD_ID,
      )) as unknown as { readonly code: string; readonly message: string };
      expect(error).toMatchObject({ code: "invalid_request" });
      expect(error.message).toBe("Only the team manager can queue tasks.");
    }),
  );

  it.effect("the manager can still queue tasks", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const result = yield* harness.call("team_queue_add", {
        tasks: [{ key: "next", task: "Do the work." }],
      });
      expect(result.message).toContain("go in To do");
    }),
  );

  it.effect("team_send posts a message, and refuses a reply to a message it cannot find", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        ...doc(),
        messages: { "team-1": [{ id: "agent-mxm1p66i-12-t891f", role: "agent", text: "Which?" }] },
      });
      const sent = yield* harness.call(
        "team_send",
        { message: "@Manager fix/csv", reply: "#m2t891f" },
        WORKER_THREAD_ID,
      );
      expect(sent.message).toContain("Posted to the team chat");
      const error = (yield* harness.call(
        "team_send",
        { message: "main", reply: "m000000" },
        WORKER_THREAD_ID,
      )) as unknown as { readonly code: string; readonly message: string };
      expect(error).toMatchObject({ code: "invalid_request" });
      expect(error.message).toContain("m000000");
    }),
  );

  it.effect("team_send hands out @name: lines, one task per member", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const sent = yield* harness.call("team_send", {
        message: "Report the PR link.\n@Worker: fix the CSV export",
      });
      expect(sent.message).toContain("Worker");
      expect(sent.message).toContain("as a task");
      const error = (yield* harness.call("team_send", {
        message: "Go.\n@Worker: fix the export\n@Worker: fix the login",
      })) as unknown as { readonly code: string; readonly message: string };
      expect(error).toMatchObject({ code: "invalid_request" });
      expect(error.message).toContain("one task per member");
    }),
  );

  it.effect("team_send takes a line about a card in `tasks` as that card's message", () =>
    Effect.gen(function* () {
      const initial = doc();
      const harness = yield* makeHarness({
        ...initial,
        tasks: [
          {
            id: "waits",
            agentId: "m",
            title: "Port it",
            status: "queued" as const,
            progress: 0,
            startedAt: at,
            finishedAt: null,
            result: "",
            card: 148,
            queue: { groupId: "team-1", key: "waits" },
          },
        ],
      });
      expect(
        yield* harness.call("team_send", {
          message: "Go.\n@Worker: card #148 port it",
          tasks: [{ card: 148, to: "Worker" }],
        }),
      ).not.toHaveProperty("code");
    }),
  );

  const takenByWorker = (): TeamDocument => ({
    ...doc(),
    tasks: [
      {
        id: "task-1148",
        agentId: "w",
        title: "Handle issue #1148",
        status: "completed",
        progress: 100,
        startedAt: at,
        finishedAt: at,
        result: "PR opened.",
        queue: { groupId: "team-1", key: "issue-1148-model-rank" },
      },
    ],
  });

  it.effect(
    "team_queue_send refuses a key a member already took instead of claiming it goes out",
    () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness(takenByWorker());
        const error = (yield* harness.call("team_queue_send", {
          tasks: [
            { key: "new-work", to: "Worker" },
            { key: "issue-1148-model-rank", to: "Other" },
          ],
        })) as unknown as { readonly code: string; readonly message: string };
        expect(error).toMatchObject({ code: "invalid_request" });
        expect(error.message).toContain('"issue-1148-model-rank" already left the queue');
        expect(error.message).toContain("Worker took it");
        expect(error.message).not.toContain("next");
      }),
  );

  it.effect("team_queue_edit refuses a key a member already took", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness(takenByWorker());
      const error = (yield* harness.call("team_queue_edit", {
        key: "ISSUE-1148-model-rank",
        to: ["Other"],
      })) as unknown as { readonly code: string; readonly message: string };
      expect(error).toMatchObject({ code: "invalid_request" });
      expect(error.message).toContain("already left the queue");
    }),
  );

  it.effect("team_queue_send still accepts a key queued earlier in the same turn", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const result = yield* harness.call("team_queue_send", {
        tasks: [{ key: "new-work", to: "Other" }],
      });
      expect(result.message).toContain('"new-work" goes to Other next');
    }),
  );

  it.effect("team_queue_send hands out several cards in one call", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const result = yield* harness.call("team_queue_send", {
        tasks: [
          { key: "x-1", to: "Worker" },
          { key: "x-2", to: "Other" },
        ],
      });
      expect(result.message).toContain('"x-1" goes to Worker next; "x-2" goes to Other next');
    }),
  );

  it.effect("team_queue_send warns that a member held after a model failure waits", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        ...doc(),
        tasks: [
          {
            id: "waiting",
            agentId: "m",
            title: "Handle issue #1148",
            status: "queued",
            progress: 0,
            startedAt: at,
            finishedAt: null,
            result: "",
            queue: { groupId: "team-1", key: "issue-1148-model-rank" },
          },
        ],
        groupRequests: [
          {
            id: "req-1",
            groupId: "team-1",
            agentId: "o",
            status: "failed",
            createdAt: at,
            lastFailure: "provider_error||The agent did not accept the model",
            failedOn: "codex\u0000gpt-5",
          },
        ],
      });
      const result = yield* harness.call("team_queue_send", {
        tasks: [{ key: "issue-1148-model-rank", to: "Other" }],
      });
      expect(result.message).toContain('"issue-1148-model-rank" goes to Other next');
      expect(result.message).toContain("Other's last run failed on the model it still runs");
    }),
  );
});
