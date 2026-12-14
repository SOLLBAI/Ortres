import { describe, expect, it } from "vite-plus/test";

import {
  memberTaskSettled,
  needsOwnWorktree,
  recoveryWorktree,
  releasableMemberWorktree,
  withKeptWorktree,
  withKeptWorktreeGone,
  withWorktreeRemoved,
  worktreeToReuse,
} from "./memberWorktrees";
import type { WorkspaceGroupRequest, WorkspaceTask } from "./types";
import { seedWorkspace } from "./workspaceData";

describe("member worktrees", () => {
  const state = seedWorkspace("project", "C:/repo");
  const group = { ...state.groups[0]!, leaderId: "lead", deputyId: null };
  const groups = [group];
  const member = { groupId: group.id, agentId: "dev" };

  it("removes a member's own worktree once its task is done", () => {
    expect(releasableMemberWorktree({ groups }, member, "C:/wt/t3-1234", "C:/repo")).toBe(true);
  });

  it("keeps the manager's worktree and the project folder", () => {
    const lead = { groupId: group.id, agentId: "lead" };
    expect(releasableMemberWorktree({ groups }, lead, "C:/wt/t3-1234", "C:/repo")).toBe(false);
    expect(releasableMemberWorktree({ groups }, member, "c:\\repo\\", "C:/repo")).toBe(false);
    expect(releasableMemberWorktree({ groups }, member, null, "C:/repo")).toBe(false);
  });

  it("releases a worktree a member got when needed in a team that shares the project folder", () => {
    const shared = [{ ...group, memberWorktrees: false }];
    expect(releasableMemberWorktree({ groups: shared }, member, "C:/wt/t3-1234", "C:/repo")).toBe(
      true,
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

  it("gives a member whose kept worktree is gone a fresh one on its next turn", () => {
    const agent = state.agents[0]!;
    const kept = withKeptWorktree(state, agent.id, { path: "C:/wt/t3-1234", finished: true });
    const gone = withKeptWorktreeGone(kept, agent.id).agents[0]!;
    expect(gone.keptWorktree).toBeUndefined();
    expect(gone.worktreeRemoved).toBe(true);
    expect(worktreeToReuse(gone, false)).toBeUndefined();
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

describe("a member's branch survives a hand-off (issue #312)", () => {
  const request = { agentId: "dev" };
  const task = (status: WorkspaceTask["status"], assignedBy = "dev"): WorkspaceTask =>
    ({
      id: `task-${status}-${assignedBy}`,
      agentId: "other",
      title: "Work",
      status,
      progress: 0,
      startedAt: "",
      finishedAt: null,
      result: "",
      assignedBy,
    }) as WorkspaceTask;

  it("is not settled while work it handed on is still open", () => {
    expect(memberTaskSettled({ tasks: [task("queued")] }, request)).toBe(false);
    expect(memberTaskSettled({ tasks: [task("running")] }, request)).toBe(false);
  });

  it("is settled when no work it handed on is still open", () => {
    expect(memberTaskSettled({ tasks: [] }, request)).toBe(true);
    expect(memberTaskSettled({ tasks: [task("completed")] }, request)).toBe(true);
    expect(memberTaskSettled({ tasks: [task("failed")] }, request)).toBe(true);
    // Work someone else handed out is not this member's, so it does not hold its branch.
    expect(memberTaskSettled({ tasks: [task("running", "lead")] }, request)).toBe(true);
  });

  it("keeps the same branch until the task is done, then starts a new one", () => {
    // A hand-off turn leaves the task open: the report-back turn must stay on its branch.
    expect(
      worktreeToReuse({ keptWorktree: { path: "p", finished: false } }, false),
    ).toBeUndefined();
    // A finished task gets a new branch on the next turn, or a new session.
    expect(worktreeToReuse({ keptWorktree: { path: "p", finished: true } }, false)).toBe("p");
    expect(worktreeToReuse({ keptWorktree: { path: "p", finished: false } }, true)).toBe("p");
    expect(worktreeToReuse({}, false)).toBeUndefined();
  });
});

describe("which tasks get a worktree of their own", () => {
  const seeded = seedWorkspace("project", "C:/repo");
  const shared = { ...seeded.groups[0]!, leaderId: "lead", deputyId: "manager" };
  const own = { ...shared, memberWorktrees: true };
  const sharing = { ...shared, memberWorktrees: false };
  const task = (id: string, worktree?: boolean): WorkspaceTask => ({
    id,
    agentId: "dev",
    title: id,
    status: "running",
    progress: 0,
    startedAt: "2026-12-14T00:00:00.000Z",
    finishedAt: null,
    result: "",
    ...(worktree === undefined ? {} : { worktree }),
  });
  const running = (agentId: string, handoffTaskId?: string): WorkspaceGroupRequest => ({
    id: `request-${agentId}`,
    groupId: shared.id,
    agentId,
    messageId: `message-${agentId}`,
    text: "work",
    status: "running",
    createdAt: "2026-12-14T00:00:00.000Z",
    ...(handoffTaskId === undefined ? {} : { handoffTaskId }),
  });
  const state = (
    group: typeof shared,
    groupRequests: ReadonlyArray<WorkspaceGroupRequest> = [],
    tasks: ReadonlyArray<WorkspaceTask> = [],
  ) => ({ groups: [group], groupRequests, tasks });

  it("runs a review the manager placed in the project folder there, whatever the team setting", () => {
    expect(needsOwnWorktree(state(own), own, "dev", task("review", false))).toBe(false);
    expect(needsOwnWorktree(state(sharing), sharing, "dev", task("pr", true))).toBe(true);
  });

  it("gives every unplaced member task a worktree when the team setting is on", () => {
    expect(needsOwnWorktree(state(own), own, "dev", undefined)).toBe(true);
  });

  it("keeps a member working alone in the shared project folder", () => {
    expect(needsOwnWorktree(state(sharing), sharing, "dev", task("fix"))).toBe(false);
    // The manager hands work out, so its running turn changes nothing in the folder.
    expect(needsOwnWorktree(state(sharing, [running("manager")]), sharing, "dev", undefined)).toBe(
      false,
    );
  });

  it("gives a member a worktree while another member may be changing the shared folder", () => {
    const busy = state(sharing, [running("qa", "fix-qa")], [task("fix-qa")]);
    expect(needsOwnWorktree(busy, sharing, "dev", task("fix"))).toBe(true);
  });

  it("does not count members that change no files or work in a worktree of their own", () => {
    const busy = state(
      sharing,
      [running("qa", "review"), running("ops", "pr")],
      [task("review", false), task("pr", true)],
    );
    expect(needsOwnWorktree(busy, sharing, "dev", task("fix"))).toBe(false);
  });

  it("leaves the manager on the team setting", () => {
    const busy = state(sharing, [running("qa", "fix-qa")], [task("fix-qa")]);
    expect(needsOwnWorktree(busy, sharing, "manager", task("fix", true))).toBe(false);
    expect(needsOwnWorktree(state(own), own, "lead", task("review", false))).toBe(true);
  });
});
