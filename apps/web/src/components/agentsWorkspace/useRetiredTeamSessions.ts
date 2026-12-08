import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import { threadRuntimeCanArchive } from "@t3tools/client-runtime/state/models";
import type { EnvironmentId, ProjectId } from "@t3tools/contracts";
import { useEffect, useRef } from "react";

import { useStableCallback } from "~/hooks/useStableCallback";
import { useThreadShellsForProjectRefs } from "~/state/entities";
import { threadEnvironment } from "~/state/threads";
import { useOrchestrationCommand } from "~/state/use-orchestration-command";
import {
  adoptPastSessions,
  dropPastSessions,
  expiredPastSessions,
  markPastSessionsArchived,
  orphanTeamSessions,
  pastSessionsToArchive,
  type TeamSessionShell,
} from "./retiredSessions";
import { TEAM_SESSION_THREAD_TAG } from "./teamSessionTag";
import type { AgentsWorkspaceState } from "./types";

/**
 * Archives the sessions team members left for new ones once nothing runs in them, deletes them
 * after the retention window, and sweeps team sessions no member names any more. Runs only once
 * the server copy is loaded and the user may operate, so a stale copy never archives live work.
 */
export function useRetiredTeamSessions(input: {
  readonly state: AgentsWorkspaceState;
  readonly setState: (update: (current: AgentsWorkspaceState) => AgentsWorkspaceState) => void;
  readonly environmentId: string;
  readonly projectId: string;
  readonly enabled: boolean;
}) {
  const { state, setState, environmentId, projectId, enabled } = input;
  const archiveCommand = useOrchestrationCommand(threadEnvironment.archive, {
    reportFailure: false,
  });
  const deleteCommand = useOrchestrationCommand(threadEnvironment.delete, {
    reportFailure: false,
  });
  // The commands are new functions each render; these keep the effect from re-running on that.
  const archiveThread = useStableCallback((threadId: string) =>
    archiveCommand({
      environmentId: environmentId as never,
      input: { threadId: threadId as never },
    }),
  );
  const deleteThread = useStableCallback((threadId: string) =>
    deleteCommand({
      environmentId: environmentId as never,
      input: { threadId: threadId as never },
    }),
  );
  /** Threads with a command in flight, or one that failed, so a render does not resend it. */
  const handled = useRef<Set<string>>(new Set());

  const projectThreads = useThreadShellsForProjectRefs([
    scopeProjectRef(environmentId as EnvironmentId, projectId as ProjectId),
  ]);
  const shells: TeamSessionShell[] = [];
  for (const thread of projectThreads) {
    if (thread.environmentId !== environmentId) continue;
    if (!(thread.tags ?? []).includes(TEAM_SESSION_THREAD_TAG)) continue;
    shells.push({
      threadId: thread.id,
      createdAt: thread.createdAt,
      archivedAt: thread.archivedAt,
      canArchive: threadRuntimeCanArchive(thread.runtime),
    });
  }

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- archives and deletes server threads, then records it
  useEffect(() => {
    if (!enabled) return;
    const byId = new Map(shells.map((shell) => [shell.threadId, shell]));
    const now = Date.now();
    const at = new Date(now).toISOString();
    const fresh = (threadId: string) => {
      if (handled.current.has(threadId)) return false;
      handled.current.add(threadId);
      return true;
    };

    const orphans = orphanTeamSessions(state, shells, now);
    if (orphans.adopt.length > 0) setState((current) => adoptPastSessions(current, orphans.adopt));
    for (const threadId of orphans.archive.filter(fresh)) {
      void archiveThread(threadId);
    }

    const { archive, alreadyArchived } = pastSessionsToArchive(state, byId);
    if (alreadyArchived.length > 0) {
      setState((current) => markPastSessionsArchived(current, alreadyArchived, at));
    }
    for (const threadId of archive.filter(fresh)) {
      void Promise.resolve(archiveThread(threadId)).then((result) => {
        // A thread the client no longer holds is archived or gone; either way it is done.
        if (result._tag === "Success" || !byId.has(threadId)) {
          handled.current.delete(threadId);
          setState((current) => markPastSessionsArchived(current, [threadId], at));
        }
      });
    }

    for (const threadId of expiredPastSessions(state, now).filter(fresh)) {
      void Promise.resolve(deleteThread(threadId)).then((result) => {
        if (result._tag === "Success" || !byId.has(threadId)) {
          handled.current.delete(threadId);
          setState((current) => dropPastSessions(current, [threadId]));
        }
      });
    }
  }, [archiveThread, deleteThread, enabled, setState, shells, state]);
}
