import { decodeOptions, msg } from "gt-react";

import { ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE } from "@ortres/contracts";

import { membersLinkedInWorkflow } from "@ortres/shared/teamPlanning";
import {
  findTeamMessageByRef,
  namesOtherWork,
  teamMessageRef,
  teamSendLineTasks,
  teamSendTasks,
} from "@ortres/shared/teamWork";
import {
  memberHasWorkOut,
  memberHeldAfterFailure,
  sameTeamWork,
  teamMemberModelKey,
} from "@ortres/shared/teamWork";

import { m } from "~/i18n/messages";

import { deputyInstructions } from "./deputyPolicy";
import { managerSettings } from "./managerPackage";
import { startAgents } from "./orchestration";
import {
  QUEUE_TOOL,
  applyQueueOps,
  isWaitingInQueue,
  latestTaskOf,
  queueSummary,
  runningWorkOwner,
  runQueueOps,
  type QueueOp,
} from "./taskQueue";
import {
  HELD_STOP_NOTICE,
  NO_REPORT_FAILURE,
  failureKey,
  providerOutOfBalance,
  providerOutOfCapacity,
  releaseBackupModel,
  type RunFailure,
} from "./stoppedRecovery";
import { retireSession } from "./retiredSessions";
import { takePoolCards } from "./taskCards";
import { CANCEL_TOOL, runCancels, type TeamCancel } from "./teamCancel";
import { RETURN_TOOL, runReturns, type TeamReturn } from "./teamReturn";
import { runTaskMark, type TeamTaskMark } from "./teamTaskMark";
import {
  RULE_CHANGE_TOOL,
  runRules,
  teamUserRulesKey,
  teamUserRulesText,
  type TeamRuleChange,
} from "./teamUserRules";
import { mentionedMemberIds } from "./teamChatMentions";
import { MENTION_ALL, SEND_TOOL, runSends, type TeamSend } from "./teamSend";
import { isGroupDeleted } from "./teamDeletion";
import { shortToolName } from "./teamToolName";
import {
  applyMermaidWorkflow,
  extractMermaidBlock,
  parseMermaidWorkflow,
  workflowToMermaid,
} from "./workflowMermaid";
import type {
  AgentsWorkspaceState,
  DeputyDecisionPolicy,
  WorkspaceAgent,
  WorkspaceEdge,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceMessage,
  WorkspaceTask,
} from "./types";

/**
 * True when an agent with a live session is now set to a different provider. The next turn must
 * start a new session, since a thread cannot change provider mid-session.
 */
export function providerChangedForSession(
  agent: Pick<WorkspaceAgent, "threadId" | "providerInstanceId" | "sessionProviderInstanceId">,
): boolean {
  return (
    agent.threadId !== undefined &&
    agent.sessionProviderInstanceId !== undefined &&
    agent.sessionProviderInstanceId !== agent.providerInstanceId
  );
}

/**
 * Delivers a group request to exactly one member and starts its working session. The user's
 * message is the only thing added to the group channel here; the agent's work (events, task
 * progress) stays out of it until the single final answer is posted.
 */
export function startGroupRequest(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    readonly agentId: string;
    readonly text: string;
    readonly requestId: string;
    readonly at: string;
    /** The harness session the request goes to; absent runs the old simulation. */
    readonly threadId?: string;
    /** `threadId` is a new session that replaces the agent's old one. */
    readonly newSession?: boolean;
    readonly turnMessageId?: string;
    /**
     * Set when the deputy hands this work out rather than the user asking: the hand-off shows in
     * the chat as the deputy's task card, and the deputy's queued task for the member is the one
     * that runs.
     */
    readonly handoff?: { readonly fromAgentId: string; readonly taskId: string };
    /**
     * Messages already in the chat that this request sends together (see replyBatching); they
     * become the request instead of a new message. `requestId` is the last one's id.
     */
    readonly batchedMessageIds?: ReadonlyArray<string>;
    /** Hand-offs between the user's message and this request. */
    readonly depth?: number;
    /** The manager's @mention started it (see WorkspaceGroupRequest.answersManager). */
    readonly answersManager?: boolean;
    /** The request's opening message stays in the session (results routed back to an agent). */
    readonly hidden?: boolean;
    /**
     * The hand-off this request carries on with, without a new hand-off message: an agent
     * reporting back on work it was asked for replies to whoever asked it.
     */
    readonly continuesTaskId?: string;
    /** A take-over turn: it must hand the stopped work on, not finish it itself. */
    readonly takeover?: boolean;
    /** A wake while members still work: an answer that does nothing stays out of the chat. */
    readonly statusWake?: boolean;
    /**
     * The failed task this request takes over: the task it creates is linked to it, so the
     * original shows done when this work finishes.
     */
    readonly supersedesTaskId?: string;
    /**
     * A failed hand-off the user told this member to carry on with: the task runs again, so the
     * reply goes back to whoever handed it out and finishing it completes it.
     */
    readonly resumesTaskId?: string;
    /** Tasks whose results this turn reports, so a final summary is not repeated. */
    readonly reportsTaskIds?: ReadonlyArray<string> | undefined;
  },
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === input.groupId);
  const agent = state.agents.find((candidate) => candidate.id === input.agentId);
  // A standalone agent chats in its own conversation, keyed by the agent id, with no team.
  const standalone = agent !== undefined && agent.groupId === null && input.groupId === agent.id;
  if (
    agent === undefined ||
    (!standalone &&
      (group === undefined || isGroupDeleted(group) || agent.groupId !== input.groupId))
  ) {
    return state;
  }

  // startAgents titles the task from currentTask, so claim the request before starting.
  const claimed: AgentsWorkspaceState = {
    ...state,
    agents: state.agents.map((candidate) => {
      if (candidate.id !== agent.id) return candidate;
      // Replies it was waiting to hear go into this turn's text (see repliesTurnText). A member
      // that starts work is not paused any more: a pause left on it would list it as "Paused by
      // the user" to the manager while it works, and keep the manager from handing it more.
      const { pendingReplies: _heard, pausedByUser: _paused, ...kept } = candidate;
      // A new session needs the team again, its own tag and its own worktree.
      const {
        sessionRosterKey: _roster,
        sessionTagged: _tagged,
        worktreeRemoved: _removed,
        ...fresh
      } = kept;
      // The session it leaves is kept as a past one, archived once nothing runs in it.
      const rest =
        input.newSession === true
          ? retireSession(fresh, {
              threadId: candidate.threadId === input.threadId ? undefined : candidate.threadId,
              task: candidate.currentTask,
              at: input.at,
            })
          : kept;
      return {
        ...rest,
        status: "idle" as const,
        progress: 0,
        currentTask: input.text,
        ...(input.threadId === undefined ? {} : { threadId: input.threadId }),
        // Remember which provider this session runs on, so a later switch starts a new one.
        sessionProviderInstanceId: candidate.providerInstanceId,
        // A final summary reports a round once; the ids are kept for late replies (see inboxTurn).
        ...(input.reportsTaskIds === undefined || input.reportsTaskIds.length === 0
          ? {}
          : {
              reportedTaskIds: [
                ...new Set([...(candidate.reportedTaskIds ?? []), ...input.reportsTaskIds]),
              ],
            }),
      };
    }),
    // startAgents adds a task unless one is running, so the handed-out task starts running here.
    tasks: state.tasks.map((task) =>
      task.id === (input.handoff?.taskId ?? input.resumesTaskId)
        ? {
            ...withoutCancel(task),
            status: "running" as const,
            finishedAt: null,
            // Tells another tab that this try is newer than the one it took off the board.
            ...(task.id === input.resumesTaskId ? { startedAt: input.at } : {}),
          }
        : task,
    ),
  };
  const resumed = withResumeNote(claimed, agent, input.resumesTaskId);
  const knownTaskIds = new Set(resumed.tasks.map((task) => task.id));
  const started = startAgents(resumed, [agent.id]);
  // A take-over request works under a task that points back at the one it replaces.
  const replaces = input.supersedesTaskId;
  const linked =
    replaces === undefined
      ? started
      : {
          ...started,
          tasks: started.tasks.map((task) =>
            !knownTaskIds.has(task.id) && task.agentId === agent.id
              ? { ...task, supersedes: replaces, takeover: true }
              : task,
          ),
        };
  const message: WorkspaceMessage =
    input.handoff === undefined
      ? {
          id: input.requestId,
          role: "user",
          text: input.text,
          at: input.at,
          recipientId: agent.id,
          requestId: input.requestId,
          visibility: input.hidden === true ? "session" : "group",
        }
      : {
          // The assigner's message to the member, like one person tagging another in a group.
          id: input.requestId,
          role: "agent",
          text: `@${agent.name} ${
            state.tasks.find((task) => task.id === input.handoff?.taskId)?.chatText ?? input.text
          }`,
          at: input.at,
          senderId: input.handoff.fromAgentId,
          recipientId: agent.id,
          requestId: input.requestId,
          visibility: "group",
        };
  const request: WorkspaceGroupRequest = {
    id: input.requestId,
    groupId: input.groupId,
    agentId: agent.id,
    messageId: input.requestId,
    text: input.text,
    status: "running",
    createdAt: input.at,
    ...(input.threadId === undefined ? {} : { threadId: input.threadId }),
    ...(input.turnMessageId === undefined ? {} : { turnMessageId: input.turnMessageId }),
    ...(input.handoff !== undefined
      ? { handoffTaskId: input.handoff.taskId }
      : (input.continuesTaskId ?? input.resumesTaskId) === undefined
        ? {}
        : { handoffTaskId: input.continuesTaskId ?? input.resumesTaskId }),
    ...(input.depth === undefined ? {} : { depth: input.depth }),
    ...(input.answersManager === true ? { answersManager: true } : {}),
    ...(input.takeover === true ? { takeover: true } : {}),
    ...(input.statusWake === true ? { statusWake: true } : {}),
  };
  const batched = new Set(input.batchedMessageIds ?? []);
  const log = linked.messages[input.groupId] ?? [];
  return {
    ...linked,
    messages: {
      ...linked.messages,
      [input.groupId]:
        batched.size === 0
          ? [...log, message]
          : log.map((existing) => {
              if (!batched.has(existing.id)) return existing;
              const { pending: _pending, ...sent } = existing;
              return { ...sent, recipientId: agent.id, requestId: input.requestId };
            }),
    },
    groupRequests: [...(linked.groupRequests ?? []), request],
    updatedAt: input.at,
  };
}

/** A task that runs again is not cancelled any more. */
function withoutCancel(task: WorkspaceTask): WorkspaceTask {
  const { cancelled: _cancelled, ...rest } = task;
  return rest;
}

/**
 * Tells whoever handed out a task that the user put its member back on it, so the take-over
 * it was sent does not give the same work to someone else.
 */
function withResumeNote(
  state: AgentsWorkspaceState,
  member: WorkspaceAgent,
  taskId: string | undefined,
): AgentsWorkspaceState {
  const task = taskId === undefined ? undefined : state.tasks.find((t) => t.id === taskId);
  if (task?.assignedBy === undefined) return state;
  const note = {
    fromName: member.name,
    text: resumedTaskText(task.title),
  };
  return {
    ...state,
    agents: state.agents.map((candidate) =>
      candidate.id === task.assignedBy
        ? { ...candidate, pendingReplies: [...(candidate.pendingReplies ?? []), note] }
        : candidate,
    ),
  };
}

function resumedTaskText(title: string): string {
  return [
    "[The user told me to carry on with this task myself, so do not hand it to anyone else; I will reply when it is done]",
    title,
  ].join("\n");
}

/** Whether the agent has a turn running in its session right now. */
export function isAgentBusy(
  state: Pick<AgentsWorkspaceState, "groupRequests">,
  agentId: string,
): boolean {
  return (state.groupRequests ?? []).some(
    (candidate) =>
      candidate.agentId === agentId &&
      candidate.status === "running" &&
      // A run stopped and held for Continue leaves its session idle: replies and new turns
      // still reach it, or a manager stopped once never hears its members again.
      candidate.interrupted === undefined,
  );
}

/**
 * The hand-off a user's message to a member carries on with: the member's latest task, when
 * someone handed it out and it failed or stopped without being finished by anyone else.
 */
export function resumableTask(
  state: Pick<AgentsWorkspaceState, "tasks">,
  agentId: string,
  /** The user's message: one that asks for other work leaves the stopped card alone. */
  message = "",
): WorkspaceTask | null {
  const latest = latestTaskOf(state.tasks, agentId);
  if (latest === undefined || latest.assignedBy === undefined || latest.assignedBy === agentId) {
    return null;
  }
  if (latest.status !== "failed" && latest.status !== "stopped") return null;
  if (namesOtherWork(message, latest)) return null;
  // A manager's take-over finishing did not do the work; only a member finishing it counts.
  const finishedElsewhere = state.tasks.some(
    (task) =>
      task.supersedes === latest.id && task.status === "completed" && task.takeover !== true,
  );
  return finishedElsewhere ? null : latest;
}

/**
 * A member's most recent request when it failed, so the user can run it again. A newer running
 * or answered request means the failure is no longer what the member is waiting on.
 */
export function failedRequestForAgent(
  state: Pick<AgentsWorkspaceState, "groupRequests">,
  agentId: string,
): WorkspaceGroupRequest | null {
  const latest = (state.groupRequests ?? [])
    .filter((request) => request.agentId === agentId)
    .at(-1);
  return latest?.status === "failed" ? latest : null;
}

/** A turn held back because its agent was busy, sent once that agent's run ends. */
export interface DeferredTurn {
  readonly groupId: string;
  readonly agentId: string;
  readonly text: string;
  readonly depth: number;
  readonly supersedesTaskId?: string;
}

/**
 * Turns held for a busy agent, as one take-over turn: the agent reads everything that happened
 * meanwhile together (its waiting replies are added when it is sent, see repliesTurnText).
 */
export function mergeDeferredTurns(turns: ReadonlyArray<DeferredTurn>): DeferredTurn | null {
  const first = turns[0];
  if (first === undefined) return null;
  const supersedesTaskId = turns.find(
    (turn) => turn.supersedesTaskId !== undefined,
  )?.supersedesTaskId;
  return {
    groupId: first.groupId,
    agentId: first.agentId,
    text: turns.map((turn) => turn.text).join("\n\n"),
    depth: Math.max(...turns.map((turn) => turn.depth)),
    ...(supersedesTaskId === undefined ? {} : { supersedesTaskId }),
  };
}

const FINAL_AGENT_STATUSES = new Set(["completed", "failed", "blocked"]);

/**
 * Posts the one final answer for each finished request. Idempotent per request: a second run (or a
 * reload followed by a late tick) finds the existing final message and only settles the ledger.
 */
export function finalizeGroupRequests(
  state: AgentsWorkspaceState,
  input: { readonly at: string; readonly newId: () => string },
): AgentsWorkspaceState {
  const requests = state.groupRequests ?? [];
  if (requests.length === 0) return state;
  const messages: Record<string, ReadonlyArray<WorkspaceMessage>> = { ...state.messages };
  let changed = false;
  const nextRequests = requests.map((request) => {
    // A request sent to a real session is settled by settleGroupRequest when the session answers.
    if (request.status !== "running" || request.threadId !== undefined) return request;
    const agent = state.agents.find((candidate) => candidate.id === request.agentId);
    if (agent === undefined || !FINAL_AGENT_STATUSES.has(agent.status)) return request;
    const succeeded = agent.status === "completed";
    const log = messages[request.groupId] ?? [];
    if (!log.some((message) => message.requestId === request.messageId && message.final === true)) {
      const final: WorkspaceMessage = {
        id: input.newId(),
        role: "agent",
        text: succeeded
          ? msg("Done: {task}", { task: request.text })
          : msg("Could not finish: {task}", { task: request.text }),
        at: input.at,
        senderId: request.agentId,
        recipientId: null,
        requestId: request.messageId,
        replyToId: request.messageId,
        visibility: "group",
        final: true,
      };
      messages[request.groupId] = [...log, final];
    }
    changed = true;
    return { ...request, status: succeeded ? ("done" as const) : ("failed" as const) };
  });
  if (!changed) return state;
  return { ...state, messages, groupRequests: nextRequests, updatedAt: input.at };
}

/**
 * What the group channel shows: the request itself and its one final answer. Messages from before
 * this contract (no request id) stay visible, so existing saved chats keep working.
 */
export function isGroupVisibleMessage(message: WorkspaceMessage): boolean {
  if (message.visibility === "session") return false;
  if (message.requestId === undefined) return true;
  // A request's opening message (the user's, or the deputy's hand-off) and its final answer.
  return message.role === "user" || message.final === true || message.id === message.requestId;
}

/**
 * The text to show for a workspace message. Replies the app writes itself are stored as `msg()`
 * strings (so they follow the UI language); those are resolved here. Anything else, such as what
 * the user typed, is shown as is so braces in it are never read as placeholders.
 */
export function workspaceMessageText(text: string): string {
  return typeof decodeOptions(text)?.$_source === "string" ? m(text) : text;
}

/**
 * The hand-offs in a reply's explicitly tagged hand-off blocks: a ```tasks (or ```task) block.
 * Each starts with an `@name: what to do` line (a leading "-" is fine; the name is read up to the
 * colon, so "Kilo Code 2" works) and runs on over the lines below it until the next `@name:` line,
 * so a task can carry its details and lists. Untagged fences are quoted content, never hand-offs.
 */
function taskLines(text: string): ReadonlyArray<{ readonly name: string; readonly title: string }> {
  const out: Array<{ name: string; first: string; rest: string[] }> = [];
  for (const block of text.matchAll(/```([^\n`]*)\n([\s\S]*?)```/g)) {
    const lang = block[1]!.trim().toLowerCase();
    if (lang !== "tasks" && lang !== "task") continue;
    let current: { name: string; first: string; rest: string[] } | null = null;
    for (const line of block[2]!.split(/\r?\n/)) {
      const match = /^\s*(?:[-*]\s*)?@([^:\n]+?)\s*:\s*(.*?)\s*$/.exec(line);
      if (match !== null && match[1]!.trim().length > 0) {
        current = { name: match[1]!.trim(), first: match[2]!, rest: [] };
        out.push(current);
      } else if (current !== null) {
        current.rest.push(line.trimEnd());
      }
    }
  }
  return out.flatMap((task) => {
    const details = task.rest.join("\n").trim();
    const title = [task.first.trim(), details].filter((part) => part.length > 0).join("\n");
    return title.length === 0 ? [] : [{ name: task.name, title }];
  });
}

const teamMemberKey = (name: string) => name.trim().replace(/^@/, "").trim().toLowerCase();

/** A task an agent handed out: a team_send `@name:` line or board card, or a ```tasks line. */
export interface TeamHandoff {
  readonly to: string;
  readonly task: string;
  /** Whether the task runs in a git worktree of its own; left out, the team's setting decides. */
  readonly worktree?: boolean;
  /** Why the server refused it, when it did ("Kilo Code 9 is already working on …"). */
  readonly reason?: string;
  /** Handed out with others under one shared brief (a team_send message), its parent card. */
  readonly batch?: WorkspaceTask["cardBatch"];
  /** The team_send call it came from, by its place in the turn. */
  readonly send?: number;
  /** What the chat shows for it when that call's first hand-off already shows the brief. */
  readonly chatText?: string;
}

/** What a hand-off carries from its call to the task it makes. */
type HandoffExtras = Pick<TeamHandoff, "worktree" | "batch" | "send" | "chatText">;

const handoffExtras = (from: HandoffExtras): HandoffExtras => ({
  ...(from.worktree === undefined ? {} : { worktree: from.worktree }),
  ...(from.batch === undefined ? {} : { batch: from.batch }),
  ...(from.send === undefined ? {} : { send: from.send }),
  ...(from.chatText === undefined ? {} : { chatText: from.chatText }),
});

/** The tool calls first, then any lines of a hand-off block (for harnesses without the tool). */
function handoffLines(
  text: string,
  handoffs: ReadonlyArray<TeamHandoff>,
): ReadonlyArray<{ readonly name: string; readonly title: string } & HandoffExtras> {
  return [
    ...handoffs.flatMap((handoff) => {
      const name = handoff.to.trim().replace(/^@/, "").trim();
      const title = handoff.task.trim();
      if (name.length === 0 || title.length === 0) return [];
      return [{ name, title, ...handoffExtras(handoff) }];
    }),
    ...taskLines(text),
  ];
}

/**
 * The tasks a deputy hands out: one `@name: what to do` line each in a hand-off block (see
 * taskLines). Lines for someone outside the team are skipped (unknownTaskNames lists them). Each
 * task is then sent to that member's session, so the member really does the work.
 */
export function taskAssignments(
  text: string,
  members: ReadonlyArray<Pick<WorkspaceAgent, "id" | "name">>,
  handoffs: ReadonlyArray<TeamHandoff> = [],
): ReadonlyArray<{ readonly agentId: string; readonly title: string } & HandoffExtras> {
  const byName = new Map(members.map((member) => [member.name.trim().toLowerCase(), member.id]));
  const out: Array<{ agentId: string; title: string } & HandoffExtras> = [];
  for (const line of handoffLines(text, handoffs)) {
    const agentId = byName.get(line.name.toLowerCase());
    if (agentId !== undefined) {
      out.push({ agentId, title: line.title, ...handoffExtras(line) });
    }
  }
  return out;
}

/** The names on hand-off lines that match no team member, so the chat can say nothing was sent. */
export function unknownTaskNames(
  text: string,
  members: ReadonlyArray<Pick<WorkspaceAgent, "name">>,
  handoffs: ReadonlyArray<TeamHandoff> = [],
): ReadonlyArray<string> {
  const names = new Set(members.map((member) => member.name.trim().toLowerCase()));
  return [
    ...new Set(
      handoffLines(text, handoffs)
        .map((line) => line.name)
        .filter((name) => !names.has(name.toLowerCase())),
    ),
  ];
}

/**
 * Whether `fromId` may hand work to `toId` along the workflow: the manager reaches anyone (it can
 * go straight to whoever raised a problem); other members follow the workflow's links. A member
 * may also go up its task's chain (chainAbove) to raise a problem; settleGroupRequest adds that.
 */
function mayHandTo(
  group: Pick<WorkspaceGroup, "deputyId">,
  fromId: string,
  toId: string,
  edges: ReadonlyArray<Pick<WorkspaceEdge, "source" | "target">>,
): boolean {
  if (fromId === toId) return false;
  if (group.deputyId === fromId) return true;
  return linkedInWorkflow(fromId, toId, edges);
}

/**
 * Who is above a hand-off, nearest first: whoever handed the task, whoever handed them theirs,
 * and so on up to the start (usually the manager). A member that finds a problem in earlier work
 * may go straight to any of them instead of passing it back node by node.
 */
export function chainAbove(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks">,
  taskId: string | undefined,
): ReadonlyArray<WorkspaceAgent> {
  const out: WorkspaceAgent[] = [];
  const seen = new Set<string>();
  let task = state.tasks.find((candidate) => candidate.id === taskId);
  while (task !== undefined && !seen.has(task.id)) {
    seen.add(task.id);
    const asker = state.agents.find((agent) => agent.id === task?.assignedBy);
    if (asker !== undefined && !out.some((agent) => agent.id === asker.id)) out.push(asker);
    const parentId = task.parentTaskId;
    task =
      parentId === undefined
        ? undefined
        : state.tasks.find((candidate) => candidate.id === parentId);
  }
  return out;
}

/** Two agents may talk only when the team workflow draws a link between them, either way. */
function linkedInWorkflow(
  a: string,
  b: string,
  edges: ReadonlyArray<Pick<WorkspaceEdge, "source" | "target">>,
): boolean {
  return membersLinkedInWorkflow(a, b, edges);
}

/**
 * The members a member's finished work goes on to next: those its workflow links point to (such as
 * worker → reviewer), apart from the manager and whoever asked, who hear the result anyway.
 */
export function nextStepMembers(
  state: Pick<AgentsWorkspaceState, "agents" | "groups" | "edges">,
  agentId: string,
  exceptIds: ReadonlyArray<string> = [],
): ReadonlyArray<WorkspaceAgent> {
  const agent = state.agents.find((candidate) => candidate.id === agentId);
  const group = state.groups.find((candidate) => candidate.id === agent?.groupId);
  if (agent === undefined || group === undefined || group.deputyId === agentId) return [];
  const targets = new Set(
    state.edges
      .filter((edge) => edge.source === agentId && edge.kind !== "result")
      .map((edge) => edge.target),
  );
  return state.agents.filter(
    (member) =>
      targets.has(member.id) &&
      member.groupId === group.id &&
      member.id !== agentId &&
      member.id !== group.deputyId &&
      !exceptIds.includes(member.id),
  );
}

/**
 * Who picks up a member's work when it stops before finishing (out of quota, cancelled): the
 * agent that asked for it, or the manager when the user asked the member directly or paused
 * the member that asked. Null when the team turned this off, the work did not fail, or nobody
 * else can take it. A manager may be paused: a turn would end that, so it is told on Resume.
 */
export function stoppedWorkTakenBy(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks">,
  group: WorkspaceGroup,
  request: Pick<WorkspaceGroupRequest, "agentId" | "handoffTaskId" | "stopRequested" | "depth">,
  succeeded: boolean,
): WorkspaceAgent | null {
  // Work the user stopped stays stopped; the asker is only told (see settleGroupRequest).
  if (succeeded || request.stopRequested === true || !managerSettings(group).takeOverStopped) {
    return null;
  }
  // A take-over is another hand-off: past the limit nothing is sent, so no note is posted either.
  if ((request.depth ?? 0) + 1 > managerSettings(group).handoffLimit) {
    return null;
  }
  const askedBy = state.tasks.find((task) => task.id === request.handoffTaskId)?.assignedBy;
  const member = (id: string | null | undefined) =>
    state.agents.find((agent) => agent.id === id && agent.groupId === group.id);
  const asker = member(askedBy ?? group.deputyId);
  const taker = asker?.pausedByUser === true ? (member(group.deputyId) ?? asker) : asker;
  return taker === undefined || taker.id === request.agentId ? null : taker;
}

/** A turn that has an agent act on replies waiting in its inbox (see inboxTurn). */
export interface InboxTurn {
  readonly groupId: string;
  readonly agentId: string;
  readonly text: string;
  readonly depth: number;
  readonly continuesTaskId?: string;
  /** The manager's @mention woke it, so the manager hears its answer. */
  readonly answersManager?: boolean;
  /** Members it asked are still working, so the turn can wait for more replies to join it. */
  readonly stillWorking: boolean;
  /**
   * The tasks whose results this turn reports, for the final summary only: they are recorded on
   * the agent (reportedTaskIds) so a late reply does not build the same summary again.
   */
  readonly reportsTaskIds?: ReadonlyArray<string>;
}

/**
 * The turn that has an idle agent act on the replies waiting for it right away, like a person
 * reading new messages in a group chat, instead of waiting for the user to write. Once everyone
 * it asked has replied, it reports on to whoever asked it. Null when nothing is waiting or the
 * agent is busy (it then hears the replies when its run ends).
 */
export function inboxTurn(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  agentId: string,
  groupId: string,
  options: InboxOptions = {},
): InboxTurn | null {
  const agent = state.agents.find(
    (candidate) => candidate.id === agentId && candidate.groupId === groupId,
  );
  if (agent === undefined || (agent.pendingReplies ?? []).length === 0) return null;
  if (isAgentBusy(state, agentId)) return null;
  const pending = agent.pendingReplies ?? [];
  if (pending.every((reply) => reply.mention !== undefined)) {
    const names = [...new Set(pending.map((reply) => `@${reply.fromName}`))].join(", ");
    if (pending.some((reply) => reply.mention?.report === true)) {
      return {
        groupId,
        agentId,
        text: [
          `[${names} answered your message in the team chat]`,
          ...teamStatusLines(state, groupId, agentId),
          "Act on it now: hand out the next work, answer a question, or tell the user a result, a blocker or a decision you need. If nothing here needs you or the user, end your turn without writing anything.",
          queueSummary(state, { groupId, managerId: agentId }),
        ]
          .filter((line) => line.length > 0)
          .join("\n"),
        depth: Math.max(...pending.map((reply) => reply.mention?.depth ?? 0)),
        stillWorking: false,
      };
    }
    return {
      groupId,
      agentId,
      text: [
        `[${names} mentioned you in the team chat]`,
        "Act on it only if it needs you: answer a question, or do the work if it is yours along the workflow. Answer with the team_send tool, `reply` set to the id in front of the message. If nothing here needs you, end your turn without writing anything. No acknowledgements.",
      ].join("\n"),
      depth: Math.max(...pending.map((reply) => reply.mention?.depth ?? 0)),
      stillWorking: false,
      ...(pending.some((reply) => reply.mention?.byManager === true)
        ? { answersManager: true }
        : {}),
    };
  }
  // Work is still out while a task, anything handed on from it, or its take-over has not been
  // answered at the end of the chain.
  const openTask = (task: WorkspaceTask, seen: Set<string>): WorkspaceTask | null => {
    if (seen.has(task.id)) return null;
    seen.add(task.id);
    if (task.status === "queued" || task.status === "running") return task;
    const successor = state.tasks.find((candidate) => candidate.supersedes === task.id);
    const takenOver = successor === undefined ? null : openTask(successor, seen);
    if (takenOver !== null) return takenOver;
    for (const child of state.tasks) {
      if (child.parentTaskId !== task.id) continue;
      const next = openTask(child, seen);
      if (next !== null) return next;
    }
    return null;
  };
  const handedOut = state.tasks.filter((task) => task.assignedBy === agentId);
  // Each member still working, with the work it holds: the asker must not hand that work out again.
  const working = new Map<string, string>();
  for (const task of handedOut) {
    // A task still in the queue is held by the asker itself, not worked on yet.
    if (isWaitingInQueue(task)) continue;
    const open = openTask(task, new Set());
    if (open === null) continue;
    const name = state.agents.find((member) => member.id === open.agentId)?.name;
    if (name !== undefined && !working.has(name)) working.set(name, taskHeadline(open.title));
  }
  const waitingOn = [...working.keys()];
  const latest = handedOut.at(-1);
  const parent = state.tasks.find((task) => task.id === latest?.parentTaskId);
  const above =
    parent?.assignedBy === undefined
      ? null
      : state.agents.find((member) => member.id === parent.assignedBy);
  const target = above == null ? "the user" : `@${above.name}`;
  // The asker's own place in the chain, the depth of the work it was asked for (none: the
  // user's message): handing out task after task as replies come in never reaches the limit.
  const depth =
    parent === undefined
      ? 0
      : parent.agentId === agentId
        ? (parent.depth ?? 0)
        : Math.max(0, (latest?.depth ?? 1) - 1);
  const queue = queueSummary(state, { groupId, managerId: agentId });
  if (waitingOn.length > 0) {
    return {
      groupId,
      agentId,
      text: [
        `[New replies to you; still working: ${waitingOn.map((name) => `@${name}`).join(", ")}]`,
        `Still working on: ${[...working].map(([name, title]) => `@${name}: ${title}`).join(" | ")}`,
        ...teamStatusLines(state, groupId, agentId),
        `Act on what needs you now: answer a question, fix or resend a hand-off, or hand on the next step. Never hand work someone above is doing to another member, unless the user asked for several members on it. If nothing here needs ${target}, end your turn without writing anything: an empty reply stays out of the team chat. When you ask ${target} something, need a decision, or report a result or blocker, write it: your reply is posted to the team chat. Report to ${target} once everyone has replied.`,
        queue,
      ]
        .filter((line) => line.length > 0)
        .join("\n"),
      depth,
      stillWorking: true,
    };
  }
  // Nobody is working, yet tasks wait in the queue: none can be given out as they stand.
  if (queue !== "") {
    return {
      groupId,
      agentId,
      text: [
        "[New replies to you; nobody is working, and cards still wait in To do]",
        queue,
        "Nothing goes out by itself: hand out the next cards now, one per free member, in one team_send with `tasks`. If a card cannot go yet, say what blocks it, or take it out with team_queue_remove if nobody needs it.",
      ].join("\n"),
      depth,
      stillWorking: false,
    };
  }
  // The round this report covers: the tasks handed out in the asker's latest batch.
  const round = handedOut.filter((task) => task.parentTaskId === latest?.parentTaskId);
  const reported = new Set(agent.reportedTaskIds ?? []);
  // The final summary goes out once per round: a late reply after it must not repeat it.
  if (round.length > 0 && round.every((task) => reported.has(task.id))) {
    // Messages that came in with that late reply still need an answer.
    const mentions = pending.filter((reply) => reply.mention !== undefined);
    if (mentions.length === 0) return null;
    const agents = state.agents.map((candidate) =>
      candidate.id === agentId ? { ...candidate, pendingReplies: mentions } : candidate,
    );
    return inboxTurn({ ...state, agents }, agentId, groupId, options);
  }
  // List only what no earlier summary did. A manager asked by the user directly hands out tasks
  // with no parent, so every such task it ever handed out shares one "round": listing them all
  // repeated hundreds of finished tasks each time a few new ones came back.
  const fresh = round.filter((task) => !reported.has(task.id));
  const results = roundResults(fresh, state.agents, state.tasks);
  return {
    groupId,
    agentId,
    text: [
      "[Everyone you asked has replied]",
      results,
      options.worktrees === true
        ? `Members worked in their own git worktrees, each on its own branch, and named it in its reply. Do not merge those branches unless the user asked you to; tell ${target} in one short message how it went, which branch holds each task, and what is left. If you do merge, never settle a conflict by taking one side's whole file (\`git checkout --theirs\` or \`--ours\`): keep both sides' changes, or leave that branch out and say so.`
        : `Tell ${target} how it went in one short message. The replies are in the chat for everyone, so sum up instead of copying them.`,
      "If something is still missing, hand it out instead.",
    ]
      .filter((line) => line.length > 0)
      .join("\n"),
    depth,
    stillWorking: false,
    reportsTaskIds: fresh.map((task) => task.id),
    ...(parent === undefined ? {} : { continuesTaskId: parent.id }),
  };
}

/** What the team chat knows about the team that changes an asker's turn. */
export interface InboxOptions {
  /** Members work in their own git worktrees, so the final report names each one's branch. */
  readonly worktrees?: boolean;
}

/**
 * The task whose status decides `task`'s fate: a task taken over by another follows the chain of
 * take-overs to the run that actually finished (or is still going). A manager's take-over that
 * handed nothing on did no work, so the chain stops at the task before it.
 */
function taskOutcome(task: WorkspaceTask, tasks: ReadonlyArray<WorkspaceTask>): WorkspaceTask {
  const seen = new Set<string>();
  let current = task;
  let lastWork = task;
  while (!seen.has(current.id)) {
    seen.add(current.id);
    if (current.takeover !== true) lastWork = current;
    const successor = tasks.find((candidate) => candidate.supersedes === current.id);
    if (successor === undefined) return current.takeover === true ? lastWork : current;
    current = successor;
  }
  return current;
}

/**
 * The manager's take-over still running for `agentId` that has not handed its work on yet: the
 * first task it hands out continues that chain.
 */
export function openTakeover(
  tasks: ReadonlyArray<WorkspaceTask>,
  agentId: string,
): WorkspaceTask | undefined {
  return tasks.find(
    (task) =>
      task.takeover === true &&
      task.agentId === agentId &&
      task.status === "running" &&
      !tasks.some((candidate) => candidate.supersedes === task.id),
  );
}

/** Links the first task a take-over turn hands out to that take-over, so its result counts. */
function linkToTakeover(
  tasks: ReadonlyArray<WorkspaceTask>,
  agentId: string,
  assigned: ReadonlyArray<WorkspaceTask>,
): ReadonlyArray<WorkspaceTask> {
  const takeover = openTakeover(tasks, agentId);
  if (takeover === undefined || assigned.length === 0) return assigned;
  return assigned.map((task, index) => (index === 0 ? { ...task, supersedes: takeover.id } : task));
}

/**
 * Failed tasks a manager took over but has not handed on yet: no member works on them, so the
 * manager must still see them to hand them out once someone is free.
 */
export function takeoversNotHandedOn(
  tasks: ReadonlyArray<WorkspaceTask>,
): ReadonlyArray<WorkspaceTask> {
  return tasks.filter((task) => {
    if (task.status !== "failed" || task.takeover === true) return false;
    const successor = tasks.find((candidate) => candidate.supersedes === task.id);
    if (successor?.takeover !== true || successor.status === "running") return false;
    return !tasks.some((candidate) => candidate.supersedes === successor.id);
  });
}

/**
 * Finishes every failed task whose take-over chain now ends in a completed task. A manager's
 * take-over finishing is not enough: only work a member finished counts.
 */
function completeSuperseded(
  tasks: ReadonlyArray<WorkspaceTask>,
  at: string,
): ReadonlyArray<WorkspaceTask> {
  const done = new Set(
    tasks
      .filter((task) => task.status === "completed" && task.takeover !== true)
      .map((task) => task.id),
  );
  if (done.size === 0) return tasks;
  const resultOf = new Map<string, string>();
  for (const task of tasks) if (done.has(task.id)) resultOf.set(task.id, task.result);
  let added = true;
  while (added) {
    added = false;
    for (const task of tasks) {
      const replaced = task.supersedes;
      if (replaced === undefined || !done.has(task.id) || done.has(replaced)) continue;
      done.add(replaced);
      resultOf.set(replaced, resultOf.get(task.id) ?? "");
      added = true;
    }
  }
  return tasks.map((task) =>
    task.status === "completed" || task.takeover === true || !done.has(task.id)
      ? task
      : {
          ...task,
          status: "completed" as const,
          progress: 100,
          finishedAt: at,
          result: resultOf.get(task.id) || task.result,
        },
  );
}

/** The results of the tasks an asker handed out, one line each, for its report. */
function roundResults(
  tasks: ReadonlyArray<WorkspaceTask>,
  agents: ReadonlyArray<WorkspaceAgent>,
  allTasks: ReadonlyArray<WorkspaceTask> = tasks,
): string {
  // A task that was taken over stands for its chain; the take-over would double the count.
  const batch = new Set(tasks.map((task) => task.id));
  // Also through a manager's take-over: the task it handed on supersedes the take-over, not the
  // original.
  const replacesOneInBatch = (task: WorkspaceTask): boolean => {
    const seen = new Set<string>();
    let replaced = task.supersedes;
    while (replaced !== undefined && !seen.has(replaced)) {
      if (batch.has(replaced)) return true;
      seen.add(replaced);
      replaced = allTasks.find((candidate) => candidate.id === replaced)?.supersedes;
    }
    return false;
  };
  const rows = tasks
    .filter((task) => !replacesOneInBatch(task))
    .map((task) => ({ task, outcome: taskOutcome(task, allTasks) }));
  const finished = rows.filter(
    ({ outcome }) => outcome.status === "completed" || outcome.status === "failed",
  );
  if (finished.length < 2) return "";
  const line = ({ task, outcome }: (typeof rows)[number]) => {
    const who = agents.find((agent) => agent.id === task.agentId)?.name ?? "";
    const by = agents.find((agent) => agent.id === outcome.agentId)?.name ?? "";
    const name = task.queue?.key ?? task.title.split("\n")[0]!.slice(0, 60);
    const result = outcome.result.trim().split("\n")[0]!.slice(0, 200);
    const label = outcome.status === "failed" ? "failed" : "done";
    // Say who finished the work when it was taken over from the member it was handed to.
    const handedTo =
      outcome.status === "completed" && outcome.agentId !== task.agentId && by !== "";
    return `- ${label} ${name} (@${who}${handedTo ? `, by @${by}` : ""}): ${result}`;
  };
  const failed = finished.filter(({ outcome }) => outcome.status === "failed").length;
  return [
    `Tasks: ${finished.length - failed} done${failed === 0 ? "" : `, ${failed} failed`}.`,
    ...finished.map(line),
  ].join("\n");
}

/** The turns that wake the members a settled reply @mentioned (see settleGroupRequest). */
export function mentionTurns(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  requestId: string,
  options: InboxOptions = {},
): ReadonlyArray<InboxTurn> {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === requestId);
  if (request === undefined) return [];
  return state.agents.flatMap((agent) => {
    if (agent.groupId !== request.groupId || agent.id === request.agentId) return [];
    if (!(agent.pendingReplies ?? []).some((reply) => reply.mention !== undefined)) return [];
    const turn = inboxTurn(state, agent.id, request.groupId, options);
    return turn === null ? [] : [turn];
  });
}

/** After a member answers a hand-off, the turn that has whoever asked act on the reply. */
export function reportBackTurn(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  requestId: string,
  options: InboxOptions = {},
): InboxTurn | null {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === requestId);
  if (request === undefined || request.status !== "done") return null;
  const askerId = state.tasks.find((task) => task.id === request.handoffTaskId)?.assignedBy;
  return askerId === undefined ? null : inboxTurn(state, askerId, request.groupId, options);
}

/**
 * Members of a team that can take work now: no request running and no task waiting for them, and
 * not paused. Their last status does not matter: a member whose run failed, finished or stopped
 * is free again, including one whose provider just crashed.
 */
export function freeMemberNames(
  state: Pick<AgentsWorkspaceState, "agents" | "groupRequests" | "tasks">,
  groupId: string,
  exclude: ReadonlyArray<string>,
): ReadonlyArray<string> {
  return state.agents
    .filter(
      (agent) =>
        agent.groupId === groupId &&
        !exclude.includes(agent.id) &&
        agent.pausedByUser !== true &&
        !memberHasWorkOut(state, agent.id),
    )
    .map((agent) => agent.name);
}

/**
 * Where the rest of the team stands, for a wake while some members still work: who is free now,
 * and who stopped on an error with that error. Without it a manager answered only the member that
 * just replied and left free members idle for up to 18 minutes.
 */
export function teamStatusLines(
  state: Pick<AgentsWorkspaceState, "agents" | "groupRequests" | "tasks">,
  groupId: string,
  managerId: string,
): ReadonlyArray<string> {
  const free = freeMemberNames(state, groupId, [managerId]);
  const lastRequest = (agentId: string) =>
    (state.groupRequests ?? [])
      .filter((request) => request.agentId === agentId)
      .toSorted((left, right) => left.createdAt.localeCompare(right.createdAt))
      .at(-1);
  const failedMembers = state.agents
    .filter((agent) => agent.groupId === groupId && free.includes(agent.name))
    .flatMap((agent) => {
      const request = lastRequest(agent.id);
      if (agent.status !== "failed" && request?.status !== "failed") return [];
      // A request saved without a provider error was stopped, not failed; a real failure
      // always stores lastFailure.
      const failure = request?.lastFailure;
      if (failure === undefined) return [];
      const [kind = "", code = "", ...message] = failure.split("|");
      const error = [kind, code === "" ? "" : `code ${code}`, message.join("|")]
        .filter((part) => part !== "")
        .join(", ");
      return [
        {
          line: `@${agent.name} (${error === "" ? "failed, no error recorded" : error})`,
          held: memberHeldAfterFailure(state, agent),
          silent: kind === NO_REPORT_FAILURE,
          name: `@${agent.name}`,
        },
      ];
    });
  const failed = failedMembers.filter((entry) => !entry.held).map((entry) => entry.line);
  const silent = failedMembers.filter((entry) => entry.held && entry.silent);
  const held = failedMembers
    .filter((entry) => entry.held && !entry.silent)
    .map((entry) => entry.line);
  const paused = state.agents
    .filter(
      (agent) => agent.groupId === groupId && agent.id !== managerId && agent.pausedByUser === true,
    )
    .map((agent) => `@${agent.name}`);
  return [
    free.length === 0
      ? "Free now: nobody."
      : `Free now: ${free.map((name) => `@${name}`).join(", ")}. If there is work worth handing out, give a free member its next task (team_send). A member left free is fine when nothing needs it.`,
    failed.length === 0
      ? ""
      : `Their last run stopped on an error (they are free again and can take work): ${failed.join("; ")}.`,
    silent.length === 0
      ? ""
      : `Their last run ended without writing anything, so the queue gives them nothing until you hand them work with team_send: ${silent.map((entry) => entry.name).join(", ")}.`,
    held.length === 0
      ? ""
      : `Their last run failed on the model they still run, so give them no work until the user changes their model; use team_send for them only if the user says the problem is fixed: ${held.join("; ")}.`,
    paused.length === 0 ? "" : `Paused by the user (do not hand them work): ${paused.join(", ")}.`,
  ].filter((line) => line !== "");
}

/** The turn that hands a stopped member's work, with what it did so far, to whoever takes over. */
export function takeoverTurnText(input: {
  readonly stoppedName: string;
  readonly task: string;
  readonly workSoFar: string;
  /** Members idle right now, the ones this turn may hand the work to by name. */
  readonly freeNames?: ReadonlyArray<string>;
  /** Why the run stopped, when its provider said. */
  readonly failure?: RunFailure | undefined;
  /** What happened to a run that never started or was lost, said in place of "stopped". */
  readonly happened?: string | undefined;
}): string {
  const free =
    input.freeNames === undefined || input.freeNames.length === 0
      ? "No other member is free right now."
      : `Free members you can hand it to: ${input.freeNames.map((name) => `@${name}`).join(", ")}.`;
  const why =
    input.failure === undefined
      ? "it may be out of quota or was cancelled"
      : input.failure.class === NO_REPORT_FAILURE
        ? "it ended its turn without writing anything"
        : `its provider failed: ${input.failure.message.trim().slice(0, 300)}`;
  // Handing it straight back to a member on the same overloaded provider fails the same way.
  const busyProvider = providerOutOfCapacity(input.failure)
    ? [
        "The provider is overloaded or unavailable right now. Sending the task again at once will most likely fail the same way: give it to a member on another provider, or wait and tell the user.",
      ]
    : input.failure?.class === NO_REPORT_FAILURE
      ? [
          `The task is not done and its card is in Needs you. Work may exist that @${input.stoppedName} did not report, such as a branch or a pull request, so tell whoever continues to look for it first. The queue gives @${input.stoppedName} nothing until you hand it work with team_send.`,
        ]
      : providerOutOfBalance(input.failure)
        ? [
            `The account behind @${input.stoppedName}'s model has no balance left, so its runs fail until someone adds money. Do not send @${input.stoppedName} more work: give the task to a member on another account, or tell the user which account needs a top-up.`,
          ]
        : [
            // A crashed run does not retire the member: its next hand-off starts a fresh session.
            `@${input.stoppedName} is free again: only this run ended, and its next hand-off starts a new session. You can hand the task back to @${input.stoppedName} or to another free member.`,
          ];
  return [
    `[@${input.stoppedName} ${input.happened ?? `stopped before finishing: ${why}`}]`,
    ...busyProvider,
    `Its task:\n${input.task}`,
    `What @${input.stoppedName} did so far:\n${input.workSoFar.trim() || "(nothing yet)"}`,
    free,
    "Hand the rest to a free member with team_send (or a ```tasks block), saying what is already done so they continue from there. Do not edit files, run commands, commit or push yourself on this turn. If no one can take it, tell the user in one short message.",
  ].join("\n\n");
}

/**
 * A task's first line, cut to fit one roster line. The full task went to the member; a manager
 * resent every open task in full on each wake, 12 KB for six issues.
 */
export function taskHeadline(title: string): string {
  const first = title.trim().split(/\r?\n/, 1)[0]?.trim() ?? "";
  return first.length > 100 ? `${first.slice(0, 99).trimEnd()}…` : first;
}

/** What an asker that already heard of a held stop hears when the user dismisses it. */
const DISMISSED_STOP_NOTICE =
  "[The user dismissed this stopped run; it will not continue. Do not restart it unless the user asks]";

/**
 * A session whose worktree could not be made has none, and the server holds every later turn in
 * it rather than run it in the project folder, so the member's next task would never start.
 * The member leaves that session; its next task starts a new one, which asks for a worktree again.
 */
function withoutSessionMissingWorktree(
  agent: WorkspaceAgent,
  request: Pick<WorkspaceGroupRequest, "threadId" | "text">,
  input: { readonly failure?: RunFailure | undefined; readonly at: string },
): WorkspaceAgent {
  if (
    input.failure?.code !== ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE ||
    request.threadId === undefined ||
    agent.threadId !== request.threadId
  ) {
    return agent;
  }
  const {
    threadId: _threadId,
    sessionRosterKey: _roster,
    sessionTagged: _tagged,
    worktreeRemoved: _removed,
    ...rest
  } = agent;
  return retireSession(rest, { threadId: request.threadId, task: request.text, at: input.at });
}

/** What an asker hears when the user stopped the member it asked, with the work so far. */
function stoppedReplyText(workSoFar: string): string {
  return [
    "[The user stopped this run before it finished; do not restart it unless the user asks]",
    `Work so far:\n${workSoFar.trim() || "(nothing yet)"}`,
  ].join("\n");
}

/**
 * Tasks whose runs are stopped or stopping: held for the user's Continue, stopped by the user, or
 * cancelled by the manager. The manager may queue that work again without being told it runs.
 */
export function stoppedTaskIds(
  state: Pick<AgentsWorkspaceState, "groupRequests">,
): ReadonlySet<string> {
  return new Set(
    (state.groupRequests ?? []).flatMap((request) =>
      request.status === "running" &&
      request.handoffTaskId !== undefined &&
      (request.interrupted !== undefined || request.stopRequested === true)
        ? [request.handoffTaskId]
        : [],
    ),
  );
}

/** Clears the user's pause on these agents. */
export function resumeMembers<State extends Pick<AgentsWorkspaceState, "agents">>(
  state: State,
  agentIds: ReadonlySet<string>,
): State {
  let changed = false;
  const agents = state.agents.map((agent) => {
    if (!agentIds.has(agent.id) || agent.pausedByUser !== true) return agent;
    changed = true;
    return { ...agent, pausedByUser: false };
  });
  return changed ? { ...state, agents } : state;
}

/** The team's members whose sessions are running a request now, for the chat's Stop buttons. */
export function workingMembers(
  state: Pick<AgentsWorkspaceState, "agents" | "groupRequests">,
  group: Pick<WorkspaceGroup, "id" | "deputyId">,
): ReadonlyArray<{
  readonly requestId: string;
  readonly agent: WorkspaceAgent;
  readonly isManager: boolean;
  readonly stopping: boolean;
}> {
  return (state.groupRequests ?? []).flatMap((request) => {
    if (request.groupId !== group.id || request.status !== "running") return [];
    if (request.threadId === undefined || request.interrupted !== undefined) return [];
    const agent = state.agents.find((candidate) => candidate.id === request.agentId);
    if (agent === undefined) return [];
    return [
      {
        requestId: request.id,
        agent,
        isManager: agent.id === group.deputyId,
        stopping: request.stopRequested === true,
      },
    ];
  });
}

/**
 * Requests still being started: handed out or queued, with no session turn to interrupt yet.
 * Stop all marks them too, so they end as stopped instead of starting after the team was stopped.
 */
export function startingRequestIds(
  state: Pick<AgentsWorkspaceState, "groupRequests">,
  group: Pick<WorkspaceGroup, "id">,
): ReadonlyArray<string> {
  return (state.groupRequests ?? []).flatMap((request) =>
    request.groupId === group.id &&
    request.status === "running" &&
    request.threadId === undefined &&
    request.interrupted === undefined &&
    request.stopRequested !== true
      ? [request.id]
      : [],
  );
}

/**
 * Members whose runs were interrupted and wait for the user to press Continue, one row per
 * member: `requestId` is its latest held request, `requestIds` all of them, oldest first.
 */
export function interruptedMembers(
  state: Pick<AgentsWorkspaceState, "agents" | "groupRequests">,
  group: Pick<WorkspaceGroup, "id">,
): ReadonlyArray<{
  readonly requestId: string;
  readonly requestIds: ReadonlyArray<string>;
  readonly agent: WorkspaceAgent;
}> {
  const byAgent = new Map<string, Array<string>>();
  for (const request of state.groupRequests ?? []) {
    if (request.groupId !== group.id || request.status !== "running") continue;
    if (request.interrupted === undefined || request.stopRequested === true) continue;
    byAgent.set(request.agentId, [...(byAgent.get(request.agentId) ?? []), request.id]);
  }
  return [...byAgent].flatMap(([agentId, requestIds]) => {
    const agent = state.agents.find((candidate) => candidate.id === agentId);
    return agent === undefined ? [] : [{ requestId: requestIds.at(-1)!, requestIds, agent }];
  });
}

/** The request marked as stopped by the user, before its session is interrupted. */
export function markStopRequested(
  state: AgentsWorkspaceState,
  requestId: string,
  options: { readonly teamStop?: boolean } = {},
): AgentsWorkspaceState {
  const requests = state.groupRequests ?? [];
  if (!requests.some((request) => request.id === requestId && request.status === "running")) {
    return state;
  }
  return {
    ...state,
    groupRequests: requests.map((request) =>
      request.id === requestId
        ? {
            ...request,
            stopRequested: true,
            ...(options.teamStop === true ? { teamStop: true } : {}),
          }
        : request,
    ),
  };
}

/**
 * What a request that has been prepared for its turn does when it reaches `startTurn`: the user
 * can press Stop while the turn's worktree is released or made, before there is any run to
 * interrupt. A stopped request must never start; one another client already settled is left alone.
 */
export type PreparedTurn =
  | { readonly kind: "start" }
  | { readonly kind: "stop" }
  | { readonly kind: "settled" };

export function preparedTurn(
  state: Pick<AgentsWorkspaceState, "groupRequests">,
  requestId: string,
): PreparedTurn {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === requestId);
  if (request === undefined || request.status !== "running") return { kind: "settled" };
  return request.stopRequested === true ? { kind: "stop" } : { kind: "start" };
}

/** Who a session turn is from, for `sessionTurnText`; undefined when it is the user's message. */
export function turnHeading(input: {
  readonly fromName: string | undefined;
  readonly hidden: boolean;
  /** The chat message the turn carries, shown by its short id for team_send's `reply`. */
  readonly messageId?: string;
}): string | undefined {
  const ref = input.messageId === undefined ? "" : ` (#${teamMessageRef(input.messageId)})`;
  // Model prompt text, like the other turn texts here; the chat UI never shows it.
  const [fromMember, fromApp] = [
    `Message from @${input.fromName ?? ""} in the team chat${ref}`,
    "From the team chat",
  ];
  if (input.fromName !== undefined) return fromMember;
  if (input.hidden) return fromApp;
  // oxlint-disable-next-line t3code/no-untranslated-copy -- sent to the agent
  return ref === "" ? undefined : `Message in the team chat${ref}`;
}

/** What a member's session is told when another agent asks it something in the team chat. */
export function handoffTurnText(
  fromName: string,
  task: string,
  isManager = false,
  /** Who is further up this task's chain, above `fromName` (chainAbove). */
  furtherUp: ReadonlyArray<string> = [],
  /** The hand-off's chat message, so the member can answer it with team_send's `reply`. */
  messageId?: string,
  /** Where the workflow sends this member's finished work next (nextStepMembers). */
  nextSteps: ReadonlyArray<string> = [],
): string {
  return [
    `[${messageId === undefined ? "" : `#${teamMessageRef(messageId)} `}@${fromName}${isManager ? ", the team manager," : ""} asked you in the team chat]`,
    task,
    nextSteps.length === 0
      ? `Reply to @${fromName} with the result only.`
      : `When it is done, the workflow's next step is ${nextSteps.map((name) => `@${name}`).join(", ")}: hand your result on to them with team_send (an \`@name: what to check\` line), then reply to @${fromName} with the result only.`,
    ...(furtherUp.length === 0
      ? []
      : [
          `If the problem is in earlier work, you may go straight to someone further up this task: ${furtherUp
            .map((name) => `@${name}`)
            .join(", ")}.`,
        ]),
  ].join("\n");
}

/**
 * Replies to an agent's hand-offs that arrived since its last turn, put in front of its next
 * turn: it hears them like messages it scrolled past, without a model turn of their own.
 */
export function repliesTurnText(
  replies: ReadonlyArray<{ readonly fromName: string; readonly text: string }> | undefined,
  text: string,
): string {
  const block = repliesBlock(replies);
  return block === "" ? text : `${block}\n\n${text}`;
}

/**
 * The replies part of a turn alone, or "" when there are none. Turn texts put it before the
 * labelled message, so the user's (or a teammate's) words never read as the end of a reply.
 */
export function repliesBlock(
  replies:
    | ReadonlyArray<{
        readonly fromName: string;
        readonly text: string;
        readonly messageId?: string;
      }>
    | undefined,
): string {
  if (replies === undefined || replies.length === 0) return "";
  return [
    "[Replies to you in the team chat since your last turn]",
    ...replies.map(
      (reply) =>
        `${reply.messageId === undefined ? "" : `#${teamMessageRef(reply.messageId)} `}@${reply.fromName}:\n${reply.text.trim()}`,
    ),
  ].join("\n\n");
}

/** A turn's message under its label, after the replies that came in before it. */
function labelledMessage(heading: string, text: string, replies: string | undefined): string {
  const message = `${heading}:\n${text}`;
  return replies === undefined || replies === "" ? message : `${replies}\n\n${message}`;
}

/**
 * A reply's text without its hand-off blocks: each `@name: task` line is posted as its own
 * message, so the chat would otherwise show the work twice.
 */
export function withoutTaskBlocks(text: string): string {
  return text
    .replace(/```([^\n`]*)\n([\s\S]*?)```/g, (block, lang: string, body: string) => {
      const tag = lang.trim().toLowerCase();
      const handOff =
        (tag === "tasks" || tag === "task" || tag === "") && /^\s*(?:[-*]\s*)?@[^:]+:/m.test(body);
      return handOff ? "" : block;
    })
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/** The parts of a thread projection that decide whether a session answered a turn. */
export interface SessionTurnView {
  readonly runs: ReadonlyArray<{
    readonly id: string;
    readonly userMessageId: string;
    readonly status: string;
    /** Unset for a run that never left the queue. */
    readonly startedAt?: unknown;
    /** A queued run the server holds (after a restart) until a client message resumes it. */
    readonly queueHeld?: boolean | undefined;
  }>;
  readonly messages: ReadonlyArray<{
    readonly runId: string | null;
    readonly role: string;
    readonly text: string;
    readonly streaming: boolean;
  }>;
  /** Tool calls are read for the team calls of the run (team_send, team_queue_*, ...). */
  readonly turnItems?: ReadonlyArray<{
    /** Stable id of the provider item, so a hand-off is dispatched exactly once. */
    readonly id?: string;
    readonly ordinal?: number;
    readonly runId: string | null;
    readonly type: string;
    readonly status?: string;
    readonly toolName?: string | null;
    readonly input?: unknown;
    /** A tool's compacted output: a refused team call keeps its `refusal` text. */
    readonly output?: unknown;
    /** A command's text, for a command_execution item. */
    readonly title?: string | null;
    /** The provider error, for an error item (other items use the name differently). */
    readonly failure?: unknown;
  }>;
}

export type SessionTurnOutcome =
  | { readonly kind: "pending" }
  | {
      readonly kind: "answered";
      readonly text: string;
      /** It wrote nothing: the turn stays out of the team chat. */
      readonly silent: boolean;
      /** Its team_queue_* calls, in order. */
      readonly queueOps: ReadonlyArray<QueueOp>;
      /** Its team_cancel calls: members whose runs end with this turn. */
      readonly cancels: ReadonlyArray<TeamCancel>;
      /** Its team_task_return calls: board cards taken back to To do. */
      readonly returns: ReadonlyArray<TeamReturn>;
      /** Where it said its task stands (team_task_status). */
      readonly mark?: TeamTaskMark;
      /** Rules it was asked to remember for the team (team_rule_add). */
      readonly rules: ReadonlyArray<TeamRuleChange>;
      readonly sends: ReadonlyArray<TeamSend>;
      /** A take-over turn edited files or ran a write command instead of handing the work on. */
      readonly overstepped?: true;
      /** The run is still going but looping (workAfterHandoff): settle and stop it. */
      readonly stopRun?: true;
      /** What the session shows where the run was ended; only set with `stopRun`. */
      readonly stopReason?: string;
    }
  | {
      readonly kind: "failed";
      readonly status: string;
      readonly text: string;
      /** The provider error that ended the run, when it reported one. */
      readonly failure?: RunFailure;
      /** The server or the agent's process died under the run; nobody stopped it. */
      readonly processLost?: boolean;
      /** Its card removals and rule changes; the server answered them, so the stop keeps them. */
      readonly removals?: ReadonlyArray<QueueOp>;
      readonly rules?: ReadonlyArray<TeamRuleChange>;
    }
  /**
   * The message waits in the session's queue. `held`: the server holds the queue (it does after
   * a restart) and only a client action starts it; `busy`: another run is still going.
   */
  | {
      readonly kind: "queued";
      readonly runId: string;
      readonly held: boolean;
      readonly busy: boolean;
    };

const SESSION_RUN_ACTIVE = new Set(["preparing", "starting", "running", "waiting"]);

export const ORPHANED_REQUEST_GRACE_MS = 60_000;

/**
 * A running request whose turn never reached the server (or fell out of history) while the
 * thread is idle. Without retiring it, `isAgentBusy` stays true forever and blocks all wakes.
 */
export function isOrphanedRunningRequest(
  view: SessionTurnView,
  request: Pick<
    WorkspaceGroupRequest,
    "status" | "turnMessageId" | "createdAt" | "dispatchedAt" | "interrupted"
  >,
  nowMs: number,
  graceMs = ORPHANED_REQUEST_GRACE_MS,
): boolean {
  if (
    request.status !== "running" ||
    request.interrupted !== undefined ||
    request.turnMessageId === undefined
  ) {
    return false;
  }
  if (view.runs.length === 0) return false;
  if (answeringRun(view, request.turnMessageId) !== undefined) return false;
  if (view.runs.some((run) => SESSION_RUN_ACTIVE.has(run.status) || run.status === "queued")) {
    return false;
  }
  const sinceMs = Date.parse(request.dispatchedAt ?? request.createdAt);
  return Number.isFinite(sinceMs) && nowMs - sinceMs >= graceMs;
}

/** Records when the turn is actually dispatched to the server, after worktree prep finishes. */
export function markRequestDispatched(
  state: AgentsWorkspaceState,
  requestId: string,
  at: string,
): AgentsWorkspaceState {
  const target = (state.groupRequests ?? []).find(
    (candidate) => candidate.id === requestId && candidate.status === "running",
  );
  if (target === undefined) return state;
  return {
    ...state,
    groupRequests: (state.groupRequests ?? []).map((candidate) =>
      candidate.id === requestId ? { ...candidate, dispatchedAt: at } : candidate,
    ),
  };
}

/** Retires a zombie running request so `isAgentBusy` unblocks and queued replies can wake it. */
export function retireOrphanedRequest(
  state: AgentsWorkspaceState,
  requestId: string,
  at: string,
): AgentsWorkspaceState {
  const target = (state.groupRequests ?? []).find(
    (candidate) =>
      candidate.id === requestId &&
      candidate.status === "running" &&
      candidate.interrupted === undefined,
  );
  if (target === undefined) return state;
  const groupRequests = (state.groupRequests ?? []).map((candidate) =>
    candidate.id === requestId ? { ...candidate, status: "stopped" as const } : candidate,
  );
  const stillBusy = groupRequests.some(
    (candidate) =>
      candidate.agentId === target.agentId &&
      candidate.status === "running" &&
      candidate.interrupted === undefined,
  );
  const tasks = state.tasks.map((task) => {
    const retires =
      target.handoffTaskId !== undefined
        ? task.id === target.handoffTaskId &&
          (task.status === "running" || task.status === "queued")
        : !stillBusy && task.agentId === target.agentId && task.status === "running";
    return retires ? { ...task, status: "stopped" as const, finishedAt: at } : task;
  });
  return {
    ...state,
    agents: stillBusy
      ? state.agents
      : state.agents.map((agent) =>
          agent.id === target.agentId && agent.status === "running"
            ? { ...agent, status: "idle" as const }
            : agent,
        ),
    tasks,
    groupRequests,
    updatedAt: at,
  };
}

/** Marks a running or stopped team task as completed and unblocks its member and pending requests. */
export function completeTeamTask(
  state: AgentsWorkspaceState,
  input: { readonly taskId: string; readonly at: string },
): {
  readonly state: AgentsWorkspaceState;
  readonly interruptedThreadIds: ReadonlyArray<string>;
  readonly releasedRequestIds: ReadonlyArray<string>;
  readonly groupId: string | null;
} {
  const task = state.tasks.find((candidate) => candidate.id === input.taskId);
  if (task === undefined || task.status === "completed" || task.status === "queued") {
    return { state, interruptedThreadIds: [], releasedRequestIds: [], groupId: null };
  }
  const updatedTasks = state.tasks.map((candidate) =>
    candidate.id === task.id
      ? {
          ...candidate,
          status: "completed" as const,
          progress: 100,
          finishedAt: candidate.finishedAt ?? input.at,
        }
      : candidate,
  );
  const tasks = completeSuperseded(updatedTasks, input.at);
  const matchingRequests = (state.groupRequests ?? []).filter(
    (request) => request.status === "running" && request.handoffTaskId === task.id,
  );
  const releasedRequestIds = matchingRequests.map((request) => request.id);
  const interruptedThreadIds = [
    ...new Set(
      matchingRequests.flatMap((request) =>
        request.interrupted === undefined && request.threadId !== undefined
          ? [request.threadId]
          : [],
      ),
    ),
  ];
  const matchingIds = new Set(releasedRequestIds);
  const groupRequests = (state.groupRequests ?? []).map((request) => {
    if (!matchingIds.has(request.id)) return request;
    const { interrupted: _interrupted, ...rest } = request;
    return { ...rest, status: "done" as const };
  });
  const stillBusy = groupRequests.some(
    (candidate) =>
      candidate.agentId === task.agentId &&
      candidate.status === "running" &&
      candidate.interrupted === undefined,
  );
  const groupId =
    state.agents.find((agent) => agent.id === task.agentId)?.groupId ??
    matchingRequests[0]?.groupId ??
    null;
  return {
    state: {
      ...state,
      agents: stillBusy
        ? state.agents
        : state.agents.map((agent) =>
            agent.id === task.agentId && agent.status === "running"
              ? { ...agent, status: "idle" as const }
              : agent,
          ),
      tasks,
      groupRequests,
      updatedAt: input.at,
    },
    interruptedThreadIds,
    releasedRequestIds,
    groupId,
  };
}

/**
 * The run that answers a message: after a server restart cancels a run, the server goes on with
 * it in a continuation run of its own, which answers the message in its place.
 */
function answeringRun(
  view: SessionTurnView,
  turnMessageId: string,
): SessionTurnView["runs"][number] | undefined {
  let run = view.runs.find((candidate) => candidate.userMessageId === turnMessageId);
  const seen = new Set<string>();
  while (run !== undefined && SESSION_RUN_FAILED.has(run.status) && !seen.has(run.id)) {
    seen.add(run.id);
    const continuationOf = `message:restart-continuation:${run.id}`;
    const next = view.runs.find((candidate) => candidate.userMessageId === continuationOf);
    if (next === undefined) break;
    run = next;
  }
  return run;
}

const SESSION_RUN_FAILED = new Set(["failed", "interrupted", "cancelled", "rolled_back"]);

/**
 * Why the team chat ends a run it did not get an answer from. The session shows it where the run
 * ended; without a reason the server names the user's Stop.
 */
export const WORK_AFTER_HANDOFF_STOP_REASON =
  "Ended by the team chat: kept working after handing off";
export const RECOVERY_STOP_REASON = "Stopped for recovery";
export const TEAM_CANCEL_STOP_REASON = "Cancelled by the team manager";

/** The reason an app-sent interrupt carries; undefined means the user pressed Stop. */
export function teamChatStopReason(outcome: {
  readonly stopRun?: boolean;
  readonly stopReason?: string | undefined;
}): string | undefined {
  return outcome.stopRun === true ? (outcome.stopReason ?? RECOVERY_STOP_REASON) : undefined;
}

const TOOL_ITEMS = new Set([
  "dynamic_tool",
  "command_execution",
  "file_change",
  "file_search",
  "web_search",
]);

/**
 * Whether the run kept working after a team_send that hands out work: another non-team tool call.
 * Its tasks go out when the run settles, so a manager re-reading and handing out the same issues
 * again (seen four times in 16 minutes) can be stopped without losing them.
 */
function workAfterHandoff(view: SessionTurnView, runId: string): boolean {
  let handedOut = false;
  for (const item of view.turnItems ?? []) {
    if (item.runId !== runId || !TOOL_ITEMS.has(item.type) || item.status === "failed") continue;
    const name = item.toolName ?? "";
    if (
      handedOut &&
      !QUEUE_TOOL.test(name) &&
      !SEND_TOOL.test(name) &&
      !CANCEL_TOOL.test(name) &&
      !RETURN_TOOL.test(name) &&
      !RULE_CHANGE_TOOL.test(name)
    ) {
      return true;
    }
    if (item.type === "dynamic_tool" && SEND_TOOL.test(name) && sendHandsOutWork(item.input)) {
      handedOut = true;
    }
  }
  return false;
}

/** Whether a team_send call's input hands out work: board cards, or `@name: what to do` lines. */
export function sendHandsOutWork(input: unknown): boolean {
  const { message, tasks } = (input ?? {}) as {
    readonly message?: unknown;
    readonly tasks?: unknown;
  };
  if (Array.isArray(tasks) && tasks.length > 0) return true;
  return typeof message === "string" && teamSendTasks(message).tasks.length > 0;
}

/** Git commands that change a branch or the remote; a take-over turn must not run these. */
const WRITE_COMMAND =
  /\bgit\s+(?:add|commit|push|checkout|switch|merge|rebase|reset|restore|cherry-pick|apply)\b/i;

/** Whether a take-over turn edited files or wrote to git instead of handing the work on. */
function takeoverWorkedItself(view: SessionTurnView, runId: string): boolean {
  return (view.turnItems ?? []).some((item) => {
    if (item.runId !== runId || item.status === "failed") return false;
    if (item.type === "file_change") return true;
    return item.type === "command_execution" && WRITE_COMMAND.test(item.title ?? "");
  });
}

/** A session's latest step while it runs, for the team chat's working rows. */
export interface SessionStep {
  /** The step's title (a command, a file, a tool), or the tool's short name. */
  readonly label: string;
  /** Steps the run has taken so far. */
  readonly count: number;
}

/**
 * The latest tool step of the session's newest run: a long run (a two-hour merge) shows in the
 * team chat that it is still going and what it is doing, not only "is working…".
 */
export function latestSessionStep(view: {
  readonly turnItems?: ReadonlyArray<{
    readonly runId: string | null;
    readonly type: string;
    readonly title?: string | null;
    readonly toolName?: string | null;
  }>;
}): SessionStep | null {
  const steps = (view.turnItems ?? []).filter((item) => TOOL_ITEMS.has(item.type));
  const last = steps.at(-1);
  if (last === undefined) return null;
  const tool = shortToolName(last.toolName ?? "");
  const label = (last.title ?? "").trim() || tool || last.type.replace(/_/g, " ");
  const count = steps.filter((item) => item.runId === last.runId).length;
  return { label: label.replace(/\s+/g, " "), count };
}

// A fenced block the team acts on: hand-offs (tasks) and workflows (mermaid).
const ACTION_BLOCK = /```(?:tasks?|mermaid)[^\n`]*\n[\s\S]*?```/gi;

/**
 * What a run answered: its last assistant message, as the session view shows it. Messages
 * before it are progress notes between tool calls ("I'll check the tree first…"), so they stay
 * in the session; a tasks or mermaid block written in one of them is kept.
 */
function finalReply(texts: ReadonlyArray<string>): string {
  const parts = texts.map((text) => text.trim()).filter((part) => part.length > 0);
  const last = parts.at(-1) ?? "";
  const earlierBlocks = parts
    .slice(0, -1)
    .flatMap((part) => part.match(ACTION_BLOCK) ?? [])
    .filter((block) => !last.includes(block));
  return [last, ...earlierBlocks].filter((part) => part.length > 0).join("\n\n");
}

/**
 * Whether the session finished the turn started by `turnMessageId`, and with what answer: the
 * run's last assistant message (finalReply). A run that is still going is pending; a run that
 * stopped keeps all it wrote, as the work so far.
 */
export function sessionTurnOutcome(
  view: SessionTurnView,
  turnMessageId: string,
  options: { readonly takeover?: boolean } = {},
): SessionTurnOutcome {
  const run = answeringRun(view, turnMessageId);
  if (run === undefined) return { kind: "pending" };
  if (run.status === "queued") {
    return {
      kind: "queued",
      runId: run.id,
      held: run.queueHeld === true,
      busy: view.runs.some((candidate) => SESSION_RUN_ACTIVE.has(candidate.status)),
    };
  }
  const replies = view.messages.filter(
    (message) => message.runId === run.id && message.role === "assistant",
  );
  const queueOps = runQueueOps(view, run.id);
  const cancels = runCancels(view, run.id);
  const returns = runReturns(view, run.id);
  const taskMark = runTaskMark(view, run.id);
  const mark = taskMark === null ? {} : { mark: taskMark };
  const rules = runRules(view, run.id);
  const sends = runSends(view, run.id);
  // A take-over turn that hands nothing on and edits or commits is doing the work itself.
  const overstepped =
    options.takeover === true &&
    !sends.some((send) => sendHandsOutWork(send)) &&
    queueOps.length === 0 &&
    takeoverWorkedItself(view, run.id)
      ? ({ overstepped: true } as const)
      : {};
  if (
    run.status !== "completed" &&
    !SESSION_RUN_FAILED.has(run.status) &&
    workAfterHandoff(view, run.id)
  ) {
    // Ended here, the first batch goes out (one task per member) and the run stops.
    const text = finalReply(replies.filter((message) => !message.streaming).map((m) => m.text));
    return {
      kind: "answered",
      text,
      silent: text.trim() === "",
      queueOps,
      cancels,
      returns,
      ...mark,
      rules,
      sends,
      stopRun: true,
      stopReason: WORK_AFTER_HANDOFF_STOP_REASON,
      ...overstepped,
    };
  }
  if (run.status === "completed") {
    if (replies.some((message) => message.streaming)) return { kind: "pending" };
    const text = finalReply(replies.map((message) => message.text));
    return {
      kind: "answered",
      text,
      // Only team_send posts to the team chat: a turn that writes nothing stays out of it.
      silent: text.trim() === "",
      queueOps,
      cancels,
      returns,
      ...mark,
      rules,
      sends,
      ...overstepped,
    };
  }
  if (SESSION_RUN_FAILED.has(run.status)) {
    const text = replies
      .map((message) => message.text.trim())
      .filter((part) => part.length > 0)
      .join("\n\n");
    const failure = runFailure(view, run.id);
    const removals = queueOps.filter((op) => op.kind === "remove");
    return {
      kind: "failed",
      status: run.status,
      text,
      ...(removals.length === 0 ? {} : { removals }),
      ...(rules.length === 0 ? {} : { rules }),
      ...(processLostRun(view, run) ? { processLost: true } : {}),
      ...(failure === undefined ? {} : { failure }),
    };
  }
  return { kind: "pending" };
}

/**
 * Whether a started run ended because the server or the agent's process died. A Stop the server
 * did not live to finish ends the run as cancelled too, but leaves its interrupt request.
 */
function processLostRun(view: SessionTurnView, run: SessionTurnView["runs"][number]): boolean {
  return (
    run.status === "cancelled" &&
    run.startedAt != null &&
    !(view.turnItems ?? []).some(
      (item) => item.runId === run.id && item.type === "run_interrupt_request",
    )
  );
}

/** The provider error that ended a run: its last `error` turn item. */
function runFailure(view: SessionTurnView, runId: string): RunFailure | undefined {
  const failure = (view.turnItems ?? [])
    .filter((item) => item.runId === runId && item.type === "error")
    .at(-1)?.failure;
  if (typeof failure !== "object" || failure === null) return undefined;
  const { class: kind, message, code } = failure as Record<string, unknown>;
  if (typeof kind !== "string" || typeof message !== "string") return undefined;
  return { class: kind, message, code: typeof code === "string" ? code : null };
}

/**
 * Whether a member already has work out: a running request, or a task waiting for it. The same
 * rule as the server's hand-off refusal, so a hand-off the tool reported as sent is not refused here.
 */
function isWorkingMember(
  state: Pick<AgentsWorkspaceState, "groupRequests" | "tasks">,
  agentId: string,
): boolean {
  return memberHasWorkOut(state, agentId);
}

/** What a member is working on now, for the note that refuses more work for it. */
function currentWorkText(
  state: Pick<AgentsWorkspaceState, "groupRequests" | "tasks">,
  agentId: string,
): string {
  const running = (state.groupRequests ?? []).find(
    (request) => request.agentId === agentId && request.status === "running",
  );
  const title =
    running?.text ??
    state.tasks
      .filter(
        (task) =>
          task.agentId === agentId && (task.status === "queued" || task.status === "running"),
      )
      .at(-1)?.title ??
    "";
  return `"${taskHeadline(title)}"`;
}

/**
 * A handed-out task whose session never started (the start was refused or failed) ends as failed
 * with a note, so its member is not taken as busy with it forever and the manager can hand it out
 * again.
 */
/**
 * Hand-offs a closed or crashed app left queued with no request: their session never started and
 * nothing will start it, yet they keep the member busy. Run once the workspace has loaded; each
 * ends as failed with a note. Queue tasks and tasks a request holds are left alone.
 */
export function failStrandedHandoffs(
  state: AgentsWorkspaceState,
  input: { readonly at: string; readonly newId: () => string },
): AgentsWorkspaceState {
  const held = new Set(
    (state.groupRequests ?? []).flatMap((request) =>
      request.handoffTaskId === undefined ? [] : [request.handoffTaskId],
    ),
  );
  const stranded = state.tasks.filter(
    (task) =>
      task.status === "queued" &&
      task.queue === undefined &&
      task.assignedBy !== undefined &&
      task.assignedBy !== task.agentId &&
      !held.has(task.id),
  );
  return stranded.reduce(
    (current, task) => failUnstartedTask(current, { taskId: task.id, ...input }),
    state,
  );
}

export function failUnstartedTask(
  state: AgentsWorkspaceState,
  input: { readonly taskId: string; readonly at: string; readonly newId: () => string },
): AgentsWorkspaceState {
  const task = state.tasks.find((candidate) => candidate.id === input.taskId);
  if (task === undefined || task.status !== "queued") return state;
  const started = (state.groupRequests ?? []).some(
    (request) => request.handoffTaskId === task.id && request.status === "running",
  );
  if (started) return state;
  const agent = state.agents.find((candidate) => candidate.id === task.agentId);
  const groupId = agent?.groupId ?? null;
  const note: WorkspaceMessage = {
    id: input.newId(),
    role: "system",
    text: msg("@{name} did not get {task}: its session could not start. Hand it out again.", {
      name: agent?.name ?? "",
      task: `"${taskHeadline(task.title)}"`,
    }),
    at: input.at,
    visibility: "group",
  };
  return {
    ...state,
    tasks: state.tasks.map((candidate) =>
      candidate.id === task.id
        ? {
            ...candidate,
            status: "failed" as const,
            finishedAt: input.at,
            result: msg("Its session could not start."),
          }
        : candidate,
    ),
    messages:
      groupId === null
        ? state.messages
        : { ...state.messages, [groupId]: [...(state.messages[groupId] ?? []), note] },
    updatedAt: input.at,
  };
}

/**
 * Posts the session's answer as the request's one final group message and settles the agent.
 * Idempotent: a request that is no longer running is left as it is.
 */
export function settleGroupRequest(
  before: AgentsWorkspaceState,
  input: {
    readonly requestId: string;
    readonly succeeded: boolean;
    /** Re-settle a stopped or failed request when the same run answers late. */
    readonly revive?: boolean;
    /** Why the run failed, when the provider said. */
    readonly failure?: RunFailure | undefined;
    readonly text: string;
    /** A stopped run's partial work, kept apart from its final answer. */
    readonly workSoFar?: string;
    /** The run's own end status, shown in the one stopped note. */
    readonly status?: string;
    readonly at: string;
    readonly newId: () => string;
    /** The run wrote nothing: its turn stays in its session and goes to no one. */
    readonly silent?: boolean;
    /** Where the member said its task stands; absent, an answered task is done. */
    readonly mark?: TeamTaskMark | undefined;
    /** It answered nothing and sent nothing: `text` only says so, and the task is not done. */
    readonly unanswered?: boolean;
    /** The run's team_send messages, posted to the team chat and routed to whom they mention. */
    readonly sends?: ReadonlyArray<TeamSend>;
    /** The manager's team_queue_* calls; anyone else's are refused with a note. */
    readonly queueOps?: ReadonlyArray<QueueOp>;
    /** A take-over turn edited files or committed instead of handing the work on. */
    readonly overstepped?: boolean;
    /** The harness new members get when an applied workflow adds them. */
    readonly harness?: {
      readonly id: string;
      readonly label: string;
      readonly model: string;
    } | null;
  },
): AgentsWorkspaceState {
  const request = (before.groupRequests ?? []).find(
    (candidate) => candidate.id === input.requestId,
  );
  if (request === undefined || (request.status !== "running" && input.revive !== true))
    return before;
  // A run that stopped without a provider error is stopped work, not a failure. The
  // session reports "interrupted" or "cancelled" for both the user's Stop and a lost app.
  const stoppedWithoutFailure =
    !input.succeeded &&
    input.failure === undefined &&
    (input.status === "interrupted" || input.status === "cancelled");
  // A run that stopped before finishing shows its partial text only as work left for a taker;
  // it is never the member's answer. A request that failed before it ran keeps its reason.
  const stoppedRun = !input.succeeded && input.workSoFar !== undefined;
  const workSoFar = input.workSoFar ?? "";
  const log = before.messages[request.groupId] ?? [];
  const group = before.groups.find((candidate) => candidate.id === request.groupId);
  const depth = (request.depth ?? 0) + 1;
  // How many hand-offs one user message may set off is a team setting (managerPackage).
  const limit = group === undefined ? 0 : managerSettings(group).handoffLimit;
  // The manager's queue changes apply when its turn ends (see taskQueue), before its hand-offs, so
  // a card it made and handed out in one turn is there to take.
  const queueOps = input.succeeded ? (input.queueOps ?? []) : [];
  const queued: ReturnType<typeof applyQueueOps> =
    queueOps.length === 0
      ? { tasks: before.tasks, notes: [], renumbered: new Map() }
      : group === undefined || group.deputyId !== request.agentId
        ? {
            tasks: before.tasks,
            notes: [msg("Only the team manager can queue tasks.")],
            renumbered: new Map(),
          }
        : applyQueueOps(before, {
            groupId: request.groupId,
            managerId: request.agentId,
            ops: queueOps,
            at: input.at,
            newId: input.newId,
            depth,
            handoffLimit: limit,
            stoppedTaskIds: stoppedTaskIds(before),
            ...(request.handoffTaskId === undefined ? {} : { parentTaskId: request.handoffTaskId }),
          });
  const state: AgentsWorkspaceState = { ...before, tasks: queued.tasks };
  const workflow = extractMermaidBlock(input.text);
  // A diagram with unreadable lines is not applied: replacing links wholesale would drop work.
  const workflowErrors = workflow === null ? [] : parseMermaidWorkflow(workflow).errors;
  // Outside "Ask me first", a workflow the deputy draws is applied right away, as it said it
  // would; otherwise the user applies it from the chat.
  const autoApply =
    input.succeeded &&
    workflow !== null &&
    workflowErrors.length === 0 &&
    group !== undefined &&
    !isGroupDeleted(group) &&
    deputyAppliesWorkflows(request.agentId, group);
  // Work is handed out with team_send or a ```tasks block, along the workflow
  // (mayHandTo) or up the chain of the task being worked on, to raise a problem (chainAbove).
  const others =
    group === undefined
      ? []
      : state.agents.filter(
          (member) => member.groupId === group.id && member.id !== request.agentId,
        );
  const above = new Set(chainAbove(state, request.handoffTaskId).map((member) => member.id));
  const reachable =
    group === undefined
      ? []
      : others.filter(
          (member) =>
            above.has(member.id) || mayHandTo(group, request.agentId, member.id, state.edges),
        );
  // team_send's `@name: what to do` lines hand out work, each with the message's other lines as
  // a shared brief written once.
  const cardHandouts = (input.sends ?? []).flatMap((send, index) => {
    const { tasks: lines, cardLines } = teamSendLineTasks(send.message, send.tasks ?? []);
    return (send.tasks ?? []).map((entry, at) => {
      const card = queued.renumbered.get(entry.card) ?? entry.card;
      const alone = at === 0 && lines.length === 0;
      const own = cardLines.find(
        (line) => teamMemberKey(line.to) === teamMemberKey(entry.to),
      )?.task;
      return {
        card,
        handoff: {
          to: entry.to,
          task: `card #${card}: ${own ?? send.message}`,
          send: index,
          ...(send.worktree === undefined ? {} : { worktree: send.worktree }),
          // oxlint-disable-next-line t3code/no-untranslated-copy -- names the card, matched by cardReference
          ...(alone ? {} : { chatText: `card #${card}` }),
        } satisfies TeamHandoff,
      };
    });
  });
  // A new card the queue refused has no text to hand out: say so instead of sending the message.
  const teamIds = new Set([...others.map((member) => member.id), request.agentId]);
  const missingCards = [...new Set(cardHandouts.map(({ card }) => card))].filter(
    (card) =>
      !state.tasks.some(
        (task) =>
          task.card === card &&
          (task.queue === undefined
            ? teamIds.has(task.agentId)
            : task.queue.groupId === request.groupId),
      ),
  );
  const handoffs: ReadonlyArray<TeamHandoff> = [
    // Several lines under one brief are one piece of work: the brief gets a parent card.
    ...(input.sends ?? []).flatMap((send, index) => {
      const where = send.worktree === undefined ? {} : { worktree: send.worktree };
      const { brief, tasks: lines } = teamSendLineTasks(send.message, send.tasks ?? []);
      const tasks = lines.map((task, at) => ({
        ...task,
        ...where,
        send: index,
        // The first hand-off shows the shared brief; the others only what is theirs.
        ...(at === 0 || brief === ""
          ? {}
          : { chatText: task.task.slice(0, -brief.length).trimEnd() }),
      }));
      if (tasks.length < 2) return tasks;
      const title =
        brief
          .split("\n")
          .find((line) => line.trim() !== "")
          ?.trim() ?? tasks.map((task) => `@${task.to}`).join(", ");
      return tasks.map((task) => ({ ...task, batch: { key: `${request.id}:${index}`, title } }));
    }),
    // Board cards handed out by number go out with the message as their brief (takePoolCards).
    ...cardHandouts
      .filter(({ card }) => !missingCards.includes(card))
      .map(({ handoff }) => handoff),
  ];
  const asked =
    input.succeeded && group !== undefined ? taskAssignments(input.text, others, handoffs) : [];
  // A direct hand-off is one task per member: it reports back when that one is done. The manager
  // hands out the rest itself as members report back.
  const firstFor = new Set<string>();
  const wanted = asked.filter((assignment) => {
    if (firstFor.has(assignment.agentId)) return false;
    firstFor.add(assignment.agentId);
    return true;
  });
  const doubled = [
    ...new Set(
      asked
        .filter((assignment) => !wanted.includes(assignment))
        .map((assignment) => others.find((member) => member.id === assignment.agentId)!.name),
    ),
  ];
  const tooDeep = wanted.length > 0 && depth > limit;
  const reachableIds = new Set(reachable.map((member) => member.id));
  // A hand-off line that cannot be sent sends nothing; say so instead of letting a claim stand.
  const unknown =
    input.succeeded && group !== undefined ? unknownTaskNames(input.text, others, handoffs) : [];
  const unlinked = [
    ...new Set(
      wanted
        .filter((assignment) => !reachableIds.has(assignment.agentId))
        .map((assignment) => others.find((member) => member.id === assignment.agentId)!.name),
    ),
  ];
  // A member that is already working, or has a task waiting in the queue for it, would run this
  // work a second time in its session: it is refused instead, like an unknown or unlinked name.
  const busy = [
    ...new Set(
      wanted
        .filter(
          (assignment) =>
            reachableIds.has(assignment.agentId) && isWorkingMember(state, assignment.agentId),
        )
        .map((assignment) => assignment.agentId),
    ),
  ];
  // Work another member already runs, or the same work twice in this reply, goes to one member:
  // a manager re-reading the queue once handed one issue to five members in a row.
  const heldTaskIds = new Set(
    (state.groupRequests ?? []).flatMap((candidate) =>
      candidate.interrupted !== undefined && candidate.handoffTaskId !== undefined
        ? [candidate.handoffTaskId]
        : [],
    ),
  );
  const liveTasks = state.tasks.filter((task) => !heldTaskIds.has(task.id));
  const duplicates: Array<{
    readonly agentId: string;
    readonly owner: string;
    readonly title: string;
  }> = [];
  for (const [index, assignment] of wanted.entries()) {
    if (!reachableIds.has(assignment.agentId) || busy.includes(assignment.agentId)) continue;
    const owner =
      runningWorkOwner(
        liveTasks,
        others.filter((member) => member.id !== assignment.agentId),
        assignment.title,
      )?.name ??
      others.find((member) =>
        wanted
          .slice(0, index)
          .some(
            (earlier) =>
              earlier.agentId === member.id &&
              reachableIds.has(earlier.agentId) &&
              !busy.includes(earlier.agentId) &&
              sameTeamWork(earlier.title, assignment.title),
          ),
      )?.name;
    if (owner !== undefined) {
      duplicates.push({ agentId: assignment.agentId, owner, title: assignment.title });
    }
  }
  const sender = state.agents.find((candidate) => candidate.id === request.agentId);
  const takeOver =
    group === undefined ? null : stoppedWorkTakenBy(state, group, request, input.succeeded);
  // The user stopped this run: whoever asked for the work (or the manager) is told, so its next
  // turn knows the work did not finish and why.
  const stoppedByUser = request.stopRequested === true && !input.succeeded;
  // A run the manager cancelled: its note is already in the chat, and the manager asked for it.
  const cancelled = stoppedByUser && request.cancelledBy !== undefined;
  const note = (text: string): WorkspaceMessage => ({
    id: input.newId(),
    role: "system",
    text,
    at: input.at,
    visibility: "group",
  });
  const plainName = (name: string) => name.trim().replace(/^@/, "").toLowerCase();
  // A drawn workflow that did not reach the canvas says so, so nobody waits on it.
  const workflowNotApplied: ReadonlyArray<WorkspaceMessage> =
    !input.succeeded ||
    workflow === null ||
    autoApply ||
    group === undefined ||
    isGroupDeleted(group)
      ? []
      : [
          note(
            workflowErrors.length > 0
              ? msg(
                  "The workflow {name} drew was not applied: these lines could not be read: {lines}. Ask for it again with those lines fixed.",
                  {
                    name: sender?.name ?? "",
                    lines: workflowErrors
                      .slice(0, 3)
                      .map((line) => `\`${line}\``)
                      .join(", "),
                  },
                )
              : msg(
                  "The workflow {name} drew is only proposed: press Apply workflow under it to put it on the team canvas.",
                  { name: sender?.name ?? "" },
                ),
          ),
        ];
  const notSent: ReadonlyArray<WorkspaceMessage> = [
    ...(unknown.length === 0
      ? []
      : [
          note(
            msg("Not handed out: no team member is named {names}.", {
              names: unknown.map((name) => `@${name}`).join(", "),
            }),
          ),
        ]),
    ...(missingCards.length === 0
      ? []
      : [
          note(
            msg("Not handed out: {cards} is not on the board.", {
              cards: missingCards.map((card) => `card #${card}`).join(", "),
            }),
          ),
        ]),
    ...(unlinked.length === 0 || tooDeep
      ? []
      : [
          note(
            msg("Not handed out: @{from} is not linked to {names} in the team workflow.", {
              from: sender?.name ?? "",
              names: unlinked.map((name) => `@${name}`).join(", "),
            }),
          ),
        ]),
    ...(doubled.length === 0
      ? []
      : [
          note(
            msg(
              "Not handed out: {names} already got a task in this reply. Hand out one task per member; queue the rest, or hand them out as members report back.",
              { names: doubled.map((name) => `@${name}`).join(", ") },
            ),
          ),
        ]),
    ...duplicates.map((duplicate) =>
      note(
        msg(
          "Not handed out to @{name}: @{owner} is already working on {task}. One member per task.",
          {
            name: others.find((member) => member.id === duplicate.agentId)?.name ?? "",
            owner: duplicate.owner,
            task: `"${taskHeadline(duplicate.title)}"`,
          },
        ),
      ),
    ),
    ...busy.map((agentId) => {
      const member = others.find((candidate) => candidate.id === agentId)!;
      return note(
        msg(
          "Not handed out: @{name} is still working on {task}. Wait for its answer, then hand it out again.",
          { name: member.name, task: currentWorkText(state, agentId) },
        ),
      );
    }),
    ...(takeOver === null
      ? []
      : [
          note(
            msg("@{name} stopped before finishing; @{manager} takes over its work.", {
              name: sender?.name ?? "",
              manager: takeOver.name,
            }),
          ),
        ]),
    ...(input.overstepped === true
      ? [
          note(
            msg(
              "@{manager} took over a stopped member's work and did it itself instead of handing it on.",
              { manager: sender?.name ?? "" },
            ),
          ),
        ]
      : []),
    ...(tooDeep
      ? [
          note(
            msg(
              "Stopped handing out: this request already went through {count} hand-offs. Reply in the chat to continue.",
              { count: limit },
            ),
          ),
        ]
      : []),
  ];
  const handedOut = tooDeep
    ? []
    : wanted
        .filter(
          (assignment) =>
            reachableIds.has(assignment.agentId) &&
            !busy.includes(assignment.agentId) &&
            !duplicates.some((duplicate) => duplicate.agentId === assignment.agentId),
        )
        .map((assignment): WorkspaceTask => ({
          id: input.newId(),
          ...(assignment.chatText === undefined ? {} : { chatText: assignment.chatText }),
          agentId: assignment.agentId,
          title: assignment.title,
          status: "queued",
          progress: 0,
          startedAt: input.at,
          finishedAt: null,
          result: "",
          assignedBy: request.agentId,
          depth,
          ...(assignment.worktree === undefined ? {} : { worktree: assignment.worktree }),
          ...(assignment.batch === undefined ? {} : { cardBatch: assignment.batch }),
          // The work the assigner was itself asked for, so it can report back up the chain.
          ...(request.handoffTaskId === undefined ? {} : { parentTaskId: request.handoffTaskId }),
        }));
  // `card #N` of a card waiting in the pool takes it (see takePoolCards).
  const { taken: takenFromPool, assigned } = takePoolCards(state, handedOut, request.groupId);
  // A team_send whose hand-offs all went out shows as those `A → @B` messages, not a second time
  // as a message of its own.
  const shownAsHandoffs = (index: number) => {
    const own = handoffs.filter((handoff) => handoff.send === index);
    return (
      own.length > 0 &&
      own.every((handoff) =>
        wanted.some(
          (assignment) =>
            assignment.send === index &&
            plainName(others.find((member) => member.id === assignment.agentId)?.name ?? "") ===
              plainName(handoff.to) &&
            assigned.some((task) => task.agentId === assignment.agentId),
        ),
      )
    );
  };
  // A member answering a hand-off replies to whoever asked, like a person in a group chat.
  const handOff = state.tasks.find((task) => task.id === request.handoffTaskId);
  const askedBy = handOff?.assignedBy ?? null;
  const replier = state.agents.find((candidate) => candidate.id === request.agentId);
  const toldOfStop =
    !stoppedByUser || cancelled
      ? undefined
      : state.agents.find(
          (candidate) =>
            candidate.id === (askedBy ?? group?.deputyId) &&
            candidate.id !== request.agentId &&
            candidate.groupId === request.groupId,
        );
  // Stop all stops the whole team, so the manager hears of every member it stopped, even one
  // another member asked: its next turn must know who is stopped and not count on them.
  const managerId = group?.deputyId ?? null;
  const teamStopped = request.teamStop === true || request.interrupted?.teamStop === true;
  const managerAlsoTold =
    stoppedByUser &&
    !cancelled &&
    teamStopped &&
    managerId !== null &&
    managerId !== request.agentId &&
    managerId !== toldOfStop?.id
      ? managerId
      : null;
  const stopNote: ReadonlyArray<WorkspaceMessage> =
    !stoppedByUser || cancelled
      ? []
      : [
          {
            id: input.newId(),
            role: "system",
            text:
              toldOfStop === undefined
                ? msg("You stopped @{name}.", { name: replier?.name ?? "" })
                : msg("You stopped @{name}; @{manager} was told.", {
                    name: replier?.name ?? "",
                    manager: toldOfStop.name,
                  }),
            at: input.at,
            visibility: "group",
          },
        ];
  // One stopped note for one stopped run: the user's stop, a take-over, or neither.
  const stoppedNote: ReadonlyArray<WorkspaceMessage> =
    !stoppedRun || stoppedByUser || takeOver !== null
      ? []
      : [
          {
            id: input.newId(),
            role: "system",
            text: msg("@{name} stopped before finishing ({status}).", {
              name: replier?.name ?? "",
              status: input.status ?? "failed",
            }),
            at: input.at,
            visibility: "group",
          },
        ];
  // Only a run that wrote nothing stays out of the chat. A guess from the text ("no ?") hid
  // questions and reports the user needed.
  // Only an answered run can be silent; a stopped one always shows what it did. A message the user
  // wrote in the chat always gets an answer there, even that nothing was written.
  const askedInChat = log.some(
    (message) =>
      message.id === request.messageId &&
      message.role === "user" &&
      message.senderId == null &&
      message.visibility !== "session",
  );
  const silent = input.silent === true && input.succeeded && !askedInChat;
  const noReport = input.failure?.class === NO_REPORT_FAILURE;
  // A member's team_send messages, each posted as its own chat message and told to whom it
  // mentions. One answering the hand-off, or naming the member who asked, is part of the report.
  // The run's last message is posted too, unless it is empty or only repeats one of them.
  const sendPosts: ReadonlyArray<WorkspaceMessage> = input.succeeded
    ? (input.sends ?? []).map((send, index) => {
        const answered = send.reply === undefined ? null : findTeamMessageByRef(log, send.reply);
        return {
          id: input.newId(),
          role: "agent" as const,
          text: send.message,
          at: input.at,
          senderId: request.agentId,
          recipientId: answered?.senderId ?? null,
          ...(answered === null ? {} : { replyToId: answered.id }),
          visibility: shownAsHandoffs(index) ? ("session" as const) : ("group" as const),
        };
      })
    : [];
  // Work the manager gave in a message instead of a task has no hand-off to answer: without this
  // a member that finished it without writing `@manager` left the team standing still.
  const answersManager =
    askedBy === null && request.answersManager === true && managerId !== request.agentId;
  const reportsTo = answersManager ? managerId : askedBy;
  const asker = reportsTo === null ? undefined : others.find((member) => member.id === reportsTo);
  const addressed = sendPosts.filter(
    (post) =>
      post.replyToId === request.messageId ||
      (asker !== undefined && mentionedMemberIds(post.text, [asker]).length > 0),
  );
  // The answer whoever asked hears, and the task's result.
  const lastText = input.text.trim();
  // With no last message either, what it sent to the chat is all there is to report.
  const reports =
    asker !== undefined && addressed.length === 0 && lastText === "" ? sendPosts : addressed;
  const repeated = sendPosts.some((post) => post.text.trim() === lastText);
  const sentInstead = sendPosts.length > 0 && (lastText === "" || repeated);
  const answer = [
    ...reports.map((post) => post.text),
    ...(reports.length > 0 && (lastText === "" || repeated) ? [] : [input.text]),
  ].join("\n\n");
  const final: WorkspaceMessage | null = stoppedRun
    ? null
    : {
        id: input.newId(),
        role: "agent",
        text: input.text,
        at: input.at,
        senderId: request.agentId,
        recipientId: askedBy,
        requestId: request.messageId,
        replyToId: request.messageId,
        visibility: silent || sentInstead ? "session" : "group",
        final: true,
        ...(autoApply ? { workflowApplied: true } : {}),
      };
  // Like a person in a group chat, a team_send message tells every member it @mentions, and the
  // sender of the message it answers. A member reaches only members linked to it in the
  // workflow (or above it on its task); the manager reaches everyone, and `@all` is every member.
  // The last message's @names stay text: it often names members only to report on them.
  const isManager = group?.deputyId === request.agentId;
  const told = new Map<string, { readonly messageIds: string[]; readonly texts: string[] }>();
  const notLinkedIds = new Set<string>();
  for (const post of sendPosts) {
    // Its `@name:` lines are hand-offs, told as tasks; only the rest of it mentions anyone.
    const { brief, tasks: lines } = teamSendTasks(post.text);
    const said = lines.length > 0 ? brief : post.text;
    const targets = new Set(
      isManager && MENTION_ALL.test(said)
        ? others.map((member) => member.id)
        : mentionedMemberIds(said, others),
    );
    if (post.recipientId != null) targets.add(post.recipientId);
    for (const id of targets) {
      // Whoever asked already hears the report; a member handed a task here gets the task.
      if (id === request.agentId || (id === reportsTo && reports.includes(post))) continue;
      if (assigned.some((task) => task.agentId === id)) continue;
      if (!others.some((member) => member.id === id)) continue;
      if (!reachableIds.has(id)) {
        notLinkedIds.add(id);
        continue;
      }
      const entry = told.get(id) ?? { messageIds: [], texts: [] };
      entry.messageIds.push(post.id);
      entry.texts.push(post.text);
      told.set(id, entry);
    }
  }
  const mentionTooDeep = told.size > 0 && depth > limit;
  const mentionTold = mentionTooDeep ? new Map<string, never>() : told;
  const mentionNames = (ids: Iterable<string>) =>
    [...ids].map((id) => `@${others.find((member) => member.id === id)?.name ?? id}`).join(", ");
  const mentionNotes: ReadonlyArray<WorkspaceMessage> = [
    ...(notLinkedIds.size === 0
      ? []
      : [
          note(
            msg("Not told: @{from} is not linked to {names} in the team workflow.", {
              from: sender?.name ?? "",
              names: mentionNames(notLinkedIds),
            }),
          ),
        ]),
    ...(mentionTooDeep
      ? [
          note(
            msg(
              "Not told: this request already went through {count} hand-offs, the team's limit, so {names} were not woken.",
              { count: limit, names: mentionNames(told.keys()) },
            ),
          ),
        ]
      : []),
  ];
  const base =
    autoApply && workflow !== null
      ? applyMermaidWorkflow(state, {
          groupId: request.groupId,
          parentId: request.agentId,
          code: workflow,
          harness: input.harness ?? null,
        })
      : state;
  const preliminaryStatus = input.succeeded
    ? ("completed" as const)
    : stoppedWithoutFailure
      ? ("idle" as const)
      : ("failed" as const);
  const markStatus = input.mark?.status;
  const unfinished: WorkspaceTask["unfinished"] =
    !input.succeeded || markStatus === "done"
      ? undefined
      : markStatus !== undefined
        ? {
            kind: markStatus,
            ...(input.mark?.note === undefined ? {} : { note: input.mark.note }),
          }
        : input.unanswered === true
          ? { kind: "unanswered" }
          : undefined;
  const settledTasks = [
    ...base.tasks
      .flatMap((task) => (takenFromPool.has(task.id) ? [] : [task]))
      .map((task) => {
        // Work that waits for a card taken from the pool now waits for the hand-off that took it.
        const ids = task.queue?.afterIds;
        return task.queue === undefined || ids?.some((id) => takenFromPool.has(id)) !== true
          ? task
          : {
              ...task,
              queue: { ...task.queue, afterIds: ids.map((id) => takenFromPool.get(id) ?? id) },
            };
      })
      .map((task) => {
        // A deputy's task waiting to be sent stays queued; a sent one is running.
        // A late answer of the same run also finishes the card its earlier end left open.
        const revived =
          input.revive === true &&
          task.id === request.handoffTaskId &&
          task.agentId === request.agentId &&
          (task.status === "failed" || task.status === "stopped");
        const settles =
          task.id === request.handoffTaskId
            ? task.status === "running" || revived
            : task.agentId === request.agentId &&
              (task.status === "running" ||
                (task.status === "queued" && task.assignedBy === undefined));
        const left = task.id === request.handoffTaskId ? unfinished : undefined;
        const { workSoFar: _partial, unfinished: _left, ...clean } = task;
        return settles
          ? {
              ...(revived ? clean : task),
              ...(left === undefined ? {} : { unfinished: left }),
              status:
                stoppedRun || stoppedWithoutFailure || left !== undefined
                  ? ("stopped" as const)
                  : input.succeeded
                    ? ("completed" as const)
                    : ("failed" as const),
              progress: input.succeeded && left === undefined ? 100 : task.progress,
              finishedAt: input.at,
              // The partial text is work left for a taker, not this task's answer.
              result: stoppedRun ? "" : answer,
              ...(stoppedRun && workSoFar.trim() !== "" ? { workSoFar } : {}),
            }
          : task;
      }),
    ...linkToTakeover(base.tasks, request.agentId, assigned),
  ];
  // A take-over's task finishes the failed task it replaced, so the original counts as done.
  const tasks = input.succeeded ? completeSuperseded(settledTasks, input.at) : settledTasks;
  const hitHandoffLimit =
    tooDeep || queued.notes.some((text) => text.startsWith("Stopped handing out:"));
  const status = input.succeeded && hitHandoffLimit ? ("waiting" as const) : preliminaryStatus;
  return {
    ...base,
    agents: base.agents.map((candidate) => {
      // A reply that only handed the work on is not an answer yet; the asker hears the real one.
      if (stoppedByUser && candidate.id === toldOfStop?.id) {
        const stoppedReply = {
          fromName: replier?.name ?? "",
          text: stoppedReplyText(input.workSoFar ?? input.text),
        };
        const replies = candidate.pendingReplies ?? [];
        if (request.interrupted?.toldManager !== true) {
          return { ...candidate, pendingReplies: [...replies, stoppedReply] };
        }
        // Told when the stop held the run: the notice it has not read yet is replaced, so it
        // hears the run is stopped once; one it already read gets a short update.
        const unread = replies.findIndex(
          (reply) =>
            reply.fromName === stoppedReply.fromName && reply.text.startsWith(HELD_STOP_NOTICE),
        );
        return {
          ...candidate,
          pendingReplies:
            unread === -1
              ? [
                  ...replies,
                  {
                    fromName: stoppedReply.fromName,
                    text: DISMISSED_STOP_NOTICE,
                  },
                ]
              : replies.map((reply, index) => (index === unread ? stoppedReply : reply)),
        };
      }
      if (
        candidate.id === reportsTo &&
        // With nobody taking the work over, the asker still hears that no report came.
        (input.succeeded || (noReport && takeOver === null)) &&
        assigned.length === 0 &&
        (!silent || reports.length > 0)
      ) {
        // The asker hears the reply with its next turn, not with a turn of its own.
        const reportId = reports.at(-1)?.id ?? final?.id;
        return {
          ...candidate,
          pendingReplies: [
            ...(candidate.pendingReplies ?? []),
            {
              fromName: replier?.name ?? "",
              text: answer,
              ...(reportId === undefined ? {} : { messageId: reportId }),
              // The manager's own place in the chain: rounds of messages never reach the limit.
              ...(answersManager
                ? { mention: { depth: Math.max(0, depth - 2), report: true } }
                : {}),
            },
          ],
        };
      }
      const mention = mentionTold.get(candidate.id);
      if (mention !== undefined) {
        // Read with its next turn, or woken for it when free (see mentionTurns).
        return {
          ...candidate,
          pendingReplies: [
            ...(candidate.pendingReplies ?? []),
            ...mention.texts.map((text, index) => ({
              fromName: replier?.name ?? "",
              text,
              messageId: mention.messageIds[index]!,
              mention: { depth, ...(isManager ? { byManager: true } : {}) },
            })),
          ],
        };
      }
      if (candidate.id === managerAlsoTold) {
        return {
          ...candidate,
          pendingReplies: [
            ...(candidate.pendingReplies ?? []),
            {
              fromName: replier?.name ?? "",
              text: stoppedReplyText(input.workSoFar ?? input.text),
            },
          ],
        };
      }
      if (candidate.id !== request.agentId) return candidate;
      const settled = releaseBackupModel(
        withoutSessionMissingWorktree(
          {
            ...candidate,
            status,
            progress: input.succeeded ? 100 : candidate.progress,
          },
          request,
          input,
        ),
        request,
        input.at,
      );
      // Even a workflow the deputy drew itself is told back on its next turn: what was applied
      // can differ from what it wrote (a node for the user dropped, labels and new prompts).
      return settled;
    }),
    tasks,
    messages: {
      ...base.messages,
      [request.groupId]: [
        ...log,
        ...(final === null ? [] : [final]),
        ...sendPosts,
        ...stopNote,
        ...stoppedNote,
        ...notSent,
        ...workflowNotApplied,
        ...mentionNotes,
        ...queued.notes.map(note),
      ],
    },
    groupRequests: (base.groupRequests ?? []).map((candidate) => {
      if (candidate.id === request.id) {
        return {
          ...candidate,
          status: input.succeeded
            ? ("done" as const)
            : stoppedWithoutFailure
              ? ("stopped" as const)
              : ("failed" as const),
          // Kept so the manager's wake can say why a member stopped.
          ...(input.succeeded || input.failure === undefined
            ? {}
            : { lastFailure: failureKey(input.failure) }),
          // Kept so the queue skips the member until its model changes (memberHeldAfterFailure).
          ...(input.succeeded ||
          input.failure === undefined ||
          stoppedWithoutFailure ||
          replier === undefined
            ? {}
            : { failedOn: teamMemberModelKey(replier) }),
        };
      }
      if (
        candidate.agentId === request.agentId &&
        candidate.status === "running" &&
        candidate.interrupted === undefined &&
        candidate.createdAt <= request.createdAt
      ) {
        return { ...candidate, status: "stopped" as const };
      }
      return candidate;
    }),
    updatedAt: input.at,
  };
}

/** Whether this agent is the deputy of a user-led team whose mode lets it apply workflows. */
function deputyAppliesWorkflows(agentId: string, group: WorkspaceGroup): boolean {
  return (
    group.ownerIsUser === true &&
    group.deputyId === agentId &&
    (group.decidePolicy ?? "balanced") !== "ask"
  );
}

const DEPUTY_POLICIES: ReadonlyArray<DeputyDecisionPolicy> = ["decide", "balanced", "ask"];

/** The deputy rule the team currently uses, or null when the agent is not this team's deputy. */
function deputyRule(agent: WorkspaceAgent, group: WorkspaceGroup): string | null {
  if (group.ownerIsUser !== true || group.deputyId !== agent.id) return null;
  return deputyInstructions(group.decidePolicy ?? "balanced");
}

/**
 * The agent's own instructions without the deputy rule older teams wrote into them, so the
 * session only hears the team's current rule.
 */
function ownInstructions(agent: WorkspaceAgent): string {
  let text = agent.instructions;
  for (const policy of DEPUTY_POLICIES) text = text.replace(deputyInstructions(policy), "");
  return text.trim();
}

/**
 * What a member does, in one line for its teammates' rosters, so a vague name or role still says
 * when to ask it. Empty when it only repeats the role.
 */
function memberDescription(member: Pick<WorkspaceAgent, "role" | "description">): string {
  const text = (member.description ?? "").replace(/\s+/g, " ").trim();
  if (text.toLowerCase() === (member.role ?? "").trim().toLowerCase()) return "";
  return text.length > 300 ? `${text.slice(0, 299).trimEnd()}…` : text;
}

/** What a session knows about its team; compared part by part to send only what changed. */
interface TeamSnapshot {
  readonly roster: string;
  readonly workflow: string;
  readonly tasks: string;
  readonly mode: string;
  /** The rules the user set for the team; the saved copy holds teamUserRulesKey instead. */
  readonly rules: string;
  /** The agent's own instructions; a workflow's `%% prompt` line can change them. */
  readonly instructions: string;
}

/**
 * The team as the agent should know it. The manager sees everyone and the whole workflow; any
 * other member sees only who it can talk to (the manager and its linked members, with their
 * roles), so a worker is not told about parts of the team it never deals with. Each turn sends
 * what changed (sessionTurnText), so a redrawn workflow reaches every member on its next turn.
 */
function teamSnapshot(input: {
  readonly agent: WorkspaceAgent;
  readonly group: WorkspaceGroup;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly tasks?: ReadonlyArray<WorkspaceTask>;
  /** Tasks whose runs the user or the manager stopped (see stoppedTaskIds). */
  readonly stoppedTaskIds?: ReadonlySet<string>;
  /** The project is a git repository, so a task may run in a worktree of its own. */
  readonly gitProject?: boolean | undefined;
}): TeamSnapshot {
  const everyone = [input.agent, ...input.members.filter((member) => member.id !== input.agent.id)];
  const manager = everyone.find((member) => member.id === input.group.deputyId) ?? null;
  const isDeputy = manager?.id === input.agent.id;
  // Without a manager in the team there is no one coordinating, so everyone sees all of it.
  const seesWholeTeam = isDeputy || manager === null;
  const ids = new Set(everyone.map((member) => member.id));
  const teamEdges = input.edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target));
  const contacts = everyone.filter((member) =>
    mayHandTo(input.group, input.agent.id, member.id, teamEdges),
  );
  const line = (member: WorkspaceAgent) => {
    const about = memberDescription(member);
    return `- @${member.name}${member.role ? ` (${member.role})` : ""}${
      member.id === manager?.id ? " (team manager)" : ""
    }${member.id === input.agent.id ? " (you)" : about === "" ? "" : `: ${about}`}`;
  };
  const roster = [
    ...(input.group.ownerIsUser === true
      ? ["- the user (team leader, writes in the team chat)"]
      : []),
    ...(seesWholeTeam ? everyone : [input.agent, ...contacts]).map(line),
  ].join("\n");
  // Members' prompts stay out: they are long, each agent has its own, and they would make every
  // prompt edit resend the whole workflow.
  const workflow = seesWholeTeam
    ? workflowToMermaid(
        everyone.map((member) => ({ ...member, instructions: "" })),
        teamEdges,
      )
    : "";
  const rule = deputyRule(input.agent, input.group);
  // Only the manager sees the team's open tasks, as it alone sees the whole team. Its own are left
  // out: the message it is answering is one, and listing it reads as work already handed out.
  const teamTasks = (seesWholeTeam ? (input.tasks ?? []) : []).filter(
    (task) =>
      (task.status === "queued" ||
        task.status === "running" ||
        (task.status === "stopped" &&
          task.cancelled === true &&
          task.returned !== true &&
          !(input.tasks ?? []).some((other) => other.supersedes === task.id))) &&
      task.agentId !== input.agent.id,
  );
  // Work a member failed and the manager took over but could not hand on yet stays in view.
  const notHandedOn = isDeputy ? takeoversNotHandedOn(input.tasks ?? []) : [];
  const tasks =
    teamTasks.length === 0 && notHandedOn.length === 0
      ? ""
      : [
          "Open team tasks:",
          ...teamTasks.slice(0, 20).map((task) => {
            const assignee = everyone.find((member) => member.id === task.agentId);
            // A stopped run's task is still open, but nobody works on it until the user continues.
            const status =
              task.cancelled === true
                ? task.returning !== undefined
                  ? "stopping, then it goes back to To do"
                  : task.status === "stopped"
                    ? "cancelled, nobody is on it; team_task_return puts it back in To do"
                    : "stopping"
                : input.stoppedTaskIds?.has(task.id) === true
                  ? "stopped, waits for the user to press Continue or Dismiss"
                  : task.status;
            return `- ${task.card === undefined ? "" : `card #${task.card}: `}${taskHeadline(task.title)} -> @${assignee?.name ?? task.agentId} (${status})`;
          }),
          ...notHandedOn.slice(0, 20).map((task) => {
            const assignee = everyone.find((member) => member.id === task.agentId);
            return `- ${task.card === undefined ? "" : `card #${task.card}: `}${taskHeadline(task.title)} -> @${assignee?.name ?? task.agentId} (failed, not handed on yet: hand it to a free member)`;
          }),
        ].join("\n");
  const mode = [
    teamRules({
      isDeputy,
      managerName: manager?.name ?? null,
      contactNames: contacts.map((member) => member.name),
      gitProject: input.gitProject === true,
    }),
    ...(seesWholeTeam
      ? [
          deputyAppliesWorkflows(input.agent.id, input.group)
            ? "A ```mermaid workflow in your reply is applied to the team canvas as soon as you answer."
            : "A ```mermaid workflow in your reply is only proposed: the user applies it with a button, so do not say it is applied.",
          ...(input.group.requireApproval === true && isDeputy
            ? [
                "The user requires approval: your task plans and workflows wait for them before they are applied.",
              ]
            : []),
        ]
      : []),
    ...(rule === null ? [] : [`How you decide (the user set this for the team): ${rule}`]),
  ].join("\n");
  const instructions = input.agent.profileId === undefined ? ownInstructions(input.agent) : "";
  return {
    roster,
    workflow,
    tasks,
    mode,
    rules: teamUserRulesText(input.group),
    instructions,
  };
}

/**
 * How agents talk in a team: each works in its own session and only its final answer is shared;
 * hand-offs follow the workflow's links; no small talk, since every message costs a model turn.
 */
function teamRules(input: {
  readonly isDeputy: boolean;
  readonly managerName: string | null;
  /** Who this agent may hand work to (mayHandTo). */
  readonly contactNames: ReadonlyArray<string>;
  readonly gitProject: boolean;
}): string {
  // Whom this agent answers to, so a member knows where its replies go.
  const chain = input.isDeputy
    ? "- You are the team manager: the user leads the team and you report to them. You hand work to members and hear their replies; you may go straight to any member, such as the one who raised a problem."
    : "- Whoever hands you work is who you report to. Hand work on along the workflow; only to raise a problem in earlier work may you go straight to someone further up the task (they are named when you are asked).";
  const reach = input.isDeputy
    ? "You may hand work to any member."
    : input.contactNames.length === 0
      ? "There is no one you can hand work to, so do the work yourself."
      : `You may hand work only to: ${input.contactNames.map((name) => `@${name}`).join(", ")}.`;
  return [
    "Team rules:",
    "- You are one member of a group chat. Work in your own session; only your reply is posted.",
    chain,
    "- A task handed to you is Working on the board until you say otherwise. Right before your final answer call team_task_status: `done` only when all of it is finished and checked, `blocked` when something keeps you from finishing (say what), `working` when it is not finished yet. Your final answer is always posted to the team chat, so do not also send it with team_send.",
    `- ${reach} Hand off with one team_send call listing everything you hand out now, so the members start at the same time: write what the tasks share once (context, rules, how to report), then one \`@name: what to do\` line per task, with the name as in the roster; each member gets its line with the shared part. One task at a time per member: never two tasks for one member in a call, and nothing for a member still working on one; each reports back when it is done. Without that tool, use a \`\`\`tasks block: start each task with an \`@name: what to do\` line; its details may follow on the lines below, up to the next \`@name:\` line.`,
    ...(input.isDeputy
      ? [
          "- When there are more tasks than one per member, or a task waits for another, hand out one task per free member now, and keep the rest in your own list. Members get nothing by themselves: each time one reports back you are woken, so give it its next task with team_send then, until nothing is left. Cards already waiting in To do go out the same way, by number (`tasks`). Change those with team_queue_edit, team_queue_move (their order) and team_queue_remove.",
        ]
      : []),
    ...(input.isDeputy
      ? [
          "- Work that is still needed but went wrong (the wrong member, a wrong text, stuck or failing): take the card back with one team_task_return call, which stops the member and can give the card new text, and a place in To do; then hand it out again with team_send. Work nobody should do any more, or the same work given to two: end the run with team_cancel and a one-sentence reason.",
        ]
      : []),
    ...(input.isDeputy && input.gitProject
      ? [
          "- Say where each task you hand out or queue runs with `worktree`: `false` for work that changes no files, such as a review, a question or research, so the member works in the project folder; `true` for code changes on a branch of their own, such as work that ends in a pull request, or work that must check out another branch. Left out, the team's setting decides. On team_send it covers every task of that call, so send each kind of work in its own call.",
        ]
      : []),
    `- ${
      input.isDeputy
        ? "Hand work out only when it is worth it: small or single tasks (reading the project, answering, a short look, a change to a few files) you do yourself; split work across members only when it is large and its parts can run at the same time. Never bring members in just to keep them busy."
        : "A task you can do yourself, do yourself: hand part of it on only when that part is large and someone you may hand to fits it better. Finished work goes on to the next step your workflow links you to (such as a reviewer) without waiting for the manager to send it there."
    }`,
    `- To tell members something (a question, a blocker, or finished work for the next step in the workflow), call the team_send tool: @name each member who should get it${input.isDeputy ? ", or @all for every member. That only tells them: work you want done, also stopped work to go on with, goes out as a task for each member" : "; you may mention only members you may hand work to, and whoever asked you"}. Set \`reply\` to the id shown in front of the message you answer (such as #m4f2a9c) instead of quoting it.`,
    "- Team work lives on the team's board, never in project tasks or issues: do not use project task or issue tools for it. Work handed out with team_send becomes a card by itself. A card already waiting in To do goes out with team_send `tasks: [{ card: N, to: name }]`, all the cards handed out now in one call; each member gets the card's text and your message.",
    "- Every task is a card on the team's board (card #N in your task list). To hand on, retry or review the work of a card, name it in the task as `card #N`: one member holds a card at a time. Work several members do side by side, such as variants of one thing, is a card each; never name one card for all of them.",
    "- The board follows the chat: finished work you hand with `card #N` to someone who checks it (such as a reviewer) moves the card to Checking. A reviewer approves by answering without handing it on (the card is Done), or sends it back by handing `card #N` to whoever did it, with what to fix (Working again).",
    "- No greetings, thanks, acknowledgements or status pings, and never hand off just to confirm, say hello or report that you started.",
    "- When you hand work off, do not do it yourself in the same reply; just say whom you asked. When someone asks you, reply to them with the result only.",
  ].join("\n");
}

function parseSnapshot(
  key: string | undefined,
): (Omit<TeamSnapshot, "instructions"> & { readonly instructions: string | null }) | null {
  if (key === undefined) return null;
  try {
    const value = JSON.parse(key) as Partial<TeamSnapshot>;
    return typeof value.roster === "string" &&
      typeof value.workflow === "string" &&
      typeof value.mode === "string"
      ? {
          roster: value.roster,
          workflow: value.workflow,
          tasks: typeof value.tasks === "string" ? value.tasks : "",
          mode: value.mode,
          rules: typeof value.rules === "string" ? value.rules : "",
          // A key saved before instructions were part of it: assume the session has them.
          instructions: typeof value.instructions === "string" ? value.instructions : null,
        }
      : null;
  } catch {
    // A key saved before snapshots were stored part by part.
    return null;
  }
}

const WORKFLOW_FORMAT = [
  "To design or change the team workflow, answer with one ```mermaid flowchart the team page can apply:",
  '- start with `flowchart LR`; give every member a node whose label is exactly its name, e.g. `kilo_code_3["Kilo Code 3"]`',
  "- draw each link as an arrow with what it means on its label: `a -->|delegates| b`, `b -->|reports to| a`, `a -->|then| b` (b waits for a), `a <-->|talks| b`",
  "- add `on failure`, `on success` or `on approval` to a label for conditional paths, and `max N` to cap a loop, e.g. `qa -->|delegates on failure, max 3| dev`",
  "- add `%% prompt <node id>: <instruction>` comment lines for each member's role instructions",
  "Use only the members listed; a node with a new name adds a new member. The user leads from the team chat and is not a node.",
].join("\n");

const mermaidBlock = (code: string) => `\`\`\`mermaid\n${code}\n\`\`\``;

/**
 * What the agent's session receives for a team request. The session keeps its history, so the
 * team (and how to draw a workflow) is sent once, on the first turn; later turns carry only the
 * parts that changed since, as a short note, and otherwise just the user's message.
 */
/**
 * How an agent in its own git worktree shares its work. The app makes and keeps the worktrees: a
 * member has one worktree, each task starts a new branch in it and its old branches stay, so no
 * agent creates or removes worktrees itself.
 */
function worktreeRules(manager: boolean): string {
  return [
    "Your workspace:",
    "- You work in your own git worktree, on your own branch, so teammates' edits never collide with yours. `git branch --show-current` names your branch; `git rev-parse --show-toplevel` gives your worktree's path.",
    "- Teammates do not see your files. Commit your work before you hand it on or report back, and say which branch it is on, so the next member can `git merge` it.",
    "- Work only in this worktree. Never create another worktree or clone (no `git worktree add`), and never remove one, even when a task says so: the app does both.",
    manager
      ? "- Members get their own worktrees and branches from the app too. Never tell them to create or remove worktrees; just hand out the work and ask for the branch in their reply."
      : "- The app keeps your worktree across tasks: when a task is done its branch stays, and your next task starts on a new branch in the same worktree. While you wait for a teammate you asked to report back, stay on the same branch, so your own commits are there to merge theirs into. Anything left uncommitted keeps the worktree as it is, so commit everything before you reply.",
  ].join("\n");
}

/**
 * How a member in the project folder of a git project works there: the user and other members
 * use the same checkout, so switching its branch or resetting it would pull work from under them.
 */
function sharedFolderRules(): string {
  return [
    "Your workspace:",
    "- You work in the project folder, which the user and other members use too. Never switch branches, check out a pull request, stash, reset or clean there; read other branches with `git diff`, `git show <branch>:<file>` or `gh pr diff`.",
    "- If the task names another branch, do not run `git checkout` or `git switch`: work on the folder's current branch, or tell the manager you need a worktree first.",
    "- Commit only files you changed. If the task needs a branch of its own, say so in your reply instead of switching.",
  ].join("\n");
}

/**
 * A short recap for a new session after a provider switch, so the agent does not start blank.
 * Only the visible conversation is used, and each line is clipped to keep the turn small.
 */
export function providerSwitchSummary(input: {
  readonly agent: WorkspaceAgent;
  readonly messages: ReadonlyArray<WorkspaceMessage>;
}): string {
  const recent = input.messages
    .filter(
      (message) =>
        message.visibility !== "session" &&
        (message.role === "user" || message.role === "agent") &&
        withoutTaskBlocks(workspaceMessageText(message.text)).trim().length > 0,
    )
    .slice(-6);
  const lines = recent.map((message) => {
    const text = withoutTaskBlocks(workspaceMessageText(message.text)).trim();
    const clipped = text.length > 300 ? `${text.slice(0, 300)}…` : text;
    const who =
      message.role === "user"
        ? "User"
        : message.senderId === input.agent.id
          ? input.agent.name
          : "Teammate";
    return `${who}: ${clipped}`;
  });
  return [
    "You are continuing this conversation in a new session because your provider changed.",
    lines.length === 0 ? "" : "Summary of the conversation so far:",
    ...lines,
  ]
    .filter((line) => line.length > 0)
    .join("\n");
}

/** What a standalone agent's session receives for a chat message. */
export function standaloneTurnText(input: {
  readonly agent: WorkspaceAgent;
  readonly text: string;
  readonly firstTurn: boolean;
  readonly heading?: string | undefined;
  /** A short recap when a provider switch moved the agent to a fresh session. */
  readonly carryover?: string | undefined;
  /** Replies that came in since its last turn (repliesBlock), read before the message. */
  readonly replies?: string | undefined;
  /** What the session last learned about starting work sessions (`WorkspaceAgent.sessionRosterKey`). */
  readonly previousGuideKey?: string | undefined;
}): { readonly text: string; readonly guideKey: string | undefined } {
  const heading = input.heading ?? "Message from the user";
  const message = labelledMessage(heading, input.text, input.replies);
  const { agent } = input;
  const guideKey = agentSessionGuideKey(agent);
  // The guide goes out once per session and again when the agent's profile changes.
  const guide =
    guideKey !== undefined && (input.firstTurn || input.previousGuideKey !== guideKey)
      ? agentSessionGuide(agent.profileId!)
      : "";
  if (!input.firstTurn) {
    return { text: guide === "" ? message : `${guide}\n\n${message}`, guideKey };
  }
  const lines = [
    `You are @${agent.name}${agent.role ? `, ${agent.role}` : ""}.`,
    "The user writes to you from your chat. Reply with the answer they should see there.",
    memberDescription(agent) === "" ? "" : `Your part: ${memberDescription(agent)}`,
    (agent.instructions ?? "").trim() === "" ? "" : `Your instructions:\n${agent.instructions}`,
    guide,
    input.carryover === undefined ? "" : input.carryover,
    message,
  ];
  return { text: lines.filter((line) => line.length > 0).join("\n\n"), guideKey };
}

function agentSessionGuideKey(agent: Pick<WorkspaceAgent, "profileId">): string | undefined {
  return agent.profileId === undefined ? undefined : `profile:${agent.profileId}`;
}

/** How a lone agent starts a work session as itself; each session is listed under it in the app. */
function agentSessionGuide(profileId: string): string {
  return [
    "Work sessions: this chat is for talking with the user. For a task that changes or studies a project, start a work session as yourself instead of doing it here:",
    `call \`t3_thread_launch\` with \`agentProfile: "${profileId}"\`, a short \`title\`, and the full task in \`message\`. Omit \`projectId\` for this chat's project; for another, take its id from \`t3_project_list\`.`,
    "After it returns, reply with one line saying what you started, ending with the `link` value from its result copied exactly; it is a Markdown link the user clicks to open the session. Answer questions and small requests here without a session.",
  ].join(" ");
}

export function sessionTurnText(input: {
  readonly agent: WorkspaceAgent;
  readonly group: WorkspaceGroup;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly tasks?: ReadonlyArray<WorkspaceTask>;
  readonly stoppedTaskIds?: ReadonlySet<string>;
  readonly text: string;
  readonly firstTurn: boolean;
  /** The team snapshot the session last received (`WorkspaceAgent.sessionRosterKey`). */
  readonly previousRosterKey?: string | undefined;
  /** What the message is, when it is not the user's: another member asking, or the app reporting. */
  readonly heading?: string | undefined;
  /** The session was started in its own git worktree of this project folder. */
  readonly worktreeOf?: string | undefined;
  /** The member's session was started in this project folder, shared with the team (git only). */
  readonly sharedFolder?: string | undefined;
  /** The project is a git repository, so a task may run in a worktree of its own. */
  readonly gitProject?: boolean | undefined;
  /** The member's last task is done and this turn runs on a new branch (a fresh or kept worktree). */
  readonly newWorktree?:
    | {
        readonly path: string;
        readonly branch: string;
        readonly previousBranch?: string | null;
        /** It worked in the shared project folder until now, so it never heard the worktree rules. */
        readonly fromSharedFolder?: boolean;
      }
    | undefined;
  /** The member's worktree is gone, and from this turn on it works in this project folder. */
  readonly movedToSharedFolder?: string | undefined;
  /** A short recap when a provider switch moved the agent to a fresh session. */
  readonly carryover?: string | undefined;
  /**
   * The session was compacted: its summary may have dropped who it is and the team's rules, so
   * they are sent again in full, as on a first turn but without starting a new worktree.
   */
  readonly reintroduce?: boolean | undefined;
  /** Replies that came in since its last turn (repliesBlock), read before the message. */
  readonly replies?: string | undefined;
}): { readonly text: string; readonly rosterKey: string } {
  const heading = input.heading ?? "Message from the user";
  const message = labelledMessage(heading, input.text, input.replies);
  const { agent, group } = input;
  const snapshot = teamSnapshot(input);
  const rulesKey = teamUserRulesKey(snapshot.rules);
  const rosterKey = JSON.stringify({ ...snapshot, rules: rulesKey });
  // A member under a manager only hears who it can talk to, not the whole team (teamSnapshot).
  const wholeTeam = snapshot.workflow !== "";
  if (input.firstTurn || input.reintroduce === true) {
    const lines = [
      input.reintroduce === true && !input.firstTurn
        ? "[Your session was compacted. Here again is who you are and how your team works]"
        : "",
      `You are @${agent.name}${agent.role ? `, ${agent.role},` : ""} in the team "${group.name}".${
        memberDescription(agent) === "" ? "" : ` Your part: ${memberDescription(agent)}`
      }`,
      "The user writes to you from the team chat. Reply with the answer they should see there.",
      wholeTeam ? `Team members:\n${snapshot.roster}` : `Who you can talk to:\n${snapshot.roster}`,
      snapshot.tasks,
      snapshot.workflow === "" ? "" : `Current team workflow:\n${mermaidBlock(snapshot.workflow)}`,
      snapshot.workflow === "" ? "" : WORKFLOW_FORMAT,
      snapshot.mode,
      snapshot.rules === ""
        ? ""
        : `Rules the user set for this team. Follow them in all your work:\n${snapshot.rules}`,
      input.worktreeOf === undefined
        ? ""
        : worktreeRules(group.leaderId === agent.id || group.deputyId === agent.id),
      input.worktreeOf === undefined && input.sharedFolder !== undefined ? sharedFolderRules() : "",
      snapshot.instructions === "" ? "" : `Your instructions:\n${snapshot.instructions}`,
      input.carryover === undefined ? "" : input.carryover,
      message,
    ];
    return { text: lines.filter((line) => line.length > 0).join("\n\n"), rosterKey };
  }
  const previous = parseSnapshot(input.previousRosterKey);
  const changed = [
    previous?.roster === snapshot.roster
      ? ""
      : wholeTeam
        ? `Members now:\n${snapshot.roster}`
        : `Who you can talk to now:\n${snapshot.roster}`,
    previous?.workflow === snapshot.workflow || snapshot.workflow === ""
      ? ""
      : `Workflow now:\n${mermaidBlock(snapshot.workflow)}`,
    previous?.tasks === snapshot.tasks ? "" : snapshot.tasks,
    previous?.mode === snapshot.mode ? "" : snapshot.mode,
    (previous?.rules ?? "") === rulesKey
      ? ""
      : `Rules the user set for this team now, replacing the earlier ones:\n${snapshot.rules === "" ? "(none)" : snapshot.rules}`,
    previous === null ||
    previous.instructions === null ||
    previous.instructions === snapshot.instructions
      ? ""
      : `Your instructions now:\n${snapshot.instructions === "" ? "(none)" : snapshot.instructions}`,
    input.newWorktree?.fromSharedFolder === true
      ? [
          `Your last task is done. You now work in your own git worktree at ${input.newWorktree.path}, on the new branch ${input.newWorktree.branch}, started from what the project folder has checked out. Install dependencies there if the project needs them.`,
          worktreeRules(false),
        ].join("\n")
      : "",
    input.newWorktree === undefined || input.newWorktree.fromSharedFolder === true
      ? ""
      : [
          `Your last task is done and its branch${input.newWorktree.previousBranch ? ` ${input.newWorktree.previousBranch}` : ""} stays. You now work in the worktree at ${input.newWorktree.path}, on the new branch ${input.newWorktree.branch}, started from what the project folder has checked out.`,
          input.newWorktree.previousBranch
            ? `Merge ${input.newWorktree.previousBranch} into this branch if the new task builds on your last work.`
            : "",
          "Install dependencies there if the project needs them, and commit your work on this branch.",
        ]
          .filter((part) => part.length > 0)
          .join(" "),
    input.movedToSharedFolder === undefined
      ? ""
      : [
          `Your last task is done and your worktree was removed; its branch stays. You now work in the project folder at ${input.movedToSharedFolder}.`,
          sharedFolderRules(),
        ].join("\n"),
  ].filter((part) => part.length > 0);
  // One short line on every later turn: a session the harness compacted on its own may have lost
  // its opening prompt, and the member must still know which member it is.
  const identity = `[You are @${agent.name} in the team "${group.name}"]`;
  if (changed.length === 0) {
    // With replies in front, the message gets its label so it is not read as the last reply.
    return {
      text:
        input.replies === undefined || input.replies === ""
          ? `${identity}\n${input.text}`
          : `${identity}\n\n${message}`,
      rosterKey,
    };
  }
  // Only what changed since the session last heard about the team, so long chats stay cheap.
  const lines = [identity, `[Team update]`, ...changed, message];
  return { text: lines.join("\n\n"), rosterKey };
}
