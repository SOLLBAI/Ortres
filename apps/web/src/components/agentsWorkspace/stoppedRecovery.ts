/**
 * When a member's run stops before it finishes (the harness failed, ran out of quota, or was
 * interrupted), the team first tries to get it going again, as you would by typing "continue":
 * it tells the member to continue in its own session, then moves it to the team's backup models
 * one by one. Only when none of that works does the request fail and the manager take over.
 */

import { msg } from "gt-react";

import { managerSettings } from "./managerPackage";
import { retireSession } from "./retiredSessions";
import type {
  AgentsWorkspaceState,
  WorkspaceAgent,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceMessage,
} from "./types";

export type RecoveryStep =
  /** With `waitMs`, the turn goes out only after that wait (a provider out of capacity). */
  | { readonly kind: "continue"; readonly waitMs?: number }
  /** Sends `/compact` to the session, then tells the member to continue (see COMPACTED_STATUS). */
  | { readonly kind: "compact" }
  /** Starts a new session on the same model, with the task and the work so far. */
  | { readonly kind: "fresh" }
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

/** The provider error that ended a run (the run's last `error` turn item). */
export interface RunFailure {
  readonly class: string;
  readonly message: string;
  readonly code: string | null;
}

// Provider wording for a conversation longer than the model takes.
const CONTEXT_OVERFLOW =
  /context[ _-]?(?:length|window|limit)|maximum context|too many tokens|prompt is too long|input is too long|token limit|exceeds? (?:the )?(?:max|maximum)[^.]{0,40}tokens|request too large/i;
// Classes that say nothing about the session's length.
const NOT_OVERFLOW = new Set(["usage_limit", "permission_error", "transport_error"]);
// Provider wording for a model that is busy right now: the same request works again later.
const OUT_OF_CAPACITY =
  /capacity (?:is )?exhausted|no (?:available )?capacity|over ?capacity|overloaded|rate[ _-]?limit|too many requests|\b(?:429|529)\b|service (?:is )?unavailable|temporarily unavailable|server is busy|try again later/i;
// How long to wait before each continue while the provider is out of capacity.
const CAPACITY_WAITS_MS = [20_000, 45_000, 90_000];

// Wording for a request that never reached the model: a gateway, proxy or WAF in front of the
// provider refused it (TokenRouter answers 403 from its load balancer), or the network broke the
// connection (a TLS interceptor's self-signed certificate, a reset, a timeout). The same network
// fails the same way at once, so continuing, compacting or a new session cannot help.
const ACCESS_BLOCKED =
  /blocked by a (?:gateway|proxy|firewall)|\b403\b|\bforbidden\b|access denied|request (?:was )?blocked|self[ -]signed certificate|certificate (?:has expired|is not trusted)|unable to (?:get|verify) (?:local issuer|the first) certificate|\bECONNRESET\b|\bECONNREFUSED\b|\bETIMEDOUT\b|\bENOTFOUND\b|socket hang up/i;

// Wording for an account that cannot pay. It fails the same way until someone adds money, so
// continuing, compacting or a new session cannot help.
const OUT_OF_BALANCE =
  /insufficient[ _](?:account[ _])?(?:balance|credits?|funds|quota)|(?:out of|not enough|no (?:more|remaining)) (?:credits?|balance|funds)|credit balance is too low|payment required|\b402\b/i;

// Wording that names no cause, which some providers answer an oversized request with. Any other
// message says what went wrong, and that was not the session's length.
const UNEXPLAINED =
  /unexpected error|unknown error|something went wrong|internal (?:server )?error[.!]?$|provider returned error[.!]?$/i;

/** Whether the provider refused the run because the account behind it has no money left. */
export function providerOutOfBalance(failure: RunFailure | undefined): boolean {
  return failure !== undefined && OUT_OF_BALANCE.test(failure.message);
}

/** Whether something in front of the provider refused the request, not the model or session. */
export function providerAccessBlocked(failure: RunFailure | undefined): boolean {
  return failure !== undefined && ACCESS_BLOCKED.test(failure.message);
}

/** Whether the provider stopped the run because it is out of capacity, not because of the session. */
export function providerOutOfCapacity(failure: RunFailure | undefined): boolean {
  return failure !== undefined && OUT_OF_CAPACITY.test(failure.message);
}

const withoutRequestId = (message: string) =>
  message
    .replace(/\(?\s*request[_ -]?id\s*[:=]?\s*[\w-]+\s*\)?/gi, "")
    .replace(/\s+/g, " ")
    .trim();

/** A handed-out task whose member ended its turns without writing or sending anything. */
export const NO_REPORT_FAILURE = "no_report";

export function noReportFailure(name: string): RunFailure {
  return {
    class: NO_REPORT_FAILURE,
    // oxlint-disable-next-line t3code/no-untranslated-copy -- sent to the agent
    message: `${name} ended its turn without writing anything, so nobody knows what it did`,
    code: null,
  };
}

/** A failure with its request id left out, so the same failure twice compares equal. */
export function failureKey(failure: RunFailure): string {
  return `${failure.class}|${failure.code ?? ""}|${withoutRequestId(failure.message)}`;
}

const unexplained = (failure: RunFailure) => UNEXPLAINED.test(withoutRequestId(failure.message));

/**
 * Whether a failure looks like the session outgrew the model: the provider says so, or the same
 * unexplained error came back right after the member was told to continue. Some providers answer an
 * oversized request with a generic error (Zenmux: "Internal error: Server encountered an
 * unexpected error"), so a repeat counts as well.
 */
export function sessionLooksTooLong(
  failure: RunFailure | undefined,
  request: Pick<WorkspaceGroupRequest, "lastFailure">,
): boolean {
  if (failure === undefined || NOT_OVERFLOW.has(failure.class)) return false;
  if (
    providerOutOfCapacity(failure) ||
    providerAccessBlocked(failure) ||
    providerOutOfBalance(failure)
  ) {
    return false;
  }
  return (
    CONTEXT_OVERFLOW.test(failure.message) ||
    (unexplained(failure) && request.lastFailure === failureKey(failure))
  );
}

/** What to try next for a request whose run ended with `status`, or null to let it fail. */
export function recoveryStep(input: {
  readonly group: WorkspaceGroup;
  readonly agent: Pick<WorkspaceAgent, "providerInstanceId" | "model">;
  readonly request: Pick<
    WorkspaceGroupRequest,
    "attempt" | "triedModels" | "lastFailure" | "compaction" | "freshSession"
  >;
  readonly status: string;
  readonly failure?: RunFailure | undefined;
  /** The member's harness offers `/compact`; without it a long session goes to a new one. */
  readonly canCompact?: boolean;
}): RecoveryStep | null {
  if (!RECOVERABLE.has(input.status)) return null;
  const canCompact = input.canCompact !== false;
  const settings = managerSettings(input.group);
  const { request, failure } = input;
  const tried = new Set(
    request.triedModels ?? [modelKey(input.agent.providerInstanceId, input.agent.model)],
  );
  // A session too long for its model fails the same way on every continue: compact it once,
  // then move to a new session.
  if (sessionLooksTooLong(failure, request)) {
    if (canCompact && request.compaction === undefined) return { kind: "compact" };
    if (request.freshSession !== true) return { kind: "fresh" };
  }
  const accessBlocked = providerAccessBlocked(failure);
  const backup = settings.backupModels.find(
    (candidate) => !tried.has(modelKey(candidate.instanceId, candidate.model)),
  );
  const switchTo = (candidate: NonNullable<typeof backup>): RecoveryStep => ({
    kind: "switch",
    instanceId: candidate.instanceId,
    label: candidate.label ?? candidate.instanceId,
    model: candidate.model,
    newSession: candidate.instanceId !== input.agent.providerInstanceId,
  });
  if (providerOutOfBalance(failure)) return backup === undefined ? null : switchTo(backup);
  // Refused before the model: go straight to a backup. Without one, wait and try again (a
  // gateway block often lifts after a while); the session itself is fine.
  if (accessBlocked) {
    if (backup !== undefined) return switchTo(backup);
    const attempt = request.attempt ?? 0;
    if (attempt >= settings.retryStopped) return null;
    return {
      kind: "continue",
      waitMs: CAPACITY_WAITS_MS[Math.min(attempt, CAPACITY_WAITS_MS.length - 1)]!,
    };
  }
  const outOfCapacity = providerOutOfCapacity(failure);
  // Continue on the member's own model first, as long as it has not been moved yet.
  if (request.triedModels === undefined && (request.attempt ?? 0) < settings.retryStopped) {
    if (!outOfCapacity) return { kind: "continue" };
    const attempt = request.attempt ?? 0;
    return {
      kind: "continue",
      waitMs: CAPACITY_WAITS_MS[Math.min(attempt, CAPACITY_WAITS_MS.length - 1)]!,
    };
  }
  // An unexplained error with no continue left can still be a long session: compact it once.
  if (
    canCompact &&
    !outOfCapacity &&
    failure?.class === "provider_error" &&
    unexplained(failure) &&
    request.compaction === undefined
  ) {
    return { kind: "compact" };
  }
  return backup === undefined ? null : switchTo(backup);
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
    /** The failure that stopped the run (see failureKey), to notice it coming back. */
    readonly failure?: RunFailure | undefined;
    /** The stopped run's work so far, kept while the session compacts. */
    readonly workSoFar?: string;
    /** The user pressed Continue: it does not use up the team's own tries. */
    readonly byUser?: boolean;
    /** The run lost its process: counted apart, since the member did not fail. */
    readonly processLost?: boolean;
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
  const newSession = (step.kind === "switch" && step.newSession) || step.kind === "fresh";
  const threadId = newSession ? input.threadId : (request.threadId ?? agent.threadId);
  if (threadId === undefined) return null;

  // The first switch keeps the member's own model and session, so the request can return to them.
  const backupFrom =
    step.kind === "switch" && request.backupFrom === undefined
      ? {
          instanceId: agent.providerInstanceId,
          label: agent.providerLabel,
          model: agent.model,
          ...(agent.threadId === undefined ? {} : { threadId: agent.threadId }),
        }
      : undefined;
  const { sessionRosterKey: _roster, sessionTagged: _tagged, ...withoutRoster } = agent;
  // The session it leaves is kept as a past one, archived once nothing runs in it.
  const withoutSession = retireSession(withoutRoster, {
    threadId: agent.threadId === threadId ? undefined : agent.threadId,
    task: request.text,
    at: input.at,
  });
  const movedAgent: WorkspaceAgent =
    step.kind === "switch"
      ? {
          ...(newSession ? withoutSession : agent),
          providerInstanceId: step.instanceId,
          providerLabel: step.label,
          model: step.model,
          threadId,
        }
      : step.kind === "fresh"
        ? { ...withoutSession, threadId }
        : agent;
  const tried = request.triedModels ?? [modelKey(agent.providerInstanceId, agent.model)];
  const { stoppedWork: _work, interrupted: _interrupted, ...withoutWork } = request;
  const resumed: WorkspaceGroupRequest = {
    ...withoutWork,
    threadId,
    turnMessageId: input.turnMessageId,
    // Compacting is not a try of its own; the continue after it is.
    attempt:
      (request.attempt ?? 0) +
      (step.kind === "compact" || input.byUser === true || input.processLost === true ? 0 : 1),
    ...(input.processLost === true ? { processLosses: (request.processLosses ?? 0) + 1 } : {}),
    ...(input.failure === undefined ? {} : { lastFailure: failureKey(input.failure) }),
    ...(step.kind === "compact"
      ? { compaction: "running" as const, stoppedWork: input.workSoFar ?? "" }
      : request.compaction === "running"
        ? { compaction: "done" as const }
        : {}),
    ...(step.kind === "fresh" ? { freshSession: true } : {}),
    ...(input.status === UNFINISHED_STATUS.notPushed && (input.workSoFar ?? "").trim() !== ""
      ? { unfinishedReply: joinUnfinishedReply(request.unfinishedReply, input.workSoFar ?? "") }
      : {}),
    ...(step.kind === "switch"
      ? { triedModels: [...tried, modelKey(step.instanceId, step.model)] }
      : {}),
    ...(backupFrom === undefined ? {} : { backupFrom }),
  };
  const note: WorkspaceMessage = {
    id: input.newId(),
    role: "system",
    text:
      input.byUser === true
        ? msg("Continuing @{name}.", { name: agent.name })
        : recoveryNote(step, agent.name, input.status),
    at: input.at,
    visibility: "group",
  };
  return {
    state: {
      ...state,
      agents: state.agents.map((candidate) => (candidate.id === agent.id ? movedAgent : candidate)),
      // Continuing a held run puts its task back to running, so it counts as active again.
      tasks: state.tasks.map((task) => {
        if (task.id !== request.handoffTaskId || task.status !== "stopped") return task;
        const { workSoFar: _work, ...withoutWork } = task;
        return { ...withoutWork, status: "running" as const, finishedAt: null };
      }),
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

/**
 * The member back on its own model after the request that moved it to a backup settled. Its own
 * session is its current one again, and the session the backup ran in becomes a past one. A model
 * the user picked themselves after the switch is kept, since that is a deliberate choice.
 */
export function releaseBackupModel(
  agent: WorkspaceAgent,
  request: Pick<WorkspaceGroupRequest, "backupFrom" | "triedModels" | "text">,
  at: string,
): WorkspaceAgent {
  const original = request.backupFrom;
  if (original === undefined) return agent;
  const lastTried = request.triedModels?.at(-1);
  if (lastTried !== undefined && lastTried !== modelKey(agent.providerInstanceId, agent.model)) {
    return agent;
  }
  const { sessionRosterKey: _roster, ...withoutRoster } = agent;
  const backupThread =
    original.threadId === undefined || agent.threadId === original.threadId
      ? undefined
      : agent.threadId;
  const leftBackup =
    backupThread === undefined
      ? withoutRoster
      : retireSession(withoutRoster, { threadId: backupThread, task: request.text, at });
  // Its own session may have been retired when the backup started; it is current again.
  const pastSessions = (leftBackup.pastSessions ?? []).filter(
    (session) => session.threadId !== original.threadId,
  );
  const { pastSessions: _past, ...withoutPast } = leftBackup;
  return {
    ...withoutPast,
    providerInstanceId: original.instanceId,
    providerLabel: original.label,
    model: original.model,
    ...(original.threadId === undefined ? {} : { threadId: original.threadId }),
    ...(pastSessions.length === 0 ? {} : { pastSessions }),
  };
}

/**
 * The backup a running request keeps a member on, with the member's own model to return to, or
 * null when it is on its own model. Used to show that a member runs on a backup.
 */
export function backupInUse(
  state: AgentsWorkspaceState,
  agentId: string,
): {
  readonly backup: { readonly label: string; readonly model: string };
  readonly original: { readonly label: string; readonly model: string };
} | null {
  const request = (state.groupRequests ?? []).find(
    (candidate) =>
      candidate.agentId === agentId &&
      candidate.status === "running" &&
      candidate.backupFrom !== undefined,
  );
  if (request?.backupFrom === undefined) return null;
  const agent = state.agents.find((candidate) => candidate.id === agentId);
  if (agent === undefined) return null;
  const lastTried = request.triedModels?.at(-1);
  if (lastTried !== undefined && lastTried !== modelKey(agent.providerInstanceId, agent.model)) {
    return null;
  }
  return {
    backup: { label: agent.providerLabel, model: agent.model },
    original: { label: request.backupFrom.label, model: request.backupFrom.model },
  };
}

/**
 * What a member's badge shows while it runs on a backup: the backup model and its own model to
 * return to, or undefined when it is on its own model.
 */
export function backupModelBadge(
  state: AgentsWorkspaceState,
  agentId: string,
): { readonly model: string; readonly original: string } | undefined {
  const inUse = backupInUse(state, agentId);
  if (inUse === null) return undefined;
  return {
    model: `${inUse.backup.label} · ${inUse.backup.model}`,
    original: `${inUse.original.label} · ${inUse.original.model}`,
  };
}

/**
 * Whether a stopped run waits for the user's Continue instead of being continued by the team: a
 * run interrupted or cancelled without a provider error. Closing the app, the agent's process
 * dying and a Stop all end a run as cancelled; none of them is the work failing.
 */
export function waitsForContinue(status: string, failure: RunFailure | undefined): boolean {
  return (status === "interrupted" || status === "cancelled") && failure === undefined;
}

/** Enough for a bad night, and an end to a run that itself keeps taking the server down. */
const MAX_PROCESS_LOSS_CONTINUES = 5;

/**
 * Whether the team continues a run whose process died, instead of waiting for the user: the
 * server came back while the app stayed open, so an unattended team keeps working. A team that
 * turned continuing off, or was not let go since the app opened, still waits.
 */
export function continuesAfterProcessLoss(input: {
  readonly group: WorkspaceGroup;
  readonly request: Pick<WorkspaceGroupRequest, "processLosses" | "stopRequested">;
  readonly processLost: boolean;
  readonly heldTeam: boolean;
}): boolean {
  return (
    input.processLost &&
    !input.heldTeam &&
    input.request.stopRequested !== true &&
    managerSettings(input.group).retryStopped > 0 &&
    (input.request.processLosses ?? 0) < MAX_PROCESS_LOSS_CONTINUES
  );
}

/** What the asker hears when the user stops a member, which now waits for Continue or Dismiss. */
export const HELD_STOP_NOTICE =
  "[The user stopped this run; it waits for the user to press Continue or Dismiss. Do not restart it or hand its task to anyone else unless the user asks]";

function heldStopReplyText(workSoFar: string): string {
  return [HELD_STOP_NOTICE, `Work so far:\n${workSoFar.trim() || "(nothing yet)"}`].join("\n");
}

/**
 * The request marked as interrupted, with a chat note that it waits for Continue. A run the user
 * stopped also tells its asker (or the manager) at once, so the manager does not count on it.
 */
export function holdInterruptedRequest(
  state: AgentsWorkspaceState,
  input: {
    readonly requestId: string;
    readonly status: string;
    readonly workSoFar: string;
    readonly worktree: { readonly path: string; readonly branch: string | null } | undefined;
    readonly at: string;
    readonly newId: () => string;
  },
): AgentsWorkspaceState {
  const request = (state.groupRequests ?? []).find((candidate) => candidate.id === input.requestId);
  if (request === undefined || request.status !== "running" || request.interrupted !== undefined) {
    return state;
  }
  const agent = state.agents.find((candidate) => candidate.id === request.agentId);
  const byUser = request.stopRequested === true && request.cancelledBy === undefined;
  const askedBy =
    state.tasks.find((task) => task.id === request.handoffTaskId)?.assignedBy ??
    state.groups.find((group) => group.id === request.groupId)?.deputyId;
  const told = byUser
    ? state.agents.find(
        (candidate) =>
          candidate.id === askedBy &&
          candidate.id !== request.agentId &&
          candidate.groupId === request.groupId,
      )
    : undefined;
  const note: WorkspaceMessage = {
    id: input.newId(),
    role: "system",
    text: !byUser
      ? msg("@{name} was interrupted before finishing; press Continue to pick it up.", {
          name: agent?.name ?? "",
        })
      : told === undefined
        ? msg("You stopped @{name}; press Continue to pick it up.", { name: agent?.name ?? "" })
        : msg("You stopped @{name}; @{manager} was told. Press Continue to pick it up.", {
            name: agent?.name ?? "",
            manager: told.name,
          }),
    at: input.at,
    visibility: "group",
  };
  // A run the user stopped waits the same way; Dismiss ends it as stopped.
  const { stopRequested: _stopped, teamStop: _teamStop, ...waiting } = request;
  const held: WorkspaceGroupRequest = {
    ...waiting,
    interrupted: {
      status: input.status,
      workSoFar: input.workSoFar,
      ...(input.worktree === undefined ? {} : { worktree: input.worktree }),
      ...(told === undefined ? {} : { toldManager: true }),
      ...(request.teamStop === true ? { teamStop: true } : {}),
    },
  };
  // One note per member: its other held requests already said it waits.
  const alreadyWaiting = (state.groupRequests ?? []).some(
    (candidate) =>
      candidate.id !== request.id &&
      candidate.agentId === request.agentId &&
      candidate.groupId === request.groupId &&
      candidate.status === "running" &&
      candidate.interrupted !== undefined,
  );
  // Its task shows as stopped while the run waits, so it is not counted as active work.
  const tasks = state.tasks.map((task) =>
    task.id === request.handoffTaskId && task.status === "running"
      ? {
          ...task,
          status: "stopped" as const,
          finishedAt: input.at,
          result: "",
          ...(input.workSoFar.trim() === "" ? {} : { workSoFar: input.workSoFar }),
        }
      : task,
  );
  return {
    ...state,
    tasks,
    agents:
      told === undefined
        ? state.agents
        : state.agents.map((candidate) =>
            candidate.id === told.id
              ? {
                  ...candidate,
                  pendingReplies: [
                    ...(candidate.pendingReplies ?? []),
                    { fromName: agent?.name ?? "", text: heldStopReplyText(input.workSoFar) },
                  ],
                }
              : candidate,
          ),
    groupRequests: (state.groupRequests ?? []).map((candidate) =>
      candidate.id === request.id ? held : candidate,
    ),
    messages: alreadyWaiting
      ? state.messages
      : {
          ...state.messages,
          [request.groupId]: [...(state.messages[request.groupId] ?? []), note],
        },
    updatedAt: input.at,
  };
}

/** The chat note for a recovery step. */
function recoveryNote(step: RecoveryStep, name: string, status: string): string {
  switch (step.kind) {
    case "continue":
      if (step.waitMs !== undefined) {
        return msg(
          "@{name} stopped ({status}) because its provider is out of capacity right now; telling it to continue in {seconds} seconds.",
          { name, status, seconds: Math.round(step.waitMs / 1000) },
        );
      }
      return status === COMPACTED_STATUS
        ? msg("@{name}'s session is compacted; telling it to continue.", { name })
        : msg("@{name} stopped ({status}); telling it to continue.", { name, status });
    case "compact":
      return msg(
        "@{name} stopped ({status}), likely because its session grew too long for the model; compacting the session, then it continues.",
        { name, status },
      );
    case "fresh":
      return msg(
        "@{name}'s session could not go on ({status}); starting a new session with the task and its work so far.",
        { name, status },
      );
    case "switch":
      return msg("@{name} stopped ({status}); moving it to {model} to continue.", {
        name,
        status,
        model: `${step.label} · ${step.model}`,
      });
  }
}

/** The status a member is told to continue with after its session was compacted. */
export const COMPACTED_STATUS = "compacted";

/** The message that makes a harness compact its session (the server turns it into a compaction). */
export const COMPACT_COMMAND = "/compact";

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
  if (!input.newSession && input.status === COMPACTED_STATUS) {
    return [
      "[Your session was compacted because it grew too long for the model]",
      "Continue the task where you left off and finish it. Reply with the result only.",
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

// Tool-call markup a model wrote as text. The harness never ran it, and the turn ended there.
const RAW_TOOL_CALL = /<\/?tool_call>|<parameter=|<function=|<\/?invoke\b|<\|tool_call|<tool_use>/i;
// A reply that only says what comes next ("I'll explore the relevant source files first.").
const NEXT_STEP_ONLY =
  /^(?:i'll|i will|i'm going to|let me|let's|now(?:,)? (?:i'll|let me)|next(?:,)? i'll|first(?:,)? i'll|running|checking|tôi sẽ|để tôi)\b/i;
const NEXT_STEP_MAX_LENGTH = 400;
const ASKS_TO_PUSH = /\bpush\b|đẩy lên/i;
const SAYS_PUSHED = /\bpush(?:ed|ing)?\b|đã đẩy/i;
// A reply that had nothing new to push: CI re-run, already green, no changes to commit.
const NOTHING_TO_PUSH =
  /\bno (?:new )?(?:changes|commits?)\b|\bnothing (?:new )?to (?:commit|push)\b|\bhead (?:is )?unchanged\b|\bre-?ran\b|\brerun\b|\balready (?:green|up to date|in sync)\b|không có thay đổi/i;

/** A reply held while its member was told to finish, put before the reply that finished it. */
export function joinUnfinishedReply(held: string | undefined, reply: string): string {
  const parts = [held, reply].map((part) => part?.trim() ?? "").filter((part) => part !== "");
  return parts.join("\n\n");
}

/**
 * Why a member's answer to its task looks unfinished, or null when it looks done:
 * - `cut off`: the reply is empty, ends inside tool-call markup the harness never ran, or only says
 *   what the member will do next. Unstable providers end turns like this.
 * - `not pushed`: the task asks for a push and the reply never mentions pushing, nor that there was
 *   nothing new to push.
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
  if (ASKS_TO_PUSH.test(input.task) && !SAYS_PUSHED.test(reply) && !NOTHING_TO_PUSH.test(reply)) {
    return UNFINISHED_STATUS.notPushed;
  }
  return null;
}

/**
 * Whether a member that finished its turn with the task unfinished is told to continue: only for
 * a handed-out task, as many times as the team's "Tell it to continue" setting allows (shared with
 * stopped runs), and not after it was moved to a backup model.
 */
export function shouldNudgeUnfinished(
  group: WorkspaceGroup,
  request: Pick<
    WorkspaceGroupRequest,
    "handoffTaskId" | "attempt" | "triedModels" | "stopRequested"
  >,
): boolean {
  return (
    request.handoffTaskId !== undefined &&
    request.stopRequested !== true &&
    request.triedModels === undefined &&
    (request.attempt ?? 0) < managerSettings(group).retryStopped
  );
}

/**
 * Whether a cut-off turn (empty reply, raw tool call, or "I'll check..." with no action) should be
 * nudged to continue, including manager turns without a `handoffTaskId`.
 */
export function shouldNudgeCutOff(
  group: WorkspaceGroup,
  request: Pick<WorkspaceGroupRequest, "attempt" | "triedModels" | "stopRequested">,
): boolean {
  return (
    request.stopRequested !== true &&
    request.triedModels === undefined &&
    (request.attempt ?? 0) < managerSettings(group).retryStopped
  );
}
