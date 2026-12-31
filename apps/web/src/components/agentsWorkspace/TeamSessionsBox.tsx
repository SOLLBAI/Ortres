import { scopeThreadRef } from "@ortres/client-runtime/environment";
import { threadRuntimeIsActive } from "@ortres/client-runtime/state/models";
import type {
  ContextMenuItem,
  ContextMenuSource,
  EnvironmentId,
  ThreadId,
} from "@ortres/contracts";
import { useGT } from "gt-react";
import { EllipsisIcon, PauseIcon, PlayIcon } from "lucide-react";
import { useEffect, useState } from "react";

import { contextMenuSourceOf, openContextMenuFromKeyboard } from "~/contextMenuSource";
import { readLocalApi } from "~/localApi";
import { useQuietThreadShell } from "~/state/entities";
import { statusDotClass, STATUS_PALETTE } from "~/lib/statusPalette";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { AgentAvatar } from "./WorkspaceChrome";
import { MemberRoleBadge } from "./MemberRoleBadge";
import { ProviderModelLabel } from "./ProviderModelLabel";
import { cancelLongPress, consumeLongPress, startLongPress } from "./longPressContextMenu";
import { formatElapsed, type TeamSession } from "./workspaceChat";

/** What a session row shows: running is green, like a working thread in the chat sidebar. */
type SessionActivity = "running" | "needs-you" | "failed" | "paused" | "idle" | "none";

const ACTIVITY_DOT: Readonly<Record<SessionActivity, string>> = {
  running: statusDotClass("running"),
  "needs-you": statusDotClass("needs-you"),
  failed: statusDotClass("failed"),
  paused: statusDotClass("idle"),
  idle: "bg-muted-foreground/40",
  none: "border border-muted-foreground/50 bg-transparent",
};

/**
 * A member's activity: from its real session when it has one (so work started from the chat page
 * shows too), otherwise from the workspace status.
 */
function sessionActivity(
  session: Pick<TeamSession, "status" | "threadId">,
  shell: {
    readonly runtime: Parameters<typeof threadRuntimeIsActive>[0];
    readonly hasPendingApprovals: boolean;
    readonly hasPendingUserInput: boolean;
  } | null,
): SessionActivity {
  if (session.threadId !== null && shell !== null) {
    if (shell.hasPendingApprovals || shell.hasPendingUserInput) return "needs-you";
    if (threadRuntimeIsActive(shell.runtime)) return "running";
    if (shell.runtime?.status === "failed") return "failed";
    return "idle";
  }
  switch (session.status) {
    case "running":
    case "planning":
      return "running";
    case "waiting":
    case "blocked":
      return "needs-you";
    case "failed":
      return "failed";
    case "paused":
      return "paused";
    default:
      return session.threadId === null ? "none" : "idle";
  }
}

/** Ticks once a second so elapsed times stay current while sessions run. */
function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- a clock for elapsed session times
  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [active]);
  return now;
}

function SessionRow({
  session,
  teamName,
  environmentId,
  onOpen,
  onPause,
  onResume,
  onEditAgent,
  onRemoveFromTeam,
  readOnly = false,
}: {
  session: TeamSession;
  /** The team whose default thread titles are "<team> · <member>". */
  teamName: string;
  environmentId: string | undefined;
  onOpen: (agentId: string) => void;
  onPause: (agentId: string) => void;
  onResume: (agentId: string) => void;
  onEditAgent?: ((agentId: string) => void) | undefined;
  onRemoveFromTeam?: ((agentId: string) => void) | undefined;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const ref =
    session.threadId === null || environmentId === undefined
      ? null
      : scopeThreadRef(environmentId as EnvironmentId, session.threadId as ThreadId);
  const shell = useQuietThreadShell(ref);
  const activity = sessionActivity(session, shell);
  const now = useNow(activity === "running" && session.startedAt !== null);
  const defaultTitle = `${teamName} · ${session.name}`;
  const threadTitle = shell?.title?.trim() ?? "";
  const renamedTitle = threadTitle !== "" && threadTitle !== defaultTitle ? threadTitle : null;
  const modelLabel = session.model?.trim() || session.runtime;
  const detail =
    activity === "needs-you"
      ? gt("Waiting for you")
      : activity === "failed"
        ? gt("Stuck")
        : activity === "paused"
          ? gt("Paused")
          : activity === "running"
            ? (session.taskTitle ?? gt("Working"))
            : session.threadId === null
              ? gt("No session yet")
              : (renamedTitle ?? (modelLabel === "" ? "" : null));
  // A member at rest says so in words, before its thread's title or its model.
  const resting =
    activity === "idle" ? (session.status === "completed" ? gt("Done") : gt("Idle")) : null;
  // Only simulated work can be paused here; a real session is stopped from its thread.
  const pausable = session.threadId === null && (activity === "running" || activity === "paused");
  const hasSession = session.threadId !== null;

  const openMenu = async (
    position: { x: number; y: number },
    source: ContextMenuSource,
  ): Promise<void> => {
    const api = readLocalApi();
    if (api === undefined) return;
    const items: ContextMenuItem<"view" | "edit" | "remove">[] = [
      {
        id: "view",
        label: gt("View session"),
        icon: "message-square",
        disabled: !hasSession,
        ...(hasSession ? {} : { detail: gt("No session yet") }),
      },
    ];
    if (!readOnly && onEditAgent !== undefined) {
      items.push({ id: "edit", label: gt("Edit agent"), icon: "pencil" });
    }
    if (!readOnly && onRemoveFromTeam !== undefined) {
      items.push({
        id: "remove",
        label: gt("Remove from team"),
        icon: "trash",
        destructive: true,
        separatorBefore: true,
      });
    }
    const clicked = await api.contextMenu.show(items, position, source);
    switch (clicked) {
      case "view":
        onOpen(session.agentId);
        return;
      case "edit":
        onEditAgent?.(session.agentId);
        return;
      case "remove":
        onRemoveFromTeam?.(session.agentId);
        return;
    }
  };

  return (
    <li className="group/session flex items-center gap-1 px-1">
      <Tooltip>
        <TooltipTrigger
          render={
            <button
              type="button"
              className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-1 text-left hover:bg-accent/60 aria-disabled:text-muted-foreground"
              aria-label={
                session.threadId === null
                  ? gt("{name} has no session yet", { name: session.name })
                  : gt("View {name}'s session", { name: session.name })
              }
              aria-disabled={session.threadId === null}
              onClick={(event) => {
                if (consumeLongPress(event.currentTarget)) {
                  event.preventDefault();
                  return;
                }
                // A member without a session has nothing to view; its menu still edits or removes it.
                if (session.threadId === null) return;
                onOpen(session.agentId);
              }}
              onContextMenu={(event) => {
                event.preventDefault();
                void openMenu({ x: event.clientX, y: event.clientY }, contextMenuSourceOf(event));
              }}
              onKeyDown={openContextMenuFromKeyboard}
              onPointerDown={(event) =>
                startLongPress(event, (position) => {
                  void openMenu(position, "mouse");
                })
              }
              onPointerUp={cancelLongPress}
              onPointerCancel={cancelLongPress}
              onPointerLeave={cancelLongPress}
            />
          }
        >
          <span
            aria-hidden
            data-activity={activity}
            className={cn("size-1.5 shrink-0 rounded-full", ACTIVITY_DOT[activity])}
          />
          <AgentAvatar
            name={session.name}
            color={session.color}
            avatar={session.avatar}
            size="sm"
          />
          <span className="min-w-0 flex-1">
            <span className="flex min-w-0 items-center gap-1">
              <span
                className={cn(
                  "max-w-[60%] shrink-0 truncate text-3xs font-medium",
                  activity === "running" && STATUS_PALETTE.running.textClass,
                )}
              >
                {session.name}
              </span>
              {session.badge === null ? null : <MemberRoleBadge badge={session.badge} />}
            </span>
            <span className="mt-0.5 flex min-w-0 items-center gap-1 text-4xs">
              {resting === null ? null : (
                <span className="shrink-0 text-muted-foreground">
                  {detail === "" ? resting : `${resting} ·`}
                </span>
              )}
              {detail === null ? (
                <ProviderModelLabel
                  provider={session.provider}
                  model={modelLabel}
                  className="text-muted-foreground"
                />
              ) : (
                <span
                  className={cn(
                    "min-w-0 truncate",
                    activity === "failed" ? "text-destructive-foreground" : "text-muted-foreground",
                  )}
                >
                  {detail}
                </span>
              )}
            </span>
          </span>
          {activity === "running" && session.startedAt !== null ? (
            <span className="shrink-0 text-4xs tabular-nums text-muted-foreground">
              {formatElapsed(session.startedAt, now)}
            </span>
          ) : null}
        </TooltipTrigger>
        <TooltipPopup side="bottom" align="start" className="max-w-56">
          <span className="grid gap-0.5 text-3xs">
            {session.role === "" ? null : <span className="font-medium">{session.role}</span>}
            <span className="text-muted-foreground">{session.runtime}</span>
            {session.taskTitle === null ? null : <span>{session.taskTitle}</span>}
          </span>
        </TooltipPopup>
      </Tooltip>
      {pausable ? (
        <Button
          aria-label={
            activity === "paused"
              ? gt("Resume {name}", { name: session.name })
              : gt("Pause {name}", { name: session.name })
          }
          size="icon-xs"
          variant="ghost"
          disabled={readOnly}
          onClick={() =>
            activity === "paused" ? onResume(session.agentId) : onPause(session.agentId)
          }
        >
          {activity === "paused" ? (
            <PlayIcon className="size-3" />
          ) : (
            <PauseIcon className="size-3" />
          )}
        </Button>
      ) : null}
      <span className="opacity-0 group-hover/session:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
        <Button
          aria-label={gt("Actions for {name}'s session", { name: session.name })}
          size="icon-xs"
          variant="ghost-muted"
          onClick={(event) => {
            const rect = event.currentTarget.getBoundingClientRect();
            void openMenu(
              { x: rect.left, y: rect.bottom },
              event.detail === 0 ? "keyboard" : "mouse",
            );
          }}
        >
          <EllipsisIcon className="size-3.5" />
        </Button>
      </span>
    </li>
  );
}

/**
 * Every member's session under its team, like the chat sidebar nests threads under a project.
 * The team row's own arrow shows or hides it; running sessions are green.
 */
export function TeamSessionsBox({
  sessions,
  teamName,
  environmentId,
  onOpen,
  onPause,
  onResume,
  onEditAgent,
  onRemoveFromTeam,
  readOnly = false,
}: {
  sessions: ReadonlyArray<TeamSession>;
  teamName: string;
  environmentId?: string | undefined;
  onOpen: (agentId: string) => void;
  onPause: (agentId: string) => void;
  onResume: (agentId: string) => void;
  onEditAgent?: ((agentId: string) => void) | undefined;
  onRemoveFromTeam?: ((agentId: string) => void) | undefined;
  readOnly?: boolean;
}) {
  if (sessions.length === 0) return null;
  return (
    <ul className="mb-1 ms-7 border-s border-border/60 ps-1">
      {sessions.map((session) => (
        <SessionRow
          key={session.agentId}
          session={session}
          teamName={teamName}
          environmentId={environmentId}
          onOpen={onOpen}
          onPause={onPause}
          onResume={onResume}
          onEditAgent={onEditAgent}
          onRemoveFromTeam={onRemoveFromTeam}
          readOnly={readOnly}
        />
      ))}
    </ul>
  );
}
