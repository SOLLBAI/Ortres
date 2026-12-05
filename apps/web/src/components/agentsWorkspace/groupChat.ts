import { decodeOptions, msg } from "gt-react";

import { m } from "~/i18n/messages";

import { deputyInstructions } from "./deputyPolicy";
import { managerSettings } from "./managerPackage";
import { startAgents } from "./orchestration";
import { isGroupDeleted } from "./teamDeletion";
import { applyMermaidWorkflow, extractMermaidBlock, workflowToMermaid } from "./workflowMermaid";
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
    /** The request's opening message stays in the session (results routed back to an agent). */
    readonly hidden?: boolean;
    /**
     * The hand-off this request carries on with, without a new hand-off message: an agent
     * reporting back on work it was asked for replies to whoever asked it.
     */
    readonly continuesTaskId?: string;
  },
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === input.groupId);
  const agent = state.agents.find(
    (candidate) => candidate.id === input.agentId && candidate.groupId === input.groupId,
  );
  if (group === undefined || isGroupDeleted(group) || agent === undefined) return state;

  // startAgents titles the task from currentTask, so claim the request before starting.
  const claimed: AgentsWorkspaceState = {
    ...state,
    agents: state.agents.map((candidate) => {
      if (candidate.id !== agent.id) return candidate;
      // Replies it was waiting to hear go into this turn's text (see repliesTurnText).
      const { pendingReplies: _heard, ...rest } = candidate;
      return {
        ...rest,
        status: "idle" as const,
        progress: 0,
        currentTask: input.text,
        ...(input.threadId === undefined ? {} : { threadId: input.threadId }),
      };
    }),
    // startAgents adds a task unless one is running, so the handed-out task starts running here.
    tasks: state.tasks.map((task) =>
      task.id === input.handoff?.taskId ? { ...task, status: "running" as const } : task,
    ),
  };
  const started = startAgents(claimed, [agent.id]);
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
          text: `@${agent.name} ${input.text}`,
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
      : input.continuesTaskId === undefined
        ? {}
        : { handoffTaskId: input.continuesTaskId }),
    ...(input.depth === undefined ? {} : { depth: input.depth }),
  };
  const batched = new Set(input.batchedMessageIds ?? []);
  const log = started.messages[input.groupId] ?? [];
  return {
    ...started,
    messages: {
      ...started.messages,
      [input.groupId]:
        batched.size === 0
          ? [...log, message]
          : log.map((existing) => {
              if (!batched.has(existing.id)) return existing;
              const { pending: _pending, ...sent } = existing;
              return { ...sent, recipientId: agent.id, requestId: input.requestId };
            }),
    },
    groupRequests: [...(started.groupRequests ?? []), request],
    updatedAt: input.at,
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
 * The hand-offs in a reply's hand-off blocks: a ```tasks block, or any fenced block without a
 * language (models often drop the tag). Each starts with an `@name: what to do` line (a leading
 * "-" is fine; the name is read up to the colon, so "Kilo Code 2" works) and runs on over the
 * lines below it until the next `@name:` line, so a task can carry its details and lists.
 */
function taskLines(text: string): ReadonlyArray<{ readonly name: string; readonly title: string }> {
  const out: Array<{ name: string; first: string; rest: string[] }> = [];
  for (const block of text.matchAll(/```([^\n`]*)\n([\s\S]*?)```/g)) {
    const lang = block[1]!.trim().toLowerCase();
    if (lang !== "tasks" && lang !== "task" && lang !== "") continue;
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

/**
 * The tasks a deputy hands out: one `@name: what to do` line each in a hand-off block (see
 * taskLines). Lines for someone outside the team are skipped (unknownTaskNames lists them). Each
 * task is then sent to that member's session, so the member really does the work.
 */
export function taskAssignments(
  text: string,
  members: ReadonlyArray<Pick<WorkspaceAgent, "id" | "name">>,
): ReadonlyArray<{ readonly agentId: string; readonly title: string }> {
  const byName = new Map(members.map((member) => [member.name.trim().toLowerCase(), member.id]));
  const out: Array<{ agentId: string; title: string }> = [];
  for (const line of taskLines(text)) {
    const agentId = byName.get(line.name.toLowerCase());
    if (agentId !== undefined) out.push({ agentId, title: line.title });
  }
  return out;
}

/** The names on hand-off lines that match no team member, so the chat can say nothing was sent. */
export function unknownTaskNames(
  text: string,
  members: ReadonlyArray<Pick<WorkspaceAgent, "name">>,
): ReadonlyArray<string> {
  const names = new Set(members.map((member) => member.name.trim().toLowerCase()));
  return [
    ...new Set(
      taskLines(text)
        .map((line) => line.name)
        .filter((name) => !names.has(name.toLowerCase())),
    ),
  ];
}

/** Two agents may talk only when the team workflow draws a link between them, either way. */
function linkedInWorkflow(
  a: string,
  b: string,
  edges: ReadonlyArray<Pick<WorkspaceEdge, "source" | "target">>,
): boolean {
  return (
    a !== b &&
    edges.some(
      (edge) =>
        (edge.source === a && edge.target === b) || (edge.source === b && edge.target === a),
    )
  );
}

/**
 * Who picks up a member's work when it stops before finishing (out of quota, cancelled): the
 * agent that asked for it, or the manager when the user asked the member directly. Null when
 * the team turned this off, the work did not fail, or there is no one else to take it.
 */
export function stoppedWorkTakenBy(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks">,
  group: WorkspaceGroup,
  request: Pick<WorkspaceGroupRequest, "agentId" | "handoffTaskId" | "stopRequested">,
  succeeded: boolean,
): WorkspaceAgent | null {
  // Work the user stopped stays stopped; the asker is only told (see settleGroupRequest).
  if (succeeded || request.stopRequested === true || !managerSettings(group).takeOverStopped) {
    return null;
  }
  const askedBy = state.tasks.find((task) => task.id === request.handoffTaskId)?.assignedBy;
  const id = askedBy ?? group.deputyId ?? null;
  if (id === null || id === request.agentId) return null;
  return state.agents.find((agent) => agent.id === id && agent.groupId === group.id) ?? null;
}

/** A turn that has an agent act on replies waiting in its inbox (see inboxTurn). */
export interface InboxTurn {
  readonly groupId: string;
  readonly agentId: string;
  readonly text: string;
  readonly depth: number;
  readonly continuesTaskId?: string;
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
): InboxTurn | null {
  const agent = state.agents.find(
    (candidate) => candidate.id === agentId && candidate.groupId === groupId,
  );
  if (agent === undefined || (agent.pendingReplies ?? []).length === 0) return null;
  const busy = (state.groupRequests ?? []).some(
    (candidate) => candidate.agentId === agentId && candidate.status === "running",
  );
  if (busy) return null;
  // Work is still out while a task, or anything handed on from it, has not been answered.
  const open = (task: WorkspaceTask): boolean =>
    task.status === "queued" ||
    task.status === "running" ||
    state.tasks.some((child) => child.parentTaskId === task.id && open(child));
  const handedOut = state.tasks.filter((task) => task.assignedBy === agentId);
  const waitingOn = [
    ...new Set(
      handedOut
        .filter(open)
        .map((task) => state.agents.find((member) => member.id === task.agentId)?.name)
        .filter((name): name is string => name !== undefined),
    ),
  ];
  const latest = handedOut.at(-1);
  const parent = state.tasks.find((task) => task.id === latest?.parentTaskId);
  const above =
    parent?.assignedBy === undefined
      ? null
      : state.agents.find((member) => member.id === parent.assignedBy);
  const target = above == null ? "the user" : `@${above.name}`;
  // Counted on from the hand-offs, so acting on replies never resets the team's hand-off limit.
  const depth = latest?.depth ?? 1;
  if (waitingOn.length > 0) {
    return {
      groupId,
      agentId,
      text: [
        `[New replies to you; still working: ${waitingOn.map((name) => `@${name}`).join(", ")}]`,
        `Act on what needs you now: answer a question, fix or resend a hand-off, or hand on the next step. If nothing needs you yet, reply in one short line. Report to ${target} once everyone has replied.`,
      ].join("\n"),
      depth,
    };
  }
  return {
    groupId,
    agentId,
    text: [
      "[Everyone you asked has replied]",
      `Tell ${target} how it went in one short message. The replies are in the chat for everyone, so sum up instead of copying them. If something is still missing, hand it out instead.`,
    ].join("\n"),
    depth,
    ...(parent === undefined ? {} : { continuesTaskId: parent.id }),
  };
}

/** After a member answers a hand-off, the turn that has whoever asked act on the reply. */
export function reportBackTurn(
  state: Pick<AgentsWorkspaceState, "agents" | "tasks" | "groupRequests">,
  requestId: string,
): InboxTurn | null {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === requestId);
  if (request === undefined || request.status !== "done") return null;
  const askerId = state.tasks.find((task) => task.id === request.handoffTaskId)?.assignedBy;
  return askerId === undefined ? null : inboxTurn(state, askerId, request.groupId);
}

/** The turn that hands a stopped member's work, with what it did so far, to whoever takes over. */
export function takeoverTurnText(input: {
  readonly stoppedName: string;
  readonly task: string;
  readonly workSoFar: string;
}): string {
  return [
    `[@${input.stoppedName} stopped before finishing: it may be out of quota or was cancelled]`,
    `Its task:\n${input.task}`,
    `What @${input.stoppedName} did so far:\n${input.workSoFar.trim() || "(nothing yet)"}`,
    "Hand the rest to another member you may hand work to, with a ```tasks block that says what is already done so they continue from there. If no one can take it, tell the user in one short message.",
  ].join("\n\n");
}

/** What an asker hears when the user stopped the member it asked, with the work so far. */
function stoppedReplyText(workSoFar: string): string {
  return [
    "[The user stopped this run before it finished; do not restart it unless the user asks]",
    `Work so far:\n${workSoFar.trim() || "(nothing yet)"}`,
  ].join("\n");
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
    if (request.threadId === undefined) return [];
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

/** The request marked as stopped by the user, before its session is interrupted. */
export function markStopRequested(
  state: AgentsWorkspaceState,
  requestId: string,
): AgentsWorkspaceState {
  const requests = state.groupRequests ?? [];
  if (!requests.some((request) => request.id === requestId && request.status === "running")) {
    return state;
  }
  return {
    ...state,
    groupRequests: requests.map((request) =>
      request.id === requestId ? { ...request, stopRequested: true } : request,
    ),
  };
}

/** Who a session turn is from, for `sessionTurnText`; undefined when it is the user's message. */
export function turnHeading(input: {
  readonly fromName: string | undefined;
  readonly hidden: boolean;
}): string | undefined {
  // Model prompt text, like the other turn texts here; the chat UI never shows it.
  const [fromMember, fromApp] = [
    `Message from @${input.fromName ?? ""} in the team chat`,
    "From the team chat",
  ];
  if (input.fromName !== undefined) return fromMember;
  return input.hidden ? fromApp : undefined;
}

/** What a member's session is told when another agent asks it something in the team chat. */
export function handoffTurnText(fromName: string, task: string, isManager = false): string {
  return [
    `[@${fromName}${isManager ? ", the team manager," : ""} asked you in the team chat]`,
    task,
    `Reply to @${fromName} with the result only.`,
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
  if (replies === undefined || replies.length === 0) return text;
  return [
    "[Replies to you in the team chat since your last turn]",
    ...replies.map((reply) => `@${reply.fromName}:\n${reply.text.trim()}`),
    text,
  ].join("\n\n");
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
  }>;
  readonly messages: ReadonlyArray<{
    readonly runId: string | null;
    readonly role: string;
    readonly text: string;
    readonly streaming: boolean;
  }>;
}

export type SessionTurnOutcome =
  | { readonly kind: "pending" }
  | { readonly kind: "answered"; readonly text: string }
  | { readonly kind: "failed"; readonly status: string; readonly text: string };

const SESSION_RUN_FAILED = new Set(["failed", "interrupted", "cancelled", "rolled_back"]);

/**
 * Whether the session finished the turn started by `turnMessageId`, and with what answer: the
 * run's assistant messages, joined in order. A run that is still going is pending.
 */
export function sessionTurnOutcome(
  view: SessionTurnView,
  turnMessageId: string,
): SessionTurnOutcome {
  const run = view.runs.find((candidate) => candidate.userMessageId === turnMessageId);
  if (run === undefined) return { kind: "pending" };
  const replies = view.messages.filter(
    (message) => message.runId === run.id && message.role === "assistant",
  );
  if (run.status === "completed") {
    if (replies.some((message) => message.streaming)) return { kind: "pending" };
    const text = replies
      .map((message) => message.text.trim())
      .filter((part) => part.length > 0)
      .join("\n\n");
    return { kind: "answered", text };
  }
  if (SESSION_RUN_FAILED.has(run.status)) {
    const text = replies
      .map((message) => message.text.trim())
      .filter((part) => part.length > 0)
      .join("\n\n");
    return { kind: "failed", status: run.status, text };
  }
  return { kind: "pending" };
}

/**
 * Posts the session's answer as the request's one final group message and settles the agent.
 * Idempotent: a request that is no longer running is left as it is.
 */
export function settleGroupRequest(
  state: AgentsWorkspaceState,
  input: {
    readonly requestId: string;
    readonly succeeded: boolean;
    readonly text: string;
    readonly at: string;
    readonly newId: () => string;
    /** The harness new members get when an applied workflow adds them. */
    readonly harness?: {
      readonly id: string;
      readonly label: string;
      readonly model: string;
    } | null;
  },
): AgentsWorkspaceState {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === input.requestId);
  if (request === undefined || request.status !== "running") return state;
  const log = state.messages[request.groupId] ?? [];
  const group = state.groups.find((candidate) => candidate.id === request.groupId);
  const workflow = extractMermaidBlock(input.text);
  // Outside "Ask me first", a workflow the deputy draws is applied right away, as it said it
  // would; otherwise the user applies it from the chat.
  const autoApply =
    input.succeeded &&
    workflow !== null &&
    group !== undefined &&
    !isGroupDeleted(group) &&
    deputyAppliesWorkflows(request.agentId, group);
  // Work is handed out with a ```tasks block. The deputy coordinates the whole team; any other
  // member hands work only to the members it is linked to in the team workflow.
  const isDeputy = group !== undefined && group.deputyId === request.agentId;
  const others =
    group === undefined
      ? []
      : state.agents.filter(
          (member) => member.groupId === group.id && member.id !== request.agentId,
        );
  const reachable = isDeputy
    ? others
    : others.filter((member) => linkedInWorkflow(request.agentId, member.id, state.edges));
  const depth = (request.depth ?? 0) + 1;
  const wanted = input.succeeded && group !== undefined ? taskAssignments(input.text, others) : [];
  // How many hand-offs one user message may set off is a team setting (managerPackage).
  const limit = group === undefined ? 0 : managerSettings(group).handoffLimit;
  const tooDeep = wanted.length > 0 && depth > limit;
  const reachableIds = new Set(reachable.map((member) => member.id));
  // A hand-off line that cannot be sent sends nothing; say so instead of letting a claim stand.
  const unknown =
    input.succeeded && group !== undefined ? unknownTaskNames(input.text, others) : [];
  const unlinked = [
    ...new Set(
      wanted
        .filter((assignment) => !reachableIds.has(assignment.agentId))
        .map((assignment) => others.find((member) => member.id === assignment.agentId)!.name),
    ),
  ];
  const sender = state.agents.find((candidate) => candidate.id === request.agentId);
  const takeOver =
    group === undefined ? null : stoppedWorkTakenBy(state, group, request, input.succeeded);
  // The user stopped this run: whoever asked for the work (or the manager) is told, so its next
  // turn knows the work did not finish and why.
  const stoppedByUser = request.stopRequested === true && !input.succeeded;
  const note = (text: string): WorkspaceMessage => ({
    id: input.newId(),
    role: "system",
    text,
    at: input.at,
    visibility: "group",
  });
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
  const assigned = tooDeep
    ? []
    : wanted
        .filter((assignment) => reachableIds.has(assignment.agentId))
        .map((assignment): WorkspaceTask => ({
          id: input.newId(),
          agentId: assignment.agentId,
          title: assignment.title,
          status: "queued",
          progress: 0,
          startedAt: input.at,
          finishedAt: null,
          result: "",
          assignedBy: request.agentId,
          depth,
          // The work the assigner was itself asked for, so it can report back up the chain.
          ...(request.handoffTaskId === undefined ? {} : { parentTaskId: request.handoffTaskId }),
        }));
  // A member answering a hand-off replies to whoever asked, like a person in a group chat.
  const handOff = state.tasks.find((task) => task.id === request.handoffTaskId);
  const askedBy = handOff?.assignedBy ?? null;
  const replier = state.agents.find((candidate) => candidate.id === request.agentId);
  const toldOfStop = !stoppedByUser
    ? undefined
    : state.agents.find(
        (candidate) =>
          candidate.id === (askedBy ?? group?.deputyId) &&
          candidate.id !== request.agentId &&
          candidate.groupId === request.groupId,
      );
  const stopNote: ReadonlyArray<WorkspaceMessage> = !stoppedByUser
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
  const final: WorkspaceMessage = {
    id: input.newId(),
    role: "agent",
    text: input.text,
    at: input.at,
    senderId: request.agentId,
    recipientId: askedBy,
    requestId: request.messageId,
    replyToId: request.messageId,
    visibility: "group",
    final: true,
    ...(autoApply ? { workflowApplied: true } : {}),
  };
  const status = input.succeeded ? ("completed" as const) : ("failed" as const);
  const base =
    autoApply && workflow !== null
      ? applyMermaidWorkflow(state, {
          groupId: request.groupId,
          parentId: request.agentId,
          code: workflow,
          harness: input.harness ?? null,
        })
      : state;
  return {
    ...base,
    agents: base.agents.map((candidate) => {
      // A reply that only handed the work on is not an answer yet; the asker hears the real one.
      if (stoppedByUser && candidate.id === toldOfStop?.id) {
        return {
          ...candidate,
          pendingReplies: [
            ...(candidate.pendingReplies ?? []),
            { fromName: replier?.name ?? "", text: stoppedReplyText(input.text) },
          ],
        };
      }
      if (candidate.id === askedBy && input.succeeded && assigned.length === 0) {
        // The asker hears the reply with its next turn, not with a turn of its own.
        return {
          ...candidate,
          pendingReplies: [
            ...(candidate.pendingReplies ?? []),
            { fromName: replier?.name ?? "", text: input.text },
          ],
        };
      }
      if (candidate.id !== request.agentId) return candidate;
      const settled = {
        ...candidate,
        status,
        progress: input.succeeded ? 100 : candidate.progress,
      };
      // The deputy drew the workflow it just applied, so its session must not be told it back.
      if (!autoApply || group === undefined || candidate.sessionRosterKey === undefined) {
        return settled;
      }
      return {
        ...settled,
        sessionRosterKey: teamContextKey({
          agent: candidate,
          group,
          members: base.agents.filter((member) => member.groupId === group.id),
          edges: base.edges,
          tasks: base.tasks,
        }),
      };
    }),
    tasks: [
      ...base.tasks.map((task) =>
        // A deputy's task waiting to be sent stays queued; a sent one is running.
        task.agentId === request.agentId &&
        (task.status === "running" || (task.status === "queued" && task.assignedBy === undefined))
          ? {
              ...task,
              status,
              progress: input.succeeded ? 100 : task.progress,
              finishedAt: input.at,
              result: input.text,
            }
          : task,
      ),
      ...assigned,
    ],
    messages: {
      ...base.messages,
      [request.groupId]: [...log, final, ...stopNote, ...notSent],
    },
    groupRequests: (base.groupRequests ?? []).map((candidate) =>
      candidate.id === request.id
        ? { ...candidate, status: input.succeeded ? ("done" as const) : ("failed" as const) }
        : candidate,
    ),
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

/** What a session knows about its team; compared part by part to send only what changed. */
interface TeamSnapshot {
  readonly roster: string;
  readonly workflow: string;
  readonly tasks: string;
  readonly mode: string;
}

/** The team as the agent should know it: who is in it, how the workflow links them, its work. */
function teamSnapshot(input: {
  readonly agent: WorkspaceAgent;
  readonly group: WorkspaceGroup;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly tasks?: ReadonlyArray<WorkspaceTask>;
}): TeamSnapshot {
  const everyone = [input.agent, ...input.members.filter((member) => member.id !== input.agent.id)];
  const manager = everyone.find((member) => member.id === input.group.deputyId) ?? null;
  const roster = [
    ...(input.group.ownerIsUser === true
      ? ["- the user (team leader, writes in the team chat)"]
      : []),
    ...everyone.map(
      (member) =>
        `- @${member.name}${member.role ? ` (${member.role})` : ""}${
          member.id === manager?.id ? " (team manager)" : ""
        }${member.id === input.agent.id ? " (you)" : ""}`,
    ),
  ].join("\n");
  const ids = new Set(everyone.map((member) => member.id));
  const teamEdges = input.edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target));
  // Members' prompts stay out: they are long, each agent has its own, and they would make every
  // prompt edit resend the whole workflow.
  const workflow = workflowToMermaid(
    everyone.map((member) => ({ ...member, instructions: "" })),
    teamEdges,
  );
  const rule = deputyRule(input.agent, input.group);
  const linked = input.members.filter((member) =>
    linkedInWorkflow(input.agent.id, member.id, teamEdges),
  );
  const isDeputy = input.group.deputyId === input.agent.id;
  const teamTasks = (input.tasks ?? []).filter(
    (task) => task.status === "queued" || task.status === "running",
  );
  const tasks =
    teamTasks.length === 0
      ? ""
      : [
          "Open team tasks:",
          ...teamTasks.slice(0, 20).map((task) => {
            const assignee = everyone.find((member) => member.id === task.agentId);
            return `- ${task.title} -> @${assignee?.name ?? task.agentId} (${task.status})`;
          }),
        ].join("\n");
  const mode = [
    teamRules({
      isDeputy,
      managerName: manager?.name ?? null,
      linkedNames: linked.map((member) => member.name),
    }),
    deputyAppliesWorkflows(input.agent.id, input.group)
      ? "A ```mermaid workflow in your reply is applied to the team canvas as soon as you answer."
      : "A ```mermaid workflow in your reply is only proposed: the user applies it with a button, so do not say it is applied.",
    ...(input.group.requireApproval === true
      ? [
          "The user requires approval: your task plans and workflows wait for them before they are applied.",
        ]
      : []),
    ...(rule === null ? [] : [`How you decide (the user set this for the team): ${rule}`]),
  ].join("\n");
  return { roster, workflow, tasks, mode };
}

/**
 * How agents talk in a team: each works in its own session and only its final answer is shared;
 * hand-offs follow the workflow's links; no small talk, since every message costs a model turn.
 */
function teamRules(input: {
  readonly isDeputy: boolean;
  readonly managerName: string | null;
  readonly linkedNames: ReadonlyArray<string>;
}): string {
  // Who is above this agent, so a member knows whom it works for and reports to.
  const chain = input.isDeputy
    ? "- You are the team manager: the user leads the team and you report to them. You hand work to members and hear their replies."
    : input.managerName === null
      ? "- The user leads the team. Whoever hands you work is who you report to."
      : `- The user leads the team and @${input.managerName} is its manager. Whoever hands you work (usually @${input.managerName}) is who you report to.`;
  const reach = input.isDeputy
    ? "As the deputy you may hand work to any member."
    : input.linkedNames.length === 0
      ? "No one is linked to you in the workflow, so do the work yourself; do not hand it off."
      : `You may hand work only to the members linked to you in the workflow: ${input.linkedNames
          .map((name) => `@${name}`)
          .join(", ")}.`;
  return [
    "Team rules:",
    "- You are one member of a group chat. Work in your own session; only your reply is posted.",
    chain,
    `- ${reach} Hand off with a \`\`\`tasks block: start each task with an \`@name: what to do\` line; its details may follow on the lines below, up to the next \`@name:\` line.`,
    "- No greetings, thanks, acknowledgements or status pings, and never hand off just to confirm, say hello or report that you started.",
    "- When you hand work off, do not do it yourself in the same reply; just say whom you asked. When someone asks you, reply to them with the result only.",
  ].join("\n");
}

function parseSnapshot(key: string | undefined): TeamSnapshot | null {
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
        }
      : null;
  } catch {
    // A key saved before snapshots were stored part by part.
    return null;
  }
}

/** The key a session's team snapshot is stored under (`WorkspaceAgent.sessionRosterKey`). */
function teamContextKey(input: {
  readonly agent: WorkspaceAgent;
  readonly group: WorkspaceGroup;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly tasks?: ReadonlyArray<WorkspaceTask>;
}): string {
  return JSON.stringify(teamSnapshot(input));
}

const WORKFLOW_FORMAT = [
  "To design or change the team workflow, answer with one ```mermaid flowchart the team page can apply:",
  '- start with `flowchart LR`; give every member a node whose label is exactly its name, e.g. `kilo_code_3["Kilo Code 3"]`',
  "- draw each link as an arrow with what it means on its label: `a -->|delegates| b`, `b -->|reports to| a`, `a -->|then| b` (b waits for a), `a <-->|talks| b`",
  "- add `on failure`, `on success` or `on approval` to a label for conditional paths, and `max N` to cap a loop, e.g. `qa -->|delegates on failure, max 3| dev`",
  "- add `%% prompt <node id>: <instruction>` comment lines for each member's role instructions",
  "Use only the members listed; a node with a new name adds a new member.",
].join("\n");

const mermaidBlock = (code: string) => `\`\`\`mermaid\n${code}\n\`\`\``;

/**
 * What the agent's session receives for a team request. The session keeps its history, so the
 * team (and how to draw a workflow) is sent once, on the first turn; later turns carry only the
 * parts that changed since, as a short note, and otherwise just the user's message.
 */
export function sessionTurnText(input: {
  readonly agent: WorkspaceAgent;
  readonly group: WorkspaceGroup;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly tasks?: ReadonlyArray<WorkspaceTask>;
  readonly text: string;
  readonly firstTurn: boolean;
  /** The team snapshot the session last received (`teamContextKey`). */
  readonly previousRosterKey?: string | undefined;
  /** What the message is, when it is not the user's: another member asking, or the app reporting. */
  readonly heading?: string | undefined;
}): { readonly text: string; readonly rosterKey: string } {
  const heading = input.heading ?? "Message from the user";
  const { agent, group } = input;
  const snapshot = teamSnapshot(input);
  const rosterKey = JSON.stringify(snapshot);
  if (input.firstTurn) {
    const lines = [
      `You are @${agent.name}${agent.role ? `, ${agent.role},` : ""} in the team "${group.name}".`,
      "The user writes to you from the team chat. Reply with the answer they should see there.",
      `Team members:\n${snapshot.roster}`,
      snapshot.tasks,
      `Current team workflow:\n${mermaidBlock(snapshot.workflow)}`,
      WORKFLOW_FORMAT,
      snapshot.mode,
      agent.profileId === undefined && ownInstructions(agent)
        ? `Your instructions:\n${ownInstructions(agent)}`
        : "",
      `${heading}:\n${input.text}`,
    ];
    return { text: lines.filter((line) => line.length > 0).join("\n\n"), rosterKey };
  }
  const previous = parseSnapshot(input.previousRosterKey);
  const changed = [
    previous?.roster === snapshot.roster ? "" : `Members now:\n${snapshot.roster}`,
    previous?.workflow === snapshot.workflow
      ? ""
      : `Workflow now:\n${mermaidBlock(snapshot.workflow)}`,
    previous?.tasks === snapshot.tasks ? "" : snapshot.tasks,
    previous?.mode === snapshot.mode ? "" : snapshot.mode,
  ].filter((part) => part.length > 0);
  if (changed.length === 0) return { text: input.text, rosterKey };
  // Only what changed since the session last heard about the team, so long chats stay cheap.
  const lines = [`[Team update]`, ...changed, `${heading}:\n${input.text}`];
  return { text: lines.join("\n\n"), rosterKey };
}
