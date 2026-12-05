import { OrchestratorMcpFailure, ProjectId, TrimmedNonEmptyString } from "@t3tools/contracts";
import * as Schema from "effect/Schema";
import { McpSchema, Tool, Toolkit } from "effect/ai";

import * as ThreadManagementService from "../../../orchestration-v2/ThreadManagementService.ts";
import * as TaskService from "../../../tasks/TaskService.ts";
import * as TeamWorkspaceService from "../../../team/TeamWorkspaceService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";

const teamTarget = {
  projectId: Schema.optional(ProjectId).annotate({
    description: "The project's team. Omit it to use the calling thread's project.",
  }),
  teamId: Schema.optional(TrimmedNonEmptyString).annotate({
    description: "The team. Omit it when the caller belongs to exactly one team.",
  }),
};

const shared = {
  failure: OrchestratorMcpFailure,
  failureMode: "return" as const,
  dependencies: [
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
    TeamWorkspaceService.TeamWorkspaceService,
    TaskService.TaskService,
  ],
};

const TeamMemberSummary = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  role: Schema.String,
  specialization: Schema.optional(Schema.String),
  providerLabel: Schema.optional(Schema.String),
  harness: Schema.optional(Schema.String),
  model: Schema.optional(Schema.String),
  skills: Schema.Array(Schema.String),
  status: Schema.String,
  currentTask: Schema.optional(Schema.String),
  progress: Schema.optional(Schema.Number),
});

const TeamEdgeSummary = Schema.Struct({
  id: Schema.String,
  source: Schema.String,
  target: Schema.String,
  kind: Schema.String,
  condition: Schema.optional(Schema.String),
  maxLoops: Schema.optional(Schema.Number),
});

const TeamTaskSummary = Schema.Struct({
  id: Schema.String,
  title: Schema.String,
  status: Schema.String,
  assigneeId: Schema.String,
  dependsOn: Schema.optional(Schema.Array(Schema.String)),
  expectedOutput: Schema.optional(Schema.String),
  parentTodoId: Schema.optional(Schema.String),
});

const TeamTodoSummary = Schema.Struct({
  id: Schema.String,
  title: Schema.String,
  status: Schema.String,
  parentTodoId: Schema.optional(Schema.String),
});

const TeamInfo = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  description: Schema.optional(Schema.String),
  ownerIsUser: Schema.Boolean,
  managerId: Schema.String,
});

const TeamConstraints = Schema.Struct({
  maxDelegationDepth: Schema.Number,
  executionMode: Schema.String,
  approvalRequired: Schema.Boolean,
});

const TeamProposalSummary = Schema.Struct({
  id: Schema.String,
  kind: Schema.String,
  summary: Schema.String,
  createdAt: Schema.String,
  createdBy: Schema.String,
});

const TeamContextResult = Schema.Struct({
  role: Schema.Literals(["manager", "member", "user"]),
  team: TeamInfo,
  managerId: Schema.String,
  members: Schema.optional(Schema.Array(TeamMemberSummary)),
  edges: Schema.optional(Schema.Array(TeamEdgeSummary)),
  allowedContacts: Schema.Record(Schema.String, Schema.Array(Schema.String)),
  contacts: Schema.optional(
    Schema.Array(Schema.Struct({ id: Schema.String, name: Schema.String, role: Schema.String })),
  ),
  member: Schema.optional(TeamMemberSummary),
  tasks: Schema.Array(TeamTaskSummary),
  todos: Schema.optional(Schema.Array(TeamTodoSummary)),
  workflowMermaid: Schema.optional(Schema.String),
  validationIssues: Schema.optional(Schema.Array(Schema.String)),
  constraints: Schema.optional(TeamConstraints),
  proposals: Schema.optional(Schema.Array(TeamProposalSummary)),
});

const TeamTaskPlanItem = Schema.Struct({
  key: TrimmedNonEmptyString,
  title: TrimmedNonEmptyString,
  description: Schema.optional(Schema.String),
  assigneeId: TrimmedNonEmptyString,
  priority: Schema.Literals(["low", "medium", "high", "critical"]),
  expectedOutput: Schema.optional(Schema.String),
  dependsOn: Schema.optional(Schema.Array(TrimmedNonEmptyString)),
  parentTodoId: Schema.optional(TrimmedNonEmptyString),
});

const TeamPlanResult = Schema.Struct({
  status: Schema.Literals(["created", "pending_approval", "unchanged"]),
  taskIds: Schema.Array(Schema.String),
  summary: Schema.String,
  proposalId: Schema.optional(Schema.String),
  issues: Schema.optional(
    Schema.Array(Schema.Struct({ code: Schema.String, message: Schema.String })),
  ),
});

const TeamWorkflowDesignResult = Schema.Struct({
  ok: Schema.Boolean,
  issues: Schema.Array(Schema.String),
  warnings: Schema.Array(Schema.String),
  mermaid: Schema.String,
  edges: Schema.Array(TeamEdgeSummary),
  members: Schema.Array(Schema.Struct({ id: Schema.String, name: Schema.String })),
});

const TeamWorkflowApplyResult = Schema.Struct({
  status: Schema.Literals(["applied", "pending_approval", "unchanged"]),
  summary: Schema.String,
  proposalId: Schema.optional(Schema.String),
  issues: Schema.Array(Schema.String),
  warnings: Schema.Array(Schema.String),
  mermaid: Schema.String,
});

const TeamContextTool = Tool.make("t3_team_context", {
  ...shared,
  description:
    "The calling team member's canonical picture of its team: members with roles, skills, harness/model and live status; workflow edges; whom the caller may work with; team tasks and project to-dos; the workflow as Mermaid and its validation state. Managers get the full brief; members get their own context and allowed contacts. Omit `projectId`/`teamId` to use the calling thread's team.",
  parameters: Schema.Struct(teamTarget),
  success: TeamContextResult,
})
  .annotate(Tool.Title, "Read the team brief")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const TeamPlanTasksTool = Tool.make("t3_team_plan_tasks", {
  ...shared,
  description:
    "Manager only: turn a user goal into assigned team tasks. Each task needs a `key`, `title`, `assigneeId` and `priority`; optional `description`, `expectedOutput`, `dependsOn` keys and `parentTodoId`. Every assignee must be a member this caller may contact, dependencies must exist and be acyclic, and the plan must fit the team's delegation depth. The whole plan is validated before anything is created; retrying the same plan creates nothing twice. When the team requires approval, the plan is stored as a proposal for the user to approve.",
  parameters: Schema.Struct({
    ...teamTarget,
    goal: TrimmedNonEmptyString,
    tasks: Schema.Array(TeamTaskPlanItem).check(Schema.isMinLength(1)),
  }),
  success: TeamPlanResult,
})
  .annotate(Tool.Title, "Plan team tasks")
  .annotate(Tool.Destructive, true)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const TeamWorkflowDesignTool = Tool.make("t3_team_workflow_design", {
  ...shared,
  description:
    "Manager only: read a proposed Mermaid workflow against the team and return the exact validation issues without changing anything. Nodes must be existing members; link labels say what a link means (`delegates`, `then`, `reports to`, `talks`, `on failure`, `max N`) as in the team designer. Use `t3_team_workflow_apply` to apply it.",
  parameters: Schema.Struct({
    ...teamTarget,
    mermaid: TrimmedNonEmptyString,
  }),
  success: TeamWorkflowDesignResult,
})
  .annotate(Tool.Title, "Check a team workflow")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const TeamWorkflowApplyTool = Tool.make("t3_team_workflow_apply", {
  ...shared,
  description:
    "Manager only: validate and apply a Mermaid workflow to the team in one step. Invalid code returns its issues and changes nothing. Valid code replaces the team's links atomically; a retry does not duplicate edges. When the team requires approval, the workflow is stored as a proposal for the user instead.",
  parameters: Schema.Struct({
    ...teamTarget,
    mermaid: TrimmedNonEmptyString,
  }),
  success: TeamWorkflowApplyResult,
})
  .annotate(Tool.Title, "Apply a team workflow")
  .annotate(Tool.Destructive, true)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

export const TeamToolkit = Toolkit.make(
  TeamContextTool,
  TeamPlanTasksTool,
  TeamWorkflowDesignTool,
  TeamWorkflowApplyTool,
);
