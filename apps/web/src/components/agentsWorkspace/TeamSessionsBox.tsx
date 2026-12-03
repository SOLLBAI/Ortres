import { useGT } from "gt-react";
import { ChevronDownIcon, ChevronRightIcon, PauseIcon, PlayIcon } from "lucide-react";
import { useEffect, useState } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { AgentAvatar, StatusDot } from "./WorkspaceChrome";
import { formatElapsed, type TeamSession } from "./workspaceChat";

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

/**
 * The live sessions of a team's agents, shown under the team in the conversation list: who is
 * working, on what, for how long, and how far along. Resting agents are folded into a count.
 */
export function TeamSessionsBox({
  sessions,
  resting,
  onOpen,
  onPause,
  onResume,
}: {
  sessions: ReadonlyArray<TeamSession>;
  resting: number;
  onOpen: (agentId: string) => void;
  onPause: (agentId: string) => void;
  onResume: (agentId: string) => void;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(true);
  const running = sessions.filter(
    (session) => session.status === "running" || session.status === "planning",
  ).length;
  const now = useNow(open && running > 0);
  if (sessions.length === 0) return null;

  return (
    <div className="mx-2 mb-1.5 ms-9 rounded-lg border border-border bg-card/40">
      <button
        type="button"
        aria-expanded={open}
        className="flex w-full items-center gap-1 px-2 py-1 text-left text-4xs font-medium uppercase tracking-widest text-muted-foreground hover:text-foreground"
        onClick={() => setOpen((value) => !value)}
      >
        {open ? <ChevronDownIcon className="size-3" /> : <ChevronRightIcon className="size-3" />}
        {gt("Sessions")}
        <span className="ms-auto normal-case tracking-normal">
          {running > 0
            ? gt("{count} running", { count: running })
            : gt("{count} active", { count: sessions.length })}
        </span>
      </button>
      {open ? (
        <ul className="border-t border-border/60 py-0.5">
          {sessions.map((session) => {
            const paused = session.status === "paused";
            const detail =
              session.status === "waiting"
                ? gt("Waiting for another agent")
                : session.status === "blocked"
                  ? gt("Blocked")
                  : session.status === "failed"
                    ? gt("Failed")
                    : (session.taskTitle ?? gt("No task"));
            return (
              <li key={session.agentId} className="group/session flex items-center gap-1.5 px-1">
                <button
                  type="button"
                  className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-1 text-left hover:bg-accent/60"
                  aria-label={gt("Open {name}'s session", { name: session.name })}
                  onClick={() => onOpen(session.agentId)}
                >
                  <span className="relative">
                    <AgentAvatar
                      name={session.name}
                      color={session.color}
                      avatar={session.avatar}
                      size="sm"
                    />
                    <span className="absolute -end-0.5 -bottom-0.5 rounded-full bg-background p-px">
                      <StatusDot status={session.status} />
                    </span>
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="flex items-baseline gap-1">
                      <span className="truncate text-3xs font-medium">{session.name}</span>
                      <span className="truncate text-4xs text-muted-foreground">
                        {session.runtime}
                      </span>
                    </span>
                    <span
                      className={cn(
                        "block truncate text-4xs",
                        session.status === "blocked" || session.status === "failed"
                          ? "text-destructive-foreground"
                          : "text-muted-foreground",
                      )}
                    >
                      {detail}
                    </span>
                    {session.status === "running" || session.status === "planning" ? (
                      <span className="mt-0.5 block h-0.5 overflow-hidden rounded-full bg-muted">
                        <span
                          className="block h-full rounded-full bg-primary transition-[width] duration-500"
                          style={{ width: `${session.progress}%` }}
                        />
                      </span>
                    ) : null}
                  </span>
                  <span className="shrink-0 text-end text-4xs tabular-nums text-muted-foreground">
                    {session.startedAt === null ? null : (
                      <span className="block">{formatElapsed(session.startedAt, now)}</span>
                    )}
                    {session.status === "running" ? (
                      <span className="block">{session.progress}%</span>
                    ) : null}
                  </span>
                </button>
                <Button
                  aria-label={
                    paused
                      ? gt("Resume {name}", { name: session.name })
                      : gt("Pause {name}", { name: session.name })
                  }
                  size="icon-xs"
                  variant="ghost"
                  disabled={session.status === "failed"}
                  onClick={() => (paused ? onResume(session.agentId) : onPause(session.agentId))}
                >
                  {paused ? <PlayIcon className="size-3" /> : <PauseIcon className="size-3" />}
                </Button>
              </li>
            );
          })}
          {resting > 0 ? (
            <li className="px-2 py-1 text-4xs text-muted-foreground">
              {gt("+{count} resting", { count: resting })}
            </li>
          ) : null}
        </ul>
      ) : null}
    </div>
  );
}
