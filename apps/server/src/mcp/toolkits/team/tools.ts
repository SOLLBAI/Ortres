import { OrchestratorMcpFailure, ProjectId, TrimmedNonEmptyString } from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { McpSchema, Tool, Toolkit } from "effect/ai";

import * as IssueService from "../../../issue/IssueService.ts";
import * as ThreadManagementService from "../../../orchestration-v2/ThreadManagementService.ts";
import * as TaskService from "../../../tasks/TaskService.ts";
import * as TeamWorkspaceService from "../../../team/TeamWorkspaceService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";

const TASK_WORKTREE =
  "Where the member works, in a git project: false in the project folder, for work that changes no files, such as a review, a question or research; true in a git worktree of its own, for code changes on a branch of their own or work that must check out another branch. Left out, a member gets a worktree of its own so code changes never run in the project folder; the manager follows the team's setting.";
const TaskWorktree = Schema.Boolean.annotate({ description: TASK_WORKTREE });

// The team chat runs in the web app: the call only records the message, and the web team chat
// posts it when the caller's turn ends, routes it to the members it @mentions, and sends the tasks
// it hands out to each member's session.
const TeamSendTool = Tool.make("team_send", {
  description:
    "In an agent team chat, post a message to the team chat, like a person in a group chat. Write @name (exactly as in the roster) for each member who should get it; each one mentioned is told, a free one right away and a busy one with its next turn. You may mention only members linked to you in the team's workflow (the manager may mention anyone, or @all for every member). Set `reply` to the id of the message you answer (shown as `#m…` in front of messages you receive) to quote it; leave it out for a new message. Send results, questions and blockers with it; no greetings or acknowledgements. Only what you send with it reaches the team chat, except the answer to a task handed to you: when you send nothing about it, your last message goes to whoever asked. It is also how work is handed out: a line `@name: what to do` gives that member a task, with the rest of the message as the brief they share, and `tasks` hands out board cards by number. One task per member at a time: never name a member twice, or one still working on a task; such a call is refused. Each member's reply comes back to you when its task is done, so you can hand out the next one then. Give each piece of work to one member; that is the normal case. Give the same work to several members only when the user asks for it, or when independent results really help (a hard problem where you will compare attempts and keep the best, or a second independent review of a risky change), and say why. Never hand the same check to several members to wait for or watch something. Outside a team chat it does nothing.",
  parameters: Schema.Struct({
    message: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(20_000)).annotate({
      description: "The message. @name each member who should get it.",
    }),
    reply: Schema.optional(
      Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(40)).annotate({
        description: "The id of the message this answers, such as `m4f2a9c`.",
      }),
    ),
    tasks: Schema.optional(
      Schema.Array(
        Schema.Struct({
          card: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 999_999 })).annotate({
            description: "The card's number on the team board (card #N).",
          }),
          to: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)).annotate({
            description: "The member who takes it, exactly as in the team roster.",
          }),
        }),
      )
        .check(Schema.isMinLength(1), Schema.isMaxLength(20))
        .annotate({
          description:
            "Board cards to hand out with this message, one member per card. Each member gets the card's own text (and the work so far, if someone stopped or returned it) with your message, and the card moves to Working. Refused if a card is not on the board or someone else holds it.",
        }),
    ),
    worktree: Schema.optional(
      Schema.Boolean.annotate({
        description: `For every task this message hands out. ${TASK_WORKTREE} Work that needs both kinds goes in two team_send calls.`,
      }),
    ),
  }),
  success: Schema.Struct({ message: Schema.String }),
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
    TeamWorkspaceService.TeamWorkspaceService,
  ],
})
  .annotate(Tool.Title, "Send a message to the team chat")
  // It changes nothing on disk, so read-only sandboxes and plan mode may use it.
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const QueuePosition = Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 999 }));

const TeamTaskReturnTool = Tool.make("team_task_return", {
  description:
    "Team manager only: take board cards back from the members holding them, for work that is still needed: the wrong member has it, it is stuck or keeps failing, or its text was wrong. This one call does every step; do not cancel first. When your turn ends a member still running on the card is stopped; the card stays in Working until that run has really ended, then goes to To do with the work so far and nobody on it. `task`, `to` and `position` say how it waits there. There it waits for you to hand it out with team_send `tasks` on a later turn. For work nobody should do any more, use team_cancel. The group sees your reason. Outside a team chat it does nothing.",
  parameters: Schema.Struct({
    cards: Schema.Array(
      Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 999_999 })).annotate({
        description: "A card's number on the team board (card #N).",
      }),
    ).check(Schema.isMinLength(1), Schema.isMaxLength(20)),
    reason: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(500)).annotate({
      description: "Why, in one sentence; the group sees it.",
    }),
    task: Schema.optional(
      Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(20_000)).annotate({
        description:
          "The card's new text, replacing the old one, when its text was wrong; one card per call then. Everything the next member needs. Left out, the text stays.",
      }),
    ),
    to: Schema.optional(
      Schema.Array(Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200))).annotate({
        description:
          "Who it is meant for, by roster name, shown on the card. It still waits for you to hand it out.",
      }),
    ),
    position: Schema.optional(QueuePosition).annotate({
      description: "Its number in To do, from 1 (next to go out). Left out, the end of the queue.",
    }),
  }),
  success: Schema.Struct({ message: Schema.String }),
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
    TeamWorkspaceService.TeamWorkspaceService,
  ],
})
  .annotate(Tool.Title, "Return team cards to To do")
  // It changes nothing on disk itself; the team chat stops the runs and moves the cards.
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamTaskStatusTool = Tool.make("team_task_status", {
  description:
    "Say where the team task handed to you stands, so its card on the board is right. Your card is Working from the moment you get it; call this once, right before your final answer. `done`: everything asked is finished and checked. `blocked`: you cannot go on until someone else does something (say what in `note`); the card goes to Needs you. `working`: it is not finished but this turn ends, such as while you wait for a build or for members you asked; the card stays in Working. Never mark `done` for work that is blocked, partial or unchecked. It does not replace your final answer, which is posted to the team chat.",
  parameters: Schema.Struct({
    status: Schema.Literals(["done", "blocked", "working"]),
    note: Schema.optional(
      Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(300)).annotate({
        description: "What blocks it or what is left, in one sentence; shown on the card.",
      }),
    ),
  }),
  success: Schema.Struct({ message: Schema.String }),
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
    TeamWorkspaceService.TeamWorkspaceService,
  ],
})
  .annotate(Tool.Title, "Mark your team task")
  // It changes nothing on disk itself; the team chat moves the card when the turn ends.
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamCancelTool = Tool.make("team_cancel", {
  description:
    "Team manager only: stop members that are working now (or wait for Continue after a stop), for work that is dropped: nobody should do it any more, two members do the same work, or the user asks you to stop them. For work that is still needed, use team_task_return instead: it stops the member too and puts the card back in To do. The runs end when your turn ends and the group sees your reason. Each cancelled card rests in Working as Stopped, with the work so far, until it is taken back or removed (team_queue_remove with `card #N`). It does not touch cards waiting in To do. Outside a team chat it does nothing.",
  parameters: Schema.Struct({
    members: Schema.Array(
      Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)).annotate({
        description: "The member's name, exactly as in the team roster. Not yourself.",
      }),
    ).check(Schema.isMinLength(1), Schema.isMaxLength(20)),
    reason: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(500)).annotate({
      description: "Why, in one sentence; the group sees it.",
    }),
  }),
  success: Schema.Struct({ message: Schema.String }),
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
    TeamWorkspaceService.TeamWorkspaceService,
  ],
})
  .annotate(Tool.Title, "Cancel a team member's run")
  // It changes nothing on disk itself; the team chat stops the runs.
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const queueDependencies = [
  McpInvocationContext.McpInvocationContext,
  ThreadManagementService.ThreadManagementService,
  TeamWorkspaceService.TeamWorkspaceService,
];

const QueueKey = Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(80)).annotate({
  description: "Your short name for the task, unique in the team's queue, e.g. `api-login`.",
});
const QueueTo = Schema.Array(
  Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)),
).annotate({
  description:
    "Who it is meant for, by roster name, shown on the card. It still waits until you hand it out (team_send `tasks: [{ card: N, to: name }]`) or the user does.",
});
const QueueExclude = Schema.Array(
  Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)),
).annotate({
  description:
    "Members who must not take it, by roster name, for 'anyone except ...'. A paused member never takes queued work either way.",
});
const QueueAfter = Schema.Array(QueueKey).annotate({
  description: "Keys of queued tasks that must be done first.",
});
const QueueTaskText = Schema.String.check(
  Schema.isMinLength(1),
  Schema.isMaxLength(20_000),
).annotate({
  description:
    "Everything the member needs: the goal, the details, and what done looks like. They see only this.",
});
const QueueReview = Schema.Boolean.annotate({
  description:
    "Wake you with its result before the work goes on, to check it. Otherwise results wake you only as the team's setting says.",
});
const QueueResult = Schema.Struct({ message: Schema.String });

const TeamQueueAddTool = Tool.make("team_queue_add", {
  description:
    "Team manager only: put the team's work on its board, in To do, one card per piece of work, each with everything a member needs. This is where team work starts: plan the cards first, then hand them out. The answer gives each card's number at once: use it in the same turn with one team_send `tasks: [{ card: N, to: name }]`. Without `to`, a card waits for you to hand it out. With `to`, the queue hands it out by itself whenever a matching member is free, in To do's order, once the cards it waits for are done. The member's reply comes back to you.",
  parameters: Schema.Struct({
    tasks: Schema.Array(
      Schema.Struct({
        key: QueueKey,
        task: QueueTaskText,
        to: Schema.optional(QueueTo),
        exclude: Schema.optional(QueueExclude),
        after: Schema.optional(QueueAfter),
        urgent: Schema.optional(Schema.Boolean).annotate({
          description: "Puts it on top of To do, so it goes out next.",
        }),
        review: Schema.optional(QueueReview),
        worktree: Schema.optional(TaskWorktree),
      }),
    ).check(Schema.isMinLength(1), Schema.isMaxLength(50)),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [...queueDependencies, IssueService.IssueService],
})
  .annotate(Tool.Title, "Queue team tasks")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenWithoutAutoHandout);

const TeamQueueEditTool = Tool.make("team_queue_edit", {
  description:
    "Team manager only: change a card still waiting in To do, by its key or `card #N`. Fields left out stay as they are. It goes out only when you hand it out with team_send. A card a member already took cannot be changed: take it back with team_task_return, which can also give it new text. Its place in To do changes with team_queue_move.",
  parameters: Schema.Struct({
    key: QueueKey,
    task: Schema.optional(QueueTaskText),
    to: Schema.optional(QueueTo),
    exclude: Schema.optional(QueueExclude),
    after: Schema.optional(QueueAfter),
    urgent: Schema.optional(Schema.Boolean).annotate({
      description: "true puts it on top of To do.",
    }),
    review: Schema.optional(QueueReview),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Change a queued team task")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamQueueMoveTool = Tool.make("team_queue_move", {
  description:
    "Team manager only: change the order of To do. Each card there has a number, 1 for the next to go out; this puts cards at a number, or before another card, and the others renumber themselves. Use it whenever the user or you want work done sooner or later.",
  parameters: Schema.Struct({
    cards: Schema.Array(
      Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 999_999 })).annotate({
        description: "A card's number on the team board (card #N).",
      }),
    )
      .check(Schema.isMinLength(1), Schema.isMaxLength(50))
      .annotate({ description: "The cards to move, in the order they should go out." }),
    position: Schema.optional(QueuePosition).annotate({
      description: "The first card's new number in To do, from 1. Left out, 1.",
    }),
    before: Schema.optional(
      Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 999_999 })),
    ).annotate({
      description: "Put them right before this card (card #N) instead of at a position.",
    }),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Reorder team cards in To do")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamQueueRemoveTool = Tool.make("team_queue_remove", {
  description:
    "Team manager only: take cards off the board for good, by key or `card #N`, whatever column they are in: waiting, finished, stopped or cancelled. Name them all in one call. A card a member is still working on is refused; stop it with team_cancel first. If one card cannot be removed, none are.",
  parameters: Schema.Struct({
    keys: Schema.Array(QueueKey).check(Schema.isMinLength(1), Schema.isMaxLength(50)),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Remove team cards")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamQueueSendTool = Tool.make("team_queue_send", {
  description:
    "Team manager only: give queued tasks to members next, each before anything else in the queue. List every task you hand out now in one call, never one call per task. Each starts as soon as its member is free (right away if it is). If one key cannot be sent, none are.",
  parameters: Schema.Struct({
    tasks: Schema.Array(
      Schema.Struct({
        key: QueueKey,
        to: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)).annotate({
          description: "The member's name, exactly as in the team roster.",
        }),
      }),
    ).check(Schema.isMinLength(1), Schema.isMaxLength(50)),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Give queued team tasks to members next")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenWithoutAutoHandout);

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
  instructions: Schema.optional(Schema.String),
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
  card: Schema.optional(Schema.Number),
  dependsOn: Schema.optional(Schema.Array(Schema.String)),
  expectedOutput: Schema.optional(Schema.String),
  parentTodoId: Schema.optional(Schema.String),
  queue: Schema.optional(
    Schema.Struct({
      groupId: Schema.String,
      key: Schema.String,
      pool: Schema.optional(Schema.Array(Schema.String)),
      after: Schema.optional(Schema.Array(Schema.String)),
      urgent: Schema.optional(Schema.Boolean),
      review: Schema.optional(Schema.Boolean),
      next: Schema.optional(Schema.Boolean),
    }),
  ),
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
  workflowNodeIds: Schema.optional(Schema.Record(Schema.String, Schema.String)),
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
    "The calling team member's canonical picture of its team: members with roles, skills, harness/model and live status; workflow edges; whom the caller may work with; team tasks of every state, finished ones too, each with its card number, those waiting in To do in the order they go out; project to-dos; the workflow as Mermaid and its validation state. Managers get the full brief; members get their own context and allowed contacts. Omit `projectId`/`teamId` to use the calling thread's team.",
  parameters: Schema.Struct(teamTarget),
  success: TeamContextResult,
})
  .annotate(Tool.Title, "Read the team brief")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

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
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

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
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

export const TeamWorkflowApplyTool = Tool.make("t3_team_workflow_apply", {
  ...shared,
  description:
    "Manager only: validate and apply a Mermaid workflow to the team in one step. This replaces the team's links, and also sets each listed member's parent (who they report to), canvas position, and system prompt when the code carries a `%% prompt <member>: <text>` line; prompt changes replace what that member is told. Invalid code returns its issues and changes nothing. Valid code applies atomically; a retry does not duplicate edges. When the team requires approval, the workflow is stored as a proposal that shows the prompt and link changes for the user to approve. Your own turn never blocks it. While another member is running (or waits on an approval or question), the edit is refused with the names of the members still working and nothing changes: tell the user and try again after those runs, not in a loop.",
  parameters: Schema.Struct({
    ...teamTarget,
    mermaid: TrimmedNonEmptyString,
  }),
  success: TeamWorkflowApplyResult,
})
  .annotate(Tool.Title, "Apply a team workflow")
  .annotate(Tool.Destructive, true)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamRuleAddTool = Tool.make("team_rule_add", {
  ...shared,
  description:
    "Add a rule every member of your team follows from now on. Only when the user asks for something to be remembered or always done by the team; never on your own idea, and not for an instruction about the current task only. Write it as one short sentence that makes sense without the chat. The user sees it in the chat and can undo it.",
  parameters: Schema.Struct({
    rule: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(300)).annotate({
      description: "The rule, in the user's language, such as `Run the tests before saying done`.",
    }),
  }),
  success: Schema.Struct({ message: Schema.String }),
})
  .annotate(Tool.Title, "Add a team rule")
  // It changes nothing on disk; the team chat saves the rule when the turn ends.
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const ExistingRule = Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(300)).annotate({
  description: "The rule as it stands in your team's rules, word for word, without its number.",
});

const TeamRuleUpdateTool = Tool.make("team_rule_update", {
  ...shared,
  description:
    "Change the wording of one of your team's rules, for every member. Only when the user corrects or changes a rule; never on your own idea. When the user corrects a rule, change it here instead of adding a second rule that contradicts it. The user sees the change in the chat and can undo it.",
  parameters: Schema.Struct({
    rule: ExistingRule,
    newRule: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(300)).annotate({
      description: "What the rule says from now on: one short sentence, in the user's language.",
    }),
  }),
  success: Schema.Struct({ message: Schema.String }),
})
  .annotate(Tool.Title, "Change a team rule")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamRuleRemoveTool = Tool.make("team_rule_remove", {
  ...shared,
  description:
    "Take rules off your team's list, for every member. Only when the user asks to drop or forget them; never on your own idea. The user sees it in the chat and can undo it.",
  parameters: Schema.Struct({
    rules: Schema.Array(ExistingRule).check(Schema.isMinLength(1), Schema.isMaxLength(20)),
  }),
  success: Schema.Struct({ message: Schema.String }),
})
  .annotate(Tool.Title, "Remove team rules")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

const TeamRuleReadTool = Tool.make("team_rule_read", {
  ...shared,
  description:
    "Read one of the team's rule files in full. The files are listed with your team's rules; read one before work it covers.",
  parameters: Schema.Struct({
    file: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)).annotate({
      description: "The file's name, exactly as listed.",
    }),
  }),
  success: Schema.Struct({ name: Schema.String, content: Schema.String }),
})
  .annotate(Tool.Title, "Read a team rule file")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenOutsideTeams);

export const TeamToolkit = Toolkit.make(
  TeamRuleAddTool,
  TeamRuleUpdateTool,
  TeamRuleRemoveTool,
  TeamRuleReadTool,
  TeamSendTool,
  TeamCancelTool,
  TeamTaskReturnTool,
  TeamTaskStatusTool,
  TeamQueueAddTool,
  TeamQueueEditTool,
  TeamQueueMoveTool,
  TeamQueueRemoveTool,
  TeamQueueSendTool,
  TeamContextTool,
  TeamPlanTasksTool,
  TeamWorkflowDesignTool,
  TeamWorkflowApplyTool,
);
