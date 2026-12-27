import {
  buildTeamBrief,
  memberAllowedContacts,
  validateTaskPlan,
  type TaskPlanIssue,
  type TaskPlanItem,
  type TeamBrief,
  type TeamBriefTask,
  type TeamBriefTaskQueue,
  type TeamBriefTodo,
  type TeamEdgeKind,
  type TeamMemberStatus,
} from "@ortres/shared/teamPlanning";
import {
  memberHasWorkOut,
  memberHeldAfterFailure,
  cardOfKey,
  cardReference,
  cardHolders,
  cardWork,
  sameCardWork,
  sameTeamWork,
} from "@ortres/shared/teamWork";
import {
  delegationManagers,
  layoutWorkflowNodes,
  planMermaidWorkflow,
  validateWorkflow,
  workflowNodeIdMap,
  workflowToMermaid,
  type WorkflowEdgeCondition,
  type WorkflowEdgeKind,
} from "@ortres/shared/teamWorkflow";

export interface TeamDocumentAgent {
  readonly id: string;
  readonly name: string;
  readonly role: string;
  readonly specialization?: string;
  readonly providerInstanceId: string;
  readonly providerLabel?: string;
  readonly harness: string;
  readonly model: string;
  readonly skills: ReadonlyArray<string>;
  readonly mcpTools?: ReadonlyArray<string>;
  readonly status: TeamMemberStatus;
  readonly currentTask: string;
  readonly progress: number;
  readonly parentId: string | null;
  readonly groupId: string | null;
  readonly threadId?: string;
  readonly instructions: string;
  readonly maxDelegationDepth: number;
  readonly executionMode: string;
  /** Follows the team's default access level instead of its own `executionMode`. */
  readonly followsTeamAccess?: boolean;
  readonly x: number;
  readonly y: number;
}

export interface TeamDocumentRuleFile {
  readonly name: string;
  readonly content: string;
}

export interface TeamDocumentGroup {
  readonly id: string;
  readonly name: string;
  readonly description?: string;
  readonly leaderId?: string | null;
  readonly deputyId?: string | null;
  readonly ownerIsUser?: boolean;
  readonly requireApproval?: boolean;
  readonly rules?: ReadonlyArray<{ readonly text: string }>;
  readonly ruleFiles?: ReadonlyArray<TeamDocumentRuleFile>;
  readonly rulesFromChat?: boolean;
  /** The highest card number the team has used. */
  readonly cardCount?: number;
  readonly maxDelegationDepth?: number;
  /** Access level members following the team run with. */
  readonly defaultExecutionMode?: string;
}

export interface TeamDocumentEdge {
  readonly id: string;
  readonly source: string;
  readonly target: string;
  readonly kind: TeamEdgeKind;
  readonly condition: WorkflowEdgeCondition;
  readonly maxLoops?: number;
}

export interface TeamDocumentTask {
  readonly id: string;
  readonly agentId: string;
  readonly title: string;
  readonly description?: string;
  readonly status: "queued" | "running" | "completed" | "failed";
  readonly progress: number;
  readonly startedAt: string;
  readonly finishedAt: string | null;
  readonly result: string;
  readonly assignedBy?: string;
  readonly depth?: number;
  readonly parentTaskId?: string;
  readonly dependsOn?: ReadonlyArray<string>;
  readonly expectedOutput?: string;
  readonly parentTodoId?: string;
  /** Its card number on the team's board (`#N`). */
  readonly card?: number;
  /** The manager or the user took the card back to To do (team_task_return). */
  readonly returned?: boolean;
  /** A turn that has a manager hand a stopped member's work on; it does not do that work. */
  readonly takeover?: boolean;
  readonly queue?: TeamBriefTaskQueue;
}

export interface TeamTaskPlanProposal {
  readonly id: string;
  readonly kind: "tasks";
  readonly createdBy: string;
  readonly createdAt: string;
  readonly summary: string;
  readonly goal?: string;
  readonly signature: string;
  readonly tasks: ReadonlyArray<TeamDocumentTask>;
}

export interface TeamWorkflowProposal {
  readonly id: string;
  readonly kind: "workflow";
  readonly createdBy: string;
  readonly createdAt: string;
  readonly summary: string;
  readonly mermaid: string;
  readonly signature: string;
  readonly edges: ReadonlyArray<TeamDocumentEdge>;
  readonly agents: ReadonlyArray<{
    readonly id: string;
    readonly parentId: string | null;
    readonly instructions?: string;
    readonly x: number;
    readonly y: number;
  }>;
}

export type TeamProposal = TeamTaskPlanProposal | TeamWorkflowProposal;

export interface TeamDocument {
  readonly version?: number;
  readonly projectId?: string;
  readonly agents: ReadonlyArray<TeamDocumentAgent>;
  readonly edges: ReadonlyArray<TeamDocumentEdge>;
  readonly groups: ReadonlyArray<TeamDocumentGroup>;
  readonly tasks: ReadonlyArray<TeamDocumentTask>;
  readonly proposals?: ReadonlyArray<TeamProposal>;
  readonly messages?: Readonly<Record<string, unknown>>;
  readonly events?: ReadonlyArray<unknown>;
  readonly viewport?: unknown;
  readonly updatedAt: string;
  readonly [key: string]: unknown;
}

export function parseTeamDocument(raw: string | null): TeamDocument | null {
  if (raw === null) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (
      typeof parsed !== "object" ||
      parsed === null ||
      !Array.isArray((parsed as { agents?: unknown }).agents) ||
      !Array.isArray((parsed as { edges?: unknown }).edges) ||
      !Array.isArray((parsed as { groups?: unknown }).groups) ||
      !Array.isArray((parsed as { tasks?: unknown }).tasks)
    ) {
      return null;
    }
    return parsed as TeamDocument;
  } catch {
    return null;
  }
}

function membersOf(doc: TeamDocument, groupId: string): ReadonlyArray<TeamDocumentAgent> {
  return doc.agents.filter((agent) => agent.groupId === groupId);
}

function groupOf(doc: TeamDocument, groupId: string): TeamDocumentGroup | null {
  return doc.groups.find((group) => group.id === groupId) ?? null;
}

export function managerIdOf(group: TeamDocumentGroup): string | null {
  return group.deputyId ?? group.leaderId ?? null;
}

/**
 * The access level a member actually runs with: its own explicit choice wins, a member following
 * the team takes the team's default. Mirrors the web's `resolveExecutionMode`, so a session the
 * manager starts over MCP and one the team chat starts resolve the same way.
 */
export function resolveTeamExecutionMode(
  agent: Pick<TeamDocumentAgent, "executionMode" | "followsTeamAccess">,
  group: Pick<TeamDocumentGroup, "defaultExecutionMode"> | null | undefined,
): string {
  if (agent.followsTeamAccess === true && group?.defaultExecutionMode !== undefined) {
    return group.defaultExecutionMode;
  }
  return agent.executionMode;
}

/** The workspace agent whose harness session is this thread, if it belongs to a team. */
export function memberForThread(
  doc: TeamDocument,
  threadId: string,
): { readonly agent: TeamDocumentAgent; readonly group: TeamDocumentGroup } | null {
  const agent = doc.agents.find((candidate) => candidate.threadId === threadId);
  if (agent === undefined || agent.groupId === null) return null;
  const group = groupOf(doc, agent.groupId);
  return group === null ? null : { agent, group };
}

function allowedContactsOf(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  memberId: string,
): ReadonlyArray<string> {
  const managerId = managerIdOf(group);
  if (managerId === null) return [];
  return memberAllowedContacts({
    memberId,
    managerId,
    members: membersOf(doc, group.id),
    edges: doc.edges,
  });
}

function tasksOfTeam(doc: TeamDocument, groupId: string): ReadonlyArray<TeamBriefTask> {
  const memberIds = new Set(membersOf(doc, groupId).map((member) => member.id));
  return doc.tasks
    .filter((task) => memberIds.has(task.agentId))
    .map((task) => ({
      id: task.id,
      title: task.title,
      status: task.status,
      assigneeId: task.agentId,
      ...(task.card === undefined ? {} : { card: task.card }),
      ...(task.parentTodoId === undefined ? {} : { parentTodoId: task.parentTodoId }),
      ...(task.queue === undefined ? {} : { queue: task.queue }),
    }));
}

export function buildBrief(input: {
  readonly doc: TeamDocument;
  readonly group: TeamDocumentGroup;
  readonly todos: ReadonlyArray<TeamBriefTodo>;
}): TeamBrief {
  const { doc, group } = input;
  const members = membersOf(doc, group.id);
  const managerId = managerIdOf(group) ?? members[0]?.id ?? "";
  const manager = members.find((member) => member.id === managerId);
  const edges = doc.edges.filter(
    (edge) =>
      members.some((member) => member.id === edge.source) &&
      members.some((member) => member.id === edge.target),
  );
  const workflowAgents = members.map((member) => ({
    id: member.id,
    name: member.name,
    instructions: member.instructions,
  }));
  const validationIssues = validateWorkflow(
    members.map((member) => ({
      id: member.id,
      parentId: member.parentId,
      providerInstanceId: member.providerInstanceId,
      harness: member.harness,
    })),
    edges,
    managerId,
  ).map(
    (issue) =>
      `${issue.code}: ${issue.agentIds
        .map((id) => members.find((member) => member.id === id)?.name ?? id)
        .join(", ")}`,
  );
  return buildTeamBrief({
    team: {
      id: group.id,
      name: group.name,
      ...(group.description === undefined ? {} : { description: group.description }),
      ownerIsUser: group.ownerIsUser === true,
      managerId,
    },
    members: members.map((member) => ({
      id: member.id,
      name: member.name,
      role: member.role,
      ...(member.specialization === undefined ? {} : { specialization: member.specialization }),
      ...(member.providerLabel === undefined ? {} : { providerLabel: member.providerLabel }),
      ...(member.harness === "" ? {} : { harness: member.harness }),
      ...(member.model === "" ? {} : { model: member.model }),
      skills: member.skills,
      status: member.status,
      ...(member.currentTask === "" ? {} : { currentTask: member.currentTask }),
      ...(member.progress === 0 ? {} : { progress: member.progress }),
      ...(member.instructions === "" ? {} : { instructions: member.instructions }),
    })),
    edges: edges.map((edge) => ({
      id: edge.id,
      source: edge.source,
      target: edge.target,
      kind: edge.kind as TeamEdgeKind,
      condition: edge.condition,
      ...(edge.maxLoops === undefined ? {} : { maxLoops: edge.maxLoops }),
    })),
    tasks: tasksOfTeam(doc, group.id),
    todos: input.todos,
    workflowMermaid: workflowToMermaid(workflowAgents, edges),
    workflowNodeIds: workflowNodeIdMap(workflowAgents),
    validationIssues,
    constraints: {
      maxDelegationDepth: group.maxDelegationDepth ?? manager?.maxDelegationDepth ?? 3,
      executionMode: manager?.executionMode ?? "manual",
      approvalRequired: group.requireApproval === true,
    },
  });
}

/** A member's own picture: itself, its tasks, and whom it may work with. */
export function buildMemberBrief(input: {
  readonly doc: TeamDocument;
  readonly group: TeamDocumentGroup;
  readonly memberId: string;
}) {
  const member = input.doc.agents.find((agent) => agent.id === input.memberId);
  if (member === undefined) return null;
  const contacts = allowedContactsOf(input.doc, input.group, member.id);
  const contactSet = new Set(contacts);
  return {
    team: {
      id: input.group.id,
      name: input.group.name,
      ...(input.group.description === undefined ? {} : { description: input.group.description }),
      ownerIsUser: input.group.ownerIsUser === true,
      managerId: managerIdOf(input.group) ?? "",
    },
    member: {
      id: member.id,
      name: member.name,
      role: member.role,
      ...(member.specialization === undefined ? {} : { specialization: member.specialization }),
      skills: member.skills,
      status: member.status,
      ...(member.currentTask === "" ? {} : { currentTask: member.currentTask }),
      ...(member.progress === 0 ? {} : { progress: member.progress }),
      ...(member.instructions === "" ? {} : { instructions: member.instructions }),
    },
    allowedContacts: { [member.id]: contacts } as Readonly<Record<string, ReadonlyArray<string>>>,
    contacts: input.doc.agents
      .filter((agent) => agent.groupId === input.group.id && contactSet.has(agent.id))
      .map((agent) => ({ id: agent.id, name: agent.name, role: agent.role })),
    tasks: input.doc.tasks
      .filter((task) => task.agentId === member.id)
      .map((task) => ({
        id: task.id,
        title: task.title,
        status: task.status,
        assigneeId: task.agentId,
        ...(task.card === undefined ? {} : { card: task.card }),
        ...(task.parentTodoId === undefined ? {} : { parentTodoId: task.parentTodoId }),
      })),
  };
}

/** A short deterministic id, so retrying the same plan or workflow creates nothing twice. */
function stableId(prefix: string, parts: ReadonlyArray<string>): string {
  const text = parts.join("\u0001");
  let hash = 0x811c9dc5;
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return `${prefix}:${hash.toString(36)}`;
}

function taskSignature(teamId: string, goal: string, plan: ReadonlyArray<TaskPlanItem>): string {
  return stableId("plan", [
    teamId,
    goal.trim(),
    ...plan.map((task) => `${task.key}\u0002${task.title}\u0002${task.assigneeId}`),
  ]);
}

function workflowSignature(teamId: string, source: string): string {
  return stableId("workflow", [teamId, source.replace(/\s+/g, " ").trim()]);
}

export interface PlannedTasks {
  readonly ok: boolean;
  readonly issues: ReadonlyArray<TaskPlanIssue>;
  readonly tasks: ReadonlyArray<TeamDocumentTask>;
  readonly summary: string;
  readonly signature: string;
}

export function planTasks(input: {
  readonly doc: TeamDocument;
  readonly group: TeamDocumentGroup;
  readonly callerMemberId: string;
  readonly goal: string;
  readonly plan: ReadonlyArray<TaskPlanItem>;
  readonly at: string;
}): PlannedTasks {
  const members = membersOf(input.doc, input.group.id);
  const managerId = managerIdOf(input.group);
  if (managerId === null) {
    return {
      ok: false,
      issues: [
        {
          code: "missing-assignee",
          message: "This team has no manager, so no plan can be assigned.",
        },
      ],
      tasks: [],
      summary: "",
      signature: "",
    };
  }
  const validation = validateTaskPlan({
    plan: input.plan,
    members,
    edges: input.doc.edges,
    managerId,
    callerMemberId: input.callerMemberId,
    maxDelegationDepth: input.group.maxDelegationDepth ?? 3,
  });
  if (!validation.ok) return { ...validation, tasks: [], summary: "", signature: "" };

  const signature = taskSignature(input.group.id, input.goal, input.plan);
  const byKey = new Map<string, string>();
  for (const item of input.plan) {
    byKey.set(item.key.trim(), stableId("team-task", [input.group.id, signature, item.key.trim()]));
  }
  const known = new Set(input.doc.tasks.map((task) => task.id));
  const tasks: TeamDocumentTask[] = [];
  for (const item of input.plan) {
    const key = item.key.trim();
    const id = byKey.get(key)!;
    if (known.has(id)) continue;
    tasks.push({
      id,
      agentId: item.assigneeId,
      title: item.title,
      ...(item.description === undefined ? {} : { description: item.description }),
      status: "queued",
      progress: 0,
      startedAt: input.at,
      finishedAt: null,
      result: "",
      assignedBy: managerId,
      depth: 0,
      dependsOn: (item.dependsOn ?? []).map((dependency) => byKey.get(dependency) ?? dependency),
      ...(item.expectedOutput === undefined ? {} : { expectedOutput: item.expectedOutput }),
      ...(item.parentTodoId === undefined ? {} : { parentTodoId: item.parentTodoId }),
    });
  }
  const summary =
    tasks.length === 0
      ? "That plan is already on the team's task list."
      : [
          `${tasks.length} task${tasks.length === 1 ? "" : "s"} created:`,
          ...input.plan.map(
            (item) =>
              `- ${item.title} -> ${
                members.find((member) => member.id === item.assigneeId)?.name ?? item.assigneeId
              }`,
          ),
        ].join("\n");
  return { ok: true, issues: [], tasks, summary, signature };
}

export function addTasksToDocument(
  doc: TeamDocument,
  tasks: ReadonlyArray<TeamDocumentTask>,
  at: string,
): TeamDocument {
  if (tasks.length === 0) return doc;
  const known = new Set(doc.tasks.map((task) => task.id));
  return {
    ...doc,
    tasks: [...doc.tasks, ...tasks.filter((task) => !known.has(task.id))],
    updatedAt: at,
  };
}

export function upsertProposal(
  doc: TeamDocument,
  proposal: TeamProposal,
  at: string,
): { readonly doc: TeamDocument; readonly existing: boolean } {
  const existing = (doc.proposals ?? []).find(
    (candidate) => candidate.signature === proposal.signature,
  );
  if (existing !== undefined) return { doc, existing: true };
  return {
    doc: { ...doc, proposals: [...(doc.proposals ?? []), proposal], updatedAt: at },
    existing: false,
  };
}

export interface WorkflowPreview {
  readonly ok: boolean;
  /** Parse errors, unknown nodes and an uncapped loop block the apply. */
  readonly issues: ReadonlyArray<string>;
  /** Design-time warnings the canvas also shows; they do not block. */
  readonly warnings: ReadonlyArray<string>;
  readonly edges: ReadonlyArray<TeamDocumentEdge>;
  readonly agents: ReadonlyArray<{
    readonly id: string;
    readonly parentId: string | null;
    readonly instructions?: string;
    readonly x: number;
    readonly y: number;
  }>;
  readonly mermaid: string;
}

export function previewWorkflow(input: {
  readonly doc: TeamDocument;
  readonly group: TeamDocumentGroup;
  readonly source: string;
}): WorkflowPreview {
  const members = membersOf(input.doc, input.group.id);
  const managerId = managerIdOf(input.group);
  const plan = planMermaidWorkflow(input.source, members);
  const issues: string[] = [...plan.errors];
  if (plan.newNodes.length > 0) {
    issues.push(
      `Unknown members: ${plan.newNodes.map((node) => node.label).join(", ")}. Add new members in the team first.`,
    );
  }
  const links = plan.links.flatMap((link) => {
    const source = plan.matched.get(link.from);
    const target = plan.matched.get(link.to);
    if (source === undefined || target === undefined || source === target) {
      issues.push(`Link ${link.from} -> ${link.to} does not join two team members.`);
      return [];
    }
    return [
      {
        id: stableId("team-edge", [input.group.id, source, target, link.kind]),
        source,
        target,
        kind: link.kind as TeamEdgeKind,
        condition: link.condition,
        ...(link.maxLoops === undefined ? {} : { maxLoops: link.maxLoops }),
      },
    ];
  });
  const seen = new Set<string>();
  const edges = links.filter((edge) => {
    const key = `${edge.source}>${edge.target}>${edge.kind}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  const managerOf = delegationManagers(edges);
  const promptOf = new Map<string, string>();
  for (const [nodeId, prompt] of plan.prompts) {
    const agentId = plan.matched.get(nodeId);
    if (agentId !== undefined) promptOf.set(agentId, prompt);
  }
  const placedIds = [...new Set(plan.matched.values())];
  const origin =
    members.length === 0
      ? { x: 80, y: 80 }
      : {
          x: Math.min(...members.map((member) => member.x)),
          y: Math.min(...members.map((member) => member.y)),
        };
  const positions = layoutWorkflowNodes(
    placedIds,
    edges.map((edge) => ({ from: edge.source, to: edge.target })),
    origin,
  );
  const placed = new Set(placedIds);
  const agents: WorkflowPreview["agents"] = members
    .filter((member) => placed.has(member.id))
    .map((member) => {
      const prompt = promptOf.get(member.id);
      const delegated = managerOf.get(member.id);
      return {
        id: member.id,
        parentId: delegated ?? (member.id === managerId ? member.parentId : managerId),
        ...(prompt === undefined ? {} : { instructions: prompt }),
        ...(positions.get(member.id) ?? { x: member.x, y: member.y }),
      };
    });

  // Existing design-time checks, run on the graph the code would create.
  const parentById = new Map(agents.map((agent) => [agent.id, agent.parentId]));
  const warnings = validateWorkflow(
    members.map((member) => ({
      id: member.id,
      parentId: parentById.get(member.id) ?? member.parentId,
      providerInstanceId: member.providerInstanceId,
      harness: member.harness,
    })),
    edges,
    managerId,
  ).map(
    (issue) =>
      `${issue.code}: ${issue.agentIds
        .map((id) => members.find((member) => member.id === id)?.name ?? id)
        .join(", ")}`,
  );
  const unbounded = warnings.find((warning) => warning.startsWith("unbounded-loop:"));
  if (unbounded !== undefined) issues.push(unbounded);
  return {
    ok: issues.length === 0,
    issues,
    warnings: warnings.filter((warning) => !warning.startsWith("unbounded-loop:")),
    edges,
    agents,
    mermaid: input.source.trim(),
  };
}

export function applyWorkflowPreview(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  preview: WorkflowPreview,
  at: string,
): TeamDocument {
  const teamIds = new Set(membersOf(doc, group.id).map((member) => member.id));
  const patch = new Map(preview.agents.map((agent) => [agent.id, agent]));
  return {
    ...doc,
    agents: doc.agents.map((agent) => {
      const next = patch.get(agent.id);
      if (next === undefined) return agent;
      return {
        ...agent,
        parentId: next.parentId,
        ...(next.instructions === undefined ? {} : { instructions: next.instructions }),
        x: next.x,
        y: next.y,
      };
    }),
    edges: [
      ...doc.edges.filter((edge) => !(teamIds.has(edge.source) && teamIds.has(edge.target))),
      ...preview.edges,
    ],
    updatedAt: at,
  };
}

export function workflowProposal(input: {
  readonly group: TeamDocumentGroup;
  readonly managerId: string;
  readonly members: ReadonlyArray<TeamDocumentAgent>;
  readonly preview: WorkflowPreview;
  readonly at: string;
}): TeamWorkflowProposal {
  const currentInstructions = new Map(
    input.members.map((member) => [member.id, member.instructions]),
  );
  const promptCount = input.preview.agents.filter(
    (agent) =>
      agent.instructions !== undefined && currentInstructions.get(agent.id) !== agent.instructions,
  ).length;
  return {
    id: stableId("team-proposal", [
      input.group.id,
      "workflow",
      workflowSignature(input.group.id, input.preview.mermaid),
    ]),
    kind: "workflow",
    createdBy: input.managerId,
    createdAt: input.at,
    summary:
      promptCount === 0
        ? "Workflow waiting for the user's approval."
        : `Workflow waiting for the user's approval; it replaces ${promptCount} member prompt${promptCount === 1 ? "" : "s"} as well as the links.`,
    mermaid: input.preview.mermaid,
    signature: workflowSignature(input.group.id, input.preview.mermaid),
    edges: input.preview.edges,
    agents: input.preview.agents,
  };
}

export function taskPlanProposal(input: {
  readonly group: TeamDocumentGroup;
  readonly managerId: string;
  readonly goal: string;
  readonly tasks: ReadonlyArray<TeamDocumentTask>;
  readonly signature: string;
  readonly at: string;
}): TeamTaskPlanProposal {
  const signature = input.signature;
  return {
    id: stableId("team-proposal", [input.group.id, signature]),
    kind: "tasks",
    createdBy: input.managerId,
    createdAt: input.at,
    summary: `Task plan waiting for the user's approval (${input.tasks.length} tasks).`,
    goal: input.goal,
    signature,
    tasks: input.tasks,
  };
}

/** A concise error telling the manager exactly why the code cannot be applied. */
export function workflowFailureMessage(preview: WorkflowPreview): string {
  return `The workflow was not applied. ${preview.issues.join(" ")}`;
}

export type { TaskPlanItem, TeamBrief, TeamBriefTodo, TaskPlanIssue };
export type { WorkflowEdgeKind };

/** The team chat's default for how many hand-offs one user message may set off (managerPackage). */
const DEFAULT_HANDOFF_LIMIT = 6;

interface RunningRequest {
  readonly agentId?: unknown;
  readonly threadId?: unknown;
  readonly status?: unknown;
  readonly depth?: unknown;
  readonly text?: unknown;
  readonly groupId?: unknown;
  readonly interrupted?: unknown;
}

/**
 * Why a hand-off from this member's running team-chat turn would not be sent, or null when it
 * would. The team chat refuses hand-offs past the team's hand-off limit when the call completes;
 * saying so here keeps the manager from telling the user work was handed out when none was.
 */
/** Member states that mean work is still underway, so the workflow must stay as it is. */
const WORKING_MEMBER_STATUSES: ReadonlySet<TeamMemberStatus> = new Set([
  "running",
  "planning",
  "waiting",
  "blocked",
]);

/** A task that has not finished yet. A paused team can still have one in flight. */
const ACTIVE_TASK_STATUSES: ReadonlySet<TeamDocumentTask["status"]> = new Set([
  "queued",
  "running",
]);

/** "Alex", "Alex and Bao", "Alex, Bao and Cy": the people named in a refusal. */
function memberNameList(names: ReadonlyArray<string>): string {
  const unique = [...new Set(names.map((name) => name.trim()).filter((name) => name.length > 0))];
  if (unique.length <= 1) return unique[0] ?? "";
  if (unique.length === 2) return `${unique[0]} and ${unique[1]}`;
  return `${unique.slice(0, -1).join(", ")} and ${unique[unique.length - 1]}`;
}

/**
 * The one refusal every workflow write returns while a team works, naming who still has to
 * finish so the model stops retrying and the user knows what to wait for.
 */
function teamWorkflowRunningMessage(names: ReadonlyArray<string>): string {
  const unique = [...new Set(names.map((name) => name.trim()).filter((name) => name.length > 0))];
  const list = memberNameList(unique);
  return list === ""
    ? "The team is running. The workflow can't be changed until it finishes. Try again after the run."
    : `The team is running (${list} ${unique.length === 1 ? "is" : "are"} working). The workflow can't be changed until they finish. Try again after the run.`;
}

/**
 * Why a team's workflow cannot be applied right now, or null when it can. Every write path to the
 * workflow uses this, including the caller's own turn: nobody redesigns the graph mid-run.
 * `liveWorkingMemberIds` holds members whose real session is running or waiting on an approval or
 * question, which the team document may not mark yet.
 */
export function teamWorkflowLockReason(
  doc: TeamDocument,
  groupId: string,
  liveWorkingMemberIds: ReadonlySet<string> = new Set(),
): string | null {
  const members = doc.agents.filter((agent) => agent.groupId === groupId);
  const working = members.filter(
    (member) => WORKING_MEMBER_STATUSES.has(member.status) || liveWorkingMemberIds.has(member.id),
  );
  const memberIds = new Set(members.map((member) => member.id));
  const activeTaskMemberIds = doc.tasks
    .filter((task) => memberIds.has(task.agentId) && ACTIVE_TASK_STATUSES.has(task.status))
    .map((task) => task.agentId);
  if (working.length === 0 && activeTaskMemberIds.length === 0) return null;
  const names = members
    .filter(
      (member) =>
        working.some((candidate) => candidate.id === member.id) ||
        activeTaskMemberIds.includes(member.id),
    )
    .map((member) => member.name);
  return teamWorkflowRunningMessage(names);
}

export function handoffRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  memberId: string,
  threadId: string,
): string | null {
  const requests = Array.isArray(doc.groupRequests)
    ? (doc.groupRequests as ReadonlyArray<RunningRequest>)
    : [];
  const running = requests.filter(
    (request) => request.status === "running" && request.agentId === memberId,
  );
  const request =
    running.find((candidate) => candidate.threadId === threadId) ?? running.at(-1) ?? null;
  if (request === null) return null;
  const raw = (group as { readonly handoffLimit?: unknown }).handoffLimit;
  const limit =
    typeof raw === "number" && Number.isInteger(raw) && raw >= 1 ? raw : DEFAULT_HANDOFF_LIMIT;
  const depth = (typeof request.depth === "number" ? request.depth : 0) + 1;
  if (depth <= limit) return null;
  return `Not sent: this request already went through ${limit} hand-offs, the team's limit, so nothing was handed out and no member will get this task. Don't hand out again this turn. Tell the user in one or two lines what is done and what is left; they can reply in the team chat to carry on.`;
}

const handoffName = (name: string) => name.trim().replace(/^@/, "").trim().toLowerCase();

const workHeadline = (task: string) => {
  const first = task.trim().split(/\r?\n/, 1)[0]?.trim() ?? "";
  return first.length > 80 ? `${first.slice(0, 79).trimEnd()}…` : first;
};

/**
 * Why these hand-offs give a board card (`card #5`) a member already holds, or one card to two
 * members; null when none do. Look-alike work is a card of its own; a held run and the caller's
 * own run do not count, since handing those on is a take-over.
 */
export function handoffDuplicateRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  callerAgentId: string,
  tasks: ReadonlyArray<{ readonly to: string; readonly task: string }>,
): string | null {
  const twice = tasks.find((entry, index) =>
    tasks.some((other, otherIndex) => otherIndex < index && sameTeamWork(other.task, entry.task)),
  );
  if (twice !== undefined) {
    return `Not sent: this call gives card #${cardReference(twice.task)} ("${workHeadline(twice.task)}") to more than one member. Nothing was handed out. One member per card: give it to a single member, or make each member's part a card of its own by not naming the card.`;
  }
  const requests = Array.isArray(doc.groupRequests)
    ? (doc.groupRequests as ReadonlyArray<RunningRequest>)
    : [];
  const members = new Map(
    doc.agents.filter((agent) => agent.groupId === group.id).map((agent) => [agent.id, agent]),
  );
  // A held run (interrupted, waiting for Continue) does not hold its card: handing it on is a
  // take-over.
  const held = new Set(
    requests
      .filter((request) => request.status === "running" && request.interrupted !== undefined)
      .map((request) => request.agentId),
  );
  for (const entry of tasks) {
    const owner = doc.tasks.find(
      (task) =>
        (task.status === "running" || task.status === "queued") &&
        (task as { readonly queue?: unknown }).queue === undefined &&
        task.agentId !== callerAgentId &&
        !held.has(task.agentId) &&
        members.has(task.agentId) &&
        handoffName(members.get(task.agentId)!.name) !== handoffName(entry.to) &&
        sameCardWork(task, entry.task),
    );
    if (owner === undefined) continue;
    const name = members.get(owner.agentId)!.name;
    return `Not sent: ${name} already holds card #${cardReference(entry.task)} ("${workHeadline(owner.title)}"). Nothing was handed out. One member per card: wait for ${name}'s reply instead of handing that card to someone else. Hand out other work, or end your turn without writing anything if nothing else needs doing.`;
  }
  return null;
}

/**
 * Refuses a team_queue_send/edit whose key a member already took, so the tool never answers "goes
 * to X next" for work the team chat skips; warns when a send targets a member held after a model
 * failure. An unknown key passes: it may be queued earlier in the same turn.
 */
export function queueKeyCheck(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  key: string,
  sendTo?: string,
): { readonly refusal: string | null; readonly warning: string | null } {
  const card = cardOfKey(key);
  const sameKey = (left: string) => left.trim().toLowerCase() === key.trim().toLowerCase();
  const entries = doc.tasks.filter(
    (task) =>
      task.queue !== undefined &&
      task.queue.groupId === group.id &&
      (card === null ? sameKey(task.queue.key) : task.card === card),
  );
  const waiting = entries.some((task) => task.status === "queued");
  if (!waiting && entries.length > 0) {
    const taken = entries.at(-1)!;
    const taker = doc.agents.find((agent) => agent.id === taken.agentId)?.name;
    return {
      refusal: `Not changed: "${key}" already left the queue${taker === undefined ? "" : `: ${taker} took it`} and its task is ${taken.status}. Nothing was sent or edited. Read that member's reply instead of sending the work again; to give the same work to another member, hand it out with team_send.`,
      warning: null,
    };
  }
  if (sendTo === undefined) return { refusal: null, warning: null };
  const target = doc.agents.find(
    (agent) => agent.groupId === group.id && handoffName(agent.name) === handoffName(sendTo),
  );
  if (
    target === undefined ||
    !memberHeldAfterFailure(
      {
        groupRequests: Array.isArray(doc.groupRequests)
          ? (doc.groupRequests as ReadonlyArray<Record<string, unknown>>)
          : [],
      },
      target,
    )
  ) {
    return { refusal: null, warning: null };
  }
  return {
    refusal: null,
    warning: `${target.name}'s last run failed on the model it still runs, so the queue gives it nothing until the user changes its model, and "${key}" waits until then. If the user says the problem is fixed without a model change, hand it to them with team_send instead.`,
  };
}

/**
 * Why these hand-off targets break "one task at a time per member", or null when none do: a call
 * names a member twice, or names a member still running a team-chat task.
 */
/**
 * Why a manager's team_cancel would do nothing, or null when every named member has a run to end.
 * Only the manager cancels, and only a member of its own team that is working or held.
 */
/** The tasks that decide one of a team's board cards (cardWork), oldest first. */
function cardTasks(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  card: number,
): ReadonlyArray<TeamDocumentTask> {
  const inGroup = new Set(
    doc.agents.filter((agent) => agent.groupId === group.id).map((agent) => agent.id),
  );
  return cardWork(
    doc.tasks.filter(
      (task) =>
        task.card === card && (task.queue?.groupId === group.id || inGroup.has(task.agentId)),
    ),
  );
}

/** Card numbers told to a manager in its turn, before the team chat has made the cards. */
export type PromisedCards = Map<number, string>;

/**
 * Numbers the new cards of a team_queue_add call, so the manager can hand them out in the same
 * turn. The team chat makes the cards when the turn ends, with these numbers in this order.
 * Work that names a card already on the board (`card #5`) joins it. A key still waiting is refused.
 */
export function numberNewCards(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  promised: PromisedCards,
  tasks: ReadonlyArray<{ readonly key: string; readonly task: string }>,
): { readonly refusal: string } | { readonly refusal: null; readonly text: string } {
  const inGroup = new Set(
    doc.agents.filter((agent) => agent.groupId === group.id).map((agent) => agent.id),
  );
  const parents = Array.isArray(doc.cards)
    ? (doc.cards as ReadonlyArray<{ readonly groupId?: unknown; readonly number?: unknown }>)
    : [];
  const used = [
    group.cardCount ?? 0,
    ...parents.flatMap((card) =>
      card.groupId === group.id && typeof card.number === "number" ? [card.number] : [],
    ),
    ...doc.tasks.flatMap((task) =>
      task.card !== undefined && (task.queue?.groupId === group.id || inGroup.has(task.agentId))
        ? [task.card]
        : [],
    ),
  ];
  const onBoard = new Set(used);
  for (const card of promised.keys()) if (onBoard.has(card)) promised.delete(card);
  const keyOf = (key: string) => key.trim().toLowerCase();
  const waiting = new Set([
    ...doc.tasks.flatMap((task) =>
      task.queue?.groupId === group.id && task.status === "queued" ? [keyOf(task.queue.key)] : [],
    ),
    ...[...promised.values()].map(keyOf),
  ]);
  const seen = new Set<string>();
  const twice = tasks.find((entry) => {
    const key = keyOf(entry.key);
    const known = waiting.has(key) || seen.has(key);
    seen.add(key);
    return known;
  });
  if (twice !== undefined) {
    return {
      refusal: `Nothing was queued: a card called "${twice.key}" is already waiting in To do. Change it with team_queue_edit, or give the new work another key.`,
    };
  }
  const first = Math.max(...used, ...promised.keys()) + 1;
  const numbers = tasks.map((entry, index) => {
    const named = cardReference(entry.task);
    const joins = named !== null && onBoard.has(named);
    if (!joins) promised.set(first + index, entry.key);
    return { key: entry.key, card: joins ? named : first + index, joins };
  });
  const last = first + tasks.length - 1;
  const made = numbers.filter((entry) => !entry.joins);
  // The team chat reads the first number of this text (firstNewCard), so it stays in front.
  const head =
    made.length === 0
      ? ""
      : tasks.length === 1
        ? `Card #${first}. `
        : `Cards #${first} to #${last}. `;
  return {
    refusal: null,
    text: `${head}${numbers
      .map(({ key, card, joins }) => `"${key}" ${joins ? "goes on" : "is"} card #${card}`)
      .join(", ")}.`,
  };
}

/** Why cards a call names cannot be used: none of them may be missing from the team's board. */
export function missingCardRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  tool: string,
  cards: ReadonlyArray<number>,
  promised: ReadonlyMap<number, string> = new Map(),
): string | null {
  const missing = [...new Set(cards)].filter(
    (card) => !promised.has(card) && cardTasks(doc, group, card).length === 0,
  );
  if (missing.length === 0) return null;
  return `Nothing was sent: ${missing.map((card) => `card #${card}`).join(", ")} ${missing.length === 1 ? "is" : "are"} not on the team's board. Use a number shown in To do, or ${tool} the work itself with a team_send line \`@name: what to do\`.`;
}

/** Why cards cannot be moved in To do: each must wait there, or have been queued this turn. */
export function moveRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  cards: ReadonlyArray<number>,
  promised: ReadonlyMap<number, string>,
): string | null {
  const notWaiting = [...new Set(cards)].filter(
    (card) =>
      !promised.has(card) &&
      !cardTasks(doc, group, card).some(
        (task) => task.queue !== undefined && task.status === "queued",
      ),
  );
  if (notWaiting.length === 0) return null;
  return `Nothing was moved: ${notWaiting.map((card) => `card #${card}`).join(", ")} ${notWaiting.length === 1 ? "is" : "are"} not waiting in To do. Only cards in To do have a place in the queue; take a card back from its member with team_task_return, which can also give its place.`;
}

/**
 * Why a manager cannot take cards back to To do: only the manager may, and each card must be on
 * the board, handed to a member, and not already back in To do.
 */
export function returnRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  memberId: string,
  cards: ReadonlyArray<number>,
): string | null {
  if (managerIdOf(group) !== memberId) return "Only the team manager can return a card.";
  const missing = missingCardRefusal(doc, group, "hand", cards);
  if (missing !== null) return missing;
  const latestOn = (card: number) => cardHolders(cardTasks(doc, group, card), memberId).at(-1);
  const inTodo = [...new Set(cards)].filter((card) => {
    const latest = latestOn(card);
    return (
      latest === undefined ||
      (latest.queue !== undefined && latest.status === "queued") ||
      (latest.returned === true && latest.status !== "completed")
    );
  });
  if (inTodo.length > 0) {
    return `Nothing was returned: ${inTodo.map((card) => `card #${card}`).join(", ")} ${inTodo.length === 1 ? "is" : "are"} already in To do with nobody on it. Change it with team_queue_edit, or hand it out with team_send \`tasks\`.`;
  }
  const finished = [...new Set(cards)].filter((card) => latestOn(card)?.status === "completed");
  if (finished.length > 0) {
    return `Nothing was returned: ${finished.map((card) => `card #${card}`).join(", ")} ${finished.length === 1 ? "is" : "are"} Done. To have more done on that work, hand it out by naming the card, or queue new work.`;
  }
  return null;
}

/** Why `to` names nobody the queue can give work to: a name that is not in the roster. */
export function unknownMemberRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  names: ReadonlyArray<string>,
): string | null {
  const known = new Set(
    doc.agents
      .filter((agent) => agent.groupId === group.id && agent.id !== managerIdOf(group))
      .map((agent) => handoffName(agent.name)),
  );
  const unknown = names.filter(
    (name) => handoffName(name) !== "any" && !known.has(handoffName(name)),
  );
  return unknown.length === 0
    ? null
    : `Nothing was changed: ${unknown.join(", ")} ${unknown.length === 1 ? "is" : "are"} not a member who can take work. Use names exactly as in the team roster, or "any".`;
}

export function cancelRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  memberId: string,
  targets: ReadonlyArray<string>,
): string | null {
  if (managerIdOf(group) !== memberId) return "Only the team manager can cancel a member's run.";
  const requests = Array.isArray(doc.groupRequests)
    ? (doc.groupRequests as ReadonlyArray<RunningRequest>)
    : [];
  const unknown: Array<string> = [];
  const idle: Array<string> = [];
  for (const target of targets) {
    const agent = doc.agents.find(
      (candidate) =>
        candidate.groupId === group.id && handoffName(candidate.name) === handoffName(target),
    );
    if (agent === undefined || agent.id === memberId) unknown.push(target);
    else if (
      !requests.some((request) => request.status === "running" && request.agentId === agent.id)
    ) {
      idle.push(target);
    }
  }
  if (unknown.length > 0) {
    return `Nothing was cancelled: ${unknown.join(", ")} ${unknown.length === 1 ? "is" : "are"} not a member you can cancel. Use names exactly as in the team roster.`;
  }
  if (idle.length > 0) {
    return `Nothing was cancelled: ${idle.join(", ")} ${idle.length === 1 ? "has" : "have"} no run going. Cancel only members still working.`;
  }
  return null;
}

/** The task handed to a member that its current run is on, or null when it has none. */
export function runningHandoffTask(doc: TeamDocument, memberId: string): string | null {
  const requests = Array.isArray(doc.groupRequests)
    ? (doc.groupRequests as ReadonlyArray<RunningRequest & { readonly handoffTaskId?: unknown }>)
    : [];
  const taskId = requests.findLast(
    (request) => request.status === "running" && request.agentId === memberId,
  )?.handoffTaskId;
  return typeof taskId === "string" ? taskId : null;
}

export function handoffTargetRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  memberId: string,
  targets: ReadonlyArray<string>,
): string | null {
  const counts = new Map<string, number>();
  for (const target of targets) {
    counts.set(handoffName(target), (counts.get(handoffName(target)) ?? 0) + 1);
  }
  const twice = targets.filter(
    (target, index) =>
      (counts.get(handoffName(target)) ?? 0) > 1 &&
      targets.findIndex((other) => handoffName(other) === handoffName(target)) === index,
  );
  if (twice.length > 0) {
    return `Not sent: one task per member at a time, but this call gives ${twice.join(", ")} more than one. Nothing was handed out. Send again with a single task for each member, and hand out the next one when it reports back.`;
  }
  const paused = targets.filter((target) => {
    const agent = doc.agents.find(
      (candidate) =>
        candidate.groupId === group.id && handoffName(candidate.name) === handoffName(target),
    );
    return (
      agent !== undefined &&
      agent.id !== memberId &&
      (agent as { readonly pausedByUser?: unknown }).pausedByUser === true
    );
  });
  if (paused.length > 0) {
    return `Not sent: ${paused.join(", ")} ${paused.length === 1 ? "is" : "are"} paused by the user, so nothing was handed out. The user resumes ${paused.length === 1 ? "it" : "them"}; give the work to another member.`;
  }
  const requests = Array.isArray(doc.groupRequests)
    ? (doc.groupRequests as ReadonlyArray<RunningRequest>)
    : [];
  const work = { groupRequests: requests, tasks: doc.tasks };
  const busy = targets.filter((target) => {
    const agent = doc.agents.find(
      (candidate) =>
        candidate.groupId === group.id && handoffName(candidate.name) === handoffName(target),
    );
    return agent !== undefined && agent.id !== memberId && memberHasWorkOut(work, agent.id);
  });
  if (busy.length === 0) return null;
  return `Not sent: ${busy.join(", ")} still ${busy.length === 1 ? "works" : "work"} on a task, and a member takes one task at a time. Nothing was handed out. If this was new work for ${busy.length === 1 ? "that member" : "those members"}, hand it out when the reply comes back. If you meant to correct work ${busy.length === 1 ? "that member is" : "those members are"} running, you cannot queue a correction behind it: use team_cancel to stop the run first, and on a free member the correction goes out at once.`;
}

/** Why team_queue_remove would leave cards on the board, or null when all of them can go. */
export function removeRefusal(
  doc: TeamDocument,
  group: TeamDocumentGroup,
  keys: ReadonlyArray<string>,
  promised: ReadonlyMap<number, string>,
): string | null {
  const plain = (key: string) => key.trim().toLowerCase();
  const promisedKeys = new Set([...promised.values()].map(plain));
  // A run that waits for the user's Continue still has its card, though its task reads as stopped.
  const waitingRuns = new Set(
    (Array.isArray(doc.groupRequests)
      ? (doc.groupRequests as ReadonlyArray<RunningRequest & { readonly handoffTaskId?: unknown }>)
      : []
    ).flatMap((request) =>
      request.status === "running" && request.interrupted !== undefined
        ? [request.handoffTaskId]
        : [],
    ),
  );
  const unknown: Array<string> = [];
  const working: Array<string> = [];
  for (const key of new Set(keys)) {
    const keyed = doc.tasks.findLast(
      (task) => task.queue?.groupId === group.id && plain(task.queue.key) === plain(key),
    );
    const card = cardOfKey(key) ?? keyed?.card ?? null;
    const tasks =
      card === null
        ? keyed === undefined
          ? []
          : [keyed]
        : cardHolders(cardTasks(doc, group, card), managerIdOf(group));
    if (tasks.length === 0) {
      if (!promisedKeys.has(plain(key)) && (card === null || !promised.has(card))) {
        unknown.push(key);
      }
      continue;
    }
    // A waiting task can go even while a member works on earlier work of the same card.
    if (tasks.some((task) => task.queue !== undefined && task.status === "queued")) continue;
    if (
      tasks.some(
        (task) => task.status === "running" || task.status === "queued" || waitingRuns.has(task.id),
      )
    ) {
      working.push(key);
    }
  }
  if (unknown.length === 0 && working.length === 0) return null;
  return [
    "Nothing was removed.",
    ...(unknown.length === 0 ? [] : [`Not on the team's board: ${unknown.join(", ")}.`]),
    ...(working.length === 0
      ? []
      : [
          `A member is still working on: ${working.join(", ")}. Stop it with team_cancel, then remove the card in your next turn.`,
        ]),
    "Call it again with the other cards only.",
  ].join(" ");
}

/** The web's limit on a team's rules (teamUserRules.ts), so a refused rule is refused here too. */
const TEAM_RULE_LIMIT = 20;

/** Why team_rule_add would not add this rule, or null when it would. */
export function ruleAddRefusal(group: TeamDocumentGroup, rule: string): string | null {
  if (group.rulesFromChat === false) {
    return "Not added: the user turned off adding rules from the chat. They can add it under Rules in the team panel.";
  }
  const rules = group.rules ?? [];
  const text = rule.replace(/\s+/g, " ").trim().toLowerCase();
  if (rules.some((existing) => existing.text.toLowerCase() === text)) {
    return "Not added: the team already has this rule.";
  }
  return rules.length >= TEAM_RULE_LIMIT
    ? `Not added: the team already has ${TEAM_RULE_LIMIT} rules. The user must remove one first.`
    : null;
}

const RULES_LOCKED =
  "Not changed: the user turned off changing rules from the chat. They can change them under Rules in the team panel.";

const ruleKey = (text: string) =>
  text
    .replace(/\s+/g, " ")
    .trim()
    .replace(/^[-*] /, "")
    .toLowerCase();

function unknownRules(group: TeamDocumentGroup, rules: ReadonlyArray<string>): string | null {
  const known = new Set((group.rules ?? []).map((rule) => ruleKey(rule.text)));
  const unknown = rules.filter((rule) => !known.has(ruleKey(rule)));
  if (unknown.length === 0) return null;
  const list = (group.rules ?? []).map((rule) => `- ${rule.text}`).join("\n");
  return `Nothing was changed: the team has no rule ${unknown.map((rule) => `"${rule}"`).join(", ")}. ${
    list === "" ? "It has no rules." : `Give a rule word for word. The team's rules:\n${list}`
  }`;
}

/** Why team_rule_update would not change this rule, or null when it would. */
export function ruleUpdateRefusal(
  group: TeamDocumentGroup,
  rule: string,
  newRule: string,
): string | null {
  if (group.rulesFromChat === false) return RULES_LOCKED;
  const unknown = unknownRules(group, [rule]);
  if (unknown !== null) return unknown;
  const taken = (group.rules ?? []).some(
    (existing) =>
      ruleKey(existing.text) === ruleKey(newRule) && ruleKey(existing.text) !== ruleKey(rule),
  );
  return taken
    ? "Nothing was changed: another rule already says that. Remove this one with team_rule_remove instead."
    : null;
}

/** Why team_rule_remove would not remove these rules, or null when it would. */
export function ruleRemoveRefusal(
  group: TeamDocumentGroup,
  rules: ReadonlyArray<string>,
): string | null {
  return group.rulesFromChat === false ? RULES_LOCKED : unknownRules(group, rules);
}
