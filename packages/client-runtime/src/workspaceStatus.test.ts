import { describe, expect, it } from "vite-plus/test";

import { resolveThreadWorkspaceStatus, shortWorkspaceCommit } from "./workspaceStatus.ts";

describe("resolveThreadWorkspaceStatus", () => {
  it("names the branch and the project checkout", () => {
    expect(
      resolveThreadWorkspaceStatus({
        branch: "main",
        worktreePath: null,
        isRepo: true,
      }),
    ).toEqual({ kind: "branch", branch: "main", workspace: "checkout" });
  });

  it("marks a linked worktree", () => {
    expect(
      resolveThreadWorkspaceStatus({
        branch: "fix/agents",
        worktreePath: "/tmp/agents",
        isRepo: true,
      }),
    ).toEqual({ kind: "branch", branch: "fix/agents", workspace: "worktree" });
  });

  it("prefers the detached commit over a stale thread branch", () => {
    expect(
      resolveThreadWorkspaceStatus({
        branch: "main",
        headCommit: "abcdef1234567890",
        worktreePath: null,
        isRepo: true,
      }),
    ).toEqual({ kind: "detached", commit: "abcdef1234567890", workspace: "checkout" });
  });

  it("reports detached HEAD without a readable commit", () => {
    expect(
      resolveThreadWorkspaceStatus({
        branch: null,
        worktreePath: "/tmp/agents",
        isRepo: true,
      }),
    ).toEqual({ kind: "detached", commit: null, workspace: "worktree" });
  });

  it("reports a folder that is not a repository", () => {
    expect(
      resolveThreadWorkspaceStatus({
        branch: null,
        worktreePath: null,
        isRepo: false,
      }),
    ).toEqual({ kind: "no-repository" });
  });

  it("stays unknown until branch or repository status arrives", () => {
    expect(
      resolveThreadWorkspaceStatus({
        branch: null,
        worktreePath: null,
        isRepo: null,
      }),
    ).toEqual({ kind: "unknown" });
  });
});

it("shortens a detached commit for display", () => {
  expect(shortWorkspaceCommit("abcdef1234567890")).toBe("abcdef1");
});
