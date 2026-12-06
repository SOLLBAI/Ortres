import { describe, expect, it } from "vite-plus/test";

import {
  memberIsBusy,
  releasableMemberWorktree,
  WORKTREE_RELEASE_RETRY_MS,
  withWorktreeRemoved,
} from "./memberWorktrees";
import { seedWorkspace } from "./workspaceData";

describe("member worktrees", () => {
  const state = seedWorkspace("project", "C:/repo");
  const group = { ...state.groups[0]!, leaderId: "lead", deputyId: null };
  const groups = [group];
  const member = { groupId: group.id, agentId: "dev" };

  it("removes a member's own worktree once its task is done", () => {
    expect(releasableMemberWorktree({ groups }, member, "C:/wt/t3-1234", "C:/repo")).toBe(true);
  });

  it("keeps the manager's worktree, the project folder, and teams without member worktrees", () => {
    const lead = { groupId: group.id, agentId: "lead" };
    expect(releasableMemberWorktree({ groups }, lead, "C:/wt/t3-1234", "C:/repo")).toBe(false);
    expect(releasableMemberWorktree({ groups }, member, "c:\\repo\\", "C:/repo")).toBe(false);
    expect(releasableMemberWorktree({ groups }, member, null, "C:/repo")).toBe(false);
    const shared = [{ ...group, memberWorktrees: false }];
    expect(releasableMemberWorktree({ groups: shared }, member, "C:/wt/t3-1234", "C:/repo")).toBe(
      false,
    );
  });

  it("marks and clears a removed worktree on the agent", () => {
    const agent = state.agents[0]!;
    const marked = withWorktreeRemoved(state, agent.id, true);
    expect(marked.agents[0]?.worktreeRemoved).toBe(true);
    expect("worktreeRemoved" in withWorktreeRemoved(marked, agent.id, false).agents[0]!).toBe(
      false,
    );
  });
});

describe("retrying a member worktree removal", () => {
  it("retries only while the member is idle, a few times over ten minutes", () => {
    const request = (status: "running" | "done") => ({
      id: "r",
      groupId: "team",
      agentId: "kc8",
      messageId: "m",
      text: "Fix #258",
      status,
      createdAt: "2026-12-06T08:00:00.000Z",
    });
    expect(memberIsBusy({ groupRequests: [request("running")] }, "kc8")).toBe(true);
    expect(memberIsBusy({ groupRequests: [request("done")] }, "kc8")).toBe(false);
    expect(memberIsBusy({ groupRequests: [request("running")] }, "kc9")).toBe(false);
    expect(memberIsBusy({}, "kc8")).toBe(false);
    expect(WORKTREE_RELEASE_RETRY_MS.length).toBeGreaterThan(0);
    expect(WORKTREE_RELEASE_RETRY_MS.reduce((sum, wait) => sum + wait, 0)).toBeLessThanOrEqual(
      15 * 60_000,
    );
  });
});
