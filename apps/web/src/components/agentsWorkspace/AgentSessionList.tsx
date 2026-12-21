import type { EnvironmentThreadShell } from "@ortres/client-runtime/state/models";
import { threadRuntimeIsActive } from "@ortres/client-runtime/state/models";
import { T, useGT, useMessages } from "gt-react";
import { useState } from "react";

import { useNowMinute } from "~/hooks/useNowMinute";
import { statusDotClass } from "~/lib/statusPalette";
import { cn } from "~/lib/utils";
import { formatRelativeTimeLabel } from "~/timestampFormat";

/** Sessions shown before "Show more", so a busy agent does not bury the rows under it. */
const SHOWN_SESSIONS = 5;

function sessionDot(shell: EnvironmentThreadShell): string {
  if (shell.hasPendingApprovals || shell.hasPendingUserInput) return statusDotClass("needs-you");
  if (threadRuntimeIsActive(shell.runtime)) return statusDotClass("running");
  if (shell.runtime?.status === "failed") return statusDotClass("failed");
  return "bg-muted-foreground/40";
}

/** An agent's sessions under its row: each opens in the main pane. */
export function AgentSessionList({
  agentName,
  sessions,
  projectTitle,
  selectedThreadId,
  onOpen,
}: {
  agentName: string;
  sessions: ReadonlyArray<EnvironmentThreadShell>;
  projectTitle: (shell: EnvironmentThreadShell) => string | null;
  selectedThreadId: string | null;
  onOpen: (shell: EnvironmentThreadShell) => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const [expanded, setExpanded] = useState(false);
  // The minute clock is UTC without a zone mark; read it as UTC.
  const nowMs = Date.parse(`${useNowMinute()}:00Z`);
  if (sessions.length === 0) return null;
  const shown = expanded ? sessions : sessions.slice(0, SHOWN_SESSIONS);
  const hidden = sessions.length - shown.length;
  return (
    <ul
      aria-label={gt("{name}'s sessions", { name: agentName })}
      className="mb-1 ms-6 border-s border-border ps-1.5"
    >
      {shown.map((shell) => {
        const project = projectTitle(shell);
        const time = formatRelativeTimeLabel(
          shell.latestUserMessageAt ?? shell.updatedAt,
          nowMs,
          m,
        );
        return (
          <li key={shell.id}>
            <button
              type="button"
              aria-current={selectedThreadId === shell.id ? "true" : undefined}
              className={cn(
                "flex w-full items-center gap-1.5 rounded-md px-1.5 py-1 text-left text-3xs",
                selectedThreadId === shell.id ? "bg-accent" : "hover:bg-accent/60",
              )}
              onClick={() => onOpen(shell)}
            >
              <span className={cn("size-1.5 shrink-0 rounded-full", sessionDot(shell))} />
              <span className="min-w-0 flex-1 truncate text-foreground">
                {shell.title.trim() || gt("New session")}
              </span>
              {project === null ? null : (
                <span className="max-w-[40%] shrink-0 truncate text-muted-foreground">
                  {project}
                </span>
              )}
              <span className="shrink-0 tabular-nums text-muted-foreground">{time}</span>
            </button>
          </li>
        );
      })}
      {hidden > 0 ? (
        <li>
          <button
            type="button"
            className="w-full rounded-md px-1.5 py-1 text-left text-3xs text-muted-foreground hover:bg-accent/60 hover:text-foreground"
            onClick={() => setExpanded(true)}
          >
            {gt("Show {count} more", { count: hidden })}
          </button>
        </li>
      ) : expanded && sessions.length > SHOWN_SESSIONS ? (
        <li>
          <button
            type="button"
            className="w-full rounded-md px-1.5 py-1 text-left text-3xs text-muted-foreground hover:bg-accent/60 hover:text-foreground"
            onClick={() => setExpanded(false)}
          >
            <T>Show less</T>
          </button>
        </li>
      ) : null}
    </ul>
  );
}
