import { decodeOptions, msg } from "gt-react";

import { m } from "~/i18n/messages";

import { deputyInstructions } from "./deputyPolicy";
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
    agents: state.agents.map((candidate) =>
      candidate.id === agent.id
        ? {
            ...candidate,
            status: "idle" as const,
            progress: 0,
            currentTask: input.text,
            ...(input.threadId === undefined ? {} : { threadId: input.threadId }),
          }
        : candidate,
    ),
  };
  const started = startAgents(claimed, [agent.id]);
  const message: WorkspaceMessage = {
    id: input.requestId,
    role: "user",
    text: input.text,
    at: input.at,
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
  };
  return {
    ...started,
    messages: {
      ...started.messages,
      [input.groupId]: [...(started.messages[input.groupId] ?? []), message],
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
  return message.role === "user" || message.final === true;
}

/**
 * The text to show for a workspace message. Replies the app writes itself are stored as `msg()`
 * strings (so they follow the UI language); those are resolved here. Anything else, such as what
 * the user typed, is shown as is so braces in it are never read as placeholders.
 */
export function workspaceMessageText(text: string): string {
  return typeof decodeOptions(text)?.$_source === "string" ? m(text) : text;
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
  const final: WorkspaceMessage = {
    id: input.newId(),
    role: "agent",
    text: input.text,
    at: input.at,
    senderId: request.agentId,
    recipientId: null,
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
    agents: base.agents.map((candidate) =>
      candidate.id === request.agentId
        ? { ...candidate, status, progress: input.succeeded ? 100 : candidate.progress }
        : candidate,
    ),
    tasks: base.tasks.map((task) =>
      task.agentId === request.agentId && (task.status === "running" || task.status === "queued")
        ? {
            ...task,
            status,
            progress: input.succeeded ? 100 : task.progress,
            finishedAt: input.at,
            result: input.text,
          }
        : task,
    ),
    messages: { ...base.messages, [request.groupId]: [...log, final] },
    groupRequests: (base.groupRequests ?? []).map((candidate) =>
      candidate.id === request.id
        ? { ...candidate, status: input.succeeded ? ("done" as const) : ("failed" as const) }
        : candidate,
    ),
    updatedAt: input.at,
  };
}

/** The team as the agent should know it: who is in it and how the workflow links them. */
function teamBrief(input: {
  readonly agent: WorkspaceAgent;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
}): { readonly roster: string; readonly workflow: string } {
  // The workflow carries instructions as prompt lines, so drop any old deputy rule there too.
  const everyone = [input.agent, ...input.members].map((member) => ({
    ...member,
    instructions: ownInstructions(member),
  }));
  const roster = everyone
    .map(
      (member) =>
        `- @${member.name}${member.role ? ` (${member.role})` : ""}${
          member.id === input.agent.id ? " (you)" : ""
        }`,
    )
    .join("\n");
  const ids = new Set(everyone.map((member) => member.id));
  const teamEdges = input.edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target));
  return { roster, workflow: workflowToMermaid(everyone, teamEdges) };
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

const WORKFLOW_FORMAT = [
  "To design or change the team workflow, answer with one ```mermaid block the team page can apply:",
  '- start with `flowchart LR`; give every member a node whose label is exactly its name, e.g. `n1["1"]`',
  "- `A --> B` A hands work to B, `B ==> A` B returns results to A, `A -.-> B` B waits for A, `A --- B` they talk",
  "- add `|failure|` or `|success|` to an arrow for rework or approval paths, e.g. `n2 -->|failure| n3`",
  "- add `%% prompt <node id>: <instruction>` lines for each member's role instructions",
  "Use only the members listed; a node with a new name adds a new member.",
].join("\n");

/**
 * What the agent's session receives for a team request. The first turn of a new session also
 * carries who the agent is and its team, since nothing else tells the harness that; an agent
 * saved as a profile gets its instructions from the profile instead.
 */
export function sessionTurnText(input: {
  readonly agent: WorkspaceAgent;
  readonly group: WorkspaceGroup;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly text: string;
  readonly firstTurn: boolean;
  /** The roster key the session last received; a different one sends the team again. */
  readonly previousRosterKey?: string | undefined;
}): { readonly text: string; readonly rosterKey: string } {
  const { agent, group } = input;
  const brief = teamBrief(input);
  const rule = deputyRule(agent, group);
  const rosterKey = [brief.roster, brief.workflow, rule ?? ""].join("\n");
  const team = [
    `Team members:\n${brief.roster}`,
    `Current team workflow:\n\`\`\`mermaid\n${brief.workflow}\n\`\`\``,
    WORKFLOW_FORMAT,
    deputyAppliesWorkflows(agent.id, group)
      ? "A ```mermaid workflow in your reply is applied to the team canvas as soon as you answer."
      : "A ```mermaid workflow in your reply is only proposed: the user applies it with a button, so do not say it is applied.",
    ...(rule === null ? [] : [`How you decide (the user set this for the team):\n${rule}`]),
  ];
  if (input.firstTurn) {
    const lines = [
      `You are @${agent.name}${agent.role ? `, ${agent.role},` : ""} in the team "${group.name}".`,
      "The user writes to you from the team chat. Reply with the answer they should see there.",
      ...team,
      agent.profileId === undefined && ownInstructions(agent)
        ? `Your instructions:\n${ownInstructions(agent)}`
        : "",
      `Message from the user:\n${input.text}`,
    ];
    return { text: lines.filter((line) => line.length > 0).join("\n\n"), rosterKey };
  }
  if (input.previousRosterKey === rosterKey) return { text: input.text, rosterKey };
  // The team changed since the session last heard about it (members added or removed, links
  // redrawn, the deputy's decision rule changed), so it would otherwise keep the old team.
  const lines = [
    `Team update for "${group.name}": this replaces what you knew about the team.`,
    ...team,
    `Message from the user:\n${input.text}`,
  ];
  return { text: lines.join("\n\n"), rosterKey };
}
