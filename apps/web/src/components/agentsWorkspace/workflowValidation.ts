import type { WorkspaceAgent, WorkspaceEdge } from "./types";

export type WorkflowIssueCode =
  | "unbounded-loop"
  | "too-deep"
  | "too-many-reports"
  | "unreachable"
  | "isolated"
  | "missing-harness";

export interface WorkflowIssue {
  readonly code: WorkflowIssueCode;
  /** Every issue is a warning: the user may still save; runtime limits keep it safe. */
  readonly agentIds: ReadonlyArray<string>;
  /** Extra numbers for the message (depth, report count, limit). */
  readonly detail?: Readonly<Record<string, number>>;
}

export interface WorkflowLimits {
  /** Management levels below the deputy before the team should be split into sub-teams. */
  readonly maxDepth: number;
  /** Direct reports one manager should have, as in a human team. */
  readonly maxReports: number;
}

const DEFAULT_WORKFLOW_LIMITS: WorkflowLimits = { maxDepth: 5, maxReports: 7 };

/** Strongly connected groups of agents (Tarjan); each group with a cycle is a loop. */
function loops(
  ids: ReadonlyArray<string>,
  edges: ReadonlyArray<WorkspaceEdge>,
): ReadonlyArray<ReadonlyArray<string>> {
  const next = new Map<string, string[]>(ids.map((id) => [id, []]));
  for (const edge of edges) next.get(edge.source)?.push(edge.target);
  let counter = 0;
  const index = new Map<string, number>();
  const low = new Map<string, number>();
  const stack: string[] = [];
  const onStack = new Set<string>();
  const groups: string[][] = [];
  const visit = (id: string) => {
    index.set(id, counter);
    low.set(id, counter);
    counter += 1;
    stack.push(id);
    onStack.add(id);
    for (const target of next.get(id) ?? []) {
      if (!index.has(target)) {
        visit(target);
        low.set(id, Math.min(low.get(id)!, low.get(target)!));
      } else if (onStack.has(target)) {
        low.set(id, Math.min(low.get(id)!, index.get(target)!));
      }
    }
    if (low.get(id) === index.get(id)) {
      const group: string[] = [];
      for (;;) {
        const member = stack.pop()!;
        onStack.delete(member);
        group.push(member);
        if (member === id) break;
      }
      const selfLoop = group.length === 1 && (next.get(id) ?? []).includes(id);
      if (group.length > 1 || selfLoop) groups.push(group);
    }
  };
  for (const id of ids) if (!index.has(id)) visit(id);
  return groups;
}

/**
 * Design-time checks for a team's workflow. They catch the cases a free-form designer makes easy:
 * loops with no way out, very deep chains, overloaded managers and agents nothing can reach.
 */
export function validateWorkflow(
  agents: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
  deputyId: string | null,
  limits: WorkflowLimits = DEFAULT_WORKFLOW_LIMITS,
): ReadonlyArray<WorkflowIssue> {
  const ids = agents.map((agent) => agent.id);
  const inTeam = new Set(ids);
  const teamEdges = edges.filter((edge) => inTeam.has(edge.source) && inTeam.has(edge.target));
  const issues: WorkflowIssue[] = [];

  // A loop (rework, back-and-forth) is fine only when one of its links caps the repeats.
  for (const group of loops(ids, teamEdges)) {
    const members = new Set(group);
    const capped = teamEdges.some(
      (edge) => members.has(edge.source) && members.has(edge.target) && (edge.maxLoops ?? 0) > 0,
    );
    if (!capped) issues.push({ code: "unbounded-loop", agentIds: group });
  }

  // Depth and span of control follow the management tree (parentId) below the deputy.
  const parentOf = new Map(agents.map((agent) => [agent.id, agent.parentId]));
  const reports = new Map<string, string[]>();
  for (const agent of agents) {
    if (agent.parentId !== null && inTeam.has(agent.parentId)) {
      reports.set(agent.parentId, [...(reports.get(agent.parentId) ?? []), agent.id]);
    }
  }
  const depthOf = (id: string): number => {
    let depth = 0;
    const seen = new Set<string>();
    for (let current = id; current !== deputyId; depth += 1) {
      const parent = parentOf.get(current) ?? null;
      if (parent === null || !inTeam.has(parent) || seen.has(parent)) return depth;
      seen.add(parent);
      current = parent;
    }
    return depth;
  };
  const deep = agents.filter((agent) => depthOf(agent.id) > limits.maxDepth);
  if (deep.length > 0) {
    issues.push({
      code: "too-deep",
      agentIds: deep.map((agent) => agent.id),
      detail: {
        depth: Math.max(...deep.map((agent) => depthOf(agent.id))),
        limit: limits.maxDepth,
      },
    });
  }
  for (const [managerId, team] of reports) {
    if (team.length > limits.maxReports) {
      issues.push({
        code: "too-many-reports",
        agentIds: [managerId],
        detail: { reports: team.length, limit: limits.maxReports },
      });
    }
  }

  // Everyone should be reachable from the deputy through management lines or links.
  if (deputyId !== null && inTeam.has(deputyId)) {
    const neighbours = new Map<string, string[]>(ids.map((id) => [id, []]));
    for (const edge of teamEdges) neighbours.get(edge.source)!.push(edge.target);
    for (const [managerId, team] of reports) neighbours.get(managerId)!.push(...team);
    const reached = new Set([deputyId]);
    const queue = [deputyId];
    while (queue.length > 0) {
      for (const target of neighbours.get(queue.shift()!) ?? []) {
        if (!reached.has(target)) {
          reached.add(target);
          queue.push(target);
        }
      }
    }
    const linked = new Set(teamEdges.flatMap((edge) => [edge.source, edge.target]));
    const isolated = agents.filter(
      (agent) =>
        agent.id !== deputyId &&
        !linked.has(agent.id) &&
        !reports.has(agent.id) &&
        !(agent.parentId !== null && inTeam.has(agent.parentId)),
    );
    if (isolated.length > 0) {
      issues.push({ code: "isolated", agentIds: isolated.map((agent) => agent.id) });
    }
    const isolatedIds = new Set(isolated.map((agent) => agent.id));
    const unreachable = agents.filter(
      (agent) => !reached.has(agent.id) && !isolatedIds.has(agent.id),
    );
    if (unreachable.length > 0) {
      issues.push({ code: "unreachable", agentIds: unreachable.map((agent) => agent.id) });
    }
  }

  const noHarness = agents.filter(
    (agent) => agent.providerInstanceId.trim() === "" && agent.harness.trim() === "",
  );
  if (noHarness.length > 0) {
    issues.push({ code: "missing-harness", agentIds: noHarness.map((agent) => agent.id) });
  }
  return issues;
}
