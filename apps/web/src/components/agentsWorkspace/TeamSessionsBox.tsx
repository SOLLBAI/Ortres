import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import { threadRuntimeIsActive } from "@t3tools/client-runtime/state/models";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { useGT } from "gt-react";
import { ChevronDownIcon, ChevronRightIcon, PauseIcon, PlayIcon } from "lucide-react";
import { useEffect, useState } from "react";

import { useQuietThreadShell } from "~/state/entities";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { AgentAvatar } from "./WorkspaceChrome";
import { formatElapsed, type TeamSession } from "./workspaceChat";

/** What a session row shows: running is green, like a working thread in the chat sidebar. */
type SessionActivity = "running" | "needs-you" | "failed" | "paused" | "idle" | "none";

const ACTIVITY_DOT: Readonly<Record<SessionActivity, string>> = {
  running: "bg-success animate-pulse",
  "needs-you": "bg-warning",
  failed: "bg-error",
  paused: "bg-muted-foreground/60",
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
  environmentId,
  onOpen,
  onPause,
  onResume,
}: {
  session: TeamSession;
  environmentId: string | undefined;
  onOpen: (agentId: string) => void;
  onPause: (agentId: string) => void;
  onResume: (agentId: string) => void;
}) {
  const gt = useGT();
  const ref =
    session.threadId === null || environmentId === undefined
      ? null
      : scopeThreadRef(environmentId as EnvironmentId, session.threadId as ThreadId);
  const shell = useQuietThreadShell(ref);
  const activity = sessionActivity(session, shell);
  const now = useNow(activity === "running" && session.startedAt !== null);
  const detail =
    activity === "needs-you"
      ? gt("Needs your answer")
      : activity === "failed"
        ? gt("Failed")
        : activity === "running"
          ? (session.taskTitle ?? gt("Working"))
          : session.threadId === null
            ? gt("No session yet")
            : (shell?.title ?? gt("Idle"));
  // Only simulated work can be paused here; a real session is stopped from its thread.
  const pausable = session.threadId === null && (activity === "running" || activity === "paused");

  return (
    <li className="group/session flex items-center gap-1 px-1">
      <button
        type="button"
        className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-1 text-left enabled:hover:bg-accent/60 disabled:cursor-default"
        aria-label={
          session.threadId === null
            ? gt("{name} has no session yet", { name: session.name })
            : gt("View {name}'s session", { name: session.name })
        }
        // A member without a session has nothing to view; there is no chat to open here.
        disabled={session.threadId === null}
        onClick={() => onOpen(session.agentId)}
      >
        <span
          aria-hidden
          data-activity={activity}
          className={cn("size-1.5 shrink-0 rounded-full", ACTIVITY_DOT[activity])}
        />
        <AgentAvatar name={session.name} color={session.color} avatar={session.avatar} size="sm" />
        <span className="min-w-0 flex-1">
          <span className="flex items-baseline gap-1">
            <span
              className={cn(
                "truncate text-3xs font-medium",
                activity === "running" && "text-success-foreground",
              )}
            >
              {session.name}
            </span>
            <span className="truncate text-4xs text-muted-foreground">{session.runtime}</span>
          </span>
          <span
            className={cn(
              "block truncate text-4xs",
              activity === "failed" ? "text-destructive-foreground" : "text-muted-foreground",
            )}
          >
            {detail}
          </span>
        </span>
        {activity === "running" && session.startedAt !== null ? (
          <span className="shrink-0 text-4xs tabular-nums text-muted-foreground">
            {formatElapsed(session.startedAt, now)}
          </span>
        ) : null}
      </button>
      {pausable ? (
        <Button
          aria-label={
            activity === "paused"
              ? gt("Resume {name}", { name: session.name })
              : gt("Pause {name}", { name: session.name })
          }
          size="icon-xs"
          variant="ghost"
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
    </li>
  );
}

/**
 * Every member's session under its team, like the chat sidebar nests threads under a project:
 * always listed, running ones in green. Opening one shows its real session view-only.
 */
export function TeamSessionsBox({
  sessions,
  environmentId,
  onOpen,
  onPause,
  onResume,
}: {
  sessions: ReadonlyArray<TeamSession>;
  environmentId?: string | undefined;
  onOpen: (agentId: string) => void;
  onPause: (agentId: string) => void;
  onResume: (agentId: string) => void;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(true);
  if (sessions.length === 0) return null;
  const running = sessions.filter(
    (session) => session.status === "running" || session.status === "planning",
  ).length;

  return (
    <div className="mb-1 ms-7">
      <button
        type="button"
        aria-expanded={open}
        className="flex w-full items-center gap-1 px-2 py-0.5 text-left text-4xs font-medium uppercase tracking-widest text-muted-foreground hover:text-foreground"
        onClick={() => setOpen((value) => !value)}
      >
        {open ? <ChevronDownIcon className="size-3" /> : <ChevronRightIcon className="size-3" />}
        {gt("Sessions")}
        <span className="ms-auto normal-case tracking-normal">
          {running > 0
            ? gt("{count} running", { count: running })
            : gt("{count, plural, one {{count} session} other {{count} sessions}}", {
                count: sessions.length,
              })}
        </span>
      </button>
      {open ? (
        <ul className="border-s border-border/60 ps-1">
          {sessions.map((session) => (
            <SessionRow
              key={session.agentId}
              session={session}
              environmentId={environmentId}
              onOpen={onOpen}
              onPause={onPause}
              onResume={onResume}
            />
          ))}
        </ul>
      ) : null}
    </div>
  );
}
