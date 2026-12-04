import { isAgentInDeletedGroup, isGroupDeleted } from "./teamDeletion";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";

export interface ConversationRef {
  readonly kind: "agent" | "group";
  readonly id: string;
}

/**
 * Resolves the conversation shown in the main pane.
 *
 * There is deliberately no fallback: with nothing requested the page shows the "Create your agent"
 * landing page instead of quietly opening the first team or agent, and a selection that no longer
 * exists (deleted, purged, or never valid) resolves to null rather than jumping elsewhere.
 */
export function resolveWorkspaceConversation(input: {
  readonly requested: ConversationRef | null;
  readonly groups: ReadonlyArray<WorkspaceGroup>;
  readonly agents: ReadonlyArray<WorkspaceAgent>;
}): ConversationRef | null {
  const requested = input.requested;
  if (requested === null) return null;
  if (requested.kind === "group") {
    const group = input.groups.find((candidate) => candidate.id === requested.id);
    return group === undefined || isGroupDeleted(group) ? null : requested;
  }
  const agent = input.agents.find((candidate) => candidate.id === requested.id);
  if (agent === undefined) return null;
  return isAgentInDeletedGroup({ groups: input.groups }, agent) ? null : requested;
}
