import type { WorkspaceAgent, WorkspaceEdge, WorkspaceProposal } from "./types";

export interface PromptChange {
  readonly agentId: string;
  readonly name: string;
  readonly before: string;
  readonly after: string;
}

export interface LinkChange {
  readonly change: "added" | "removed";
  readonly sourceName: string;
  readonly targetName: string;
  readonly kind: string;
  readonly condition: string;
}

export interface WorkflowProposalChanges {
  readonly prompts: ReadonlyArray<PromptChange>;
  readonly links: ReadonlyArray<LinkChange>;
}

const linkKey = (edge: Pick<WorkspaceEdge, "source" | "target" | "kind" | "condition">): string =>
  `${edge.source}>${edge.target}>${edge.kind}>${edge.condition}`;

/**
 * What a workflow proposal changes against the team as it stands: per-member system prompt edits
 * and links added or removed. The approval card shows these before the user approves them.
 */
export function workflowProposalChanges(
  proposal: WorkspaceProposal,
  members: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): WorkflowProposalChanges | null {
  if (proposal.kind !== "workflow") return null;
  const current = new Map(members.map((member) => [member.id, member]));
  const prompts: PromptChange[] = [];
  for (const next of proposal.agents) {
    if (next.instructions === undefined) continue;
    const member = current.get(next.id);
    if (member === undefined || member.instructions === next.instructions) continue;
    prompts.push({
      agentId: next.id,
      name: member.name,
      before: member.instructions,
      after: next.instructions,
    });
  }

  const teamIds = new Set(proposal.agents.map((agent) => agent.id));
  const nameOf = (id: string) => current.get(id)?.name ?? id;
  const present = new Map(
    edges
      .filter((edge) => teamIds.has(edge.source) && teamIds.has(edge.target))
      .map((edge) => [linkKey(edge), edge]),
  );
  const proposed = new Map(
    proposal.edges
      .filter((edge) => teamIds.has(edge.source) && teamIds.has(edge.target))
      .map((edge) => [linkKey(edge), edge]),
  );
  const links: LinkChange[] = [];
  for (const [key, edge] of present) {
    if (proposed.has(key)) continue;
    links.push({
      change: "removed",
      sourceName: nameOf(edge.source),
      targetName: nameOf(edge.target),
      kind: edge.kind,
      condition: edge.condition,
    });
  }
  for (const [key, edge] of proposed) {
    if (present.has(key)) continue;
    links.push({
      change: "added",
      sourceName: nameOf(edge.source),
      targetName: nameOf(edge.target),
      kind: edge.kind,
      condition: edge.condition,
    });
  }
  return { prompts, links };
}
