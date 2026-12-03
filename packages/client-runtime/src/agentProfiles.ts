import type { AgentProfile } from "@t3tools/contracts";

/** The profiles a new thread may start as: every one not archived, for every harness. */
export function selectableAgentProfiles(
  profiles: ReadonlyArray<AgentProfile> | null,
): ReadonlyArray<AgentProfile> {
  return profiles?.filter((profile) => profile.archivedAt === null) ?? [];
}
