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

/**
 * Every thread a deleted agent leaves: its own chat, sessions it left, and the threads started with
 * its profile, archived ones too. Another agent on the same profile keeps the profile's threads.
 */
export function agentOwnedThreadIds(
  agent: {
    readonly id: string;
    readonly threadId?: string | undefined;
    readonly profileId?: string | undefined;
    readonly pastSessions?: ReadonlyArray<{ readonly threadId: string }> | undefined;
  },
  otherAgents: ReadonlyArray<{ readonly id: string; readonly profileId?: string | undefined }>,
  shells: ReadonlyArray<
    Pick<EnvironmentThreadShell, "id" | "agentProfileId" | "deletedAt" | "tags">
  >,
): ReadonlyArray<string> {
  const profileId = agent.profileId;
  const profileShared =
    profileId !== undefined &&
    otherAgents.some((other) => other.id !== agent.id && other.profileId === profileId);
  const profileThreads =
    profileId === undefined || profileShared
      ? []
      : shells
          .filter(
            (shell) =>
              shell.agentProfileId === profileId &&
              shell.deletedAt === null &&
              !(shell.tags ?? []).includes(TEAM_SESSION_THREAD_TAG),
          )
          .map((shell) => String(shell.id));
  return [
    ...new Set([
      ...(agent.threadId === undefined ? [] : [agent.threadId]),
      ...(agent.pastSessions ?? []).map((session) => session.threadId),
      ...profileThreads,
    ]),
  ];
}
