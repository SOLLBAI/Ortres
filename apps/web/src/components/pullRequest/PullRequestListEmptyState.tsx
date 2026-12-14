import { RefreshIcon } from "~/components/ui/refresh-icon";
import { splitsSurrogatePair } from "@ortres/shared/assistantCitations";
import { T, useGT, Var } from "gt-react";
import { FilterXIcon, PlusIcon, SearchIcon } from "lucide-react";
import type { ReactNode } from "react";

import { openAddProjectDialog } from "../AddProjectDialog";
import { Button } from "../ui/button";
import { PullRequestListGhost } from "./PullRequestGhosts";
import type { PullRequestRepositoryAccess } from "./pullRequestList.logic";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyTitle } from "../ui/empty";

function BranchMark({ joined }: { joined: boolean }) {
  return (
    <svg
      aria-hidden
      viewBox="0 0 120 72"
      className="h-20 w-32 text-muted-foreground/60"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M10 58h100" className="text-muted-foreground/30" stroke="currentColor" />
      <circle cx="10" cy="58" r="5" fill="currentColor" fillOpacity={0.25} />
      <circle cx="110" cy="58" r="5" fill="currentColor" fillOpacity={0.25} />
      {joined ? (
        <path d="M30 58c0-18 8-26 24-26h12c16 0 24 8 24 26" />
      ) : (
        <>
          <path d="M30 58c0-18 8-26 24-26h4" />
          <path
            d="M90 58c0-18-8-26-24-26h-4"
            strokeDasharray="2 7"
            className="text-muted-foreground/50"
          />
        </>
      )}
      <circle
        cx="60"
        cy="32"
        r={joined ? 5 : 4}
        fill={joined ? "currentColor" : "none"}
        fillOpacity={0.25}
        className={joined ? undefined : "text-muted-foreground/45"}
      />
    </svg>
  );
}

export function PullRequestListEmptyState({
  query,
  filtered,
  searching,
  loading = false,
  hasProjects,
  canLoadMore,
  loadingMore,
  refreshing,
  activeFilters = [],
  locallyFiltered = false,
  onClearQuery,
  onClearFilters,
  onLoadMore,
  onRefresh,
  repositoryAccess,
  repositoryAccessControl,
}: {
  query: string;
  filtered: boolean;
  searching: boolean;
  /** The list is still being read, so its emptiness is not yet known. */
  loading?: boolean;
  hasProjects: boolean;
  canLoadMore: boolean;
  loadingMore: boolean;
  refreshing: boolean;
  /** The filters that are currently narrowing the list, in reading order. */
  activeFilters?: ReadonlyArray<string>;
  /** The host returned pull requests, but every one was dropped by a filter. */
  locallyFiltered?: boolean;
  onClearQuery: () => void;
  onClearFilters?: () => void;
  onLoadMore: () => void;
  onRefresh: () => void;
  repositoryAccess?: PullRequestRepositoryAccess | null;
  repositoryAccessControl?: ReactNode;
}) {
  const gt = useGT();
  const shownQuery =
    query.length > 48 ? `${query.slice(0, splitsSurrogatePair(query, 48) ? 47 : 48)}…` : query;
  if (!hasProjects) {
    return (
      <Empty>
        <BranchMark joined={false} />
        <EmptyHeader>
          <EmptyTitle>
            <T>No projects in this workspace</T>
          </EmptyTitle>
          <EmptyDescription>
            <T>Add a project, and the pull requests from its repository appear here.</T>
          </EmptyDescription>
        </EmptyHeader>
        <EmptyContent>
          <Button size="sm" onClick={openAddProjectDialog}>
            <PlusIcon className="size-3.5" />
            <T>Add project</T>
          </Button>
        </EmptyContent>
      </Empty>
    );
  }

  if (repositoryAccess !== undefined && repositoryAccess !== null) {
    return (
      <Empty>
        <BranchMark joined={false} />
        <EmptyHeader>
          <EmptyTitle>
            <T>Repository access required</T>
          </EmptyTitle>
          <EmptyDescription>
            {gt(
              "The GitHub App cannot read {repository} for {project}. Choose it in GitHub repositories to include its pull requests.",
              {
                repository: repositoryAccess.repository,
                project: repositoryAccess.projectTitle,
              },
            )}
          </EmptyDescription>
        </EmptyHeader>
        <EmptyContent>
          <div className="flex flex-wrap justify-center gap-2">
            {repositoryAccessControl}
            <Button size="sm" variant="outline" disabled={refreshing} onClick={onRefresh}>
              <RefreshIcon size="sm" refreshing={refreshing} />
              {refreshing ? gt("Checking...") : gt("Check again")}
            </Button>
          </div>
        </EmptyContent>
      </Empty>
    );
  }

  if (searching) {
    return (
      <PullRequestListGhost
        rows={5}
        caption={gt("Searching every host for “{query}”", { query: shownQuery })}
      />
    );
  }

  if (loading) {
    return <PullRequestListGhost rows={7} caption={gt("Loading pull requests…")} />;
  }

  if (query.length > 0) {
    return (
      <Empty>
        <BranchMark joined={false} />
        <EmptyHeader>
          <EmptyTitle>
            <T>
              Nothing matches “<Var>{shownQuery}</Var>”
            </T>
          </EmptyTitle>
          <EmptyDescription>
            <T>
              The hosts were searched for it. Try fewer words, or search by number, author or
              branch.
            </T>
          </EmptyDescription>
        </EmptyHeader>
        <div className="flex flex-wrap justify-center gap-2">
          <Button size="sm" variant="outline" onClick={onClearQuery}>
            <SearchIcon className="size-3.5" />
            <T>Clear search</T>
          </Button>
          <Button size="sm" variant="outline" disabled={refreshing} onClick={onRefresh}>
            <RefreshIcon size="sm" refreshing={refreshing} />
            {refreshing ? gt("Checking...") : gt("Check again")}
          </Button>
        </div>
      </Empty>
    );
  }

  return (
    <Empty>
      <BranchMark joined={false} />
      <EmptyHeader>
        <EmptyTitle>
          {filtered ? gt("Nothing under these filters") : gt("No pull requests")}
        </EmptyTitle>
        <EmptyDescription>
          {locallyFiltered
            ? gt("The hosts returned pull requests, but none match these filters.")
            : filtered && activeFilters.length > 0
              ? gt("Showing: {filters}.", { filters: activeFilters.join(" · ") })
              : filtered
                ? gt("Widen the state, involvement or project filter to see more.")
                : gt("Pull requests from every project in this workspace appear here.")}
        </EmptyDescription>
      </EmptyHeader>
      <div className="flex flex-wrap justify-center gap-2">
        {filtered && onClearFilters ? (
          <Button size="sm" onClick={onClearFilters}>
            <FilterXIcon className="size-3.5" />
            {locallyFiltered ? <T>Show all pull requests</T> : <T>Clear filters</T>}
          </Button>
        ) : null}
        {canLoadMore ? (
          <Button size="sm" variant="outline" disabled={loadingMore} onClick={onLoadMore}>
            {loadingMore ? gt("Loading...") : gt("Load more pull requests")}
          </Button>
        ) : null}
        <Button size="sm" variant="outline" disabled={refreshing} onClick={onRefresh}>
          <RefreshIcon size="sm" refreshing={refreshing} />
          {refreshing ? gt("Checking...") : gt("Check again")}
        </Button>
        {repositoryAccessControl}
      </div>
    </Empty>
  );
}
