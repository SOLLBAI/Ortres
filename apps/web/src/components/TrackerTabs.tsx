import { useNavigate } from "@tanstack/react-router";
import { useGT } from "gt-react";
import { CircleDotIcon } from "lucide-react";

import { readIssueListPreferences } from "~/components/issue/issueListPreferences";
import { readPullRequestListPreferences } from "~/components/pullRequest/pullRequestListPreferences";
import { cn } from "~/lib/utils";
import { PullRequestGlyph } from "~/components/pullRequest/pullRequestIcons";
import { Button } from "~/components/ui/button";

/**
 * The change-request lists share one switch: pull requests on one side, their issues on the other.
 * Each side opens with the filters it remembered last.
 */
export function TrackerTabs({
  active,
  className,
}: {
  active: "pull-requests" | "issues";
  className?: string;
}) {
  const gt = useGT();
  const navigate = useNavigate();
  return (
    <div
      role="tablist"
      aria-label={gt("Pull requests and issues")}
      className={cn("flex shrink-0 items-center gap-0.5 rounded-md bg-muted/60 p-0.5", className)}
    >
      <Button
        role="tab"
        size="xs"
        variant={active === "pull-requests" ? "secondary" : "ghost"}
        aria-selected={active === "pull-requests"}
        onClick={() => {
          if (active !== "pull-requests")
            void navigate({ to: "/pull-requests", search: readPullRequestListPreferences() });
        }}
      >
        <PullRequestGlyph.pullRequest aria-hidden className="size-3.5" />
        <span>{gt("Pull requests")}</span>
      </Button>
      <Button
        role="tab"
        size="xs"
        variant={active === "issues" ? "secondary" : "ghost"}
        aria-selected={active === "issues"}
        onClick={() => {
          if (active !== "issues")
            void navigate({ to: "/issues", search: readIssueListPreferences() });
        }}
      >
        <CircleDotIcon aria-hidden className="size-3.5" />
        <span>{gt("Issues")}</span>
      </Button>
    </div>
  );
}
