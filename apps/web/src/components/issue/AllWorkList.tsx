import type { EnvironmentIssueEntry } from "@ortres/client-runtime/issue-list";
import type { EnvironmentId, IssueListResult, PullRequestListResult } from "@ortres/contracts";
import { T, useGT } from "gt-react";

import { Button } from "~/components/ui/button";
import { Empty, EmptyHeader, EmptyMedia, EmptyTitle } from "~/components/ui/empty";
import { useStableListUpdates } from "~/hooks/useStableListUpdates";

import {
  type EnvironmentPullRequestEntry,
  type MergedPullRequestList,
  pullRequestHostActions,
} from "../pullRequest/pullRequestList.logic";
import { PullRequestRow, type PullRequestRowTarget } from "../pullRequest/PullRequestRow";
import { mixWork, workRowKey } from "./allWork.logic";
import { IssueGlyph } from "./issuePresentation";
import { IssueRow, type IssueRowTarget } from "./IssueRow";

/** Pull requests and issues as one list, most recently updated first. */
export function AllWorkList(props: {
  issues: ReadonlyArray<EnvironmentIssueEntry>;
  pullRequests: ReadonlyArray<EnvironmentPullRequestEntry>;
  issueAnswers: ReadonlyArray<readonly [EnvironmentId, IssueListResult]>;
  pullRequestAnswers: ReadonlyArray<readonly [EnvironmentId, PullRequestListResult]>;
  providers: MergedPullRequestList["providers"];
  /** What could not be read, one line each. */
  notices: ReadonlyArray<string>;
  /** A change accepts the rows as they are; anything else new waits for the reader. */
  resetKey: string;
  environmentLabels: ReadonlyMap<EnvironmentId, string> | null;
  selectedKey: string | null;
  growing: boolean;
  canGrow: boolean;
  onGrow: () => void;
  onRetry: () => void;
  onSelectIssue: (entry: IssueRowTarget) => void;
  onSelectPullRequest: (entry: PullRequestRowTarget) => void;
  onActed: () => void;
}) {
  const gt = useGT();
  const mixed = mixWork(props);
  const stable = useStableListUpdates(mixed.rows, workRowKey, { resetKey: props.resetKey });
  const showRepository =
    new Set(
      mixed.rows.map((row) =>
        (row.kind === "issue" ? row.entry.scope : row.entry.repository).toLowerCase(),
      ),
    ).size > 1;
  const showTracker = new Set(mixed.rows.map((row) => row.entry.host.toLowerCase())).size > 1;
  const hostActionsOf = pullRequestHostActions(props.providers);
  return (
    <div className="flex flex-col gap-1">
      {props.notices.length > 0 ? (
        <div className="mb-2 flex items-center justify-between gap-3 rounded-lg border border-warning/30 bg-warning-surface px-3 py-2 text-xs">
          <ul className="min-w-0">
            {props.notices.map((notice) => (
              <li key={notice}>{notice}</li>
            ))}
          </ul>
          <Button size="xs" variant="outline" onClick={props.onRetry}>
            <T>Retry</T>
          </Button>
        </div>
      ) : null}
      {stable.pendingCount > 0 ? (
        <div className="mb-2 flex justify-center">
          <Button size="sm" variant="outline" onClick={stable.apply}>
            {gt("{count, plural, one {# new update} other {# new updates}}", {
              count: stable.pendingCount,
            })}
          </Button>
        </div>
      ) : null}
      {stable.visible.length === 0 && !mixed.hasMore ? (
        <Empty>
          <EmptyMedia variant="icon">
            <IssueGlyph.issue />
          </EmptyMedia>
          <EmptyHeader>
            <EmptyTitle>
              <T>No pull requests or issues under these filters.</T>
            </EmptyTitle>
          </EmptyHeader>
        </Empty>
      ) : null}
      {stable.visible.map((row) => {
        const key = workRowKey(row);
        const label = props.environmentLabels?.get(row.entry.environmentId);
        const environment = label === undefined ? {} : { environmentLabel: label };
        return row.kind === "issue" ? (
          <IssueRow
            key={key}
            entry={row.entry}
            selected={key === props.selectedKey}
            showScope={showRepository}
            showTracker={showTracker}
            {...environment}
            onSelect={props.onSelectIssue}
          />
        ) : (
          <PullRequestRow
            key={key}
            entry={row.entry}
            selected={key === props.selectedKey}
            showProjectTitle={showRepository}
            showProvider={showTracker}
            {...environment}
            hostActions={hostActionsOf(row.entry)}
            onSelect={props.onSelectPullRequest}
            onActed={props.onActed}
          />
        );
      })}
      {mixed.hasMore ? (
        props.canGrow ? (
          <Button
            size="sm"
            variant="ghost-muted"
            className="self-start"
            disabled={props.growing}
            onClick={props.onGrow}
          >
            {props.growing ? <T>Loading…</T> : <T>Load more</T>}
          </Button>
        ) : (
          <p className="px-3 py-2 text-xs text-muted-foreground">
            <T>Older items are in the Pull requests and Issues tabs.</T>
          </p>
        )
      ) : null}
    </div>
  );
}
