import type { EnvironmentIssueEntry } from "@ortres/client-runtime/issue-list";
import { issueEntryKey } from "@ortres/client-runtime/state/issues";
import type {
  EnvironmentId,
  IssueListResult,
  IssueListState,
  ProjectId,
  PullRequestListInput,
  PullRequestListResult,
  PullRequestListState,
} from "@ortres/contracts";

import {
  type EnvironmentPullRequestEntry,
  pullRequestEntryKey,
} from "../pullRequest/pullRequestList.logic";

export type WorkRow =
  | { readonly kind: "issue"; readonly entry: EnvironmentIssueEntry }
  | { readonly kind: "pull-request"; readonly entry: EnvironmentPullRequestEntry };

export const workRowKey = (row: WorkRow) =>
  row.kind === "issue"
    ? `issue ${row.entry.environmentId}:${issueEntryKey(row.entry)}`
    : `pull-request ${pullRequestEntryKey(row.entry)}`;

/** An issue is closed or open; a pull request that is no longer open was closed or merged. */
const PULL_REQUEST_STATES: Record<IssueListState, ReadonlyArray<PullRequestListState>> = {
  open: ["open"],
  closed: ["closed", "merged"],
  all: ["all"],
};

export function workPullRequestTargets(input: {
  readonly environmentIds: ReadonlyArray<EnvironmentId>;
  readonly state: IssueListState;
  readonly authoredByMe: boolean;
  readonly limit: number;
  readonly projectId?: ProjectId | undefined;
  readonly host?: string | undefined;
  readonly query?: string | undefined;
  readonly labels?: ReadonlyArray<string> | undefined;
  readonly assignee?: string | undefined;
}) {
  const filters = {
    ...(input.labels?.length ? { labels: input.labels.map((label) => [label]) } : {}),
    ...(input.assignee ? { assignee: input.assignee } : {}),
  };
  return input.environmentIds.flatMap((environmentId) =>
    PULL_REQUEST_STATES[input.state].map((state) => ({
      environmentId,
      input: {
        state,
        involvement: input.authoredByMe ? "authored" : "all",
        limit: input.limit,
        ...(input.projectId ? { projectId: input.projectId } : {}),
        ...(input.host ? { host: input.host } : {}),
        ...(input.query ? { query: input.query } : {}),
        ...(Object.keys(filters).length > 0 ? { filters } : {}),
      } satisfies PullRequestListInput,
    })),
  );
}

const time = (date: string) => Date.parse(date);

/** The oldest row read from each repository that has more, newest of them all. */
function completeSince(
  cursors: Readonly<Record<string, string>>,
  rows: ReadonlyArray<{ readonly source: string; readonly updatedAt: string }>,
): number {
  let since = -Infinity;
  for (const key of Object.keys(cursors)) {
    const read = rows.flatMap((row) =>
      row.source.toLowerCase() === key.toLowerCase() ? [time(row.updatedAt)] : [],
    );
    if (read.length > 0) since = Math.max(since, Math.min(...read));
  }
  return since;
}

/**
 * Both kinds in one order. Each repository was read to its own depth, so rows older than the
 * shallowest read wait for the next page: shown now, they would hide that something is missing
 * between them.
 */
export function mixWork(input: {
  readonly issues: ReadonlyArray<EnvironmentIssueEntry>;
  readonly pullRequests: ReadonlyArray<EnvironmentPullRequestEntry>;
  readonly issueAnswers: ReadonlyArray<readonly [EnvironmentId, IssueListResult]>;
  readonly pullRequestAnswers: ReadonlyArray<readonly [EnvironmentId, PullRequestListResult]>;
}): { readonly rows: ReadonlyArray<WorkRow>; readonly hasMore: boolean } {
  const since = Math.max(
    -Infinity,
    ...input.issueAnswers.map(([, answer]) =>
      completeSince(
        answer.nextCursors,
        answer.entries.map((entry) => ({
          source: `${entry.host} ${entry.scope}`,
          updatedAt: entry.updatedAt,
        })),
      ),
    ),
    ...input.pullRequestAnswers.map(([, answer]) =>
      completeSince(
        answer.nextCursors,
        answer.entries.map((entry) => ({
          source: `${entry.host} ${entry.repository}`,
          updatedAt: entry.updatedAt,
        })),
      ),
    ),
  );
  const rows = [
    ...input.issues.map((entry): WorkRow => ({ kind: "issue", entry })),
    ...input.pullRequests.map((entry): WorkRow => ({ kind: "pull-request", entry })),
  ]
    .filter((row) => time(row.entry.updatedAt) >= since)
    .toSorted((left, right) => time(right.entry.updatedAt) - time(left.entry.updatedAt));
  const hasMore =
    input.issueAnswers.some(([, answer]) => Object.keys(answer.nextCursors).length > 0) ||
    input.pullRequestAnswers.some(
      ([, answer]) => answer.truncated || Object.keys(answer.nextCursors).length > 0,
    );
  return { rows, hasMore };
}
