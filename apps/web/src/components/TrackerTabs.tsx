import type { EnvironmentId, ProjectId } from "@ortres/contracts";
import { useNavigate } from "@tanstack/react-router";
import { useGT } from "gt-react";
import { CircleDotIcon, LayersIcon } from "lucide-react";

import { allWorkSearch, readIssueListPreferences } from "~/components/issue/issueListPreferences";
import { readPullRequestListPreferences } from "~/components/pullRequest/pullRequestListPreferences";
import { cn } from "~/lib/utils";
import { PullRequestGlyph } from "~/components/pullRequest/pullRequestIcons";
import { Button } from "~/components/ui/button";

export type TrackerTab = "all" | "pull-requests" | "issues";

/**
 * One page, three lists: everything, pull requests, and issues. The search, project and person
 * chosen on one tab carry to the next; each tab keeps its other filters to itself.
 */
export function TrackerTabs({
  active,
  shared = {},
  className,
}: {
  active: TrackerTab;
  shared?: {
    readonly q?: string | undefined;
    readonly assignee?: string | undefined;
    readonly environmentId?: EnvironmentId | undefined;
    readonly projectId?: ProjectId | undefined;
  };
  className?: string;
}) {
  const gt = useGT();
  const navigate = useNavigate();
  const project = {
    ...(shared.environmentId ? { environmentId: shared.environmentId } : {}),
    ...(shared.projectId ? { projectId: shared.projectId } : {}),
  };
  const issueShared = {
    ...project,
    q: shared.q || undefined,
    ...(shared.assignee ? { assignee: shared.assignee } : {}),
  };
  const tabs = [
    {
      id: "all",
      label: gt("All", { $context: "tab listing pull requests and issues together" }),
      Icon: LayersIcon,
      open: () => navigate({ to: "/issues", search: { ...allWorkSearch(), ...issueShared } }),
    },
    {
      id: "pull-requests",
      label: gt("Pull requests"),
      Icon: PullRequestGlyph.pullRequest,
      open: () => {
        const {
          environmentId: _environmentId,
          projectId: _projectId,
          ...remembered
        } = readPullRequestListPreferences();
        return navigate({
          to: "/pull-requests",
          search: {
            ...remembered,
            ...project,
            q: shared.q || undefined,
            ...(shared.assignee ? { assignedTo: shared.assignee } : {}),
          },
        });
      },
    },
    {
      id: "issues",
      label: gt("Issues"),
      Icon: CircleDotIcon,
      open: () =>
        navigate({ to: "/issues", search: { ...readIssueListPreferences(), ...issueShared } }),
    },
  ] as const;
  return (
    <div
      role="tablist"
      aria-label={gt("Pull requests and issues")}
      className={cn("flex shrink-0 items-center gap-0.5 rounded-md bg-muted/60 p-0.5", className)}
    >
      {tabs.map(({ id, label, Icon, open }) => (
        <Button
          key={id}
          role="tab"
          size="xs"
          variant={active === id ? "outline" : "ghost-muted"}
          aria-selected={active === id}
          onClick={() => {
            if (active !== id) void open();
          }}
        >
          <Icon aria-hidden className="size-3.5" />
          <span>{label}</span>
        </Button>
      ))}
    </div>
  );
}
