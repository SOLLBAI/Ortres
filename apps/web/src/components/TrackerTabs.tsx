import type { EnvironmentId, ProjectId } from "@ortres/contracts";
import { useNavigate } from "@tanstack/react-router";
import { useGT } from "gt-react";
import { CircleDotIcon } from "lucide-react";

import { readIssueListPreferences } from "~/components/issue/issueListPreferences";
import { readPullRequestListPreferences } from "~/components/pullRequest/pullRequestListPreferences";
import { cn } from "~/lib/utils";
import { PullRequestGlyph } from "~/components/pullRequest/pullRequestIcons";

export type TrackerTab = "pull-requests" | "issues";

/**
 * The pull request and issue lists, side by side in the page header. The chosen project carries to
 * the other tab; filters and the search do not, so each tab opens on everything that is open.
 */
export function TrackerTabs({
  active,
  environmentId,
  projectId,
}: {
  active: TrackerTab;
  environmentId?: EnvironmentId | undefined;
  projectId?: ProjectId | undefined;
}) {
  const gt = useGT();
  const navigate = useNavigate();
  const project = {
    ...(environmentId ? { environmentId } : {}),
    ...(projectId ? { projectId } : {}),
  };
  const tabs = [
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
        return navigate({ to: "/pull-requests", search: { ...remembered, ...project } });
      },
    },
    {
      id: "issues",
      label: gt("Issues"),
      Icon: CircleDotIcon,
      open: () =>
        navigate({ to: "/issues", search: { ...readIssueListPreferences(), ...project } }),
    },
  ] as const;
  return (
    <div
      role="tablist"
      aria-label={gt("Pull requests and issues")}
      className="flex shrink-0 items-stretch gap-5 self-stretch"
    >
      {tabs.map(({ id, label, Icon, open }) => (
        <button
          key={id}
          type="button"
          role="tab"
          aria-selected={active === id}
          onClick={() => {
            if (active !== id) void open();
          }}
          className={cn(
            "flex cursor-pointer items-center gap-2 border-b-2 px-1 text-base whitespace-nowrap outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring sm:text-sm",
            active === id
              ? "border-foreground font-medium text-foreground"
              : "border-transparent text-muted-foreground hover:border-border hover:text-foreground",
          )}
        >
          <Icon aria-hidden className="size-4" />
          <span>{label}</span>
        </button>
      ))}
    </div>
  );
}
