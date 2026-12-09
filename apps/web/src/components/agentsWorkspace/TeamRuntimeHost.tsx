import { lazy, Suspense, useSyncExternalStore } from "react";

import { teamRuntimeRegistry } from "./teamRuntimeRegistry";

// The runtime carries the whole team engine; it loads only once a project needs one.
const TeamRuntime = lazy(() => import("./TeamRuntime"));

/**
 * Runs each project's team (state, timers, leases, saves and session watchers) outside the
 * Agents page, so leaving the page does not stall the team. A runtime stays while its page is
 * open or its team has work going, and unmounts after a quiet spell.
 */
export function TeamRuntimeHost() {
  const keys = useSyncExternalStore(teamRuntimeRegistry.subscribe, teamRuntimeRegistry.mountedKeys);
  if (keys.length === 0) return null;
  return (
    <Suspense fallback={null}>
      {keys.map((key) => (
        <TeamRuntime key={key} projectKey={key} />
      ))}
    </Suspense>
  );
}
