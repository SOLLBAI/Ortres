import { describe, expect, it } from "vite-plus/test";

import { purgedMemberSessions } from "./teamDeletion";
import {
  removePurgedMemberWorktrees,
  resolvePurgedMemberWorktreeTargets,
  type PurgedMemberWorktreeTarget,
} from "./teamDeletionWorktrees";
import type { AgentsWorkspaceState, WorkspaceAgent } from "./types";

const NOW = Date.parse("2026-01-01T12:00:00.000Z");
const DELETED_AT = "2026-01-01T10:00:00.000Z";

const agent = (id: string, name: string, threadId: string): WorkspaceAgent =>
  ({ id, name, threadId, groupId: "team" }) as unknown as WorkspaceAgent;

function state(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "p",
    agents: [
      agent("lead", "Manager", "t-lead"),
      agent("deputy", "Deputy", "t-deputy"),
      agent("dev", "Dev", "t-dev"),
    ],
    groups: [
      {
        id: "team",
        name: "Team",
        color: "#5b8cff",
        leaderId: "lead",
        deputyId: "deputy",
        memberWorktrees: true,
        deletedAt: DELETED_AT,
      },
    ],
    edges: [],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: DELETED_AT,
  } as unknown as AgentsWorkspaceState;
}

describe("worktrees of a permanently deleted team", () => {
  it("targets each member's worktree, not the manager's or the project folder", () => {
    const current = state();
    const sessions = purgedMemberSessions(current, NOW);
    expect(sessions.map((session) => session.agentId)).toEqual(["dev"]);

    const targets = resolvePurgedMemberWorktreeTargets(
      current,
      sessions,
      [
        { id: "t-lead", worktreePath: "C:/wt/lead" },
        { id: "t-dev", worktreePath: "C:/wt/dev" },
      ],
      "C:/repo",
    );
    expect(targets.map((target) => target.path)).toEqual(["C:/wt/dev"]);

    expect(
      resolvePurgedMemberWorktreeTargets(
        current,
        sessions,
        [{ id: "t-dev", worktreePath: "C:/repo" }],
        "C:/repo",
      ),
    ).toEqual([]);
  });

  it("removes a clean worktree and keeps a dirty one", async () => {
    const targets: ReadonlyArray<PurgedMemberWorktreeTarget> = [
      {
        agentId: "dev",
        agentName: "Dev",
        threadId: "t-dev",
        groupId: "team",
        path: "C:/wt/dev",
      },
      {
        agentId: "qa",
        agentName: "QA",
        threadId: "t-qa",
        groupId: "team",
        path: "C:/wt/qa",
      },
    ];
    const removed: string[] = [];
    const kept: string[] = [];

    await removePurgedMemberWorktrees({
      targets,
      // Git refuses a dirty worktree, so the call reports false for it.
      remove: async (target) => target.agentId === "dev",
      onRemoved: (target) => {
        removed.push(target.path);
      },
      onKept: (target) => {
        kept.push(target.path);
      },
    });

    expect(removed).toEqual(["C:/wt/dev"]);
    expect(kept).toEqual(["C:/wt/qa"]);
  });
});
