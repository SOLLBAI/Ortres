/**
 * The team workflow dialect shared by the web designer and the server's manager tools.
 * Keeping the parser and the design-time checks here means a workflow the manager applies
 * is read and judged exactly as the canvas reads it.
 */

export type WorkflowEdgeKind = "delegation" | "dependency" | "communication" | "result";
export type WorkflowEdgeCondition = "always" | "success" | "failure" | "approval";

export interface WorkflowNode {
  readonly id: string;
  readonly label: string;
}

export interface WorkflowLink {
  readonly from: string;
  readonly to: string;
  readonly kind: WorkflowEdgeKind;
  readonly condition: WorkflowEdgeCondition;
  /** "max 3" in the link label: the loop through this link repeats at most 3 times. */
  readonly maxLoops?: number;
}

export interface ParsedWorkflow {
  readonly nodes: ReadonlyArray<WorkflowNode>;
  readonly links: ReadonlyArray<WorkflowLink>;
  /** Node id -> system prompt, from "%% prompt Node: text" lines (repeat a line to add more). */
  readonly prompts: ReadonlyMap<string, string>;
  readonly errors: ReadonlyArray<string>;
}

/** "%% prompt Backend: Own the API layer." Mermaid ignores %% lines, so diagrams still render. */
const PROMPT_LINE = /^\s*%%\s*prompt\s+([A-Za-z0-9_][\w-]*)\s*:\s?(.*)$/i;

const CONDITIONS: ReadonlyArray<WorkflowEdgeCondition> = [
  "always",
  "success",
  "failure",
  "approval",
];
const HEADER = /^(flowchart|graph)\b/i;
// id, optional shape with label: A, A[Label], A(Label), A{Label}, A([Label]), A[[Label]], A((Label)).
// A quoted label may hold any character except a quote, including ()[]{}.
const NODE =
  /^([A-Za-z0-9_][\w-]*)\s*(?:(?:\[\[|\(\(|\(\[|\[|\(|\{)\s*(?:"([^"]*)"|([^\])}"]*?))\s*(?:\]\]|\)\)|\]\)|\]|\)|\}))?$/;
// arrows, optionally with an inline label: -->, <-->, ---, -- label -->, -->|label|, and the
// older -.-> and ==> styles
const ARROW =
  /\s*(?:(--|-\.|==)\s+([^|>-][^>]*?)\s+(-->|\.->|==>)|(<-->|-->|-\.->|==>|---)(?:\s*\|([^|]*)\|)?)\s*/;

// What a link means is written on its label, in words (`-->|reports to|`), as Mermaid diagrams
// usually do. Older diagrams used the arrow's style instead; those still read the same.
const RESULT_WORDS = /\b(report|result|return|repl(y|ies)|answer|hands? back)|kết quả|báo/i;
const DEPENDENCY_WORDS = /\b(then|after|before|waits?|blocks|unblocks|depends)\b|sau đó|chờ/i;
const TALK_WORDS = /\b(talks?|chats?|discuss(es)?)\b|trao đổi/i;

function kindOfArrow(arrow: string, label: string | undefined): WorkflowEdgeKind {
  if (arrow.includes(".")) return "dependency";
  if (arrow.includes("=")) return "result";
  if (arrow === "---" || arrow === "<-->") return "communication";
  const words = label ?? "";
  if (RESULT_WORDS.test(words)) return "result";
  if (DEPENDENCY_WORDS.test(words)) return "dependency";
  if (TALK_WORDS.test(words)) return "communication";
  return "delegation";
}

function maxLoopsOf(label: string | undefined): number | undefined {
  const match = /\bmax\s*(\d{1,3})\b/i.exec(label ?? "");
  return match === null ? undefined : Number(match[1]);
}

// "on failure", "if approved", or the bare condition an older label held.
function conditionOf(label: string | undefined): WorkflowEdgeCondition {
  const value = (label ?? "").toLowerCase();
  if (/\bfail(ure|s|ed)?\b/.test(value)) return "failure";
  if (/\bapprov(al|ed|es)\b/.test(value)) return "approval";
  if (/\bsucce(ss|eds)\b/.test(value)) return "success";
  return CONDITIONS.find((condition) => value.trim() === condition) ?? "always";
}

function parseNode(raw: string, nodes: Map<string, WorkflowNode>): string | null {
  const match = NODE.exec(raw.trim());
  if (match === null) return null;
  const id = match[1]!;
  const label = (match[2] ?? match[3])?.trim();
  const existing = nodes.get(id);
  if (existing === undefined || (label && existing.label === existing.id)) {
    nodes.set(id, { id, label: label || existing?.label || id });
  }
  return id;
}

/**
 * Reads a Mermaid flowchart. A link's label says what it means: `-->|delegates|`,
 * `-->|reports to|`, `-->|then|` (the target waits), `<-->|talks|`; "on failure", "on success",
 * "on approval" and "max N" set its condition and loop cap. The older arrow styles (-.-> waits,
 * ==> reports, --- talks) still work. Unreadable lines are reported, not fatal.
 */
export function parseWorkflowMermaid(source: string): ParsedWorkflow {
  const nodes = new Map<string, WorkflowNode>();
  const links: WorkflowLink[] = [];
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
  // Comments go first: a ";" inside a "%% prompt" line is prose, not a statement separator.
  const statements = text
    .split(/\r?\n/)
    .flatMap((line) => line.replace(/%%.*$/, "").split(";"))
    .map((line) => line.trim())
    .filter((line) => line.length > 0);

  for (const statement of statements) {
    if (HEADER.test(statement)) continue;
    if (/^(classDef|class|style|linkStyle|subgraph|end|direction|click)\b/i.test(statement)) {
      continue;
    }
    // Split a chain like A --> B -.-> C into node / arrow / node ...
    const parts: string[] = [];
    const arrows: Array<{
      kind: WorkflowEdgeKind;
      condition: WorkflowEdgeCondition;
      maxLoops?: number;
    }> = [];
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
        kind: kindOfArrow(arrow, label),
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

/** A readable node id from the agent's name: "Kilo Code 3" -> kilo_code_3, "Quản lý" -> quan_ly. */
function mermaidId(agent: { readonly id: string; readonly name: string }, used: Set<string>) {
  const slug = agent.name
    .normalize("NFD")
    .replace(/\p{M}/gu, "")
    .replace(/đ/gi, "d")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "");
  const base = slug === "" ? "member" : /^[a-z]/.test(slug) ? slug : `member_${slug}`;
  let id = base;
  for (let suffix = 2; used.has(id); suffix += 1) id = `${base}_${suffix}`;
  used.add(id);
  return id;
}

function escapeLabel(label: string): string {
  return label.replace(/["[\]{}()|]/g, " ").trim() || "agent";
}

// Mermaid syntax that parseWorkflowMermaid reads back, not UI copy.
const LINKS: Record<
  WorkflowEdgeKind,
  { readonly arrow: string; readonly words: ReadonlyArray<string> }
> = {
  delegation: { arrow: "-->", words: ["delegates"] },
  dependency: { arrow: "-->", words: ["then"] },
  result: { arrow: "-->", words: ["reports", "to"] },
  communication: { arrow: "<-->", words: ["talks"] },
};

export interface WorkflowAgentExport {
  readonly id: string;
  readonly name: string;
  readonly instructions?: string;
}

export interface WorkflowEdgeExport {
  readonly source: string;
  readonly target: string;
  readonly kind: WorkflowEdgeKind;
  readonly condition: WorkflowEdgeCondition;
  readonly maxLoops?: number;
}

/** Member id -> the Mermaid node id `workflowToMermaid` draws for it. */
export function workflowNodeIdMap(
  agents: ReadonlyArray<WorkflowAgentExport>,
): Readonly<Record<string, string>> {
  const used = new Set<string>();
  const ids: Record<string, string> = {};
  for (const agent of agents) {
    ids[agent.id] = mermaidId(agent, used);
  }
  return ids;
}

/** Writes the agents and links as a Mermaid flowchart (left to right). */
export function workflowToMermaid(
  agents: ReadonlyArray<WorkflowAgentExport>,
  edges: ReadonlyArray<WorkflowEdgeExport>,
): string {
  const ids = new Map(Object.entries(workflowNodeIdMap(agents)));
  const lines = ["flowchart LR"];
  for (const agent of agents) {
    lines.push(`  ${ids.get(agent.id)}["${escapeLabel(agent.name)}"]`);
  }
  for (const edge of edges) {
    const from = ids.get(edge.source);
    const to = ids.get(edge.target);
    if (from === undefined || to === undefined) continue;
    const link = LINKS[edge.kind];
    const label = [
      ...link.words,
      ...(edge.condition === "always" ? [] : [`on ${edge.condition}`]),
    ].join(" ");
    const loops = edge.maxLoops === undefined ? "" : `, max ${edge.maxLoops}`;
    lines.push(`  ${from} ${link.arrow}|${label}${loops}| ${to}`);
  }
  for (const agent of agents) {
    const instructions = agent.instructions?.trim() ?? "";
    if (instructions.length === 0) continue;
    for (const line of instructions.split(/\r?\n/)) {
      lines.push(`  %% prompt ${ids.get(agent.id)}: ${line}`);
    }
  }
  return lines.join("\n");
}

export interface MermaidWorkflowPlan {
  /** Node id -> existing agent id. */
  readonly matched: ReadonlyMap<string, string>;
  /** Nodes with no matching agent; they become new team members. */
  readonly newNodes: ReadonlyArray<WorkflowNode>;
  readonly links: ReadonlyArray<WorkflowLink>;
  readonly prompts: ReadonlyMap<string, string>;
  readonly errors: ReadonlyArray<string>;
}

/** "kilo code 4 (deputy)" -> "kilo code 4": a role note after the name. */
const withoutNote = (label: string) => label.replace(/\s*\([^)]*\)\s*$/, "").trim();

const USER_NAMES = new Set(["user", "the user", "team leader", "leader", "người dùng"]);

function isUserNode(node: WorkflowNode): boolean {
  const label = withoutNote(node.label.trim().toLowerCase());
  return USER_NAMES.has(label) || USER_NAMES.has(node.id.trim().toLowerCase().replace(/_/g, " "));
}

/** Matches parsed nodes to the team's agents: by exported id first, then by a unique name. */
export function planMermaidWorkflow(
  source: string,
  agents: ReadonlyArray<{ readonly id: string; readonly name: string }>,
): MermaidWorkflowPlan {
  const parsed = parseWorkflowMermaid(source);
  const byName = new Map<string, string>();
  const duplicateNames = new Set<string>();
  for (const agent of agents) {
    const key = agent.name.trim().toLowerCase();
    if (byName.has(key)) duplicateNames.add(key);
    else byName.set(key, agent.id);
  }
  /** A name maps to an agent only while it is unique in the team. */
  const uniqueByName = (name: string): string | undefined =>
    duplicateNames.has(name) ? undefined : byName.get(name);
  const byId = new Set(agents.map((agent) => agent.id));
  const used = new Set<string>();
  const exportIds = new Map(agents.map((agent) => [mermaidId(agent, used), agent.id]));
  const matched = new Map<string, string>();
  const newNodes: WorkflowNode[] = [];
  const userNodes = new Set<string>();
  for (const node of parsed.nodes) {
    const label = node.label.trim().toLowerCase();
    const agentId =
      exportIds.get(node.id) ??
      (byId.has(node.id)
        ? node.id
        : (uniqueByName(label) ??
          uniqueByName(withoutNote(label)) ??
          uniqueByName(node.id.trim().toLowerCase())));
    if (agentId !== undefined) matched.set(node.id, agentId);
    // The user leads the team from the chat; a node for them is not a member to create.
    else if (isUserNode(node)) userNodes.add(node.id);
    else newNodes.push(node);
  }
  return {
    matched,
    newNodes,
    links: parsed.links.filter((link) => !userNodes.has(link.from) && !userNodes.has(link.to)),
    prompts: parsed.prompts,
    errors: parsed.errors,
  };
}

/**
 * Pulls the workflow out of a chat message: its last ```mermaid block that reads cleanly, or its
 * first block when none does (so the errors still show). A reply may sketch a draft before the
 * real diagram; the draft's "..." lines must not stand in for the workflow it ends with.
 */
export function extractMermaidBlock(text: string): string | null {
  const blocks = [...text.matchAll(/```mermaid\s*\n([\s\S]*?)```/gi)].map((match) =>
    match[1]!.trim(),
  );
  if (blocks.length === 0) return null;
  const clean = blocks.findLast((block) => {
    const parsed = parseWorkflowMermaid(block);
    return parsed.errors.length === 0 && parsed.nodes.length > 0;
  });
  return clean ?? blocks[0]!;
}

/** Most cards in one visual column before a fan-out wraps into the next column. */
export const WORKFLOW_MAX_ROWS_PER_COLUMN = 4;

/**
 * Left-to-right layered positions, like Mermaid: each node sits after the furthest node linking
 * into it (cycles broken by visiting order). Levels wider than `WORKFLOW_MAX_ROWS_PER_COLUMN`
 * wrap into extra visual columns, so fit-to-view stays readable for wide fan-outs.
 */
export function layoutWorkflowNodes(
  nodeIds: ReadonlyArray<string>,
  links: ReadonlyArray<Pick<WorkflowLink, "from" | "to">>,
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
  const perLevel = new Map<number, number>();
  for (const id of nodeIds) {
    const column = level.get(id) ?? 0;
    perLevel.set(column, (perLevel.get(column) ?? 0) + 1);
  }
  // Visual column where each level starts: every wrapped column of earlier levels counts.
  const levelStart = new Map<number, number>();
  let nextColumn = 0;
  for (const column of [...perLevel.keys()].sort((left, right) => left - right)) {
    levelStart.set(column, nextColumn);
    nextColumn += Math.ceil(perLevel.get(column)! / WORKFLOW_MAX_ROWS_PER_COLUMN);
  }
  const rows = new Map<number, number>();
  const positions = new Map<string, { x: number; y: number }>();
  for (const id of nodeIds) {
    const column = level.get(id) ?? 0;
    const index = rows.get(column) ?? 0;
    rows.set(column, index + 1);
    const visualColumn =
      (levelStart.get(column) ?? column) + Math.floor(index / WORKFLOW_MAX_ROWS_PER_COLUMN);
    positions.set(id, {
      x: origin.x + visualColumn * 300,
      y: origin.y + (index % WORKFLOW_MAX_ROWS_PER_COLUMN) * 170,
    });
  }
  return positions;
}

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

export const DEFAULT_WORKFLOW_LIMITS: WorkflowLimits = { maxDepth: 5, maxReports: 7 };

export interface WorkflowValidationAgent {
  readonly id: string;
  readonly parentId: string | null;
  readonly providerInstanceId: string;
  readonly harness: string;
}

export interface WorkflowValidationEdge {
  readonly source: string;
  readonly target: string;
  readonly kind?: WorkflowEdgeKind;
  readonly maxLoops?: number;
}

/** Strongly connected groups of agents (Tarjan); each group with a cycle is a loop. */
function loops(
  ids: ReadonlyArray<string>,
  edges: ReadonlyArray<WorkflowValidationEdge>,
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
  agents: ReadonlyArray<WorkflowValidationAgent>,
  edges: ReadonlyArray<WorkflowValidationEdge>,
  deputyId: string | null,
  limits: WorkflowLimits = DEFAULT_WORKFLOW_LIMITS,
): ReadonlyArray<WorkflowIssue> {
  const ids = agents.map((agent) => agent.id);
  const inTeam = new Set(ids);
  const teamEdges = edges.filter((edge) => inTeam.has(edge.source) && inTeam.has(edge.target));
  const issues: WorkflowIssue[] = [];

  // A loop (rework, back-and-forth) is fine only when each of its cycles has a link that caps
  // the repeats. Result edges ("reports to", "==>") close the common delegate-and-report-back
  // pattern, which is not a loop. Removing every capped edge leaves a graph whose cycles are
  // exactly the unbounded ones, so one capped link cannot hide another uncapped cycle.
  const loopEdges = teamEdges.filter((edge) => edge.kind !== "result");
  const uncappedEdges = loopEdges.filter((edge) => (edge.maxLoops ?? 0) <= 0);
  for (const group of loops(ids, uncappedEdges)) {
    issues.push({ code: "unbounded-loop", agentIds: group });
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

/**
 * Each node's manager: the first node that delegates to it. A delegation that would make a node
 * its own (indirect) manager is ignored, so the hierarchy stays a tree.
 */
export function delegationManagers(
  links: ReadonlyArray<{ source: string; target: string; kind: WorkflowEdgeKind }>,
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
