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
import { scopeThreadRef } from "@ortres/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@ortres/contracts";
import { useState } from "react";

import { useQuietThreadProjection } from "~/state/entities";
import { Button } from "../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { latestSessionStep } from "./groupChat";
import { StopAllButton } from "./StopAllButton";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent } from "./types";

/** Avatars shown on the folded summary line; the rest collapse into "+N". */
const SUMMARY_AVATARS = 5;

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

/** The most recent step across the team, for the folded summary line. */
function LatestTeamStep({
  environmentId,
  row,
}: {
  environmentId?: EnvironmentId | undefined;
  row: WorkingRow | undefined;
}) {
  const gt = useGT();
  const thread = useQuietThreadProjection(
    environmentId === undefined || row?.agent.threadId === undefined
      ? null
      : scopeThreadRef(environmentId, row.agent.threadId as ThreadId),
  );
  const step = thread === null ? null : latestSessionStep(thread.projection);
  if (row === undefined || step === null) return null;
  return (
    <>
      {" · "}
      <span className="text-muted-foreground">
        {gt("latest: @{name} · {step}", { name: row.agent.name, step: step.label })}
      </span>
    </>
  );
}

/** A stacked avatar that names the member and its step on hover or focus. */
function MemberAvatarBadge({
  agent,
  environmentId,
}: {
  agent: WorkspaceAgent;
  environmentId?: EnvironmentId | undefined;
}) {
  const gt = useGT();
  const thread = useQuietThreadProjection(
    environmentId === undefined || agent.threadId === undefined
      ? null
      : scopeThreadRef(environmentId, agent.threadId as ThreadId),
  );
  const step = thread === null ? null : latestSessionStep(thread.projection);
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <span
            tabIndex={0}
            aria-label={
              step === null
                ? gt("@{name} is working", { name: agent.name })
                : gt("@{name} is working: {step}", { name: agent.name, step: step.label })
            }
            className="inline-flex rounded-full outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          />
        }
      >
        <AgentAvatar name={agent.name} color={agent.color} avatar={agent.avatar} size="xs" />
      </TooltipTrigger>
      <TooltipPopup side="top">
        <span className="font-medium">@{agent.name}</span>
        {step === null ? null : <span className="text-muted-foreground"> · {step.label}</span>}
      </TooltipPopup>
    </Tooltip>
  );
}

/** One full row: avatar, name and step, Watch, and Stop for just that member. */
function WorkingRowItem({
  row,
  environmentId,
  onStop,
  onOpen,
  onTogglePaused,
}: {
  row: WorkingRow;
  environmentId?: EnvironmentId | undefined;
  onStop: (requestId: string) => void;
  onOpen?: ((agentId: string) => void) | undefined;
  onTogglePaused?: ((agentId: string) => void) | undefined;
}) {
  const gt = useGT();
  const { requestIds, agent, isManager, stopping } = row;
  return (
    <li className="flex items-center gap-2 rounded-lg border border-border bg-muted/40 py-1 ps-1.5 pe-1 text-3xs">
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
      <LoaderCircleIcon className="size-3 shrink-0 motion-safe:animate-status-spin text-muted-foreground motion-reduce:animate-none" />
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
        aria-label={gt("Stop {name}", { name: agent.name })}
        onClick={() => {
          for (const id of requestIds) onStop(id);
        }}
      >
        <SquareIcon className="size-3 fill-current" />
        {stopping ? <T>Force stop</T> : <T>Stop</T>}
      </Button>
    </li>
  );
}

/**
 * Who in the team is working right now, above the composer. One member keeps a full row; two or
 * more fold into a single summary line that treats every member the same, and expanding it shows
 * each member's Watch and Stop.
 */
export function WorkingMembersBar({
  working,
  environmentId,
  onStop,
  onStopAll,
  onOpen,
  onTogglePaused,
}: {
  working: ReadonlyArray<WorkingMember>;
  /** Where the members' sessions run, to show each one's latest step. */
  environmentId?: EnvironmentId | undefined;
  onStop: (requestId: string) => void;
  /** Stops every running session in the team, from the folded summary line. */
  onStopAll?: (() => void) | undefined;
  /** Opens the member's live session, drawn like the chat page with its thinking and tools. */
  onOpen?: ((agentId: string) => void) | undefined;
  /** Pauses or resumes the member: a paused member takes no queued work and no hand-offs. */
  onTogglePaused?: ((agentId: string) => void) | undefined;
}) {
  const gt = useGT();
  const [expanded, setExpanded] = useState(false);
  const rows = workingRows(working);
  if (rows.length === 0) return null;
  const single = rows.length === 1;
  const shownAvatars = rows.slice(0, SUMMARY_AVATARS);
  const overflow = rows.length - shownAvatars.length;
  const latestRow = [...rows].reverse().find((row) => row.agent.threadId !== undefined);
  const allStopping = rows.every((row) => row.stopping);
  return (
    <div className="mb-2">
      {single ? (
        <ul aria-label={gt("Working now")} className="grid gap-1">
          <WorkingRowItem
            row={rows[0]!}
            environmentId={environmentId}
            onStop={onStop}
            onOpen={onOpen}
            onTogglePaused={onTogglePaused}
          />
        </ul>
      ) : expanded ? (
        <>
          <ul aria-label={gt("Working now")} className="grid max-h-56 gap-1 overflow-y-auto">
            {rows.map((row) => (
              <WorkingRowItem
                key={row.requestId}
                row={row}
                environmentId={environmentId}
                onStop={onStop}
                onOpen={onOpen}
                onTogglePaused={onTogglePaused}
              />
            ))}
          </ul>
          <button
            type="button"
            aria-expanded={true}
            className="mt-1 flex w-full items-center justify-center gap-1 rounded-md py-0.5 text-4xs text-muted-foreground hover:bg-muted/50 hover:text-foreground"
            onClick={() => setExpanded(false)}
          >
            <ChevronUpIcon className="size-3" />
            <T>Show less</T>
          </button>
        </>
      ) : (
        <div className="flex items-center gap-2 rounded-lg border border-border bg-muted/40 py-1 ps-1.5 pe-1 text-3xs">
          <div className="flex shrink-0 items-center -space-x-1.5">
            {shownAvatars.map((row) => (
              <MemberAvatarBadge
                key={row.agent.id}
                agent={row.agent}
                environmentId={environmentId}
              />
            ))}
            {overflow > 0 ? (
              <span className="grid size-4 place-items-center rounded-full bg-muted text-4xs font-medium text-muted-foreground ring-1 ring-border">
                {`+${overflow}`}
              </span>
            ) : null}
          </div>
          <button
            type="button"
            aria-expanded={false}
            className="flex min-w-0 flex-1 items-center gap-1 rounded-md text-start"
            onClick={() => setExpanded(true)}
          >
            <span className="min-w-0 flex-1 truncate">
              <span className="font-medium">
                {gt("{count} members working", { count: rows.length })}
              </span>
              <LatestTeamStep environmentId={environmentId} row={latestRow} />
            </span>
            <ChevronDownIcon className="size-3 shrink-0 text-muted-foreground" />
          </button>
          <LoaderCircleIcon className="size-3 shrink-0 motion-safe:animate-status-spin text-muted-foreground motion-reduce:animate-none" />
          {onStopAll === undefined ? null : (
            <StopAllButton count={rows.length} disabled={allStopping} onConfirm={onStopAll} />
          )}
        </div>
      )}
    </div>
  );
}
