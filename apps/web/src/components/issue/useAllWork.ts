import type { EnvironmentId, IssueListResult, PullRequestListResult } from "@ortres/contracts";
import { useState } from "react";

import type { useIssueList } from "~/state/issues";
import { pullRequestEnvironment, usePullRequestList } from "~/state/pullRequests";
import { useAtomCommand } from "~/state/use-atom-command";

import type { workPullRequestTargets } from "./allWork.logic";

interface WorkAnswers {
  readonly key: string;
  readonly limit: number;
  readonly issues: ReadonlyArray<readonly [EnvironmentId, IssueListResult]>;
  readonly pullRequests: ReadonlyArray<readonly [EnvironmentId, PullRequestListResult]>;
}

/**
 * Issues and pull requests read side by side. A longer list is a new read, so what the reader
 * already sees stays until both halves of it have answered.
 */
export function useAllWork(input: {
  readonly issues: ReturnType<typeof useIssueList>;
  readonly enabled: boolean;
  readonly pullRequestTargets: ReturnType<typeof workPullRequestTargets>;
  /** The filters without the length, so growing the list keeps its rows. */
  readonly filterKey: string;
  readonly limit: number;
}) {
  const pullRequests = usePullRequestList(input.pullRequestTargets);
  const invalidate = useAtomCommand(pullRequestEnvironment.invalidate, { reportFailure: false });
  const isPending = input.issues.isPending || pullRequests.isPending;
  const [kept, setKept] = useState<WorkAnswers | null>(null);
  const settled: WorkAnswers = {
    key: input.filterKey,
    limit: input.limit,
    issues: input.issues.answers,
    pullRequests: pullRequests.answers,
  };
  const sameFilters = kept?.key === input.filterKey;
  if (
    input.enabled &&
    !isPending &&
    (!sameFilters ||
      kept.limit !== settled.limit ||
      kept.issues !== settled.issues ||
      kept.pullRequests !== settled.pullRequests)
  )
    setKept(settled);
  const refreshPullRequests = async () => {
    await Promise.all(
      [...new Set(input.pullRequestTargets.map((target) => target.environmentId))].map(
        (environmentId) => invalidate({ environmentId, input: {} }),
      ),
    );
    pullRequests.refresh();
  };
  return {
    shown: sameFilters ? kept : null,
    pullRequests,
    isPending,
    growing: sameFilters && kept.limit !== input.limit,
    refreshPullRequests,
  };
}
