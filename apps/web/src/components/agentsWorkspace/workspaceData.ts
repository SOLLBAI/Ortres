/* oxlint-disable t3code/no-untranslated-copy -- Orchestration events and role templates are user data, not static UI chrome. */
import { withTaskCards } from "./taskCards";
import {
  ROLE_COLORS,
  type AgentStatus,
  type AgentsWorkspaceState,
  type WorkspaceAgent,
  type WorkspaceEdge,
  type WorkspaceGroup,
  type WorkspaceViewport,
} from "./types";

const DEFAULT_VIEWPORT: WorkspaceViewport = { x: 0, y: 0, zoom: 1 };

export const executionModeOptions = ["manual", "supervised", "autonomous"] as const;

export const DEFAULT_DELEGATION_DEPTH = 2;

export const roleTemplates: ReadonlyArray<{
  readonly role: string;
  readonly specialization: string;
  readonly tools: ReadonlyArray<string>;
  readonly instructions: string;
}> = [
  {
    role: "Project Manager",
    specialization: "Plans work, delegates tasks, reviews results, and unblocks the team.",
    tools: ["task-planning", "delegation", "review", "status-report"],
    instructions:
      "Break the goal into clear tasks. Delegate only when a task needs another specialist. Track progress, validate results, and escalate blockers.",
  },
  {
    role: "Architecture Agent",
    specialization: "Owns system design, boundaries, and technical tradeoffs.",
    tools: ["read-files", "search", "design-doc"],
    instructions:
      "Map the current architecture before changing it. Produce decisions with tradeoffs and keep interfaces small.",
  },
  {
    role: "Backend Agent",
    specialization: "Builds APIs, data flows, and server-side behavior.",
    tools: ["read-files", "edit-files", "run-tests", "terminal"],
    instructions:
      "Implement the smallest server change that satisfies the contract. Add tests for failure paths and keep migrations reversible.",
  },
  {
    role: "Frontend Agent",
    specialization: "Builds accessible, responsive product interfaces.",
    tools: ["read-files", "edit-files", "run-tests", "browser"],
    instructions:
      "Match existing UI primitives and design tokens. Verify keyboard, focus, and empty states before reporting done.",
  },
  {
    role: "QA Agent",
    specialization: "Finds regressions, writes verification, and signs off on behavior.",
    tools: ["run-tests", "browser", "terminal", "issue-report"],
    instructions:
      "Reproduce the behavior first. Prove the fix with a failing test before the change and a passing test after.",
  },
  {
    role: "DevOps Agent",
    specialization: "Owns builds, deployments, environments, and release safety.",
    tools: ["terminal", "run-tests", "deploy", "monitoring"],
    instructions:
      "Automate the path to production. Make every deploy observable, reversible, and safe to retry.",
  },
  {
    role: "Database Agent",
    specialization: "Owns schemas, queries, indexes, and data integrity.",
    tools: ["read-files", "sql", "run-tests"],
    instructions:
      "Prefer additive migrations. Measure query plans before adding an index and document data-shape assumptions.",
  },
  {
    role: "Security Agent",
    specialization: "Reviews trust boundaries, secrets, and permissions.",
    tools: ["read-files", "search", "threat-model"],
    instructions:
      "Check authentication, authorization, and data exposure at every boundary. Report concrete exploit paths, not vibes.",
  },
  {
    role: "Documentation Agent",
    specialization: "Writes user-facing guidance and maintainer notes.",
    tools: ["read-files", "edit-files", "search"],
    instructions:
      "Write for the reader who just hit the problem. Keep examples runnable and link to the source of truth.",
  },
];

let idSequence = 0;

/** Visual-workspace ids never leave the device, so they do not need a secure RNG. */
export function newId(): string {
  idSequence += 1;
  return `agent-${Date.now().toString(36)}-${idSequence.toString(36)}-${Math.random()
    .toString(36)
    .slice(2, 7)}`;
}

export function nowIso(): string {
  return new Date().toISOString();
}

export function createAgent(input: {
  name: string;
  role?: string;
  specialization?: string;
  description?: string;
  favorite?: boolean;
  avatar?: string | undefined;
  instructions?: string;
  status?: AgentStatus;
  providerInstanceId?: string;
  providerLabel?: string;
  model?: string;
  effort?: string | undefined;
  harness?: string;
  tools?: ReadonlyArray<string>;
  skills?: ReadonlyArray<string>;
  mcpServers?: ReadonlyArray<string>;
  mcpTools?: ReadonlyArray<string>;
  integrations?: ReadonlyArray<string>;
  memory?: WorkspaceAgent["memory"];
  executionMode?: WorkspaceAgent["executionMode"];
  followsTeamAccess?: boolean;
  maxDelegationDepth?: number;
  parentId?: string | null;
  groupId?: string | null;
  worktree?: string;
  color?: string;
  x?: number;
  y?: number;
  progress?: number;
  currentTask?: string;
}): WorkspaceAgent {
  const role = input.role ?? "Specialist";
  return {
    id: newId(),
    name: input.name.trim() || "New Agent",
    role,
    specialization: input.specialization ?? "",
    description: input.description ?? input.specialization ?? "",
    favorite: input.favorite ?? false,
    avatar: input.avatar,
    instructions: input.instructions ?? "",
    status: input.status ?? "idle",
    progress: input.progress ?? 0,
    currentTask: input.currentTask ?? "No active task",
    providerInstanceId: input.providerInstanceId ?? "",
    providerLabel: input.providerLabel ?? "Default provider",
    model: input.model ?? "",
    effort: input.effort ?? "",
    harness: input.harness ?? "ACP",
    tools: input.tools ?? [],
    skills: input.skills ?? [],
    mcpServers: input.mcpServers ?? [],
    mcpTools: input.mcpTools ?? [],
    integrations: input.integrations ?? [],
    memory: input.memory ?? "session",
    executionMode: input.executionMode ?? "supervised",
    ...(input.followsTeamAccess === undefined
      ? {}
      : { followsTeamAccess: input.followsTeamAccess }),
    maxDelegationDepth: input.maxDelegationDepth ?? DEFAULT_DELEGATION_DEPTH,
    parentId: input.parentId ?? null,
    groupId: input.groupId ?? null,
    worktree: input.worktree ?? "",
    artifacts: [],
    color: input.color ?? ROLE_COLORS[Math.floor(Math.random() * ROLE_COLORS.length)]!,
    x: input.x ?? 0,
    y: input.y ?? 0,
    collapsed: false,
    createdAt: nowIso(),
  };
}

function edge(
  source: string,
  target: string,
  kind: WorkspaceEdge["kind"] = "delegation",
): WorkspaceEdge {
  return { id: newId(), source, target, kind, condition: "always" };
}

/** A sample team with chat history, for tests and demos only; never shown to a new user. */
export function seedWorkspace(projectId: string, workspaceRoot: string): AgentsWorkspaceState {
  const manager = createAgent({
    name: "Project Manager",
    role: "Project Manager",
    specialization: "Coordinates the team, owns the plan, and reviews completed work.",
    instructions: roleTemplates[0]!.instructions,
    tools: roleTemplates[0]!.tools,
    maxDelegationDepth: 3,
    executionMode: "autonomous",
    currentTask: "Plan the next milestone",
    x: 80,
    y: 60,
    color: ROLE_COLORS[0],
  });
  const architect = createAgent({
    name: "Architecture",
    role: "Architecture Agent",
    specialization: roleTemplates[1]!.specialization,
    instructions: roleTemplates[1]!.instructions,
    tools: roleTemplates[1]!.tools,
    parentId: manager.id,
    x: 430,
    y: -40,
    color: ROLE_COLORS[4],
  });
  const backend = createAgent({
    name: "Backend",
    role: "Backend Agent",
    specialization: roleTemplates[2]!.specialization,
    instructions: roleTemplates[2]!.instructions,
    tools: roleTemplates[2]!.tools,
    parentId: manager.id,
    x: 430,
    y: 190,
    color: ROLE_COLORS[1],
  });
  const frontend = createAgent({
    name: "Frontend",
    role: "Frontend Agent",
    specialization: roleTemplates[3]!.specialization,
    instructions: roleTemplates[3]!.instructions,
    tools: roleTemplates[3]!.tools,
    parentId: manager.id,
    x: 430,
    y: 420,
    color: ROLE_COLORS[2],
  });
  const qa = createAgent({
    name: "QA",
    role: "QA Agent",
    specialization: roleTemplates[4]!.specialization,
    instructions: roleTemplates[4]!.instructions,
    tools: roleTemplates[4]!.tools,
    parentId: manager.id,
    x: 820,
    y: 190,
    color: ROLE_COLORS[6],
  });
  const backendGroup: WorkspaceGroup = {
    id: newId(),
    name: "Product Delivery",
    description: "A software development team",
    color: "#5b8cff",
    leaderId: manager.id,
    favorite: true,
    collapsed: false,
  };
  const agents = [manager, architect, backend, frontend, qa].map((agent) => ({
    ...agent,
    groupId: backendGroup.id,
    worktree: workspaceRoot,
  }));
  return {
    version: 1,
    projectId,
    // A new workspace never had the old Stop all pauses (see clearStopAllPauses).
    stopAllPausesCleared: true,
    agents,
    edges: [
      edge(manager.id, architect.id),
      edge(manager.id, backend.id),
      edge(manager.id, frontend.id),
      edge(manager.id, qa.id),
      {
        id: newId(),
        source: backend.id,
        target: qa.id,
        kind: "dependency",
        condition: "success",
      },
      {
        id: newId(),
        source: frontend.id,
        target: qa.id,
        kind: "dependency",
        condition: "success",
      },
    ],
    groups: [backendGroup],
    tasks: [],
    messages: {
      [backendGroup.id]: [
        {
          id: newId(),
          role: "agent",
          senderId: manager.id,
          text: "Team is ready. Share the goal and I will split it into tasks.",
          at: nowIso(),
        },
        {
          id: newId(),
          role: "user",
          text: "Ship the authentication flow this week.",
          at: nowIso(),
          recipientId: manager.id,
        },
        {
          id: newId(),
          role: "agent",
          senderId: backend.id,
          text: "I will start with the API contract and rate limiting.",
          at: nowIso(),
        },
        {
          id: newId(),
          role: "agent",
          senderId: manager.id,
          text: "Task assigned to Backend Agent - Implement authentication endpoint with rate limiting.",
          at: nowIso(),
          kind: "task",
        },
      ],
    },
    events: [
      {
        id: newId(),
        at: nowIso(),
        agentId: null,
        text: "Workspace created with a starter delivery team.",
        tone: "info",
      },
    ],
    viewport: { x: 20, y: 60, zoom: 0.85 },
    updatedAt: nowIso(),
  };
}

/**
 * Recognises the untouched prototype sample from `seedWorkspace`. Builds before the empty start
 * could still write that sample to a browser or server envelope; a new install must not open it.
 * Any edit the user made (a message, task, rename, pin, deleted link, model, opened session)
 * means it is their team, so every field of the sample has to match for this to return true.
 */
export function isStarterTeamWorkspace(state: AgentsWorkspaceState): boolean {
  const seed = seedWorkspace(state.projectId, "");
  const seedGroup = seed.groups[0]!;
  if (
    state.groups.length !== 1 ||
    state.agents.length !== seed.agents.length ||
    state.edges.length !== seed.edges.length ||
    state.events.length !== seed.events.length ||
    state.tasks.length !== 0 ||
    (state.groupRequests?.length ?? 0) !== 0 ||
    (state.proposals?.length ?? 0) !== 0 ||
    state.tombstones !== undefined
  ) {
    return false;
  }
  const group = state.groups[0]!;
  if (
    group.name !== seedGroup.name ||
    group.description !== seedGroup.description ||
    group.color !== seedGroup.color ||
    group.favorite !== seedGroup.favorite ||
    group.deletedAt !== undefined
  ) {
    return false;
  }
  if (!state.agents.every((agent) => agent.groupId === group.id)) return false;
  const seedLeaderName = seed.agents.find((agent) => agent.id === seedGroup.leaderId)?.name;
  if (state.agents.find((agent) => agent.id === group.leaderId)?.name !== seedLeaderName) {
    return false;
  }
  for (const seedAgent of seed.agents) {
    const agent = state.agents.find(
      (candidate) => candidate.name === seedAgent.name && candidate.role === seedAgent.role,
    );
    if (
      !agent ||
      agent.threadId !== undefined ||
      (agent.pastSessions?.length ?? 0) !== 0 ||
      agent.providerInstanceId !== seedAgent.providerInstanceId ||
      agent.model !== seedAgent.model ||
      agent.instructions !== seedAgent.instructions
    ) {
      return false;
    }
  }
  if (!state.events.every((event, index) => event.text === seed.events[index]?.text)) return false;
  const conversationIds = Object.keys(state.messages);
  if (conversationIds.length !== 1 || conversationIds[0] !== group.id) return false;
  const messages = state.messages[group.id] ?? [];
  const seedMessages = seed.messages[seedGroup.id] ?? [];
  return (
    messages.length === seedMessages.length &&
    seedMessages.every((message, index) => messages[index]?.text === message.text)
  );
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Keeps only conversations stored as message lists. A save cut short by a crash can leave one
 * as null; reading it as a list would break the whole team page on every start.
 */
function normalizeMessages(value: unknown): AgentsWorkspaceState["messages"] {
  if (!isRecord(value)) return {};
  const messages: Record<string, AgentsWorkspaceState["messages"][string]> = {};
  for (const [conversationId, list] of Object.entries(value)) {
    if (!Array.isArray(list)) continue;
    messages[conversationId] = list.filter(
      isRecord,
    ) as unknown as AgentsWorkspaceState["messages"][string];
  }
  return messages;
}

/**
 * Stop all used to pause every member but the manager, and nothing cleared those pauses, so a
 * team stopped that way kept its members "Paused by the user" and the manager would not hand
 * them work. Once per workspace, a team whose members are all paused has the pauses cleared.
 */
function clearStopAllPauses(
  agents: ReadonlyArray<WorkspaceAgent>,
  groups: ReadonlyArray<WorkspaceGroup>,
): ReadonlyArray<WorkspaceAgent> {
  const cleared = new Set(
    groups
      .filter((group) => {
        const members = agents.filter(
          (agent) => agent.groupId === group.id && agent.id !== group.deputyId,
        );
        return members.length > 0 && members.every((agent) => agent.pausedByUser === true);
      })
      .map((group) => group.id),
  );
  if (cleared.size === 0) return agents;
  return agents.map((agent) =>
    agent.groupId !== null && cleared.has(agent.groupId) && agent.pausedByUser === true
      ? { ...agent, pausedByUser: false }
      : agent,
  );
}

export function normalizeWorkspaceState(
  value: unknown,
  projectId: string,
): AgentsWorkspaceState | null {
  if (!isRecord(value) || !Array.isArray(value.agents) || !Array.isArray(value.edges)) {
    return null;
  }
  const groups = Array.isArray(value.groups) ? (value.groups as WorkspaceGroup[]) : [];
  const agents = value.agents as ReadonlyArray<WorkspaceAgent>;
  // Tasks saved before card numbers existed get theirs now, in the order they were made.
  return withTaskCards<AgentsWorkspaceState>({
    ...(value as unknown as AgentsWorkspaceState),
    version: 1,
    projectId,
    agents: value.stopAllPausesCleared === true ? agents : clearStopAllPauses(agents, groups),
    stopAllPausesCleared: true,
    groups,
    tasks: Array.isArray(value.tasks) ? (value.tasks as AgentsWorkspaceState["tasks"]) : [],
    messages: normalizeMessages(value.messages),
    events: Array.isArray(value.events) ? (value.events as AgentsWorkspaceState["events"]) : [],
    viewport: isRecord(value.viewport)
      ? (value.viewport as unknown as WorkspaceViewport)
      : DEFAULT_VIEWPORT,
    updatedAt: typeof value.updatedAt === "string" ? value.updatedAt : nowIso(),
  });
}

export function parseWorkspaceState(raw: string, projectId: string): AgentsWorkspaceState | null {
  try {
    return normalizeWorkspaceState(JSON.parse(raw), projectId);
  } catch {
    return null;
  }
}

function titleFromDescription(description: string): string {
  const first = description.trim().split(/[.\n]/)[0]?.trim() ?? "";
  if (first.length === 0) return "Specialist Agent";
  const words = first.split(/\s+/).slice(0, 4).join(" ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** Builds a deterministic draft; the user reviews and edits every field before saving. */
export function draftAgentFromDescription(description: string): {
  name: string;
  role: string;
  specialization: string;
  instructions: string;
  tools: ReadonlyArray<string>;
  executionMode: WorkspaceAgent["executionMode"];
} {
  const lower = description.toLowerCase();
  const candidates: ReadonlyArray<{ template: (typeof roleTemplates)[number]; pattern: RegExp }> = [
    { template: roleTemplates[2]!, pattern: /api|server|backend|database|data/g },
    { template: roleTemplates[3]!, pattern: /design|ui|frontend|react|css/g },
    { template: roleTemplates[4]!, pattern: /test|qa|verify|regression/g },
    { template: roleTemplates[5]!, pattern: /deploy|devops|infra|ci\b|release/g },
    { template: roleTemplates[7]!, pattern: /security|auth|permission/g },
    { template: roleTemplates[8]!, pattern: /doc|guide|readme/g },
    { template: roleTemplates[1]!, pattern: /architect|system|tradeoff/g },
  ];
  let template = roleTemplates[1]!;
  let bestScore = 0;
  for (const candidate of candidates) {
    const score = lower.match(candidate.pattern)?.length ?? 0;
    if (score > bestScore) {
      bestScore = score;
      template = candidate.template;
    }
  }
  return {
    name: titleFromDescription(description) || template.role,
    role: template.role,
    specialization: template.specialization,
    instructions: `${template.instructions}\n\nTask context: ${description.trim()}`,
    tools: template.tools,
    executionMode: /autonomous|end-to-end|own|lead|manage/.test(lower)
      ? "autonomous"
      : "supervised",
  };
}
