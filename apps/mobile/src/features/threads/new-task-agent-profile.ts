import { selectableAgentProfiles } from "@t3tools/client-runtime/agent-profiles";
import type { AgentProfile, AgentProfileId } from "@t3tools/contracts";

export function agentProfileDisplayName(profile: AgentProfile): string {
  return profile.icon ? `${profile.icon} ${profile.name}` : profile.name;
}

type NewTaskAgentProfileRows =
  | { readonly kind: "loading" }
  | { readonly kind: "unavailable" }
  | { readonly kind: "ready"; readonly profiles: ReadonlyArray<AgentProfile> };

interface NewTaskAgentProfilePicker {
  /** Hidden while the environment offers no profile and none is chosen, as on web. */
  readonly visible: boolean;
  /** Null when no profile is chosen; the bare id while the list does not name it. */
  readonly selectedLabel: string | null;
  readonly rows: NewTaskAgentProfileRows;
}

export function resolveNewTaskAgentProfilePicker(input: {
  /** The environment's profiles; null until the list arrives. */
  readonly profiles: ReadonlyArray<AgentProfile> | null;
  readonly failed: boolean;
  readonly selectedId: AgentProfileId | undefined;
}): NewTaskAgentProfilePicker {
  const selectable = selectableAgentProfiles(input.profiles);
  const selected =
    input.selectedId === undefined
      ? undefined
      : input.profiles?.find((profile) => profile.id === input.selectedId);
  return {
    visible: input.selectedId !== undefined || selectable.length > 0,
    selectedLabel:
      input.selectedId === undefined
        ? null
        : selected
          ? agentProfileDisplayName(selected)
          : input.selectedId,
    rows:
      input.profiles !== null
        ? { kind: "ready", profiles: selectable }
        : input.failed
          ? { kind: "unavailable" }
          : { kind: "loading" },
  };
}
