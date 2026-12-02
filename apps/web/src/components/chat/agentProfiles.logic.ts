import type {
  AgentProfile,
  AgentProfileId,
  ModelSelection,
  ProviderInteractionMode,
  RuntimeMode,
} from "@t3tools/contracts";

// Only the Codex, Claude and ACP adapters deliver app context; these drivers drop it.
const DRIVERS_IGNORING_PROFILE_INSTRUCTIONS: ReadonlySet<string> = new Set([
  "cursor",
  "muse",
  "omp",
  "opencode",
  "pi",
]);

export function providerIgnoresAgentProfileInstructions(driver: string): boolean {
  return DRIVERS_IGNORING_PROFILE_INSTRUCTIONS.has(driver);
}

export function selectableAgentProfiles(
  profiles: ReadonlyArray<AgentProfile> | null,
): ReadonlyArray<AgentProfile> {
  return profiles?.filter((profile) => profile.archivedAt === null) ?? [];
}

export interface AgentProfilePrefill {
  readonly modelSelection?: ModelSelection;
  readonly runtimeMode?: RuntimeMode;
  readonly interactionMode?: ProviderInteractionMode;
}

/** Only what the profile defines; the composer's own choice stays for the rest. */
export function agentProfilePrefill(profile: AgentProfile): AgentProfilePrefill {
  return {
    ...(profile.modelSelection ? { modelSelection: profile.modelSelection } : {}),
    ...(profile.runtimeMode ? { runtimeMode: profile.runtimeMode } : {}),
    ...(profile.interactionMode ? { interactionMode: profile.interactionMode } : {}),
  };
}

export type AgentProfileHint =
  | { readonly kind: "profile"; readonly profile: AgentProfile }
  | { readonly kind: "missing"; readonly id: AgentProfileId };

export function resolveAgentProfileHint(
  profileId: AgentProfileId,
  profiles: ReadonlyArray<AgentProfile> | null,
): AgentProfileHint | null {
  const profile = profiles?.find((candidate) => candidate.id === profileId);
  if (profile) return { kind: "profile", profile };
  // Until the list arrives the profile is unknown, not deleted.
  return profiles === null ? null : { kind: "missing", id: profileId };
}
