/**
 * When a member's run stops before it finishes (the harness failed, ran out of quota, or was
 * interrupted), the team first tries to get it going again, as you would by typing "continue":
 * it tells the member to continue in its own session, then moves it to the team's backup models
 * one by one. Only when none of that works does the request fail and the manager take over.
 */

import { msg } from "gt-react";

import { managerSettings } from "./managerPackage";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceMessage,
} from "./types";

export type RecoveryStep =
  | { readonly kind: "continue" }
  | {
      readonly kind: "switch";
      readonly instanceId: string;
      readonly label: string;
      readonly model: string;
      /** A different harness cannot pick up the old session, so the member starts a new one. */
      readonly newSession: boolean;
    };

/** Run endings worth trying again; a run the user cancelled stays cancelled. */
const RECOVERABLE = new Set(["failed", "interrupted"]);

const modelKey = (instanceId: string, model: string) => `${instanceId}\u0000${model}`;

/** What to try next for a request whose run ended with `status`, or null to let it fail. */
export function recoveryStep(input: {
  readonly group: WorkspaceGroup;
  readonly agent: Pick<WorkspaceAgent, "providerInstanceId" | "model">;
  readonly request: Pick<WorkspaceGroupRequest, "attempt" | "triedModels">;
  readonly status: string;
}): RecoveryStep | null {
  if (!RECOVERABLE.has(input.status)) return null;
  const settings = managerSettings(input.group);
  const tried = new Set(
    input.request.triedModels ?? [modelKey(input.agent.providerInstanceId, input.agent.model)],
  );
  // Continue on the member's own model first, as long as it has not been moved yet.
  if (
    input.request.triedModels === undefined &&
    (input.request.attempt ?? 0) < settings.retryStopped
  ) {
    return { kind: "continue" };
  }
  const backup = settings.backupModels.find(
    (candidate) => !tried.has(modelKey(candidate.instanceId, candidate.model)),
  );
  if (backup === undefined) return null;
  return {
    kind: "switch",
    instanceId: backup.instanceId,
    label: backup.label ?? backup.instanceId,
    model: backup.model,
    newSession: backup.instanceId !== input.agent.providerInstanceId,
  };
}

/**
 * The request carried on under a new turn: the member moved to the backup model when switching
 * (with a new session when the harness changes), and a note in the chat saying what happened.
 */
export function resumeStoppedRequest(
  state: AgentsWorkspaceState,
  input: {
    readonly requestId: string;
    readonly step: RecoveryStep;
    readonly status: string;
    readonly at: string;
    readonly turnMessageId: string;
    /** The new session's id, when the step needs one. */
    readonly threadId: string | undefined;
    readonly newId: () => string;
  },
): {
  readonly state: AgentsWorkspaceState;
  readonly agent: WorkspaceAgent;
  readonly group: WorkspaceGroup;
  readonly request: WorkspaceGroupRequest;
  readonly newSession: boolean;
} | null {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === input.requestId);
  if (request === undefined || request.status !== "running") return null;
  const agent = state.agents.find((candidate) => candidate.id === request.agentId);
  const group = state.groups.find((candidate) => candidate.id === request.groupId);
  if (agent === undefined || group === undefined) return null;
  const { step } = input;
  const newSession = step.kind === "switch" && step.newSession;
  const threadId = newSession ? input.threadId : (request.threadId ?? agent.threadId);
  if (threadId === undefined) return null;

  const { sessionRosterKey: _roster, sessionTagged: _tagged, ...withoutSession } = agent;
  const movedAgent: WorkspaceAgent =
    step.kind === "continue"
      ? agent
      : {
          ...(newSession ? withoutSession : agent),
          providerInstanceId: step.instanceId,
          providerLabel: step.label,
          model: step.model,
          threadId,
        };
  const tried = request.triedModels ?? [modelKey(agent.providerInstanceId, agent.model)];
  const resumed: WorkspaceGroupRequest = {
    ...request,
    threadId,
    turnMessageId: input.turnMessageId,
    attempt: (request.attempt ?? 0) + 1,
    ...(step.kind === "switch"
      ? { triedModels: [...tried, modelKey(step.instanceId, step.model)] }
      : {}),
  };
  const note: WorkspaceMessage = {
    id: input.newId(),
    role: "system",
    text:
      step.kind === "continue"
        ? msg("@{name} stopped ({status}); telling it to continue.", {
            name: agent.name,
            status: input.status,
          })
        : msg("@{name} stopped ({status}); moving it to {model} to continue.", {
            name: agent.name,
            status: input.status,
            model: `${step.label} · ${step.model}`,
          }),
    at: input.at,
    visibility: "group",
  };
  return {
    state: {
      ...state,
      agents: state.agents.map((candidate) => (candidate.id === agent.id ? movedAgent : candidate)),
      groupRequests: (state.groupRequests ?? []).map((candidate) =>
        candidate.id === request.id ? resumed : candidate,
      ),
      messages: {
        ...state.messages,
        [request.groupId]: [...(state.messages[request.groupId] ?? []), note],
      },
      updatedAt: input.at,
    },
    agent: movedAgent,
    group,
    request: resumed,
    newSession,
  };
}

/** The turn that gets a stopped member going again. */
export function continueTurnText(input: {
  readonly status: string;
  readonly task: string;
  readonly workSoFar: string;
  readonly newSession: boolean;
}): string {
  if (!input.newSession && input.status === UNFINISHED_STATUS.notPushed) {
    return [
      "[Your task asks you to add, commit and push, and your last reply does not say you pushed]",
      "Finish that now: stage your changes, commit them and push the branch the task names. Reply with the branch and commit.",
    ].join("\n");
  }
  if (!input.newSession) {
    return [
      `[Your last run stopped before finishing (${input.status})]`,
      "Continue where you left off and finish the task. Reply with the result only.",
    ].join("\n");
  }
  return [
    "[You are picking up a task from a session that stopped before finishing]",
    `The task:\n${input.task}`,
    `What was done so far:\n${input.workSoFar.trim() || "(nothing yet)"}`,
    "Continue from there and finish it. Reply with the result only.",
  ].join("\n\n");
}

/**
 * Statuses for a run that ended normally but left the task unfinished. They are not the harness's
 * own statuses; the team uses them to tell the member to continue.
 */
export const UNFINISHED_STATUS = {
  cutOff: "cut off",
  notPushed: "not pushed",
} as const;

/** How many times a member is told to continue a run that ended with the task unfinished. */
const UNFINISHED_NUDGES = 2;

// Tool-call markup a model wrote as text. The harness never ran it, and the turn ended there.
const RAW_TOOL_CALL = /<\/?tool_call>|<parameter=|<function=|<\/?invoke\b|<\|tool_call|<tool_use>/i;
// A reply that only says what comes next ("I'll explore the relevant source files first.").
const NEXT_STEP_ONLY =
  /^(?:i'll|i will|i'm going to|let me|let's|now(?:,)? (?:i'll|let me)|next(?:,)? i'll|first(?:,)? i'll|running|checking|tôi sẽ|để tôi)\b/i;
const NEXT_STEP_MAX_LENGTH = 400;
const ASKS_TO_PUSH = /\bpush\b|đẩy lên/i;
const SAYS_PUSHED = /\bpush(?:ed|ing)?\b|đã đẩy/i;

/**
 * Why a member's answer to its task looks unfinished, or null when it looks done:
 * - `cut off`: the reply is empty, ends inside tool-call markup the harness never ran, or only says
 *   what the member will do next. Unstable providers end turns like this.
 * - `not pushed`: the task asks for a push and the reply never mentions pushing.
 */
export function unfinishedReason(input: {
  readonly task: string;
  readonly reply: string;
}): (typeof UNFINISHED_STATUS)[keyof typeof UNFINISHED_STATUS] | null {
  const reply = input.reply.trim();
  if (
    reply.length === 0 ||
    RAW_TOOL_CALL.test(reply) ||
    (reply.length <= NEXT_STEP_MAX_LENGTH && NEXT_STEP_ONLY.test(reply))
  ) {
    return UNFINISHED_STATUS.cutOff;
  }
  if (ASKS_TO_PUSH.test(input.task) && !SAYS_PUSHED.test(reply)) return UNFINISHED_STATUS.notPushed;
  return null;
}

/**
 * Whether a member that finished its turn with the task unfinished is told to continue: only for
 * a handed-out task, at most UNFINISHED_NUDGES times, and not after it was moved to a backup model.
 */
export function shouldNudgeUnfinished(
  request: Pick<
    WorkspaceGroupRequest,
    "handoffTaskId" | "attempt" | "triedModels" | "stopRequested"
  >,
): boolean {
  return (
    request.handoffTaskId !== undefined &&
    request.stopRequested !== true &&
    request.triedModels === undefined &&
    (request.attempt ?? 0) < UNFINISHED_NUDGES
  );
}
