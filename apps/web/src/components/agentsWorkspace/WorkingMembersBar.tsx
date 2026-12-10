import { T, useGT } from "gt-react";
import {
  ChevronDownIcon,
  ChevronUpIcon,
  EyeIcon,
  LoaderCircleIcon,
  PauseIcon,
  PlayIcon,
  SquareIcon,
} from "lucide-react";
import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { useQuietThreadProjection } from "~/state/entities";
import { Button } from "../ui/button";
import { latestSessionStep } from "./groupChat";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent } from "./types";

/** Rows shown while the list is folded; the rest open with "Show N more". */
const FOLDED_ROWS = 2;

export interface WorkingMember {
  /** The group request the member's session is running. */
  readonly requestId: string;
  readonly agent: WorkspaceAgent;
  readonly isManager: boolean;
  /** Stop was pressed and the session has not ended yet. */
  readonly stopping: boolean;
}

interface WorkingRow extends WorkingMember {
  readonly requestIds: ReadonlyArray<string>;
}

/**
 * One row per member: a message sent while the member works queues behind its run on the same
 * session, so it is the same work, and Stop ends all of it.
 */
export function workingRows(working: ReadonlyArray<WorkingMember>): ReadonlyArray<WorkingRow> {
  const rows = new Map<string, WorkingRow>();
  for (const member of working) {
    const row = rows.get(member.agent.id);
    rows.set(
      member.agent.id,
      row === undefined
        ? { ...member, requestIds: [member.requestId] }
        : {
            ...row,
            stopping: row.stopping && member.stopping,
            requestIds: [...row.requestIds, member.requestId],
          },
    );
  }
  return [...rows.values()];
}

/**
 * The member's latest step, from its live session: a long run shows what it is doing and that it
 * is still going (the step count grows), not only "is working…".
 */
function LatestStep({
  environmentId,
  threadId,
}: {
  environmentId: EnvironmentId;
  threadId: string;
}) {
  const gt = useGT();
  const thread = useQuietThreadProjection(scopeThreadRef(environmentId, threadId as ThreadId));
  const step = thread === null ? null : latestSessionStep(thread.projection);
  if (step === null) return null;
  return (
    <span className="block truncate text-4xs text-muted-foreground">
      {gt("Step {count}: {step}", { count: step.count, step: step.label })}
    </span>
  );
}

/**
 * Who in the team is working right now, above the composer, each with Stop: like Stop in a chat,
 * it ends that member's run (the manager's too) without stopping anyone else.
 */
export function WorkingMembersBar({
  working,
  environmentId,
  onStop,
  onOpen,
  onTogglePaused,
}: {
  working: ReadonlyArray<WorkingMember>;
  /** Where the members' sessions run, to show each one's latest step. */
  environmentId?: EnvironmentId | undefined;
  onStop: (requestId: string) => void;
  /** Opens the member's live session, drawn like the chat page with its thinking and tools. */
  onOpen?: ((agentId: string) => void) | undefined;
  /** Pauses or resumes the member: a paused member takes no queued work and no hand-offs. */
  onTogglePaused?: ((agentId: string) => void) | undefined;
}) {
  const gt = useGT();
  const [expanded, setExpanded] = useState(false);
  const rows = workingRows(working);
  if (rows.length === 0) return null;
  const hidden = expanded ? 0 : Math.max(0, rows.length - FOLDED_ROWS);
  const foldable = rows.length > FOLDED_ROWS;
  return (
    <div className="mb-2">
      <ul
        aria-label={gt("Working now")}
        className={cn("grid gap-1", expanded && "max-h-56 overflow-y-auto")}
      >
        {rows
          .slice(0, rows.length - hidden)
          .map(({ requestId, requestIds, agent, isManager, stopping }) => (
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
                <AgentAvatar
                  name={agent.name}
                  color={agent.color}
                  avatar={agent.avatar}
                  size="xs"
                />
                <span className="min-w-0 flex-1 truncate">
                  <span className="font-medium">@{agent.name}</span>{" "}
                  <span className="text-muted-foreground">
                    {agent.pausedByUser === true
                      ? gt("is paused…")
                      : stopping
                        ? gt("is stopping…")
                        : isManager
                          ? gt("(manager) is working…")
                          : gt("is working…")}
                  </span>
                  {agent.pausedByUser === true ? (
                    <span className="rounded-full bg-muted px-1.5 py-px text-4xs font-medium text-muted-foreground">
                      <T>Paused</T>
                    </span>
                  ) : null}
                  {environmentId === undefined || agent.threadId === undefined ? null : (
                    <LatestStep environmentId={environmentId} threadId={agent.threadId} />
                  )}
                </span>
                {onOpen === undefined ? null : (
                  <span className="flex shrink-0 items-center gap-0.5 text-4xs text-muted-foreground">
                    <EyeIcon className="size-3" />
                    <T>Watch</T>
                  </span>
                )}
              </button>
              <LoaderCircleIcon className="size-3 shrink-0 animate-spin text-muted-foreground" />
              {onTogglePaused === undefined || isManager ? null : (
                <Button
                  size="xs"
                  variant="outline"
                  aria-pressed={agent.pausedByUser === true}
                  aria-label={
                    agent.pausedByUser === true
                      ? gt("Resume {name}", { name: agent.name })
                      : gt("Pause {name}", { name: agent.name })
                  }
                  onClick={() => onTogglePaused(agent.id)}
                >
                  {agent.pausedByUser === true ? (
                    <PlayIcon className="size-3 fill-current" />
                  ) : (
                    <PauseIcon className="size-3 fill-current" />
                  )}
                  {agent.pausedByUser === true ? <T>Resume</T> : <T>Pause</T>}
                </Button>
              )}
              <Button
                size="xs"
                variant="outline"
                disabled={stopping}
                aria-label={gt("Stop {name}", { name: agent.name })}
                onClick={() => {
                  for (const id of requestIds) onStop(id);
                }}
              >
                <SquareIcon className="size-3 fill-current" />
                <T>Stop</T>
              </Button>
            </li>
          ))}
      </ul>
      {foldable ? (
        <button
          type="button"
          aria-expanded={expanded}
          className="mt-1 flex w-full items-center justify-center gap-1 rounded-md py-0.5 text-4xs text-muted-foreground hover:bg-muted/50 hover:text-foreground"
          onClick={() => setExpanded((open) => !open)}
        >
          {expanded ? (
            <>
              <ChevronUpIcon className="size-3" />
              <T>Show less</T>
            </>
          ) : (
            <>
              <ChevronDownIcon className="size-3" />
              {gt("Show {count} more", { count: hidden })}
            </>
          )}
        </button>
      ) : null}
    </div>
  );
}
