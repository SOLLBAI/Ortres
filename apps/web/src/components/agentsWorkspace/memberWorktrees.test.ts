import { describe, expect, it } from "vite-plus/test";

import { recoveryWorktree, releasableMemberWorktree, withWorktreeRemoved } from "./memberWorktrees";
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

  it("carries a stopped run's worktree and branch into its recovery session", () => {
    expect(
      recoveryWorktree(
        { worktreePath: "C:/wt/t3-1234", worktreeBranch: "fix/issue-311" },
        "C:/repo",
      ),
    ).toEqual({ path: "C:/wt/t3-1234", branch: "fix/issue-311" });
    // Without a recorded branch the session still reuses the worktree it left its edits in.
    expect(recoveryWorktree({ worktreePath: "C:/wt/t3-1234" }, "C:/repo")).toEqual({
      path: "C:/wt/t3-1234",
      branch: null,
    });
  });

  it("does not carry a worktree when the run was in the project folder or names none", () => {
    expect(
      recoveryWorktree({ worktreePath: "C:/repo", worktreeBranch: "main" }, "C:/repo"),
    ).toBeUndefined();
    expect(recoveryWorktree({}, "C:/repo")).toBeUndefined();
  });
});
