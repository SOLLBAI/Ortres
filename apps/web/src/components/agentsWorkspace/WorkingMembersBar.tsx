import { T, useGT } from "gt-react";
import { EyeIcon, LoaderCircleIcon, SquareIcon } from "lucide-react";

import { Button } from "../ui/button";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent } from "./types";

export interface WorkingMember {
  /** The group request the member's session is running. */
  readonly requestId: string;
  readonly agent: WorkspaceAgent;
  readonly isManager: boolean;
  /** Stop was pressed and the session has not ended yet. */
  readonly stopping: boolean;
}

/**
 * Who in the team is working right now, above the composer, each with Stop: like Stop in a chat,
 * it ends that member's run (the manager's too) without stopping anyone else.
 */
export function WorkingMembersBar({
  working,
  onStop,
  onOpen,
}: {
  working: ReadonlyArray<WorkingMember>;
  onStop: (requestId: string) => void;
  /** Opens the member's live session, drawn like the chat page with its thinking and tools. */
  onOpen?: ((agentId: string) => void) | undefined;
}) {
  const gt = useGT();
  if (working.length === 0) return null;
  return (
    <ul aria-label={gt("Working now")} className="mb-2 grid gap-1">
      {working.map(({ requestId, agent, isManager, stopping }) => (
        <li
          key={requestId}
          className="flex items-center gap-2 rounded-lg border border-border bg-muted/40 py-1 ps-1.5 pe-1 text-3xs"
        >
          <button
            type="button"
            disabled={onOpen === undefined}
            aria-label={gt("Watch {name}'s session", { name: agent.name })}
            className="flex min-w-0 flex-1 items-center gap-2 rounded-md text-start enabled:hover:text-foreground enabled:hover:underline"
            onClick={() => onOpen?.(agent.id)}
          >
            <AgentAvatar name={agent.name} color={agent.color} avatar={agent.avatar} size="xs" />
            <span className="min-w-0 flex-1 truncate">
              <span className="font-medium">@{agent.name}</span>{" "}
              <span className="text-muted-foreground">
                {stopping
                  ? gt("is stopping…")
                  : isManager
                    ? gt("(manager) is working…")
                    : gt("is working…")}
              </span>
            </span>
            {onOpen === undefined ? null : (
              <span className="flex shrink-0 items-center gap-0.5 text-4xs text-muted-foreground">
                <EyeIcon className="size-3" />
                <T>Watch</T>
              </span>
            )}
          </button>
          <LoaderCircleIcon className="size-3 shrink-0 animate-spin text-muted-foreground" />
          <Button
            size="xs"
            variant="outline"
            disabled={stopping}
            aria-label={gt("Stop {name}", { name: agent.name })}
            onClick={() => onStop(requestId)}
          >
            <SquareIcon className="size-3 fill-current" />
            <T>Stop</T>
          </Button>
        </li>
      ))}
    </ul>
  );
}
