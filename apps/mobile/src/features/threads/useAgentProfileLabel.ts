import type { AgentProfileId, EnvironmentId } from "@t3tools/contracts";

import { useEnvironmentQuery } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import {
  agentProfileDisplayName,
  resolveNewTaskAgentProfilePicker,
} from "./new-task-agent-profile";

/**
 * "icon name" for a thread's agent profile, or its bare id once the profile is gone. The list is
 * one shared subscription per environment, so rows with no profile never touch it.
 */
export function useAgentProfileLabel(
  environmentId: EnvironmentId | null,
  agentProfileId: AgentProfileId | null | undefined,
): string | null {
  const live = useEnvironmentQuery(
    agentProfileId && environmentId
      ? serverEnvironment.agentProfilesLive({ environmentId, input: {} })
      : null,
  );
  if (!agentProfileId) return null;
  if (live.data === null) return live.failure === null ? null : agentProfileId;
  const profile = live.data.profiles.find((candidate) => candidate.id === agentProfileId);
  if (!profile) return agentProfileId;
  return agentProfileDisplayName(profile);
}

/** The new-task picker's state, from the same per-environment subscription as the label. */
export function useNewTaskAgentProfilePicker(
  environmentId: EnvironmentId | null,
  selectedId: AgentProfileId | undefined,
) {
  const live = useEnvironmentQuery(
    environmentId ? serverEnvironment.agentProfilesLive({ environmentId, input: {} }) : null,
  );
  return resolveNewTaskAgentProfilePicker({
    profiles: live.data?.profiles ?? null,
    failed: live.failure !== null,
    selectedId,
  });
}
