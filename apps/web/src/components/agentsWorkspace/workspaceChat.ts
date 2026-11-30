import type { AgentStatus, WorkspaceAgent, WorkspaceEdge, WorkspaceGroup } from "./types";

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
  members: ReadonlyArray<WorkspaceAgent>,
  tasks: ReadonlyArray<{ readonly agentId: string }>,
): number {
  const ids = new Set(members.map((agent) => agent.id));
  return tasks.filter((task) => ids.has(task.agentId)).length;
}
