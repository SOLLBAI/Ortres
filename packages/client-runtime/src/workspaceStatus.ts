/** Where a thread runs: a linked worktree, or the project's own checkout. */
export type ThreadWorkspaceKind = "worktree" | "checkout";

export type ThreadWorkspaceStatus =
  | {
      readonly kind: "branch";
      readonly branch: string;
      readonly workspace: ThreadWorkspaceKind;
    }
  | {
      readonly kind: "detached";
      readonly commit: string | null;
      readonly workspace: ThreadWorkspaceKind;
    }
  | { readonly kind: "no-repository" }
  | { readonly kind: "unknown" };

/**
 * A detached checkout has no branch, and its commit is all the composer status can name. The
 * server only sends `headCommit` while detached, so it wins over a stale thread branch.
 */
export function resolveThreadWorkspaceStatus(input: {
  readonly branch: string | null;
  readonly headCommit?: string | null | undefined;
  readonly worktreePath: string | null;
  readonly isRepo?: boolean | null | undefined;
}): ThreadWorkspaceStatus {
  const workspace: ThreadWorkspaceKind = input.worktreePath === null ? "checkout" : "worktree";
  if (input.isRepo === false) return { kind: "no-repository" };
  if (input.headCommit) return { kind: "detached", commit: input.headCommit, workspace };
  if (input.branch !== null && input.branch.length > 0) {
    return { kind: "branch", branch: input.branch, workspace };
  }
  if (input.isRepo === true) return { kind: "detached", commit: null, workspace };
  return { kind: "unknown" };
}

export function shortWorkspaceCommit(commit: string): string {
  return commit.slice(0, 7);
}
