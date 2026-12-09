import { describe, expect, it } from "vite-plus/test";

import {
  EVENT_RETENTION,
  MESSAGE_RETENTION,
  REQUEST_RETENTION,
  SAVED_MESSAGE_PAGE,
  TASK_RETENTION,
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
