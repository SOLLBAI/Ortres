import { describe, expect, it } from "vite-plus/test";

import {
  EVENT_RETENTION,
  MESSAGE_RETENTION,
  REQUEST_RETENTION,
  SAVED_MESSAGE_PAGE,
  SHRUNK_TEXT_LENGTH,
  TASK_RETENTION,
  fitWorkspaceSaveJson,
  retainWorkspaceState,
  workspaceSaveJson,
} from "./workspaceRetention";
import type { AgentsWorkspaceState } from "./types";

const AT = "2026-01-01T10:00:00.000Z";

function state(): AgentsWorkspaceState {
  const messages = Array.from({ length: MESSAGE_RETENTION + 5 }, (_, index) => ({
    id: `m${index + 1}`,
    role: "user" as const,
    text: "x",
    at: AT,
  }));
  return {
    version: 1,
    projectId: "p",
    agents: [],
    edges: [],
    groups: [],
    tasks: Array.from({ length: TASK_RETENTION + 5 }, (_, index) => ({
      id: `t${index + 1}`,
    })),
    messages: { agent: messages },
    groupRequests: Array.from({ length: REQUEST_RETENTION + 5 }, (_, index) => ({
      id: `r${index + 1}`,
    })),
    events: Array.from({ length: EVENT_RETENTION + 5 }, (_, index) => ({
      id: `e${index + 1}`,
      at: AT,
      agentId: null,
      text: "x",
      tone: "info" as const,
    })),
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  } as unknown as AgentsWorkspaceState;
}

describe("workspace retention", () => {
  it("keeps the recent tasks, requests and events", () => {
    const retained = retainWorkspaceState(state());
    expect(retained.tasks.at(-1)?.id).toBe(`t${TASK_RETENTION + 5}`);
    expect(retained.tasks[0]?.id).toBe("t6");
    expect(retained.groupRequests?.length).toBe(REQUEST_RETENTION);
    expect(retained.events.length).toBe(EVENT_RETENTION);
    expect(retained.messages["agent"]?.length).toBe(MESSAGE_RETENTION);
  });

  it("never drops open work, nor the finished task a waiting one depends on", () => {
    const full = state();
    const retained = retainWorkspaceState({
      ...full,
      tasks: [
        { id: "first", status: "completed" },
        { id: "waiting", status: "queued", queue: { afterIds: ["first"] } },
        { id: "working", status: "running" },
        ...full.tasks,
      ],
      groupRequests: [{ id: "running", status: "running" }, ...(full.groupRequests ?? [])],
    } as unknown as AgentsWorkspaceState);
    expect(retained.tasks.length).toBe(TASK_RETENTION);
    expect(retained.tasks.slice(0, 4).map((task) => task.id)).toEqual([
      "first",
      "waiting",
      "working",
      "t9",
    ]);
    expect(retained.groupRequests?.length).toBe(REQUEST_RETENTION);
    expect(retained.groupRequests?.[0]?.id).toBe("running");
  });

  it("leaves a state already under the caps untouched", () => {
    const small = {
      ...state(),
      messages: { agent: [] },
      tasks: [],
      groupRequests: [],
      events: [],
    };
    expect(retainWorkspaceState(small)).toBe(small);
  });

  it("uploads only the latest page of each conversation", () => {
    const saved = JSON.parse(workspaceSaveJson(state())) as {
      messages: Record<string, ReadonlyArray<{ id: string }>>;
    };
    expect(saved.messages["agent"]?.length).toBe(SAVED_MESSAGE_PAGE);
    expect(saved.messages["agent"]?.at(-1)?.id).toBe(`m${MESSAGE_RETENTION + 5}`);
  });

  it("leaves out conversations the server already took in the last confirmed save", () => {
    const current = state();
    const other = [{ id: "o1", role: "user" as const, text: "x", at: AT }];
    const withOther = { ...current, messages: { ...current.messages, other } };
    const saved = JSON.parse(workspaceSaveJson(withOther, { agent: current.messages.agent! })) as {
      messages: Record<string, unknown>;
    };
    expect(Object.keys(saved.messages)).toEqual(["other"]);
  });
});

describe("a save kept under the server's limit", () => {
  const long = "x".repeat(5_000);
  const task = (id: string, status: string, extra: object = {}) => ({
    id,
    agentId: "w",
    title: `${id} ${long}`,
    status,
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: long,
    ...extra,
  });
  function busy(): AgentsWorkspaceState {
    return {
      version: 1,
      projectId: "p",
      agents: [],
      edges: [],
      groups: [],
      tasks: [
        ...Array.from({ length: 40 }, (_, index) => task(`done${index}`, "completed")),
        task("dep", "completed"),
        task("waiting", "queued", { queue: { groupId: "g", key: "k", afterIds: ["dep"] } }),
        task("running", "running"),
      ],
      messages: {},
      groupRequests: [
        { id: "r1", groupId: "g", agentId: "w", status: "done", text: long, createdAt: AT },
        { id: "r2", groupId: "g", agentId: "w", status: "running", text: long, createdAt: AT },
      ],
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: AT,
    } as unknown as AgentsWorkspaceState;
  }
  const parse = (json: string) =>
    JSON.parse(json) as {
      tasks: Array<{ id: string; title: string; result: string }>;
      groupRequests: Array<{ id: string; text: string }>;
    };

  it("sends the whole state when it fits", () => {
    const whole = workspaceSaveJson(busy());
    expect(fitWorkspaceSaveJson(busy(), null, whole.length)).toBe(whole);
  });

  it("cuts the long text of settled work first and keeps unsettled work whole", () => {
    const whole = workspaceSaveJson(busy()).length;
    const saved = parse(fitWorkspaceSaveJson(busy(), null, whole - 1));
    expect(saved.tasks).toHaveLength(43);
    const done = saved.tasks.find((entry) => entry.id === "done0")!;
    expect(done.result).toHaveLength(SHRUNK_TEXT_LENGTH + 1);
    expect(saved.tasks.find((entry) => entry.id === "waiting")!.result).toBe(long);
    expect(saved.tasks.find((entry) => entry.id === "running")!.result).toBe(long);
    expect(saved.groupRequests.find((entry) => entry.id === "r1")!.text).toHaveLength(
      SHRUNK_TEXT_LENGTH + 1,
    );
    expect(saved.groupRequests.find((entry) => entry.id === "r2")!.text).toBe(long);
  });

  it("then leaves out the oldest settled tasks, but never one a waiting task needs", () => {
    const json = fitWorkspaceSaveJson(busy(), null, 70_000);
    expect(json.length).toBeLessThanOrEqual(70_000);
    const ids = parse(json).tasks.map((entry) => entry.id);
    expect(ids).toContain("dep");
    expect(ids).toContain("waiting");
    expect(ids).toContain("running");
    expect(ids).not.toContain("done0");
    expect(ids).toContain("done39");
  });
});
