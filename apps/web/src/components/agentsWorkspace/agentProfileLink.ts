import {
  AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
  AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH,
  AGENT_PROFILE_NAME_MAX_LENGTH,
  type AgentProfile,
  type AgentProfileFields,
  ProviderInstanceId,
} from "@t3tools/contracts";
import * as Schema from "effect/Schema";

import type { WorkspaceAgent } from "./types";

const isProviderInstanceId = Schema.is(ProviderInstanceId);

export function workspaceAgentProfileFields(agent: WorkspaceAgent): AgentProfileFields {
  const name = agent.name.trim().slice(0, AGENT_PROFILE_NAME_MAX_LENGTH).trim() || "Agent";
  const description = (agent.description?.trim() || agent.role.trim()).slice(
    0,
    AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
  );
  const model = agent.model.trim();
  return {
    name,
    ...(description ? { description } : {}),
    instructions: agent.instructions.slice(0, AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH),
    ...(model && isProviderInstanceId(agent.providerInstanceId)
      ? { modelSelection: { instanceId: agent.providerInstanceId, model } }
      : {}),
  };
}

/** The profile a workspace agent saves into: its linked one, unless that was deleted. */
export function linkedAgentProfile(
  agent: WorkspaceAgent,
  profiles: ReadonlyArray<AgentProfile>,
): AgentProfile | undefined {
  return agent.profileId === undefined
    ? undefined
    : profiles.find((profile) => profile.id === agent.profileId);
}

/**
 * Update fields for a linked profile: what the workspace edits, plus the fields only Settings
 * edits (icon, accent color, modes), which the workspace form would otherwise erase by omitting.
 */
export function linkedProfileUpdateFields(
  agent: WorkspaceAgent,
  linked: AgentProfile,
): AgentProfileFields {
  const fields = workspaceAgentProfileFields(agent);
  return {
    ...fields,
    ...(fields.modelSelection === undefined && linked.modelSelection !== undefined
      ? { modelSelection: linked.modelSelection }
      : {}),
    ...(linked.icon === undefined ? {} : { icon: linked.icon }),
    ...(linked.accentColor === undefined ? {} : { accentColor: linked.accentColor }),
    ...(linked.runtimeMode === undefined ? {} : { runtimeMode: linked.runtimeMode }),
    ...(linked.interactionMode === undefined ? {} : { interactionMode: linked.interactionMode }),
  };
}
