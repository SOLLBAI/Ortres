import type {
  EnvironmentId,
  IssueListCursors,
  IssueListEntry,
  IssueListProjectError,
  IssueListResult,
  IssueListSort,
  IssueScopeRef,
  IssueTrackerSummary,
  SourceControlProviderKind,
} from "@ortres/contracts";

import { issueListIdentityKey, mergeIssueListPage } from "./state/issues.ts";
export { mergeIssueListDelta } from "./state/issues.ts";
import { sourceControlClients } from "./sourceControlClients.ts";
import type { EnvironmentProject } from "./state/shell.ts";

export interface EnvironmentIssueEntry extends IssueListEntry {
  readonly environmentId: EnvironmentId;
}

/** Rows from every environment that answered, with any continuation pages laid over them. */
export interface HeldIssuePage {
  readonly answer: IssueListResult;
  readonly entries: ReadonlyArray<IssueListEntry>;
  readonly errors: ReadonlyArray<IssueListProjectError>;
  /** What continuations reported, each beside the cursors it was asked to carry on. */
  readonly moreErrors: ReadonlyArray<{
    readonly asked: ReadonlyArray<string>;
    readonly errors: ReadonlyArray<IssueListProjectError>;
  }>;
  readonly nextCursors: IssueListCursors;
  /** Why the last "Load more" failed, until a retry succeeds or a new first page arrives. */
  readonly moreFailure: string | null;
}

export function issueTrackerKey(tracker: Pick<IssueTrackerSummary, "tracker" | "host">): string {
  return `${tracker.tracker} ${tracker.host.toLowerCase()}`;
}

/**
 * Whether two answers carry the same content once poll bookkeeping is left
 * out. An idle poll answers "not modified" with the held rows; its flip must
 * not reset the pages the user loaded with "Load more".
 */
function sameIssueAnswerContent(left: IssueListResult, right: IssueListResult): boolean {
  if (left === right) return true;
  const { poll: _pollA, delta: _deltaA, ...contentA } = left;
  const { poll: _pollB, delta: _deltaB, ...contentB } = right;
  return JSON.stringify(contentA) === JSON.stringify(contentB);
}

/** Continuations are laid over the first page they continue; a new first page forgets them. */
export function holdIssuePages(
  answers: ReadonlyArray<readonly [EnvironmentId, IssueListResult]>,
  pages: ReadonlyMap<EnvironmentId, HeldIssuePage>,
): ReadonlyMap<EnvironmentId, HeldIssuePage> {
  let changed = false;
  const next = new Map(pages);
  const seen = new Set<EnvironmentId>();
  for (const [environmentId, answer] of answers) {
    seen.add(environmentId);
    const previous = pages.get(environmentId);
    if (previous?.answer === answer) continue;
    if (previous !== undefined && sameIssueAnswerContent(previous.answer, answer)) continue;
    changed = true;
    next.set(environmentId, {
      answer,
      entries: answer.entries,
      errors: answer.errors,
      moreErrors: [],
      nextCursors: answer.nextCursors,
      moreFailure: null,
    });
  }
  for (const environmentId of pages.keys()) {
    if (seen.has(environmentId)) continue;
    changed = true;
    next.delete(environmentId);
  }
  return changed ? next : pages;
}

/**
 * Content equality for coalescing: an unchanged answer keeps its reference.
 * Poll bookkeeping (`poll`, `delta`) is left out: an idle poll answers
 * "not modified" with the same rows, and treating that flip as a new answer
 * would reset the pages the user loaded with "Load more".
 */
export function sameIssueListAnswers(
  left: ReadonlyArray<readonly [EnvironmentId, IssueListResult]>,
  right: ReadonlyArray<readonly [EnvironmentId, IssueListResult]>,
): boolean {
  if (left === right) return true;
  if (left.length !== right.length) return false;
  return left.every(([environmentId, answer], index) => {
    const other = right[index];
    if (other === undefined || environmentId !== other[0]) return false;
    return sameIssueAnswerContent(answer, other[1]);
  });
}

/** The cursors of one tracker host, so its "Load more" leaves the other trackers where they are. */
export function issueCursorsForHost(cursors: IssueListCursors, host: string): IssueListCursors {
  return Object.fromEntries(Object.entries(cursors).filter(([key]) => key.startsWith(`${host} `)));
}

/**
 * Lays the next page over the rows held; a failure keeps them and says why. `asked` is the
 * cursors the page was asked to carry on: only those move, and what an earlier continuation
 * reported for any of them is replaced, so a retry that works takes its error away.
 */
export function continueIssuePage(
  page: HeldIssuePage,
  next: IssueListResult | { readonly failure: string },
  asked: IssueListCursors = page.nextCursors,
): HeldIssuePage {
  if ("failure" in next) return { ...page, moreFailure: next.failure };
  const moreErrors = page.moreErrors.filter((more) => !more.asked.some((key) => key in asked));
  if (next.errors.length > 0) moreErrors.push({ asked: Object.keys(asked), errors: next.errors });
  return {
    answer: page.answer,
    entries: mergeIssueListPage(page.entries, next.entries),
    errors: [...page.answer.errors, ...moreErrors.flatMap((more) => more.errors)],
    moreErrors,
    nextCursors: {
      ...Object.fromEntries(Object.entries(page.nextCursors).filter(([key]) => !(key in asked))),
      ...next.nextCursors,
    },
    moreFailure: null,
  };
}

/** Newest first by the date the trackers were asked to sort on, so merged rows keep that order. */
export function issueOrder(sort: IssueListSort) {
  const date = (issue: IssueListEntry) =>
    Date.parse(sort === "created" ? issue.createdAt : issue.updatedAt);
  return (left: IssueListEntry, right: IssueListEntry) => date(right) - date(left);
}

export interface IssueGroup {
  tracker: IssueTrackerSummary;
  rows: EnvironmentIssueEntry[];
  errors: Array<{
    projectTitle: string;
    message: string;
    environmentId: EnvironmentId;
  }>;
  more: EnvironmentId[];
}

const issueRowCache = new Map<string, { fingerprint: string; row: EnvironmentIssueEntry }>();

function reuseIssueRow(entry: IssueListEntry, environmentId: EnvironmentId): EnvironmentIssueEntry {
  const row = { ...entry, environmentId };
  const key = `${environmentId}\u0000${issueListIdentityKey(entry)}`;
  const fingerprint = JSON.stringify(row);
  const cached = issueRowCache.get(key);
  if (cached?.fingerprint === fingerprint) return cached.row;
  if (issueRowCache.size > 5_000) issueRowCache.clear();
  issueRowCache.set(key, { fingerprint, row });
  return row;
}

export function groupIssues(
  held: ReadonlyMap<EnvironmentId, HeldIssuePage>,
  query: string,
  projects: ReadonlyArray<EnvironmentProject>,
  sort: IssueListSort = "updated",
): IssueGroup[] {
  const byTracker = new Map<string, IssueGroup>();
  const listed = new Set<string>();
  const needle = query.toLowerCase();
  for (const [environmentId, page] of held) {
    for (const tracker of page.answer.trackers) {
      const key = issueTrackerKey(tracker);
      if (!byTracker.has(key)) byTracker.set(key, { tracker, rows: [], errors: [], more: [] });
      const group = byTracker.get(key)!;
      if (!group.tracker.configured && tracker.configured) group.tracker = tracker;
      if (Object.keys(page.nextCursors).some((c) => c.startsWith(`${tracker.host} `)))
        group.more.push(environmentId);
    }
    for (const entry of page.entries) {
      const key = issueTrackerKey(entry);
      const group = byTracker.get(key);
      if (!group) continue;
      // A tracker that cannot search is narrowed here instead.
      if (
        needle.length > 0 &&
        group.tracker.capabilities?.search !== true &&
        !entry.title.toLowerCase().includes(needle) &&
        !entry.displayKey.toLowerCase().includes(needle)
      )
        continue;
      // Environments holding the same repository answer the same issue; the first one keeps it.
      if (listed.has(entry.url)) continue;
      listed.add(entry.url);
      group.rows.push(reuseIssueRow(entry, environmentId));
    }
    for (const error of page.errors) {
      const project = projects.find(
        (p) => p.environmentId === environmentId && p.id === error.projectId,
      );
      const kind = project?.repositoryIdentity?.provider as SourceControlProviderKind | undefined;
      const host = kind
        ? sourceControlClients.changeRequestHost(project?.repositoryIdentity, kind)
        : null;
      const group =
        (host ? byTracker.get(`${kind} ${host.toLowerCase()}`) : undefined) ??
        [...byTracker.values()][0];
      group?.errors.push({ ...error, environmentId });
    }
  }
  for (const group of byTracker.values()) group.rows.sort(issueOrder(sort));
  return [...byTracker.values()].sort((a, b) =>
    issueTrackerKey(a.tracker).localeCompare(issueTrackerKey(b.tracker)),
  );
}

/**
 * Keeps row object identity across a regroup so a memoized row only re-renders when its own
 * content changed. Group metadata is cheap to rebuild; rows are what the list paints.
 */
export function reuseIssueGroups(
  previous: ReadonlyArray<IssueGroup>,
  next: ReadonlyArray<IssueGroup>,
): IssueGroup[] {
  const held = new Map<string, EnvironmentIssueEntry>();
  for (const group of previous) {
    for (const row of group.rows) {
      held.set(`${row.environmentId}\u0000${issueListIdentityKey(row)}`, row);
    }
  }
  return next.map((group) => ({
    ...group,
    rows: group.rows.map((row) => {
      const before = held.get(`${row.environmentId}\u0000${issueListIdentityKey(row)}`);
      return before !== undefined && JSON.stringify(before) === JSON.stringify(row) ? before : row;
    }),
  }));
}

/** The scopes whose labels and people a list filter offers, each reached through one project. */
export function issueFilterScopes(
  held: ReadonlyMap<EnvironmentId, HeldIssuePage>,
  projects: ReadonlyArray<EnvironmentProject>,
) {
  const scopes: Array<{ readonly environmentId: EnvironmentId; readonly input: IssueScopeRef }> =
    [];
  // A repository's scope is the same scope on every server. A bound tracker's scope is not: two
  // accounts, or two servers, may both have an ENG team, so those are deduplicated per server only.
  const fromRepository = new Set<IssueScopeRef>();
  for (const [environmentId, page] of held) {
    for (const project of projects) {
      if (project.environmentId !== environmentId) continue;
      for (const { tracker: kind, host, scope } of sourceControlClients.issueBindings(
        project.repositoryIdentity,
      )) {
        const tracker = page.answer.trackers.find(
          (t) => String(t.tracker) === kind && t.host.toLowerCase() === host.toLowerCase(),
        );
        if (!tracker?.configured || tracker.capabilities === null) continue;
        if (
          scopes.some(
            (s) => s.input.scope.toLowerCase() === scope.toLowerCase() && s.input.host === host,
          )
        )
          continue;
        const input = { projectId: project.id, tracker: tracker.tracker, host, scope };
        fromRepository.add(input);
        scopes.push({ environmentId, input });
      }
    }
    // A tracker bound in settings (a Linear team) is no repository's; the answer names its scope,
    // matched or not. Older servers do not, so their rows stand in.
    const covered: ReadonlyArray<IssueScopeRef> =
      page.answer.scopes ??
      page.entries.map(({ projectId, tracker, host, scope }) => ({
        projectId,
        tracker,
        host,
        scope,
      }));
    for (const input of covered) {
      const host = input.host?.toLowerCase();
      const tracker = page.answer.trackers.find(
        (t) => t.tracker === input.tracker && t.host.toLowerCase() === host,
      );
      if (!tracker?.configured) continue;
      if (!tracker.capabilities?.labels && !tracker.capabilities?.assignees) continue;
      // An answer names each scope once per account; rows standing in for one repeat.
      if (
        scopes.some(
          (s) =>
            (fromRepository.has(s.input) ||
              (page.answer.scopes === undefined && s.environmentId === environmentId)) &&
            s.input.scope.toLowerCase() === input.scope.toLowerCase() &&
            s.input.host?.toLowerCase() === host,
        )
      )
        continue;
      scopes.push({ environmentId, input });
    }
  }
  return scopes;
}
