import { lazy, Suspense, useEffect, useSyncExternalStore } from "react";

import { useProjects } from "~/state/entities";
import { agentsWorkspaceProjectKey } from "./agentsProjectSelection";
import { hasActiveTeamWork } from "./teamActivity";
import { teamRuntimeRegistry } from "./teamRuntimeRegistry";
import { workspaceLocalStore } from "./workspaceLocalStore";

// The runtime carries the whole team engine; it loads only once a project needs one.
const TeamRuntime = lazy(() => import("./TeamRuntime"));

/**
 * Runs each project's team (state, timers, leases, saves and session watchers) outside the
 * Agents page, so leaving the page does not stall the team. A runtime stays while its page is
 * open or its team has work going, and unmounts after a quiet spell.
 */
export function TeamRuntimeHost() {
  const keys = useSyncExternalStore(teamRuntimeRegistry.subscribe, teamRuntimeRegistry.mountedKeys);
  const projects = useProjects();
  // A reload drops the runtime, but the browser copy still knows which teams had work out.
  // Wake those without a viewer; the runtime idles out again if the copy was stale.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- resumes teams after a reload
  useEffect(() => {
    let cancelled = false;
    for (const project of projects) {
      void workspaceLocalStore
        .load(project.id, project.workspaceRoot)
        .then((loaded) => {
          if (cancelled || !hasActiveTeamWork(loaded.state)) return;
          teamRuntimeRegistry.wake(agentsWorkspaceProjectKey(project));
        })
        .catch(() => {
          // An unreadable browser copy leaves the runtime to start when the page opens.
        });
    }
    return () => {
      cancelled = true;
    };
  }, [projects]);
  if (keys.length === 0) return null;
  return (
    <Suspense fallback={null}>
      {keys.map((key) => (
        <TeamRuntime key={key} projectKey={key} />
      ))}
    </Suspense>
  );
}
