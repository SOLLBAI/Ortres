import { useGT } from "gt-react";
import {
  FolderGit2Icon,
  FolderGitIcon,
  FolderIcon,
  GitBranchIcon,
  GitCommitHorizontalIcon,
} from "lucide-react";

import {
  resolveThreadWorkspaceStatus,
  shortWorkspaceCommit,
} from "@t3tools/client-runtime/workspace-status";

import { cn } from "~/lib/utils";
import { MiddleTruncate } from "../ui/middle-truncate";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

export function ComposerWorkspaceStatus(props: {
  readonly branch: string | null;
  readonly headCommit?: string | null | undefined;
  readonly worktreePath: string | null;
  readonly isRepo?: boolean | null | undefined;
  readonly onOpenControls: () => void;
}) {
  const gt = useGT();
  const status = resolveThreadWorkspaceStatus(props);
  if (status.kind === "unknown") return null;

  if (status.kind === "no-repository") {
    return (
      <button
        type="button"
        data-testid="composer-workspace-status"
        aria-label={gt("Not a Git repository")}
        onClick={props.onOpenControls}
        className={workspaceStatusButtonClass}
      >
        <FolderIcon className="size-3 shrink-0" aria-hidden="true" />
        <span className="truncate">{gt("Not a Git repository")}</span>
      </button>
    );
  }

  const workspaceLabel =
    status.workspace === "worktree" ? gt("Current worktree") : gt("Current checkout");
  const WorkspaceIcon = status.workspace === "worktree" ? FolderGit2Icon : FolderGitIcon;
  const fullLabel =
    status.kind === "branch"
      ? `${status.branch} · ${workspaceLabel}`
      : `${gt("Detached HEAD")}${status.commit === null ? "" : ` @ ${shortWorkspaceCommit(status.commit)}`} · ${workspaceLabel}`;

  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            data-testid="composer-workspace-status"
            onClick={props.onOpenControls}
            className={workspaceStatusButtonClass}
          />
        }
      >
        {status.kind === "branch" ? (
          <GitBranchIcon className="size-3 shrink-0" aria-hidden="true" />
        ) : (
          <GitCommitHorizontalIcon className="size-3 shrink-0" aria-hidden="true" />
        )}
        <span className="min-w-0 truncate">
          {status.kind === "branch" ? (
            <MiddleTruncate value={status.branch} showTitle={false} variant="cap-aligned" />
          ) : (
            <>
              {gt("Detached HEAD")}
              {status.commit === null ? null : (
                <span className="whitespace-nowrap"> @ {shortWorkspaceCommit(status.commit)}</span>
              )}
            </>
          )}
        </span>
        <span aria-hidden="true">·</span>
        <WorkspaceIcon className="size-3 shrink-0" aria-hidden="true" />
        <span className="whitespace-nowrap">{workspaceLabel}</span>
      </TooltipTrigger>
      <TooltipPopup>{fullLabel}</TooltipPopup>
    </Tooltip>
  );
}

const workspaceStatusButtonClass = cn(
  "mx-auto flex max-w-(--chat-content-max-width) min-w-0 items-center justify-center gap-1.5 px-2 pt-1.5 text-muted-foreground/70 text-xs",
  "cursor-pointer rounded-md outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
  "[&_svg]:shrink-0",
);
