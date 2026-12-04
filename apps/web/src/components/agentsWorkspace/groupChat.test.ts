import { describe, expect, it } from "vite-plus/test";

import { msg } from "gt-react";

import {
  finalizeGroupRequests,
  isGroupVisibleMessage,
  startGroupRequest,
  workspaceMessageText,
} from "./groupChat";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";
import { parseWorkspaceState } from "./workspaceData";

const AT = "2026-01-01T10:00:00.000Z";
const LATER = "2026-01-01T10:00:05.000Z";

function agent(): WorkspaceAgent {
  return {
    id: "backend",
    name: "Backend",
    groupId: "team",
    status: "idle",
    progress: 0,
    currentTask: "No active task",
    parentId: null,
  } as unknown as WorkspaceAgent;
}

function group(): WorkspaceGroup {
  return {
    id: "team",
    name: "Team",
    color: "#5b8cff",
    leaderId: "backend",
    deputyId: "backend",
    collapsed: false,
  };
}

function state(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project",
    agents: [agent()],
    groups: [group()],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

function startedState(): AgentsWorkspaceState {
  return startGroupRequest(state(), {
    groupId: "team",
    agentId: "backend",
    text: "Please add the OAuth callback",
    requestId: "req-1",
    at: AT,
  });
}

function withAgentStatus(
  current: AgentsWorkspaceState,
  status: WorkspaceAgent["status"],
): AgentsWorkspaceState {
  return {
    ...current,
    agents: current.agents.map((candidate) => ({ ...candidate, status })),
  };
}

describe("startGroupRequest", () => {
  it("stores only the user's request and starts that one agent's work", () => {
    const started = startedState();
    const log = started.messages.team ?? [];

    expect(log).toHaveLength(1);
    expect(log[0]).toMatchObject({
      role: "user",
      recipientId: "backend",
      requestId: "req-1",
      visibility: "group",
    });
    expect(log.some((message) => message.role === "system")).toBe(false);

    const backend = started.agents[0]!;
    expect(backend.status).toBe("running");
    expect(backend.currentTask).toBe("Please add the OAuth callback");
    // The working session owns the task; the group does not get a task message.
    expect(started.tasks).toHaveLength(1);
    expect(started.tasks[0]?.title).toBe("Please add the OAuth callback");
    expect(started.groupRequests).toEqual([
      expect.objectContaining({ agentId: "backend", status: "running", messageId: "req-1" }),
    ]);
  });
});

describe("finalizeGroupRequests", () => {
  it("posts exactly one final answer from the agent, linked to the request", () => {
    const finalized = finalizeGroupRequests(withAgentStatus(startedState(), "completed"), {
      at: LATER,
      newId: () => "final-1",
    });
    const finals = (finalized.messages.team ?? []).filter((message) => message.final === true);

    expect(finals).toHaveLength(1);
    expect(finals[0]).toMatchObject({
      role: "agent",
      senderId: "backend",
      requestId: "req-1",
      replyToId: "req-1",
      visibility: "group",
    });
    expect(finals[0]?.text).toContain("Done");
    expect(finalized.groupRequests?.[0]?.status).toBe("done");
  });

  it("posts one failure summary for a blocked run", () => {
    const finalized = finalizeGroupRequests(withAgentStatus(startedState(), "failed"), {
      at: LATER,
      newId: () => "final-1",
    });
    const finals = (finalized.messages.team ?? []).filter((message) => message.final === true);

    expect(finals).toHaveLength(1);
    expect(finals[0]?.text).toContain("Could not finish");
    expect(finalized.groupRequests?.[0]?.status).toBe("failed");
  });

  it("is idempotent", () => {
    const once = finalizeGroupRequests(withAgentStatus(startedState(), "completed"), {
      at: LATER,
      newId: () => "final-1",
    });
    expect(finalizeGroupRequests(once, { at: LATER, newId: () => "final-2" })).toBe(once);
  });

  it("does not duplicate a final that survived a reload", () => {
    const saved = JSON.stringify(
      finalizeGroupRequests(withAgentStatus(startedState(), "completed"), {
        at: LATER,
        newId: () => "final-1",
      }),
    );
    const reloaded = parseWorkspaceState(saved, "project")!;
    const unsettled: AgentsWorkspaceState = {
      ...reloaded,
      groupRequests:
        reloaded.groupRequests?.map((request) => ({
          ...request,
          status: "running" as const,
        })) ?? [],
      agents: reloaded.agents.map((candidate) => ({ ...candidate, status: "completed" as const })),
    };
    const finalized = finalizeGroupRequests(unsettled, { at: LATER, newId: () => "final-2" });

    expect(
      (finalized.messages.team ?? []).filter((message) => message.final === true),
    ).toHaveLength(1);
    expect(finalized.groupRequests?.[0]?.status).toBe("done");
  });
});

describe("isGroupVisibleMessage", () => {
  const base = { id: "m", text: "x", at: AT };

  it("shows requests, final answers and pre-contract messages only", () => {
    expect(isGroupVisibleMessage({ ...base, role: "user", requestId: "r1" })).toBe(true);
    expect(isGroupVisibleMessage({ ...base, role: "agent", requestId: "r1", final: true })).toBe(
      true,
    );
    // Legacy messages have no request id.
    expect(isGroupVisibleMessage({ ...base, role: "agent" })).toBe(true);
    expect(isGroupVisibleMessage({ ...base, role: "system" })).toBe(true);
  });

  it("hides session-only and unfinished agent messages", () => {
    expect(
      isGroupVisibleMessage({ ...base, role: "agent", requestId: "r1", visibility: "session" }),
    ).toBe(false);
    expect(isGroupVisibleMessage({ ...base, role: "agent", requestId: "r1" })).toBe(false);
    expect(isGroupVisibleMessage({ ...base, role: "user", visibility: "session" })).toBe(false);
  });
});

describe("workspaceMessageText", () => {
  it("shows the final answer as readable text, not the encoded msg() string", () => {
    expect(workspaceMessageText(msg("Done: {task}", { task: "@7 xin chào" }))).toBe(
      "Done: @7 xin chào",
    );
  });

  it("leaves what the user typed untouched, braces included", () => {
    expect(workspaceMessageText("@7 hello {name}")).toBe("@7 hello {name}");
  });
});
