export type TeamMemberStatus =
  | "idle"
  | "planning"
  | "running"
  | "waiting"
  | "blocked"
  | "completed"
  | "failed"
  | "paused";

export interface TeamBriefMember {
  readonly id: string;
  readonly name: string;
  readonly role: string;
  readonly specialization?: string;
  readonly providerLabel?: string;
  readonly harness?: string;
  readonly model?: string;
  readonly skills: ReadonlyArray<string>;
  readonly status: TeamMemberStatus;
  readonly currentTask?: string;
  readonly progress?: number;
  /** The member's system prompt, so the manager can read what each member was told. */
  readonly instructions?: string;
}

export type TeamEdgeKind = "delegation" | "dependency" | "communication" | "result";

export interface TeamBriefEdge {
  readonly id: string;
  readonly source: string;
  readonly target: string;
  readonly kind: TeamEdgeKind;
  readonly condition?: string;
  readonly maxLoops?: number;
}

export interface TeamBriefTaskQueue {
  readonly groupId: string;
  readonly key: string;
  readonly pool?: ReadonlyArray<string>;
  readonly after?: ReadonlyArray<string>;
  readonly urgent?: boolean;
  readonly review?: boolean;
  readonly next?: boolean;
}

export interface TeamBriefTask {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly assigneeId: string;
  /** Its card number on the team's board (`#N`), the same in every column. */
  readonly card?: number;
  /** Links the team task to a project backlog/todo item. */
  readonly parentTodoId?: string;
  /** Set while the task waits in the team's shared queue. */
  readonly queue?: TeamBriefTaskQueue;
}

export interface TeamBriefTodo {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly parentTodoId?: string;
}

export interface TeamBriefConstraints {
  readonly maxDelegationDepth: number;
  readonly executionMode: string;
  readonly approvalRequired: boolean;
}

export interface TeamBriefInput {
  readonly team: {
    readonly id: string;
    readonly name: string;
    readonly description?: string;
    readonly ownerIsUser: boolean;
    readonly managerId: string;
  };
  readonly members: ReadonlyArray<TeamBriefMember>;
  readonly edges: ReadonlyArray<TeamBriefEdge>;
  readonly tasks: ReadonlyArray<TeamBriefTask>;
  readonly todos: ReadonlyArray<TeamBriefTodo>;
  readonly workflowMermaid: string;
  /** Member id -> the Mermaid node id drawn for it, so the manager can tell which node is itself. */
  readonly workflowNodeIds: Readonly<Record<string, string>>;
  readonly validationIssues: ReadonlyArray<string>;
  readonly constraints: TeamBriefConstraints;
}

export interface TeamBrief {
  readonly team: TeamBriefInput["team"];
  readonly members: ReadonlyArray<TeamBriefMember>;
  readonly edges: ReadonlyArray<TeamBriefEdge>;
  readonly tasks: ReadonlyArray<TeamBriefTask>;
  readonly todos: ReadonlyArray<TeamBriefTodo>;
  readonly workflowMermaid: string;
  /** Member id -> the Mermaid node id drawn for it, so the manager can tell which node is itself. */
  readonly workflowNodeIds: Readonly<Record<string, string>>;
  readonly validationIssues: ReadonlyArray<string>;
  readonly constraints: TeamBriefConstraints;
  /** Member id → the member ids that member may work with (manager: everyone). */
  readonly allowedContacts: Readonly<Record<string, ReadonlyArray<string>>>;
}

/**
 * Two team members are linked when the workflow draws a link between them, of any kind and in
 * either direction. This is the one contact rule the member brief and the web share.
 */
export function membersLinkedInWorkflow(
  a: string,
  b: string,
  edges: ReadonlyArray<Pick<TeamBriefEdge, "source" | "target">>,
): boolean {
  return (
    a !== b &&
    edges.some(
      (edge) =>
        (edge.source === a && edge.target === b) || (edge.source === b && edge.target === a),
    )
  );
}

/** Work may flow between any two members the workflow links, either way. */
export function memberAllowedContacts(input: {
  readonly memberId: string;
  readonly managerId: string;
  readonly members: ReadonlyArray<{ readonly id: string }>;
  readonly edges: ReadonlyArray<Pick<TeamBriefEdge, "source" | "target">>;
}): ReadonlyArray<string> {
  const memberIds = new Set(input.members.map((member) => member.id));
  if (input.memberId === input.managerId) {
    return input.members.map((member) => member.id).filter((id) => id !== input.memberId);
  }
  return input.members
    .map((member) => member.id)
    .filter(
      (id) =>
        id !== input.memberId &&
        memberIds.has(id) &&
        membersLinkedInWorkflow(input.memberId, id, input.edges),
    );
}

/**
 * The manager's canonical view of one team: members, edges, tasks/todos, workflow state, and the
 * contacts each member is allowed to work with. Callers pass only data already scoped to their
 * team; nothing is read from any other store here.
 */
export function buildTeamBrief(input: TeamBriefInput): TeamBrief {
  const allowedContacts: Record<string, ReadonlyArray<string>> = {};
  for (const member of input.members) {
    allowedContacts[member.id] = memberAllowedContacts({
      memberId: member.id,
      managerId: input.team.managerId,
      members: input.members,
      edges: input.edges,
    });
  }
  return {
    team: input.team,
    members: input.members,
    edges: input.edges,
    tasks: input.tasks,
    todos: input.todos,
    workflowMermaid: input.workflowMermaid,
    workflowNodeIds: input.workflowNodeIds,
    validationIssues: input.validationIssues,
    constraints: input.constraints,
    allowedContacts,
  };
}

export type TaskPriority = "low" | "medium" | "high" | "critical";

export interface TaskPlanItem {
  readonly key: string;
  readonly title: string;
  readonly description?: string;
  readonly assigneeId: string;
  readonly priority: TaskPriority;
  readonly expectedOutput?: string;
  readonly dependsOn?: ReadonlyArray<string>;
  readonly parentTodoId?: string;
}

export type TaskPlanIssueCode =
  | "empty-plan"
  | "missing-title"
  | "missing-assignee"
  | "unknown-member"
  | "unauthorized-assignee"
  | "duplicate-key"
  | "unknown-dependency"
  | "self-dependency"
  | "cycle"
  | "depth-exceeded"
  | "invalid-priority";

export interface TaskPlanIssue {
  readonly code: TaskPlanIssueCode;
  readonly message: string;
  readonly taskKey?: string;
}

export interface ValidateTaskPlanInput {
  readonly plan: ReadonlyArray<TaskPlanItem>;
  readonly members: ReadonlyArray<{ readonly id: string }>;
  readonly edges: ReadonlyArray<Pick<TeamBriefEdge, "source" | "target" | "kind">>;
  readonly managerId: string;
  /** null means the user (who may assign to anyone on the team). */
  readonly callerMemberId: string | null;
  readonly maxDelegationDepth: number;
}

const PRIORITIES = new Set(["low", "medium", "high", "critical"]);

function findCycle(keys: ReadonlySet<string>, deps: ReadonlyMap<string, ReadonlyArray<string>>) {
  const visiting = new Set<string>();
  const done = new Set<string>();
  const walk = (key: string): boolean => {
    if (done.has(key)) return false;
    if (visiting.has(key)) return true;
    visiting.add(key);
    for (const dep of deps.get(key) ?? []) {
      if (keys.has(dep) && walk(dep)) return true;
    }
    visiting.delete(key);
    done.add(key);
    return false;
  };
  for (const key of keys) if (walk(key)) return true;
  return false;
}

function dependencyDepth(
  key: string,
  deps: ReadonlyMap<string, ReadonlyArray<string>>,
  keys: ReadonlySet<string>,
  memo: Map<string, number>,
): number {
  const cached = memo.get(key);
  if (cached !== undefined) return cached;
  let depth = 1;
  for (const dep of deps.get(key) ?? []) {
    if (!keys.has(dep)) continue;
    depth = Math.max(depth, 1 + dependencyDepth(dep, deps, keys, memo));
  }
  memo.set(key, depth);
  return depth;
}

/**
 * Validates a task plan before anything is created. Returns every problem so the manager can fix
 * the plan in one pass; an empty issue list means the plan may be created transactionally.
 */
export function validateTaskPlan(input: ValidateTaskPlanInput): {
  readonly ok: boolean;
  readonly issues: ReadonlyArray<TaskPlanIssue>;
} {
  const issues: TaskPlanIssue[] = [];
  if (input.plan.length === 0) {
    issues.push({ code: "empty-plan", message: "A task plan needs at least one task." });
    return { ok: false, issues };
  }

  const memberIds = new Set(input.members.map((member) => member.id));
  const callerContacts =
    input.callerMemberId === null || input.callerMemberId === input.managerId
      ? null
      : new Set(
          memberAllowedContacts({
            memberId: input.callerMemberId,
            managerId: input.managerId,
            members: input.members,
            edges: input.edges,
          }),
        );

  const keys = new Set<string>();
  const duplicateKeys = new Set<string>();
  const deps = new Map<string, ReadonlyArray<string>>();

  for (const task of input.plan) {
    const key = task.key.trim();
    if (key.length === 0) {
      issues.push({ code: "missing-title", message: "Every task needs a key." });
      continue;
    }
    if (keys.has(key)) {
      duplicateKeys.add(key);
      issues.push({
        code: "duplicate-key",
        message: `Task key "${key}" is used more than once.`,
        taskKey: key,
      });
    }
    keys.add(key);
    deps.set(key, task.dependsOn ?? []);
    if (task.title.trim().length === 0) {
      issues.push({ code: "missing-title", message: `Task "${key}" needs a title.`, taskKey: key });
    }
    if (task.assigneeId.trim().length === 0) {
      issues.push({
        code: "missing-assignee",
        message: `Task "${key}" needs an assignee.`,
        taskKey: key,
      });
    } else if (!memberIds.has(task.assigneeId)) {
      issues.push({
        code: "unknown-member",
        message: `Task "${key}" is assigned to a member who is not on this team.`,
        taskKey: key,
      });
    } else if (callerContacts !== null && !callerContacts.has(task.assigneeId)) {
      issues.push({
        code: "unauthorized-assignee",
        message: `Task "${key}" is assigned to a member this caller may not work with.`,
        taskKey: key,
      });
    }
    if (!PRIORITIES.has(task.priority)) {
      issues.push({
        code: "invalid-priority",
        message: `Task "${key}" has an unknown priority.`,
        taskKey: key,
      });
    }
    for (const dep of task.dependsOn ?? []) {
      if (dep === key) {
        issues.push({
          code: "self-dependency",
          message: `Task "${key}" cannot depend on itself.`,
          taskKey: key,
        });
      }
    }
  }

  for (const task of input.plan) {
    const key = task.key.trim();
    for (const dep of task.dependsOn ?? []) {
      if (dep !== key && !keys.has(dep)) {
        issues.push({
          code: "unknown-dependency",
          message: `Task "${key}" depends on an unknown task "${dep}".`,
          taskKey: key,
        });
      }
    }
  }

  const validKeys = new Set([...keys].filter((key) => !duplicateKeys.has(key)));
  if (findCycle(validKeys, deps)) {
    issues.push({ code: "cycle", message: "Task dependencies contain a cycle." });
  } else {
    const memo = new Map<string, number>();
    for (const key of validKeys) {
      if (dependencyDepth(key, deps, validKeys, memo) > input.maxDelegationDepth) {
        issues.push({
          code: "depth-exceeded",
          message: `Task "${key}" is deeper than the team's delegation limit (${input.maxDelegationDepth}).`,
          taskKey: key,
        });
      }
    }
  }

  return { ok: issues.length === 0, issues };
}
