import { describe, expect, it } from "vite-plus/test";

import { duplicateAgent } from "./agentCopy";
import { createAgent } from "./workspaceData";

describe("duplicateAgent", () => {
  it("copies the configuration without the profile, session or queued work", () => {
    const source = {
      ...createAgent({ name: "Reviewer", instructions: "Only flag real bugs.", model: "gpt-5.5" }),
      profileId: "reviewer",
      threadId: "thread-1",
      sessionRosterKey: "roster-1",
      sessionTagged: true,
      worktreeRemoved: true,
      pendingReplies: [{ fromName: "Manager", text: "Please review." }],
      reportedTaskIds: ["task-1"],
      worktree: "/workspace/reviewer",
      artifacts: ["report.md"],
      status: "running" as const,
      progress: 60,
      x: 10,
      y: 20,
    };

    const copy = duplicateAgent(source);

    expect(copy.id).not.toBe(source.id);
    expect(copy.name).toBe("Reviewer copy");
    expect(copy.parentId).toBeNull();
    expect(copy.status).toBe("idle");
    expect(copy.progress).toBe(0);
    expect(copy.x).toBe(50);
    expect(copy.y).toBe(60);
    expect(copy.instructions).toBe("Only flag real bugs.");
    expect(copy.model).toBe("gpt-5.5");

    expect(copy.profileId).toBeUndefined();
    expect(copy.threadId).toBeUndefined();
    expect(copy.sessionRosterKey).toBeUndefined();
    expect(copy.sessionTagged).toBeUndefined();
    expect(copy.worktreeRemoved).toBeUndefined();
    expect(copy.pendingReplies).toBeUndefined();
    expect(copy.reportedTaskIds).toBeUndefined();
    expect(copy.worktree).toBe("");
    expect(copy.artifacts).toEqual([]);

    // The source keeps its own links.
    expect(source.profileId).toBe("reviewer");
    expect(source.threadId).toBe("thread-1");
  });
});
