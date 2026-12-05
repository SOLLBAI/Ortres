/**
 * A profile a launch can name, flattened from `AgentProfileService` so the check stays pure.
 * Unusable ids are profile files the service refused to load; a launch must not silently
 * fall back to no profile for either an unknown or an unusable id.
 */
export interface LaunchAgentProfile {
  readonly id: string;
  readonly name: string;
  readonly archivedAt: string | null;
}

export function agentProfileLaunchProblem(
  profiles: ReadonlyArray<LaunchAgentProfile>,
  unusableIds: ReadonlyArray<string>,
  id: string,
): string | null {
  const profile = profiles.find((candidate) => candidate.id === id);
  if (profile === undefined) {
    return unusableIds.includes(id)
      ? `The agent profile "${id}" is unusable. Fix or delete its file, then retry.`
      : `No agent profile "${id}" exists. Call t3_agent_profiles to list the available profiles.`;
  }
  if (profile.archivedAt !== null) {
    return `The agent profile "${profile.name}" is archived, so it cannot start a thread. Restore it or pick another profile.`;
  }
  return null;
}
