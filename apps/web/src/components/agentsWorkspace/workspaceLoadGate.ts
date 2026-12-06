import type { AgentsWorkspaceState } from "./types";

/**
 * The state a reload's queue and reply-batch sweeps may act on. Until the server copy has loaded
 * and the project's Git status has resolved, the browser holds only its localStorage copy;
 * dispatching or flushing from it sends stale work and overwrites newer server changes.
 */
export function settledWorkspaceState(input: {
  readonly serverReady: boolean;
  readonly gitStatusReady: boolean;
  readonly state: AgentsWorkspaceState;
}): AgentsWorkspaceState | null {
  return input.serverReady && input.gitStatusReady ? input.state : null;
}
