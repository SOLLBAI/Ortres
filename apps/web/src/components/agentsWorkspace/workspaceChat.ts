import type {
  AgentStatus,
  WorkspaceAgent,
  WorkspaceEdge,
  WorkspaceGroup,
  WorkspaceTask,
} from "./types";

export type PipelineState =
  | "done"
  | "working"
  | "planning"
  | "pending"
  | "queued"
  | "blocked"
  | "paused"
  | "failed";

export interface PipelineStage {
  readonly agent: WorkspaceAgent;
  readonly state: PipelineState;
}

export function pipelineState(status: AgentStatus): PipelineState {
  switch (status) {
    case "completed":
      return "done";
    case "running":
      return "working";
    case "planning":
      return "planning";
    case "waiting":
      return "pending";
    case "blocked":
      return "blocked";
    case "failed":
      return "failed";
    case "paused":
      return "paused";
    default:
      return "queued";
  }
}

function flowEdges(
  members: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): ReadonlyArray<WorkspaceEdge> {
  const ids = new Set(members.map((agent) => agent.id));
  return edges.filter(
    (edge) =>
      ids.has(edge.source) &&
      ids.has(edge.target) &&
      (edge.kind === "delegation" || edge.kind === "dependency" || edge.kind === "result"),
  );
}

/**
 * Orders team members by their workflow edges. Members in a cycle keep their
 * original order after the acyclic prefix so the strip never drops a person.
 */
export function derivePipeline(
  members: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): ReadonlyArray<PipelineStage> {
  if (members.length === 0) return [];
  const order = new Map(members.map((agent, index) => [agent.id, index]));
  const internal = flowEdges(members, edges);
  const indegree = new Map(members.map((agent) => [agent.id, 0]));
  const outgoing = new Map<string, string[]>();
  for (const edge of internal) {
    indegree.set(edge.target, (indegree.get(edge.target) ?? 0) + 1);
    outgoing.set(edge.source, [...(outgoing.get(edge.source) ?? []), edge.target]);
  }

  const ready = members
    .filter((agent) => (indegree.get(agent.id) ?? 0) === 0)
    .map((agent) => agent.id);
  const ordered: string[] = [];
  while (ready.length > 0) {
    ready.sort((a, b) => (order.get(a) ?? 0) - (order.get(b) ?? 0));
    const id = ready.shift()!;
    ordered.push(id);
    for (const target of outgoing.get(id) ?? []) {
      const next = (indegree.get(target) ?? 0) - 1;
      indegree.set(target, next);
      if (next === 0) ready.push(target);
    }
  }
  for (const agent of members) {
    if (!ordered.includes(agent.id)) ordered.push(agent.id);
  }

  const byId = new Map(members.map((agent) => [agent.id, agent]));
  return ordered.flatMap((id) => {
    const agent = byId.get(id);
    return agent === undefined ? [] : [{ agent, state: pipelineState(agent.status) }];
  });
}

export function teamMembers(
  groupId: string | null,
  agents: ReadonlyArray<WorkspaceAgent>,
): ReadonlyArray<WorkspaceAgent> {
  if (groupId === null) return [];
  return agents.filter((agent) => agent.groupId === groupId);
}

export function teamLeader(
  group: WorkspaceGroup,
  members: ReadonlyArray<WorkspaceAgent>,
): WorkspaceAgent | null {
  const explicit =
    group.leaderId === null || group.leaderId === undefined
      ? null
      : (members.find((agent) => agent.id === group.leaderId) ?? null);
  if (explicit !== null) return explicit;
  return members.find((agent) => agent.parentId === null) ?? members[0] ?? null;
}

export function teamStatus(members: ReadonlyArray<WorkspaceAgent>): AgentStatus {
  if (members.length === 0) return "idle";
  if (members.some((agent) => agent.status === "running" || agent.status === "planning")) {
    return "running";
  }
  if (members.some((agent) => agent.status === "failed" || agent.status === "blocked")) {
    return "blocked";
  }
  if (members.some((agent) => agent.status === "waiting")) return "waiting";
  if (members.some((agent) => agent.status === "paused")) return "paused";
  if (members.every((agent) => agent.status === "completed")) return "completed";
  return "idle";
}

export interface MentionRoute {
  readonly targetAgentId: string | null;
  readonly mention: string | null;
}

/**
 * Finds the first `@Name` mention among team members. Names may contain spaces;
 * matching is case-insensitive and requires a word boundary so `@Backend` does
 * not match `@BackendOps`. Plain messages go to the team leader.
 */
export function routeMention(
  text: string,
  members: ReadonlyArray<WorkspaceAgent>,
  fallbackAgentId: string | null,
): MentionRoute {
  const lower = text.toLowerCase();
  const candidates = [...members].sort((a, b) => b.name.length - a.name.length);
  for (const agent of candidates) {
    const name = agent.name.trim();
    if (name.length === 0) continue;
    const token = `@${name.toLowerCase()}`;
    let index = lower.indexOf(token);
    while (index !== -1) {
      const after = lower[index + token.length] ?? " ";
      if (!/[a-z0-9_-]/u.test(after)) {
        return { targetAgentId: agent.id, mention: agent.name };
      }
      index = lower.indexOf(token, index + 1);
    }
  }
  return { targetAgentId: fallbackAgentId, mention: null };
}

export function teamTaskCount(
  members: ReadonlyArray<{ readonly id: string }>,
  tasks: ReadonlyArray<{ readonly agentId: string }>,
): number {
  const ids = new Set(members.map((agent) => agent.id));
  return tasks.filter((task) => ids.has(task.agentId)).length;
}

/** Folds case and Vietnamese/Latin accents so "@cong" finds "Công nhân". */
function foldForSearch(value: string): string {
  return value
    .normalize("NFD")
    .replace(/\p{Diacritic}/gu, "")
    .replace(/đ/g, "d")
    .replace(/Đ/g, "D")
    .toLowerCase();
}

/**
 * The "@…" being typed right before the caret, as in a chat app: an @ at the start or after a
 * space, followed by the text typed so far (names may contain spaces). Null when not mentioning.
 */
export function activeMention(
  text: string,
  caret: number,
): { readonly start: number; readonly query: string } | null {
  const before = text.slice(0, caret);
  const at = before.lastIndexOf("@");
  if (at === -1) return null;
  if (at > 0 && !/\s/u.test(before[at - 1]!)) return null;
  const query = before.slice(at + 1);
  if (query.includes("\n") || query.length > 40) return null;
  return { start: at, query };
}

/** Members whose name, role, harness or model matches the typed mention, best matches first. */
export function mentionCandidates(
  members: ReadonlyArray<WorkspaceAgent>,
  query: string,
): ReadonlyArray<WorkspaceAgent> {
  const needle = foldForSearch(query.trim());
  if (needle.length === 0) return members;
  const scored = members.flatMap((member) => {
    const name = foldForSearch(member.name);
    const rest = foldForSearch(
      `${member.role} ${member.harness} ${member.providerLabel} ${member.model}`,
    );
    const score = name.startsWith(needle)
      ? 0
      : name.includes(needle)
        ? 1
        : rest.includes(needle)
          ? 2
          : -1;
    return score === -1 ? [] : [{ member, score }];
  });
  return scored.sort((a, b) => a.score - b.score).map((entry) => entry.member);
}

/** Replaces the "@query" being typed with "@Name " and returns the new text and caret. */
export function insertMentionAt(
  text: string,
  mention: { readonly start: number; readonly query: string },
  name: string,
): { readonly text: string; readonly caret: number } {
  const end = mention.start + 1 + mention.query.length;
  const inserted = `@${name} `;
  return {
    text: `${text.slice(0, mention.start)}${inserted}${text.slice(end).replace(/^ /, "")}`,
    caret: mention.start + inserted.length,
  };
}

/**
 * Agents only talk along the workflow: A may message B when a link joins them (either way) or
 * one manages the other. Without this, every agent in a group chat greets every other agent.
 * The user can always message anyone.
 */
export function canAgentMessage(
  fromId: string,
  toId: string,
  agents: ReadonlyArray<Pick<WorkspaceAgent, "id" | "parentId">>,
  edges: ReadonlyArray<Pick<WorkspaceEdge, "source" | "target">>,
): boolean {
  if (fromId === toId) return false;
  if (
    edges.some(
      (edge) =>
        (edge.source === fromId && edge.target === toId) ||
        (edge.source === toId && edge.target === fromId),
    )
  ) {
    return true;
  }
  const parentOf = (id: string) => agents.find((agent) => agent.id === id)?.parentId ?? null;
  return parentOf(fromId) === toId || parentOf(toId) === fromId;
}

/** One agent's live session in a team, for the sessions box under the team in the list. */
export interface TeamSession {
  readonly agentId: string;
  readonly name: string;
  readonly color: string;
  /** A custom avatar: an emoji, text, or image source shown in a circle. */
  readonly avatar?: string | undefined;
  /** Harness (or provider) and model, e.g. "Codex · gpt-5". */
  readonly runtime: string;
  readonly status: AgentStatus;
  readonly taskTitle: string | null;
  readonly progress: number;
  /** When the current task started, for the elapsed time. */
  readonly startedAt: string | null;
}

const LIVE_SESSION_STATUSES: ReadonlyArray<AgentStatus> = [
  "running",
  "planning",
  "waiting",
  "blocked",
  "paused",
  "failed",
];
const SESSION_ORDER: Readonly<Record<AgentStatus, number>> = {
  running: 0,
  planning: 1,
  blocked: 2,
  failed: 3,
  waiting: 4,
  paused: 5,
  idle: 6,
  completed: 7,
};

/**
 * The team's sessions: agents with live work (running, waiting, blocked, paused or failed),
 * busiest first, and how many are resting (idle or done).
 */
export function teamSessions(
  members: ReadonlyArray<WorkspaceAgent>,
  tasks: ReadonlyArray<WorkspaceTask>,
): { readonly live: ReadonlyArray<TeamSession>; readonly resting: number } {
  const live = members
    .filter((agent) => LIVE_SESSION_STATUSES.includes(agent.status))
    .map((agent): TeamSession => {
      const task =
        [...tasks]
          .filter(
            (candidate) =>
              candidate.agentId === agent.id &&
              (candidate.status === "running" || candidate.status === "queued"),
          )
          .sort((a, b) => b.startedAt.localeCompare(a.startedAt))[0] ?? null;
      return {
        agentId: agent.id,
        name: agent.name,
        color: agent.color,
        avatar: agent.avatar,
        runtime: [agent.harness || agent.providerLabel, agent.model].filter(Boolean).join(" · "),
        status: agent.status,
        taskTitle:
          task?.title ?? (agent.currentTask === "No active task" ? null : agent.currentTask),
        progress: agent.progress,
        startedAt: task?.startedAt ?? null,
      };
    })
    .sort((a, b) => SESSION_ORDER[a.status] - SESSION_ORDER[b.status]);
  return { live, resting: members.length - live.length };
}

/** "45s", "12m", "2h 5m": how long a session has been on its task. */
export function formatElapsed(startedAt: string, now: number): string {
  const seconds = Math.max(0, Math.floor((now - Date.parse(startedAt)) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}
