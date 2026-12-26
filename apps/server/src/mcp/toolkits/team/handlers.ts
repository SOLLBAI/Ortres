import { OrchestratorMcpFailure, type ProjectId, type TaskListResult } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";

import { findTeamMessageByRef, isCancelOnlyTask, teamSendLineTasks } from "@ortres/shared/teamWork";

import * as IssueService from "../../../issue/IssueService.ts";
import * as TaskService from "../../../tasks/TaskService.ts";
import { quotedIssueReferences, quotedTitleMatches } from "../../../team/issueReferences.ts";
import { liveWorkingMemberIds, withoutMember } from "../../../team/teamLiveWork.ts";
import * as TeamWorkspaceService from "../../../team/TeamWorkspaceService.ts";
import {
  addTasksToDocument,
  applyWorkflowPreview,
  buildBrief,
  buildMemberBrief,
  handoffDuplicateRefusal,
  handoffRefusal,
  cancelRefusal,
  missingCardRefusal,
  runningHandoffTask,
  moveRefusal,
  numberNewCards,
  returnRefusal,
  unknownMemberRefusal,
  removeRefusal,
  ruleAddRefusal,
  ruleRemoveRefusal,
  ruleUpdateRefusal,
  handoffTargetRefusal,
  managerIdOf,
  memberForThread,
  parseTeamDocument,
  planTasks,
  previewWorkflow,
  queueKeyCheck,
  taskPlanProposal,
  teamWorkflowLockReason,
  upsertProposal,
  workflowFailureMessage,
  workflowProposal,
  type PromisedCards,
  type TeamDocument,
} from "../../../team/teamDocument.ts";
import * as McpToolAccess from "../../McpToolAccess.ts";
import { readCaller, unavailable } from "../../threadAccess.ts";
import { TeamToolkit } from "./tools.ts";

interface TeamTarget {
  readonly projectId?: ProjectId | undefined;
  readonly teamId?: string | undefined;
}

interface PlanTaskInput {
  readonly key: string;
  readonly title: string;
  readonly description?: string | undefined;
  readonly assigneeId: string;
  readonly priority: "low" | "medium" | "high" | "critical";
  readonly expectedOutput?: string | undefined;
  readonly dependsOn?: ReadonlyArray<string> | undefined;
  readonly parentTodoId?: string | undefined;
}

interface PlanInput extends TeamTarget {
  readonly goal: string;
  readonly tasks: ReadonlyArray<PlanTaskInput>;
}

interface WorkflowInput extends TeamTarget {
  readonly mermaid: string;
}

const invalid = (message: string) =>
  new OrchestratorMcpFailure({ code: "invalid_request", message });

const permissionDenied = () =>
  new OrchestratorMcpFailure({
    code: "capability_denied",
    message:
      "Only the team's manager may plan tasks or change its workflow. Members may read their own team context.",
  });

/**
 * Cards promised to each team's manager, by project and team. In memory: the team chat makes them
 * when the turn ends, and a promise lost to a restart only means the call is made again.
 */
export const PromisedTeamCards = Context.Reference<Map<string, PromisedCards>>(
  "t3/mcp/promisedTeamCards",
  { defaultValue: () => new Map() },
);

const promisedCards = Effect.fn("team.promisedCards")(function* (
  projectId: ProjectId,
  groupId: string,
) {
  const all = yield* PromisedTeamCards;
  const key = `${projectId}:${groupId}`;
  const cards = all.get(key) ?? new Map<number, string>();
  all.set(key, cards);
  return cards;
});

const now = Effect.map(DateTime.now, DateTime.formatIso);

/** Reads the calling thread's team, or the named team when the caller belongs to it. */
const loadTeam = Effect.fn("team.loadTeam")(function* (input: TeamTarget) {
  const caller = yield* readCaller();
  if (caller.caller === undefined) {
    return yield* invalid("Team tools run inside a team member's Ortres session.");
  }
  const projectId = input.projectId ?? caller.caller.projectId;
  const store = yield* TeamWorkspaceService.TeamWorkspaceService;
  const result = yield* store.get({ projectId }).pipe(Effect.mapError(() => unavailable()));
  const doc = parseTeamDocument(result.state);
  if (doc === null) return yield* invalid("This project has no team workspace yet.");
  const member = memberForThread(doc, caller.caller.id);
  if (member === null) return yield* invalid("This session is not a member of a team.");
  if (input.teamId !== undefined && input.teamId !== member.group.id) {
    return yield* invalid("This session is not a member of that team.");
  }
  const managerId = managerIdOf(member.group);
  if (managerId === null || managerId === "") {
    return yield* invalid("This team has no manager.");
  }
  return {
    projectId,
    doc,
    group: member.group,
    memberId: member.agent.id,
    callerThreadId: caller.caller.id,
    managerId,
    revision: result.revision ?? result.updatedAt ?? undefined,
  };
});

const saveTeam = Effect.fn("team.saveTeam")(function* (
  projectId: ProjectId,
  doc: TeamDocument,
  revision: string | undefined,
) {
  const store = yield* TeamWorkspaceService.TeamWorkspaceService;
  // @effect-diagnostics-next-line globalJsonInEffect:off - the document is already opaque JSON.
  const state = JSON.stringify(doc);
  yield* store
    .save({ projectId, state, ...(revision === undefined ? {} : { revision }) })
    .pipe(Effect.mapError(() => unavailable()));
});

const summarizeProposals = (doc: TeamDocument) =>
  (doc.proposals ?? []).map((proposal) => ({
    id: proposal.id,
    kind: proposal.kind,
    summary: proposal.summary,
    createdAt: proposal.createdAt,
    createdBy: proposal.createdBy,
  }));

const teamTodos = Effect.fn("team.teamTodos")(function* (projectId: ProjectId, teamId: string) {
  const tasks = yield* TaskService.TaskService;
  const result = yield* tasks
    .list({ projectId, teamId })
    .pipe(Effect.orElseSucceed((): TaskListResult => ({ tasks: [] })));
  return result.tasks.map((task) => ({
    id: task.id,
    title: task.title,
    status: task.status,
    ...(task.parentTaskId === undefined ? {} : { parentTodoId: task.parentTaskId }),
  }));
});

const context = Effect.fn("team.context")(function* (input: TeamTarget) {
  const loaded = yield* loadTeam(input);
  const todos = yield* teamTodos(loaded.projectId, loaded.group.id);
  if (loaded.memberId === loaded.managerId) {
    const brief = buildBrief({ doc: loaded.doc, group: loaded.group, todos });
    return {
      role: "manager" as const,
      ...brief,
      managerId: brief.team.managerId,
      proposals: summarizeProposals(loaded.doc),
    };
  }
  const own = buildMemberBrief({
    doc: loaded.doc,
    group: loaded.group,
    memberId: loaded.memberId,
  });
  if (own === null) return yield* invalid("This session is not a member of a team.");
  return { role: "member" as const, ...own, managerId: loaded.managerId };
});

const plan = Effect.fn("team.plan")(function* (input: PlanInput) {
  const loaded = yield* loadTeam(input);
  if (loaded.memberId !== loaded.managerId) return yield* permissionDenied();
  const at = yield* now;
  const planned = planTasks({
    doc: loaded.doc,
    group: loaded.group,
    callerMemberId: loaded.memberId,
    goal: input.goal,
    plan: input.tasks.map((task) => ({
      key: task.key,
      title: task.title,
      assigneeId: task.assigneeId,
      priority: task.priority,
      ...(task.description === undefined ? {} : { description: task.description }),
      ...(task.expectedOutput === undefined ? {} : { expectedOutput: task.expectedOutput }),
      ...(task.dependsOn === undefined ? {} : { dependsOn: task.dependsOn }),
      ...(task.parentTodoId === undefined ? {} : { parentTodoId: task.parentTodoId }),
    })),
    at,
  });
  if (!planned.ok) {
    return yield* invalid(planned.issues.map((issue) => issue.message).join(" "));
  }
  if (loaded.group.requireApproval === true) {
    if (planned.tasks.length === 0) {
      return { status: "unchanged" as const, taskIds: [], summary: planned.summary };
    }
    const proposal = taskPlanProposal({
      group: loaded.group,
      managerId: loaded.managerId,
      goal: input.goal,
      tasks: planned.tasks,
      signature: planned.signature,
      at,
    });
    const { doc } = upsertProposal(loaded.doc, proposal, at);
    yield* saveTeam(loaded.projectId, doc, loaded.revision);
    return {
      status: "pending_approval" as const,
      taskIds: [] as ReadonlyArray<string>,
      summary: proposal.summary,
      proposalId: proposal.id,
    };
  }
  if (planned.tasks.length === 0) {
    return { status: "unchanged" as const, taskIds: [], summary: planned.summary };
  }
  const next = addTasksToDocument(loaded.doc, planned.tasks, at);
  yield* saveTeam(loaded.projectId, next, loaded.revision);
  return {
    status: "created" as const,
    taskIds: planned.tasks.map((task) => task.id),
    summary: planned.summary,
  };
});

const design = Effect.fn("team.design")(function* (input: WorkflowInput) {
  const loaded = yield* loadTeam(input);
  if (loaded.memberId !== loaded.managerId) return yield* permissionDenied();
  const preview = previewWorkflow({
    doc: loaded.doc,
    group: loaded.group,
    source: input.mermaid,
  });
  return {
    ok: preview.ok,
    issues: preview.issues,
    warnings: preview.warnings,
    mermaid: preview.mermaid,
    edges: preview.edges.map((edge) => ({
      id: edge.id,
      source: edge.source,
      target: edge.target,
      kind: edge.kind,
      condition: edge.condition,
      ...(edge.maxLoops === undefined ? {} : { maxLoops: edge.maxLoops }),
    })),
    members: loaded.doc.agents
      .filter((agent) => agent.groupId === loaded.group.id)
      .map((agent) => ({ id: agent.id, name: agent.name })),
  };
});

const apply = Effect.fn("team.apply")(function* (input: WorkflowInput) {
  const loaded = yield* loadTeam(input);
  if (loaded.memberId !== loaded.managerId) return yield* permissionDenied();
  const liveWorking = yield* liveWorkingMemberIds(
    loaded.doc,
    loaded.group.id,
    loaded.callerThreadId,
  );
  // The manager can only call this inside its own turn, so its own run never locks the team;
  // any other member still working does.
  const lock = teamWorkflowLockReason(
    withoutMember(loaded.doc, loaded.managerId),
    loaded.group.id,
    liveWorking,
  );
  if (lock !== null) return yield* invalid(lock);
  const preview = previewWorkflow({
    doc: loaded.doc,
    group: loaded.group,
    source: input.mermaid,
  });
  if (!preview.ok) return yield* invalid(workflowFailureMessage(preview));
  const at = yield* now;
  if (loaded.group.requireApproval === true) {
    const proposal = workflowProposal({
      group: loaded.group,
      managerId: loaded.managerId,
      members: loaded.doc.agents.filter((agent) => agent.groupId === loaded.group.id),
      preview,
      at,
    });
    const { doc } = upsertProposal(loaded.doc, proposal, at);
    yield* saveTeam(loaded.projectId, doc, loaded.revision);
    return {
      status: "pending_approval" as const,
      summary: proposal.summary,
      proposalId: proposal.id,
      issues: preview.issues,
      warnings: preview.warnings,
      mermaid: preview.mermaid,
    };
  }
  const memberIds = new Set(
    loaded.doc.agents.filter((agent) => agent.groupId === loaded.group.id).map((agent) => agent.id),
  );
  /** Everything a link carries, so a changed condition or loop cap counts as a change. */
  const edgeKey = (edge: {
    readonly source: string;
    readonly target: string;
    readonly kind: string;
    readonly condition: string;
    readonly maxLoops?: number;
  }) => `${edge.source}>${edge.target}>${edge.kind}>${edge.condition}>${edge.maxLoops ?? ""}`;
  const currentEdges = loaded.doc.edges
    .filter((edge) => memberIds.has(edge.source) && memberIds.has(edge.target))
    .map(edgeKey)
    .sort();
  const nextEdges = preview.edges.map(edgeKey).sort();
  const edgesMatch =
    currentEdges.length === nextEdges.length &&
    currentEdges.every((key, index) => key === nextEdges[index]);
  const membersMatch = preview.agents.every((next) => {
    const current = loaded.doc.agents.find((agent) => agent.id === next.id);
    return (
      current !== undefined &&
      current.parentId === next.parentId &&
      current.x === next.x &&
      current.y === next.y &&
      (next.instructions === undefined || current.instructions === next.instructions)
    );
  });
  if (edgesMatch && membersMatch) {
    return {
      status: "unchanged" as const,
      summary: "The workflow already matches that code.",
      issues: preview.issues,
      warnings: preview.warnings,
      mermaid: preview.mermaid,
    };
  }
  const next = applyWorkflowPreview(loaded.doc, loaded.group, preview, at);
  yield* saveTeam(loaded.projectId, next, loaded.revision);
  const promptCount = preview.agents.filter(
    (agent) =>
      agent.instructions !== undefined &&
      loaded.doc.agents.find((member) => member.id === agent.id)?.instructions !==
        agent.instructions,
  ).length;
  return {
    status: "applied" as const,
    summary: `Workflow applied: ${preview.edges.length} links, ${preview.agents.length} members placed${promptCount === 0 ? "" : `, ${promptCount} member prompt${promptCount === 1 ? "" : "s"} set`}.`,
    issues: preview.issues,
    warnings: preview.warnings,
    mermaid: preview.mermaid,
  };
});

// The team chat applies queue changes when the manager's turn ends, as it does hand-offs.
const queued = (what: string) =>
  `${what} when your turn ends. Cards in To do wait there until you hand them out with team_send \`tasks\`, or the user does.`;

/** The same rule the web enforces: only the team's manager may change its queue. */
const queueRefusal = Effect.fn("team.queueRefusal")(function* () {
  return yield* Effect.gen(function* () {
    const caller = yield* readCaller();
    if (caller.caller === undefined) return "Only the team manager can queue tasks.";
    const store = yield* TeamWorkspaceService.TeamWorkspaceService;
    const result = yield* store.get({ projectId: caller.caller.projectId });
    const doc = parseTeamDocument(result.state);
    if (doc === null) return "Only the team manager can queue tasks.";
    const member = memberForThread(doc, caller.caller.id);
    if (member === null || managerIdOf(member.group) !== member.agent.id) {
      return "Only the team manager can queue tasks.";
    }
    return null;
  }).pipe(Effect.orElseSucceed(() => "Only the team manager can queue tasks."));
});

/** The manager's team, for calls that check cards; the failure says why the call did nothing. */
const managerTeam = Effect.fn("team.managerTeam")(function* () {
  const refusal = yield* queueRefusal();
  if (refusal !== null) return yield* invalid(refusal);
  const { projectId, doc, group } = yield* loadTeam({});
  return { doc, group, promised: yield* promisedCards(projectId, group.id) };
});

const queueAdd = Effect.fn("team.queueAdd")(function* (input: {
  readonly tasks: ReadonlyArray<{
    readonly key: string;
    readonly task: string;
    readonly to?: ReadonlyArray<string> | undefined;
  }>;
}) {
  const { doc, group, promised } = yield* managerTeam();
  const tasks = input.tasks.map((entry) => ({ to: entry.to?.join(", "), task: entry.task }));
  const cancelOnly = tasks.find((entry) => isCancelOnlyTask(entry.task));
  if (cancelOnly !== undefined) {
    return yield* invalid(
      `Not queued: "${cancelOnly.task}" only cancels or stops work, so queuing it would hand a member a task that tells them to stop. Nothing was queued. To stop a run now, use team_cancel; to drop a waiting entry, use team_queue_remove. Queue only new work.`,
    );
  }
  const mixUp = yield* issueMixUpRefusal(tasks).pipe(Effect.orElseSucceed(() => null));
  if (mixUp !== null) return yield* invalid(mixUp);
  const numbered = numberNewCards(doc, group, promised, input.tasks);
  if (numbered.refusal !== null) return yield* invalid(numbered.refusal);
  return {
    message: `${numbered.text} You can use these numbers now, in this same turn. ${queued("They go in To do")}`,
  };
});

const queueMove = Effect.fn("team.queueMove")(function* (input: {
  readonly cards: ReadonlyArray<number>;
  readonly position?: number | undefined;
  readonly before?: number | undefined;
}) {
  const { doc, group, promised } = yield* managerTeam();
  if (input.position !== undefined && input.before !== undefined) {
    return yield* invalid("Nothing was moved: give `position` or `before`, not both.");
  }
  if (input.before !== undefined && input.cards.includes(input.before)) {
    return yield* invalid("Nothing was moved: a card cannot go before itself.");
  }
  const refusal = moveRefusal(
    doc,
    group,
    input.before === undefined ? input.cards : [...input.cards, input.before],
    promised,
  );
  if (refusal !== null) return yield* invalid(refusal);
  const cards = input.cards.map((card) => `card #${card}`).join(", ");
  const place =
    input.before === undefined
      ? `to number ${input.position ?? 1} in To do`
      : `before card #${input.before}`;
  return {
    message: `${cards} ${input.cards.length === 1 ? "moves" : "move"} ${place} when your turn ends; the other cards renumber themselves.`,
  };
});

/**
 * team_queue_edit and team_queue_send name waiting tasks by key. A key a member already took
 * changes nothing in the team chat, so the whole call is refused instead of answering that it will
 * go out (the team chat applies all of a call or none of it); a send to a member the queue holds
 * after a failure says the task waits (queueKeyCheck).
 */
const keyedQueue =
  <A>(
    describe: (input: A) => string,
    entriesOf: (input: A) => ReadonlyArray<{ readonly key: string; readonly sendTo?: string }>,
  ) =>
  (input: A) =>
    Effect.gen(function* () {
      const refusal = yield* queueRefusal();
      if (refusal !== null) return yield* invalid(refusal);
      const checks = yield* Effect.gen(function* () {
        const caller = yield* readCaller();
        if (caller.caller === undefined) return [];
        const store = yield* TeamWorkspaceService.TeamWorkspaceService;
        const result = yield* store.get({ projectId: caller.caller.projectId });
        const doc = parseTeamDocument(result.state);
        const member = doc === null ? null : memberForThread(doc, caller.caller.id);
        if (doc === null || member === null) return [];
        return entriesOf(input).map((entry) =>
          queueKeyCheck(doc, member.group, entry.key, entry.sendTo),
        );
      }).pipe(Effect.orElseSucceed(() => []));
      const refusals = checks.flatMap((check) => check.refusal ?? []);
      if (refusals.length > 0) return yield* invalid(refusals.join("\n"));
      const warnings = checks.flatMap((check) => check.warning ?? []);
      return { message: [queued(describe(input)), ...warnings].join(" ") };
    });

/**
 * Hand-offs are sent by the team chat as soon as their tool call completes; past the team's
 * hand-off limit it sends none, so the caller is told now instead of reporting work that never
 * went out.
 */
/**
 * A refusal when a task names an issue number with a title that belongs to another issue, read
 * from the project's tracker. Nothing is refused when the tracker cannot be read.
 */
const issueMixUpRefusal = Effect.fn("team.issueMixUpRefusal")(function* (
  tasks: ReadonlyArray<{ readonly to?: string | undefined; readonly task: string }>,
) {
  const issues = yield* Effect.serviceOption(IssueService.IssueService);
  if (Option.isNone(issues)) return null;
  const caller = yield* readCaller();
  if (caller.caller === undefined) return null;
  const projectId = caller.caller.projectId;
  const titleOf = Effect.fn("team.issueTitle")(
    function* (key: string) {
      const scope = yield* issues.value.projectScope(projectId, { key });
      const detail = yield* issues.value.detail({ ...scope, key });
      return detail.title as string | null;
    },
    Effect.timeout("10 seconds"),
    Effect.orElseSucceed(() => null),
  );
  const titles = new Map<string, string | null>();
  for (const entry of tasks) {
    for (const reference of quotedIssueReferences(entry.task)) {
      if (!titles.has(reference.key)) titles.set(reference.key, yield* titleOf(reference.key));
      const actual = titles.get(reference.key);
      if (actual === null || actual === undefined) continue;
      if (quotedTitleMatches(reference.quotedTitle, actual)) continue;
      const who = entry.to === undefined || entry.to === "" ? "a task" : `the task for ${entry.to}`;
      return `Nothing in this call went out: ${who} names issue #${reference.key} as "${reference.quotedTitle}", but #${reference.key} is "${actual}". Read the issues you hand out (read_issue or list_issues) and give each task the number and title the tracker shows, written as #N: 'title', then call again. If that text is not meant as the title, put no quote right after the number.`;
    }
  }
  return null;
});

/**
 * Why tasks handed out with `tool` would not go out, or null when they would: the checks the
 * `@name:` lines and board cards of team_send share.
 */
const handoffCheck = Effect.fn("team.handoffCheck")(function* (
  tool: string,
  tasks: ReadonlyArray<{ readonly to: string; readonly task: string }>,
) {
  const refusal = yield* Effect.gen(function* () {
    const caller = yield* readCaller();
    if (caller.caller === undefined) {
      return `${tool} does nothing outside a team chat, and no tasks were queued.`;
    }
    const store = yield* TeamWorkspaceService.TeamWorkspaceService;
    const result = yield* store.get({ projectId: caller.caller.projectId });
    const doc = parseTeamDocument(result.state);
    if (doc === null) {
      return `This project has no team workspace, so ${tool} did nothing.`;
    }
    const member = memberForThread(doc, caller.caller.id);
    if (member === null) {
      return `This session is not a member of a team, so ${tool} did nothing.`;
    }
    return (
      handoffRefusal(doc, member.group, member.agent.id, caller.caller.id) ??
      handoffTargetRefusal(
        doc,
        member.group,
        member.agent.id,
        tasks.map((entry) => entry.to),
      ) ??
      handoffDuplicateRefusal(doc, member.group, member.agent.id, tasks)
    );
  }).pipe(
    Effect.orElseSucceed(() => `${tool} did nothing because the team workspace could not be read.`),
  );
  if (refusal !== null) return refusal;
  return yield* issueMixUpRefusal(tasks).pipe(Effect.orElseSucceed(() => null));
});

const send = Effect.fn("team.send")(function* (input: {
  readonly message: string;
  readonly reply?: string | undefined;
  readonly tasks?: ReadonlyArray<{ readonly card: number; readonly to: string }> | undefined;
}) {
  const cardTasks = input.tasks ?? [];
  const refusal = yield* Effect.gen(function* () {
    const caller = yield* readCaller();
    if (caller.caller === undefined) return "team_send does nothing outside a team chat.";
    const store = yield* TeamWorkspaceService.TeamWorkspaceService;
    const result = yield* store.get({ projectId: caller.caller.projectId });
    const doc = parseTeamDocument(result.state);
    const member = doc === null ? null : memberForThread(doc, caller.caller.id);
    if (doc === null || member === null) {
      return "This session is not a member of a team, so team_send did nothing.";
    }
    const missing = missingCardRefusal(
      doc,
      member.group,
      "hand",
      cardTasks.map((entry) => entry.card),
      yield* promisedCards(caller.caller.projectId, member.group.id),
    );
    if (missing !== null) return missing;
    if (input.reply === undefined) return null;
    const raw = doc.messages?.[member.group.id];
    const messages = Array.isArray(raw)
      ? raw.filter(
          (entry): entry is { readonly id: string } =>
            typeof entry === "object" && entry !== null && typeof entry.id === "string",
        )
      : [];
    return findTeamMessageByRef(messages, input.reply) === null
      ? `Not sent: no message in this team chat has the id ${input.reply}. Copy the id shown in front of the message you answer, or leave \`reply\` out.`
      : null;
  }).pipe(
    Effect.orElseSucceed(
      () => "team_send did nothing because the team workspace could not be read.",
    ),
  );
  if (refusal !== null) return yield* invalid(refusal);
  // `@name: what to do` lines hand out work, with the rest of the message as a shared brief.
  // Board cards by number go out like `@name: card #N` lines, the message as their brief.
  const tasks = [
    ...teamSendLineTasks(input.message, cardTasks).tasks,
    ...cardTasks.map((entry) => ({ to: entry.to, task: `card #${entry.card}: ${input.message}` })),
  ];
  if (tasks.length > 0) {
    const taskRefusal = yield* handoffCheck("team_send", tasks);
    if (taskRefusal !== null) return yield* invalid(taskRefusal);
    return {
      message: `Posted when your turn ends; ${tasks.map((entry) => entry.to).join(", ")} each get their line as a task, with the rest of the message as its brief, and report back to you when done. End your turn unless you have something else for the user.`,
    };
  }
  return {
    message:
      "Posted to the team chat when your turn ends; every member you mentioned and may reach is told. End your turn unless you have more to do.",
  };
});

const taskReturn = Effect.fn("team.taskReturn")(function* (input: {
  readonly cards: ReadonlyArray<number>;
  readonly reason: string;
  readonly task?: string | undefined;
  readonly to?: ReadonlyArray<string> | undefined;
  readonly position?: number | undefined;
}) {
  if (input.task !== undefined && input.cards.length > 1) {
    return yield* invalid(
      "Nothing was returned: `task` replaces the text of one card, so return that card in a call of its own.",
    );
  }
  const refusal = yield* Effect.gen(function* () {
    const caller = yield* readCaller();
    if (caller.caller === undefined) return "team_task_return does nothing outside a team chat.";
    const store = yield* TeamWorkspaceService.TeamWorkspaceService;
    const result = yield* store.get({ projectId: caller.caller.projectId });
    const doc = parseTeamDocument(result.state);
    const member = doc === null ? null : memberForThread(doc, caller.caller.id);
    if (doc === null || member === null) {
      return "This session is not a member of a team, so team_task_return did nothing.";
    }
    return (
      returnRefusal(doc, member.group, member.agent.id, input.cards) ??
      unknownMemberRefusal(doc, member.group, input.to ?? [])
    );
  }).pipe(
    Effect.orElseSucceed(
      () => "team_task_return did nothing because the team workspace could not be read.",
    ),
  );
  if (refusal !== null) return yield* invalid(refusal);
  const cards = input.cards.map((card) => `card #${card}`).join(", ");
  const next = "There they wait for you: hand them out with team_send `tasks` on a later turn.";
  return {
    message: `${cards}: when your turn ends, anyone still running on them is stopped. A card stays in Working until its run has really ended, then goes to To do with the work so far${input.task === undefined ? "" : " and its new text"}. ${next}`,
  };
});

const taskStatus = Effect.fn("team.taskStatus")(function* (input: {
  readonly status: "done" | "blocked" | "working";
  readonly note?: string | undefined;
}) {
  const { doc, memberId } = yield* loadTeam({});
  if (runningHandoffTask(doc, memberId) === null) {
    return yield* invalid(
      "Nothing was marked: no team task is handed to you now. Just answer; your reply is posted to the team chat.",
    );
  }
  return {
    message: `Your card is marked ${input.status} when your turn ends. Now write your final answer.`,
  };
});

const cancel = Effect.fn("team.cancel")(function* (input: {
  readonly members: ReadonlyArray<string>;
  readonly reason: string;
}) {
  const refusal = yield* Effect.gen(function* () {
    const caller = yield* readCaller();
    if (caller.caller === undefined) return "team_cancel does nothing outside a team chat.";
    const store = yield* TeamWorkspaceService.TeamWorkspaceService;
    const result = yield* store.get({ projectId: caller.caller.projectId });
    const doc = parseTeamDocument(result.state);
    const member = doc === null ? null : memberForThread(doc, caller.caller.id);
    if (doc === null || member === null) {
      return "This session is not a member of a team, so team_cancel did nothing.";
    }
    return cancelRefusal(doc, member.group, member.agent.id, input.members);
  }).pipe(
    Effect.orElseSucceed(
      () => "team_cancel did nothing because the team workspace could not be read.",
    ),
  );
  if (refusal !== null) return yield* invalid(refusal);
  const names = input.members.join(", ");
  return {
    message: `${names}: their sessions are interrupted when your turn ends, and the group is told why. Their cards rest in Working as Stopped with the work so far, and nobody works on them. To have that work done after all, take the card back with team_task_return.`,
  };
});

/** Rules apply to every member, so any member the user asks may add one; the web saves it. */
const ruleAdd = Effect.fn("team.ruleAdd")(function* (input: { readonly rule: string }) {
  const { group } = yield* loadTeam({});
  const refusal = ruleAddRefusal(group, input.rule);
  if (refusal !== null) return yield* invalid(refusal);
  return {
    message:
      "Added to the team's rules when your turn ends; every member gets it with their next message. The chat shows the user the rule with Undo.",
  };
});

const ruleUpdate = Effect.fn("team.ruleUpdate")(function* (input: {
  readonly rule: string;
  readonly newRule: string;
}) {
  const { group } = yield* loadTeam({});
  const refusal = ruleUpdateRefusal(group, input.rule, input.newRule);
  if (refusal !== null) return yield* invalid(refusal);
  return {
    message:
      "The rule changes when your turn ends; every member gets it with their next message. The chat shows the user the change with Undo.",
  };
});

const ruleRemove = Effect.fn("team.ruleRemove")(function* (input: {
  readonly rules: ReadonlyArray<string>;
}) {
  const { group } = yield* loadTeam({});
  const refusal = ruleRemoveRefusal(group, input.rules);
  if (refusal !== null) return yield* invalid(refusal);
  return {
    message: `${input.rules.length} rule(s) leave the team's list when your turn ends. The chat shows the user what was removed, with Undo.`,
  };
});

const queueRemove = Effect.fn("team.queueRemove")(function* (input: {
  readonly keys: ReadonlyArray<string>;
}) {
  const { doc, group, promised } = yield* managerTeam();
  const refusal = removeRefusal(doc, group, input.keys, promised);
  if (refusal !== null) return yield* invalid(refusal);
  return { message: `${input.keys.length} card(s) leave the board when your turn ends.` };
});

const ruleRead = Effect.fn("team.ruleRead")(function* (input: { readonly file: string }) {
  const { group } = yield* loadTeam({});
  const files = group.ruleFiles ?? [];
  const wanted = input.file.trim().toLowerCase();
  const file = files.find((candidate) => candidate.name.toLowerCase() === wanted);
  if (file === undefined) {
    return yield* invalid(
      files.length === 0
        ? "This team has no rule files."
        : `No rule file has that name. The team has: ${files.map((entry) => entry.name).join(", ")}.`,
    );
  }
  return { name: file.name, content: file.content };
});

const handlers = {
  team_rule_add: McpToolAccess.actsAsCaller(ruleAdd),
  team_rule_update: McpToolAccess.actsAsCaller(ruleUpdate),
  team_rule_remove: McpToolAccess.actsAsCaller(ruleRemove),
  team_rule_read: McpToolAccess.readsAsCaller(ruleRead),
  team_send: McpToolAccess.actsAsCaller(send),
  team_cancel: McpToolAccess.actsAsCaller(cancel),
  team_task_return: McpToolAccess.actsAsCaller(taskReturn),
  team_task_status: McpToolAccess.actsAsCaller(taskStatus),
  team_queue_add: McpToolAccess.actsAsCaller(queueAdd),
  team_queue_move: McpToolAccess.actsAsCaller(queueMove),
  team_queue_edit: McpToolAccess.actsAsCaller(
    keyedQueue(
      (input: { readonly key: string }) => `"${input.key}" changes`,
      (input) => [{ key: input.key }],
    ),
  ),
  team_queue_remove: McpToolAccess.actsAsCaller(queueRemove),
  team_queue_send: McpToolAccess.actsAsCaller(
    keyedQueue(
      (input: { readonly tasks: ReadonlyArray<{ readonly key: string; readonly to: string }> }) =>
        input.tasks.map((entry) => `"${entry.key}" goes to ${entry.to} next`).join("; "),
      (input) => input.tasks.map((entry) => ({ key: entry.key, sendTo: entry.to })),
    ),
  ),
  t3_team_context: McpToolAccess.readsAsCaller(context),
  t3_team_plan_tasks: McpToolAccess.actsAsCaller(plan),
  t3_team_workflow_design: McpToolAccess.readsAsCaller(design),
  t3_team_workflow_apply: McpToolAccess.actsAsCaller(apply),
} satisfies McpToolAccess.Handlers<typeof TeamToolkit.tools>;

export const layer = McpToolAccess.toLayer(TeamToolkit, handlers);
