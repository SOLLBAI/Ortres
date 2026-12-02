import type { AgentProfile, AgentProfileListResult, EnvironmentId } from "@t3tools/contracts";
import type { AsyncResult } from "effect/reactivity";

import { useEnvironmentQuerySelector } from "../../state/query";
import { serverEnvironment } from "../../state/server";

function selectProfiles(
  result: AsyncResult.AsyncResult<AgentProfileListResult, unknown>,
): ReadonlyArray<AgentProfile> | null {
  return result._tag === "Success" ? result.value.profiles : null;
}

/** The environment's agent profiles, or null until its list has arrived. */
export function useAgentProfiles(environmentId: EnvironmentId): ReadonlyArray<AgentProfile> | null {
  return useEnvironmentQuerySelector(
    serverEnvironment.agentProfilesLive({ environmentId, input: {} }),
    selectProfiles,
  );
}
