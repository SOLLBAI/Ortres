import { describe, expect, it } from "vite-plus/test";

import { canChangeAgentModel } from "./agentModelLock";
import { shownAgentStatus, waitsForContinueOnly } from "./heldRuns";
import type { WorkspaceAgent, WorkspaceGroupRequest } from "./types";
import { teamSessions, teamStatus } from "./workspaceChat";
import { createAgent } from "./workspaceData";

const member = (id: string, status: WorkspaceAgent["status"]) =>
  ({ id, name: id, groupId: "team", status }) as unknown as WorkspaceAgent;
const held = (agentId: string) =>
  ({
    id: `r-${agentId}`,
    agentId,
    status: "running",
    interrupted: { status: "interrupted", workSoFar: "" },
  }) as unknown as WorkspaceGroupRequest;
const live = (agentId: string) =>
  ({ id: `l-${agentId}`, agentId, status: "running" }) as unknown as WorkspaceGroupRequest;

describe("members stopped by the user (#779)", () => {
  it("shows a member that only waits for Continue as paused, and the team as not running", () => {
    const requests = [held("a"), held("b")];
    expect(waitsForContinueOnly(requests, "a")).toBe(true);
    expect(shownAgentStatus(member("a", "running"), requests)).toBe("paused");
    expect(teamStatus([member("a", "running"), member("b", "running")], requests)).toBe("paused");
    // Without the requests the old reading stays.
    expect(teamStatus([member("a", "running")])).toBe("running");
  });

  it("keeps a member with a live run running", () => {
    const requests = [held("a"), live("a")];
    expect(waitsForContinueOnly(requests, "a")).toBe(false);
    expect(teamStatus([member("a", "running")], requests)).toBe("running");
  });

  it("shows a stopped member's session row as paused, not running, after Stop all", () => {
    const session = (id: string) => ({
      ...createAgent({ name: id, role: "Developer" }),
      id,
      status: "running" as const,
      threadId: `thread-${id}`,
    });
    const [stopped, working] = [session("a"), session("b")];
    const sessions = teamSessions([stopped, working], [], () => "", null, undefined, [
      held("a"),
      live("b"),
    ]);
    expect(sessions.map((session) => session.status)).toEqual(["paused", "running"]);
  });

  it("lets the model change while a member waits for Continue, not while it runs", () => {
    expect(canChangeAgentModel(member("a", "running"), [], [held("a")])).toBe(true);
    expect(canChangeAgentModel(member("a", "running"), [], [live("a")])).toBe(false);
    expect(canChangeAgentModel(member("a", "running"), [])).toBe(false);
  });

  it("shows a legacy stopped member saved as failed as idle, not blocked", () => {
    const legacy = {
      id: "r-a",
      agentId: "a",
      status: "failed",
    } as WorkspaceGroupRequest;
    expect(shownAgentStatus(member("a", "failed"), [legacy])).toBe("idle");
    expect(teamStatus([member("a", "failed")], [legacy])).not.toBe("blocked");

    const real = { ...legacy, lastFailure: "transport_error|ECONNRESET|socket closed" };
    expect(shownAgentStatus(member("a", "failed"), [real])).toBe("failed");
    expect(teamStatus([member("a", "failed")], [real])).toBe("attention");
  });
});
