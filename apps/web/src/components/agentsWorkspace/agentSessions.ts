import type { EnvironmentThreadShell } from "@ortres/client-runtime/state/models";
import { TEAM_SESSION_THREAD_TAG } from "./teamSessionTag";

type AgentSessionShell = Pick<
  EnvironmentThreadShell,
  | "id"
  | "agentProfileId"
  | "archivedAt"
  | "deletedAt"
  | "tags"
  | "lineage"
  | "latestUserMessageAt"
  | "updatedAt"
>;

/**
 * An agent's sessions: the threads started with its profile, newest first. Its own chat and
 * team sessions carry the team tag and stay out; so do subagents, which belong to their parent.
 */
export function agentSessionThreads<T extends AgentSessionShell>(
  shells: ReadonlyArray<T>,
  profileId: string,
): ReadonlyArray<T> {
  const lastActive = (shell: T) => shell.latestUserMessageAt ?? shell.updatedAt;
  return shells
    .filter(
      (shell) =>
        shell.agentProfileId === profileId &&
        shell.archivedAt === null &&
        shell.deletedAt === null &&
        !(shell.tags ?? []).includes(TEAM_SESSION_THREAD_TAG) &&
        shell.lineage.relationshipToParent !== "subagent",
    )
    .toSorted((left, right) => (lastActive(left) < lastActive(right) ? 1 : -1));
}

/** The first line of a message, as the title of the session it starts. */
export function sessionTitleFromMessage(text: string): string {
  const line = text.trim().split("\n")[0]?.trim() ?? "";
  return line.length > 80 ? `${line.slice(0, 79).trimEnd()}…` : line;
}
