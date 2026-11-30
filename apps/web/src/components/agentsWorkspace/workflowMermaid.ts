import {
  ROLE_COLORS,
  type AgentsWorkspaceState,
  type EdgeCondition,
  type EdgeKind,
  type WorkspaceAgent,
  type WorkspaceEdge,
} from "./types";
import { createAgent, newId } from "./workspaceData";

export interface MermaidNode {
  readonly id: string;
  readonly label: string;
}

export interface MermaidLink {
  readonly from: string;
  readonly to: string;
  readonly kind: EdgeKind;
  readonly condition: EdgeCondition;
  /** "max 3" in the link label: the loop through this link repeats at most 3 times. */
  readonly maxLoops?: number;
}

export interface ParsedMermaid {
  readonly nodes: ReadonlyArray<MermaidNode>;
  readonly links: ReadonlyArray<MermaidLink>;
  /** Node id -> system prompt, from "%% prompt Node: text" lines (repeat a line to add more). */
  readonly prompts: ReadonlyMap<string, string>;
  readonly errors: ReadonlyArray<string>;
}

/** "%% prompt Backend: Own the API layer." Mermaid ignores %% lines, so diagrams still render. */
const PROMPT_LINE = /^\s*%%\s*prompt\s+([A-Za-z0-9_][\w-]*)\s*:\s?(.*)$/i;

const CONDITIONS: ReadonlyArray<EdgeCondition> = ["always", "success", "failure", "approval"];
const HEADER = /^(flowchart|graph)\b/i;
// id, optional shape with label: A, A[Label], A(Label), A{Label}, A([Label]), A[[Label]], A((Label))
const NODE =
  /^([A-Za-z0-9_][\w-]*)\s*(?:(\[\[|\(\(|\(\[|\[|\(|\{)\s*"?([^\])}"]*?)"?\s*(?:\]\]|\)\)|\]\)|\]|\)|\}))?$/;
// arrows, optionally with an inline label: -->, -.->, ==>, ---, -- label -->, -->|label|
const ARROW =
  /\s*(?:(--|-\.|==)\s+([^|>-][^>]*?)\s+(-->|\.->|==>)|(-->|-\.->|==>|---)(?:\s*\|([^|]*)\|)?)\s*/;

function kindOfArrow(arrow: string): EdgeKind {
  if (arrow.includes(".")) return "dependency";
  if (arrow.includes("=")) return "result";
  if (arrow === "---") return "communication";
  return "delegation";
}

function maxLoopsOf(label: string | undefined): number | undefined {
  const match = /\bmax\s*(\d{1,3})\b/i.exec(label ?? "");
  return match === null ? undefined : Number(match[1]);
}

function conditionOf(label: string | undefined): EdgeCondition {
  const value = (label ?? "")
    .replace(/\bmax\s*\d{1,3}\b/i, "")
    .trim()
    .toLowerCase();
  return (CONDITIONS as ReadonlyArray<string>).includes(value)
    ? (value as EdgeCondition)
    : "always";
}

function parseNode(raw: string, nodes: Map<string, MermaidNode>): string | null {
  const match = NODE.exec(raw.trim());
  if (match === null) return null;
  const id = match[1]!;
  const label = match[3]?.trim();
  const existing = nodes.get(id);
  if (existing === undefined || (label && existing.label === existing.id)) {
    nodes.set(id, { id, label: label || existing?.label || id });
  }
  return id;
}

/**
 * Reads a Mermaid flowchart. Arrows: --> delegation, -.-> dependency, ==> result, --- talk;
 * |success|, |failure|, |approval| set the condition. Unreadable lines are reported, not fatal.
 */
export function parseMermaidWorkflow(source: string): ParsedMermaid {
  const nodes = new Map<string, MermaidNode>();
  const links: MermaidLink[] = [];
  const errors: string[] = [];
  const text = source.replace(/^```(?:mermaid)?\s*|```\s*$/gim, "");
  const prompts = new Map<string, string>();
  for (const line of text.split(/\r?\n/)) {
    const match = PROMPT_LINE.exec(line);
    if (match === null) continue;
    const id = match[1]!;
    const value = match[2]!.trimEnd();
    prompts.set(id, prompts.has(id) ? `${prompts.get(id)}\n${value}` : value);
  }
  const statements = text
    .split(/\r?\n|;/)
    .map((line) => line.replace(/%%.*$/, "").trim())
    .filter((line) => line.length > 0);

  for (const statement of statements) {
    if (HEADER.test(statement)) continue;
    if (/^(classDef|class|style|linkStyle|subgraph|end|direction|click)\b/i.test(statement)) {
      continue;
    }
    // Split a chain like A --> B -.-> C into node / arrow / node …
    const parts: string[] = [];
    const arrows: Array<{ kind: EdgeKind; condition: EdgeCondition; maxLoops?: number }> = [];
    let rest = statement;
    for (;;) {
      const match = ARROW.exec(rest);
      if (match === null) {
        parts.push(rest);
        break;
      }
      parts.push(rest.slice(0, match.index));
      const arrow = match[3] ?? match[4] ?? "-->";
      const label = match[2] ?? match[5];
      const maxLoops = maxLoopsOf(label);
      arrows.push({
        kind: kindOfArrow(arrow),
        condition: conditionOf(label),
        ...(maxLoops === undefined ? {} : { maxLoops }),
      });
      rest = rest.slice(match.index + match[0].length);
    }
    const ids = parts.map((part) => parseNode(part, nodes));
    if (ids.some((id) => id === null)) {
      errors.push(statement);
      continue;
    }
    for (let index = 0; index < arrows.length; index += 1) {
      links.push({ from: ids[index]!, to: ids[index + 1]!, ...arrows[index]! });
    }
  }
  // A prompt can introduce a node the arrows never mention.
  for (const id of prompts.keys()) {
    if (!nodes.has(id)) nodes.set(id, { id, label: id });
  }
  return { nodes: [...nodes.values()], links, prompts, errors };
}

function mermaidId(agent: WorkspaceAgent, used: Set<string>): string {
  const base = agent.name.replace(/[^A-Za-z0-9_]+/g, "_").replace(/^_+|_+$/g, "") || "agent";
  let id = /^[A-Za-z_]/.test(base) ? base : `a_${base}`;
  for (let suffix = 2; used.has(id); suffix += 1) id = `${base}_${suffix}`;
  used.add(id);
  return id;
}

function escapeLabel(label: string): string {
  return label.replace(/["[\]{}()|]/g, " ").trim() || "agent";
}

const ARROWS: Record<EdgeKind, string> = {
  delegation: "-->",
  dependency: "-.->",
  result: "==>",
  communication: "---",
};

/** Writes the agents and links as a Mermaid flowchart (left to right). */
export function workflowToMermaid(
  agents: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): string {
  const used = new Set<string>();
  const ids = new Map(agents.map((agent) => [agent.id, mermaidId(agent, used)]));
  const lines = ["flowchart LR"];
  for (const agent of agents) {
    lines.push(`  ${ids.get(agent.id)}["${escapeLabel(agent.name)}"]`);
  }
  for (const edge of edges) {
    const from = ids.get(edge.source);
    const to = ids.get(edge.target);
    if (from === undefined || to === undefined) continue;
    const words = [
      ...(edge.condition === "always" ? [] : [edge.condition]),
      ...(edge.maxLoops === undefined ? [] : [`max ${edge.maxLoops}`]),
    ];
    const label = words.length === 0 ? "" : `|${words.join(" ")}|`;
    lines.push(`  ${from} ${ARROWS[edge.kind]}${label} ${to}`);
  }
  for (const agent of agents) {
    const instructions = agent.instructions.trim();
    if (instructions.length === 0) continue;
    for (const line of instructions.split(/\r?\n/)) {
      lines.push(`  %% prompt ${ids.get(agent.id)}: ${line}`);
    }
  }
  return lines.join("\n");
}

export interface MermaidWorkflowPlan {
  /** Node id → existing agent id. */
  readonly matched: ReadonlyMap<string, string>;
  /** Nodes with no matching agent; they become new team members. */
  readonly newNodes: ReadonlyArray<MermaidNode>;
  readonly links: ReadonlyArray<MermaidLink>;
  readonly prompts: ReadonlyMap<string, string>;
  readonly errors: ReadonlyArray<string>;
}

/** Matches parsed nodes to the team's agents: by id first, then by name, ignoring case. */
export function planMermaidWorkflow(
  source: string,
  agents: ReadonlyArray<WorkspaceAgent>,
): MermaidWorkflowPlan {
  const parsed = parseMermaidWorkflow(source);
  const byName = new Map(agents.map((agent) => [agent.name.trim().toLowerCase(), agent.id]));
  const byId = new Set(agents.map((agent) => agent.id));
  const used = new Set<string>();
  const exportIds = new Map(agents.map((agent) => [mermaidId(agent, used), agent.id]));
  const matched = new Map<string, string>();
  const newNodes: MermaidNode[] = [];
  for (const node of parsed.nodes) {
    const agentId = byId.has(node.id)
      ? node.id
      : (byName.get(node.label.trim().toLowerCase()) ??
        byName.get(node.id.trim().toLowerCase()) ??
        exportIds.get(node.id));
    if (agentId === undefined) newNodes.push(node);
    else matched.set(node.id, agentId);
  }
  return {
    matched,
    newNodes,
    links: parsed.links,
    prompts: parsed.prompts,
    errors: parsed.errors,
  };
}

/** Pulls the first ```mermaid block out of a chat message, if any. */
export function extractMermaidBlock(text: string): string | null {
  const match = /```mermaid\s*\n([\s\S]*?)```/i.exec(text);
  return match === null ? null : match[1]!.trim();
}

/**
 * Left-to-right layered positions, like Mermaid draws a flowchart: each node sits one column
 * after the furthest node that links into it. Cycles are broken by visiting order.
 */
function layoutMermaidNodes(
  nodeIds: ReadonlyArray<string>,
  links: ReadonlyArray<Pick<MermaidLink, "from" | "to">>,
  origin: { x: number; y: number } = { x: 80, y: 80 },
): ReadonlyMap<string, { x: number; y: number }> {
  const level = new Map<string, number>(nodeIds.map((id) => [id, 0]));
  // Longest-path layering, bounded so a cycle cannot loop forever.
  for (let pass = 0; pass < nodeIds.length; pass += 1) {
    let changed = false;
    for (const link of links) {
      if (link.from === link.to || !level.has(link.from) || !level.has(link.to)) continue;
      const next = level.get(link.from)! + 1;
      if (next > level.get(link.to)! && next < nodeIds.length) {
        level.set(link.to, next);
        changed = true;
      }
    }
    if (!changed) break;
  }
  const rows = new Map<number, number>();
  const positions = new Map<string, { x: number; y: number }>();
  for (const id of nodeIds) {
    const column = level.get(id) ?? 0;
    const row = rows.get(column) ?? 0;
    rows.set(column, row + 1);
    positions.set(id, { x: origin.x + column * 300, y: origin.y + row * 170 });
  }
  return positions;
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
  const positions = layoutMermaidNodes(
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
  // (-->) to a node is its manager, whatever either side is called ("Manager", "Quản lý", …).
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

/**
 * Each node's manager: the first node that delegates to it. A delegation that would make a node
 * its own (indirect) manager is ignored, so the hierarchy stays a tree.
 */
function delegationManagers(
  links: ReadonlyArray<{ source: string; target: string; kind: EdgeKind }>,
): ReadonlyMap<string, string> {
  const managers = new Map<string, string>();
  const reportsTo = (node: string, ancestor: string): boolean => {
    for (
      let current = managers.get(node), steps = 0;
      current !== undefined && steps < 1000;
      steps += 1
    ) {
      if (current === ancestor) return true;
      current = managers.get(current);
    }
    return false;
  };
  for (const link of links) {
    if (link.kind !== "delegation" || managers.has(link.target)) continue;
    if (link.source === link.target || reportsTo(link.source, link.target)) continue;
    managers.set(link.target, link.source);
  }
  return managers;
}
