import {
  delegationManagers,
  extractMermaidBlock,
  layoutWorkflowNodes,
  planMermaidWorkflow as planSharedMermaidWorkflow,
  parseWorkflowMermaid,
  workflowToMermaid as workflowToMermaidShared,
  type MermaidWorkflowPlan as SharedMermaidWorkflowPlan,
  type ParsedWorkflow,
  type WorkflowLink,
  type WorkflowNode,
} from "@ortres/shared/teamWorkflow";

import {
  ROLE_COLORS,
  type AgentsWorkspaceState,
  type EdgeCondition,
  type EdgeKind,
  type WorkspaceAgent,
  type WorkspaceEdge,
} from "./types";
import { createAgent, newId } from "./workspaceData";

export type MermaidNode = WorkflowNode;
export type MermaidLink = WorkflowLink;
export type ParsedMermaid = ParsedWorkflow;
export type MermaidWorkflowPlan = SharedMermaidWorkflowPlan;

export const parseMermaidWorkflow = (source: string): ParsedMermaid => parseWorkflowMermaid(source);

export const planMermaidWorkflow = (
  source: string,
  agents: ReadonlyArray<WorkspaceAgent>,
): MermaidWorkflowPlan => planSharedMermaidWorkflow(source, agents);

export const workflowToMermaid = (
  agents: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): string => workflowToMermaidShared(agents, edges);

export { extractMermaidBlock };

/** The diagram in a message that can be applied: one with an unreadable line never is. */
export function appliableMermaid(text: string): string | null {
  const code = extractMermaidBlock(text);
  return code === null || parseMermaidWorkflow(code).errors.length > 0 ? null : code;
}

/**
 * Applies Mermaid code to one team: unknown nodes join as new members (no role, on the given
 * harness), the team's links are replaced by the code's links, and the team is laid out left to
 * right like the flowchart. Agents outside the team are untouched.
 */
export function applyMermaidWorkflow(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    /** New members report to this agent (the deputy). */
    readonly parentId: string | null;
    readonly code: string;
    readonly harness: {
      readonly id: string;
      readonly label: string;
      readonly model: string;
    } | null;
  },
): AgentsWorkspaceState {
  const members = state.agents.filter((agent) => agent.groupId === input.groupId);
  const plan = planMermaidWorkflow(input.code, members);
  // A partially read diagram must not replace the team's links with the links that parsed.
  if (plan.errors.length > 0) return state;
  const nodeToAgent = new Map(plan.matched);
  const created = plan.newNodes.map((node, index) => {
    const agent = createAgent({
      name: node.label,
      role: "Member",
      providerInstanceId: input.harness?.id ?? "",
      providerLabel: input.harness?.label ?? "ACP",
      model: input.harness?.model ?? "",
      harness: input.harness?.label ?? "ACP",
      tools: [],
      skills: [],
      mcpServers: [],
      mcpTools: [],
      integrations: [],
      parentId: input.parentId,
      groupId: input.groupId,
      color: ROLE_COLORS[(members.length + index) % ROLE_COLORS.length] ?? ROLE_COLORS[0]!,
    });
    nodeToAgent.set(node.id, agent.id);
    return agent;
  });

  const links = plan.links.flatMap((link) => {
    const source = nodeToAgent.get(link.from);
    const target = nodeToAgent.get(link.to);
    return source === undefined || target === undefined || source === target
      ? []
      : [
          {
            source,
            target,
            kind: link.kind,
            condition: link.condition,
            ...(link.maxLoops === undefined ? {} : { maxLoops: link.maxLoops }),
          },
        ];
  });

  const placedIds = [...new Set(nodeToAgent.values())];
  const origin =
    members.length === 0
      ? { x: 80, y: 80 }
      : {
          x: Math.min(...members.map((agent) => agent.x)),
          y: Math.min(...members.map((agent) => agent.y)),
        };
  const positions = layoutWorkflowNodes(
    placedIds,
    links.map((link) => ({ from: link.source, to: link.target })),
    origin,
  );

  const teamIds = new Set([
    ...members.map((agent) => agent.id),
    ...created.map((agent) => agent.id),
  ]);
  const seen = new Set<string>();
  const teamEdges: WorkspaceEdge[] = [];
  for (const link of links) {
    const key = `${link.source}>${link.target}>${link.kind}`;
    if (seen.has(key)) continue;
    seen.add(key);
    teamEdges.push({ id: newId(), ...link });
  }

  // Authority comes from the arrows, never from the words in the labels: whoever delegates
  // (-->) to a node is its manager, whatever either side is called.
  const managerOf = delegationManagers(links);
  const placed = new Set(placedIds);
  // "%% prompt" lines set the system prompt of the agent they name; others keep theirs.
  const promptOf = new Map<string, string>();
  for (const [nodeId, prompt] of plan.prompts) {
    const agentId = nodeToAgent.get(nodeId);
    if (agentId !== undefined) promptOf.set(agentId, prompt);
  }
  const withHierarchy = (input0: WorkspaceAgent): WorkspaceAgent => {
    const prompt = promptOf.get(input0.id);
    const agent = prompt === undefined ? input0 : { ...input0, instructions: prompt };
    if (!placed.has(agent.id)) return agent;
    const manager = managerOf.get(agent.id);
    if (manager !== undefined) return { ...agent, parentId: manager };
    // A node nobody delegates to reports to the deputy; the deputy keeps its own place.
    return agent.id === input.parentId ? agent : { ...agent, parentId: input.parentId };
  };

  return {
    ...state,
    agents: [
      ...state.agents.map((agent) => {
        const position = positions.get(agent.id);
        const moved = position === undefined ? agent : { ...agent, x: position.x, y: position.y };
        return withHierarchy(moved);
      }),
      ...created.map((agent) => withHierarchy({ ...agent, ...positions.get(agent.id) })),
    ],
    edges: [
      ...state.edges.filter((edge) => !(teamIds.has(edge.source) && teamIds.has(edge.target))),
      ...teamEdges,
    ],
    updatedAt: new Date().toISOString(),
  };
}

export type { EdgeCondition, EdgeKind };
