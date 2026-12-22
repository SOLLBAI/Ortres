import type { EnvironmentIssueEntry } from "@ortres/client-runtime/issue-list";
import { EnvironmentId, type IssueListResult, type PullRequestListResult } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import type { EnvironmentPullRequestEntry } from "../pullRequest/pullRequestList.logic";
import { mixWork, workPullRequestTargets } from "./allWork.logic";

const environmentId = EnvironmentId.make("env-1");
const day = (number: number) => `2026-12-${String(number).padStart(2, "0")}T00:00:00Z`;
const issue = (key: string, updated: number) =>
  ({
    environmentId,
    projectId: "p1",
    tracker: "github",
    host: "github.com",
    scope: "Acme/web",
    key,
    updatedAt: day(updated),
  }) as unknown as EnvironmentIssueEntry;
const pullRequest = (number: number, updated: number) =>
  ({
    environmentId,
    projectId: "p1",
    host: "github.com",
    repository: "Acme/web",
    number,
    updatedAt: day(updated),
  }) as unknown as EnvironmentPullRequestEntry;

function mix(
  issues: ReadonlyArray<EnvironmentIssueEntry>,
  pullRequests: ReadonlyArray<EnvironmentPullRequestEntry>,
  more: { readonly issues?: boolean; readonly pullRequests?: boolean },
) {
  const cursors = (has: boolean | undefined) => (has ? { "github.com acme/web": "next" } : {});
  const mixed = mixWork({
    issues,
    pullRequests,
    issueAnswers: [
      [
        environmentId,
        { entries: issues, nextCursors: cursors(more.issues) } as unknown as IssueListResult,
      ],
    ],
    pullRequestAnswers: [
      [
        environmentId,
        {
          entries: pullRequests,
          nextCursors: cursors(more.pullRequests),
          truncated: more.pullRequests === true,
        } as unknown as PullRequestListResult,
      ],
    ],
  });
  return {
    ids: mixed.rows.map((row) => (row.kind === "issue" ? row.entry.key : `#${row.entry.number}`)),
    hasMore: mixed.hasMore,
  };
}

describe("mixWork", () => {
  it("puts both kinds in one order, most recently updated first", () => {
    expect(mix([issue("a", 20), issue("b", 10)], [pullRequest(1, 15)], {})).toEqual({
      ids: ["a", "#1", "b"],
      hasMore: false,
    });
  });

  it("keeps back rows older than where the other kind stopped reading", () => {
    expect(
      mix([issue("a", 20), issue("b", 18)], [pullRequest(1, 19), pullRequest(2, 5)], {
        issues: true,
      }),
    ).toEqual({ ids: ["a", "#1", "b"], hasMore: true });
  });
});

describe("workPullRequestTargets", () => {
  it("reads closed and merged pull requests beside closed issues", () => {
    const targets = workPullRequestTargets({
      environmentIds: [environmentId],
      state: "closed",
      authoredByMe: false,
      limit: 20,
      assignee: "octocat",
    });
    expect(targets.map((target) => target.input)).toEqual([
      { state: "closed", involvement: "all", limit: 20, filters: { assignee: "octocat" } },
      { state: "merged", involvement: "all", limit: 20, filters: { assignee: "octocat" } },
    ]);
  });
});
