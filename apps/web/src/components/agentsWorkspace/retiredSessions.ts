import type { AgentsWorkspaceState, WorkspaceAgent, WorkspacePastSession } from "./types";

/**
 * A member that moves to a new session (a new task, a backup model, a fresh start) keeps the old
 * one as a past session. Once no request runs or waits in it, it is archived, which also closes
 * its provider session; archived past sessions are deleted after a retention window.
 */
export const PAST_SESSION_RETENTION_MS = 7 * 24 * 60 * 60 * 1000;
/** Archived past sessions a member keeps beyond the retention window's own limit. */
export const MAX_PAST_SESSIONS = 30;
/** A team session no member names is swept only once this old, so another tab's new one is safe. */
export const ORPHAN_SESSION_GRACE_MS = 30 * 60 * 1000;

/** What the sweep needs to know about a thread the client holds. */
export interface TeamSessionShell {
  readonly threadId: string;
  readonly createdAt: string;
  readonly archivedAt: string | null;
  /** False while a run is starting or running in it. */
  readonly canArchive: boolean;
}

/** `agent` with `threadId` recorded as a session it left, unless it is still its current one. */
export function retireSession(
  agent: WorkspaceAgent,
  input: { readonly threadId: string | undefined; readonly task: string; readonly at: string },
): WorkspaceAgent {
  const { threadId } = input;
  if (threadId === undefined) return agent;
  const kept = (agent.pastSessions ?? []).filter((session) => session.threadId !== threadId);
  return {
    ...agent,
    pastSessions: [...kept, { threadId, task: input.task, endedAt: input.at }],
  };
}

/** Threads that must stay open: every agent's current session and any session a request holds. */
function busyThreadIds(state: AgentsWorkspaceState): ReadonlySet<string> {
  const busy = new Set<string>();
  for (const agent of state.agents) {
    if (agent.threadId !== undefined) busy.add(agent.threadId);
  }
  // A request still running includes one held for Continue (interrupted); it resumes in place.
  for (const request of state.groupRequests ?? []) {
    if (request.status === "running" && request.threadId !== undefined) busy.add(request.threadId);
  }
  return busy;
}

/**
 * Past sessions to archive now: not yet archived, no request running or held in them, and not a
 * thread the client sees running. `alreadyArchived` are archived on the server already.
 */
export function pastSessionsToArchive(
  state: AgentsWorkspaceState,
  shells: ReadonlyMap<string, TeamSessionShell>,
): { readonly archive: ReadonlyArray<string>; readonly alreadyArchived: ReadonlyArray<string> } {
  const busy = busyThreadIds(state);
  const archive: string[] = [];
  const alreadyArchived: string[] = [];
  for (const agent of state.agents) {
    for (const session of agent.pastSessions ?? []) {
      if (session.archivedAt !== undefined || busy.has(session.threadId)) continue;
      const shell = shells.get(session.threadId);
      if (shell?.archivedAt != null) alreadyArchived.push(session.threadId);
      else if (shell === undefined || shell.canArchive) archive.push(session.threadId);
    }
  }
  return { archive: [...new Set(archive)], alreadyArchived: [...new Set(alreadyArchived)] };
}

export function markPastSessionsArchived(
  state: AgentsWorkspaceState,
  threadIds: ReadonlyArray<string>,
  at: string,
): AgentsWorkspaceState {
  if (threadIds.length === 0) return state;
  const archived = new Set(threadIds);
  let changed = false;
  const agents = state.agents.map((agent) => {
    if (!(agent.pastSessions ?? []).some((s) => archived.has(s.threadId) && !s.archivedAt)) {
      return agent;
    }
    changed = true;
    return {
      ...agent,
      pastSessions: (agent.pastSessions ?? []).map((session) =>
        archived.has(session.threadId) && session.archivedAt === undefined
          ? { ...session, archivedAt: at }
          : session,
      ),
    };
  });
  return changed ? { ...state, agents } : state;
}

/** Archived past sessions to delete: past the retention window, or beyond a member's cap. */
export function expiredPastSessions(
  state: AgentsWorkspaceState,
  nowMs: number,
): ReadonlyArray<string> {
  const busy = busyThreadIds(state);
  const expired: string[] = [];
  for (const agent of state.agents) {
    const archived = (agent.pastSessions ?? []).filter(
      (session): session is WorkspacePastSession & { readonly archivedAt: string } =>
        session.archivedAt !== undefined && !busy.has(session.threadId),
    );
    const overCap = Math.max(0, (agent.pastSessions ?? []).length - MAX_PAST_SESSIONS);
    archived.forEach((session, index) => {
      const archivedAt = Date.parse(session.archivedAt);
      const old = Number.isFinite(archivedAt) && nowMs - archivedAt >= PAST_SESSION_RETENTION_MS;
      if (old || index < overCap) expired.push(session.threadId);
    });
  }
  return [...new Set(expired)];
}

export function dropPastSessions(
  state: AgentsWorkspaceState,
  threadIds: ReadonlyArray<string>,
): AgentsWorkspaceState {
  if (threadIds.length === 0) return state;
  const dropped = new Set(threadIds);
  let changed = false;
  const agents = state.agents.map((agent) => {
    const kept = (agent.pastSessions ?? []).filter((session) => !dropped.has(session.threadId));
    if (kept.length === (agent.pastSessions ?? []).length) return agent;
    changed = true;
    return { ...agent, pastSessions: kept };
  });
  return changed ? { ...state, agents } : state;
}

/**
 * Team sessions left behind before past sessions were kept: tagged threads of this project that
 * no agent or request names. One a request names joins that member's past sessions (and is
 * archived through them); the rest are archived as they are.
 */
export function orphanTeamSessions(
  state: AgentsWorkspaceState,
  shells: ReadonlyArray<TeamSessionShell>,
  nowMs: number,
): {
  readonly adopt: ReadonlyArray<{
    readonly agentId: string;
    readonly threadId: string;
    readonly task: string;
    readonly endedAt: string;
  }>;
  readonly archive: ReadonlyArray<string>;
} {
  const named = new Set(busyThreadIds(state));
  for (const agent of state.agents) {
    for (const session of agent.pastSessions ?? []) named.add(session.threadId);
  }
  const agentIds = new Set(state.agents.map((agent) => agent.id));
  const owners = new Map<string, { readonly agentId: string; readonly task: string }>();
  for (const request of state.groupRequests ?? []) {
    if (request.threadId === undefined || !agentIds.has(request.agentId)) continue;
    owners.set(request.threadId, { agentId: request.agentId, task: request.text });
  }
  const adopt: Array<{ agentId: string; threadId: string; task: string; endedAt: string }> = [];
  const archive: string[] = [];
  for (const shell of shells) {
    if (named.has(shell.threadId) || shell.archivedAt !== null || !shell.canArchive) continue;
    const createdAt = Date.parse(shell.createdAt);
    if (!Number.isFinite(createdAt) || nowMs - createdAt < ORPHAN_SESSION_GRACE_MS) continue;
    const owner = owners.get(shell.threadId);
    if (owner === undefined) archive.push(shell.threadId);
    else adopt.push({ ...owner, threadId: shell.threadId, endedAt: shell.createdAt });
  }
  return { adopt, archive };
}

export function adoptPastSessions(
  state: AgentsWorkspaceState,
  adopt: ReturnType<typeof orphanTeamSessions>["adopt"],
): AgentsWorkspaceState {
  if (adopt.length === 0) return state;
  return {
    ...state,
    agents: state.agents.map((agent) =>
      adopt.reduce(
        (current, entry) =>
          entry.agentId === agent.id
            ? retireSession(current, {
                threadId: entry.threadId,
                task: entry.task,
                at: entry.endedAt,
              })
            : current,
        agent,
      ),
    ),
  };
}

/** A member's past sessions, newest first, for the session pane's picker. */
export function pastSessionsNewestFirst(agent: {
  readonly pastSessions?: ReadonlyArray<WorkspacePastSession> | undefined;
}): ReadonlyArray<WorkspacePastSession> {
  return [...(agent.pastSessions ?? [])].sort((a, b) => b.endedAt.localeCompare(a.endedAt));
}
