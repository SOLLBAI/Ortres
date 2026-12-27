import { scopeThreadRef } from "@ortres/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@ortres/contracts";
import { useGT } from "gt-react";
import { useEffect, useRef } from "react";

import { useThreadRunDetails } from "~/state/entities";
import { isOrphanedRunningRequest, sessionTurnOutcome } from "./groupChat";
import type { RunFailure } from "./stoppedRecovery";
import type { QueueOp } from "./taskQueue";
import type { TeamCancel } from "./teamCancel";
import type { TeamReturn } from "./teamReturn";
import type { TeamTaskMark } from "./teamTaskMark";
import type { TeamSend } from "./teamSend";
import type { TeamRuleChange } from "./teamUserRules";
import type { WorkspaceGroupRequest } from "./types";

type Settle = (
  requestId: string,
  outcome: {
    succeeded: boolean;
    text: string;
    /** A stopped run's partial work, kept apart from a final answer. */
    workSoFar?: string;
    status?: string;
    turnMessageId?: string;
    silent?: boolean;
    /** Handed a task, it wrote, sent and called nothing: the task fails. */
    noReport?: boolean;
    queueOps?: ReadonlyArray<QueueOp>;
    cancels?: ReadonlyArray<TeamCancel>;
    returns?: ReadonlyArray<TeamReturn>;
    mark?: TeamTaskMark | undefined;
    /** The run wrote and sent nothing about a task handed to it. */
    unanswered?: boolean;
    rules?: ReadonlyArray<TeamRuleChange>;
    sends?: ReadonlyArray<TeamSend>;
    overstepped?: boolean;
    stopRun?: boolean;
    /** Why the team chat ended the run, for the session's interrupt label. */
    stopReason?: string;
    worktreePath?: string | null;
    worktreeBranch?: string | null;
    /** The provider error that stopped the run. */
    failure?: RunFailure;
    /** The server or the agent's process died under the run; nobody stopped it. */
    processLost?: boolean;
  },
) => void;

/** Starts (or drops) a message waiting in a session's queue. */
type QueuedRunAction = (threadId: string, runId: string) => void;

/**
 * Follows one group request in its harness session and settles it once the session's run for
 * that message ends. Mounting it also keeps the session's detail subscribed.
 */
function GroupSessionWatcher({
  environmentId,
  request,
  agentName,
  onSettle,
  onClaim,
  onOrphaned,
  isDelivering,
  onStartQueued,
  onCancelQueued,
  held = false,
}: {
  environmentId: string;
  request: WorkspaceGroupRequest & { readonly threadId: string; readonly turnMessageId: string };
  agentName: string;
  /** The team is held since the app started: nothing new starts until the user lets it go. */
  held?: boolean;
  onSettle: Settle;
  /** Takes the server lease; false when another client already owns this request. */
  onClaim: (requestId: string) => Promise<boolean>;
  onOrphaned?: ((requestId: string) => void) | undefined;
  isDelivering?: ((requestId: string) => boolean) | undefined;
  onStartQueued: QueuedRunAction;
  onCancelQueued: QueuedRunAction;
}) {
  const gt = useGT();
  const startedQueued = useRef<string | null>(null);
  const claiming = useRef(false);
  const settled = useRef(false);
  /** Only the lease holder settles, so two tabs watching the same run post one answer. */
  const gateSettle = (outcome: Parameters<Settle>[1]) => {
    if (settled.current || claiming.current) return;
    claiming.current = true;
    void onClaim(request.id).then((claimed) => {
      claiming.current = false;
      if (!claimed || settled.current) return;
      settled.current = true;
      onSettle(request.id, outcome);
    });
  };
  const ref = scopeThreadRef(environmentId as EnvironmentId, request.threadId as ThreadId);
  const runDetails = useThreadRunDetails(ref);
  const outcome =
    runDetails.runs.length === 0
      ? null
      : sessionTurnOutcome(runDetails, request.turnMessageId, {
          takeover: request.takeover === true,
        });
  const worktreePath = runDetails.thread.worktreePath;
  const worktreeBranch = runDetails.thread.branch;
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the session lives on the server; its end is copied into the team chat once
  useEffect(() => {
    if (outcome === null) return;
    if (outcome.kind === "queued") {
      if (request.stopRequested === true) {
        // Stop on a message that never started: it leaves the queue, and nothing else will end it.
        onCancelQueued(request.threadId, outcome.runId);
        gateSettle({
          succeeded: false,
          status: "interrupted",
          turnMessageId: request.turnMessageId,
          text: "",
          workSoFar: "",
        });
        return;
      }
      // After a restart the server holds the queue until a client starts it; this message is the
      // team's, so the team starts it once the session is free and the user let the team go.
      if (!held && outcome.held && !outcome.busy && startedQueued.current !== outcome.runId) {
        startedQueued.current = outcome.runId;
        onStartQueued(request.threadId, outcome.runId);
      }
      return;
    }
    if (outcome.kind === "pending") {
      if (
        onOrphaned !== undefined &&
        !(isDelivering?.(request.id) ?? false) &&
        isOrphanedRunningRequest(runDetails, request, Date.now()) &&
        !settled.current &&
        !claiming.current
      ) {
        claiming.current = true;
        void onClaim(request.id).then((claimed) => {
          claiming.current = false;
          if (!claimed || settled.current) return;
          settled.current = true;
          onOrphaned(request.id);
        });
      }
      return;
    }
    if (outcome.kind === "answered") {
      // A member that wrote and sent nothing about a task handed to it still answers whoever
      // asked, so the result is not lost; any other empty turn stays out of the chat.
      const unanswered = request.handoffTaskId !== undefined && outcome.sends.length === 0;
      const didNothing =
        [outcome.queueOps, outcome.cancels, outcome.returns, outcome.rules].every(
          (calls) => calls.length === 0,
        ) &&
        // It said itself where the task stands.
        outcome.mark === undefined &&
        outcome.stopRun !== true;
      gateSettle({
        succeeded: true,
        turnMessageId: request.turnMessageId,
        silent: outcome.silent && !unanswered,
        ...(outcome.silent && unanswered && didNothing ? { noReport: true } : {}),
        queueOps: outcome.queueOps,
        cancels: outcome.cancels,
        returns: outcome.returns,
        ...(outcome.mark === undefined ? {} : { mark: outcome.mark }),
        ...(outcome.silent && unanswered ? { unanswered: true } : {}),
        rules: outcome.rules,
        sends: outcome.sends,
        ...(outcome.overstepped === true ? { overstepped: true } : {}),
        ...(outcome.stopRun === true ? { stopRun: true } : {}),
        ...(outcome.stopReason === undefined ? {} : { stopReason: outcome.stopReason }),
        worktreePath,
        worktreeBranch,
        text:
          outcome.text ||
          // Its team_send messages are the answer; settleGroupRequest keeps this one out of the chat.
          (outcome.sends.length > 0
            ? ""
            : gt("{name} finished without a written answer.", { name: agentName })),
      });
      return;
    }
    gateSettle({
      succeeded: false,
      status: outcome.status,
      turnMessageId: request.turnMessageId,
      text: "",
      workSoFar: outcome.text,
      worktreePath,
      worktreeBranch,
      ...(outcome.failure === undefined ? {} : { failure: outcome.failure }),
      ...(outcome.processLost === true ? { processLost: true } : {}),
      ...(outcome.removals === undefined ? {} : { queueOps: outcome.removals }),
      ...(outcome.rules === undefined ? {} : { rules: outcome.rules }),
    });
  }, [
    agentName,
    gateSettle,
    gt,
    held,
    isDelivering,
    onCancelQueued,
    onClaim,
    onOrphaned,
    onStartQueued,
    outcome,
    request,
    runDetails,
    worktreeBranch,
    worktreePath,
  ]);

  return null;
}

/** One watcher per group request that is waiting on a harness session. */
export function GroupSessionWatchers({
  environmentId,
  requests,
  agentNames,
  onSettle,
  onClaim,
  onOrphaned,
  isDelivering,
  onStartQueued,
  onCancelQueued,
  heldGroupIds,
}: {
  environmentId: string;
  requests: ReadonlyArray<WorkspaceGroupRequest>;
  /** Teams held since the app started (see teamStartupHold). */
  heldGroupIds?: ReadonlySet<string> | undefined;
  agentNames: ReadonlyMap<string, string>;
  onSettle: Settle;
  /** Takes the server lease; false when another client already owns this request. */
  onClaim: (requestId: string) => Promise<boolean>;
  onOrphaned?: ((requestId: string) => void) | undefined;
  isDelivering?: ((requestId: string) => boolean) | undefined;
  onStartQueued: QueuedRunAction;
  onCancelQueued: QueuedRunAction;
}) {
  return requests.map((request) =>
    // A failed or stopped request keeps its watcher: the same run can still answer late (a
    // restart continuation or a run that only looked finished), and that answer must move it to
    // done.
    (request.status === "running" || request.status === "failed" || request.status === "stopped") &&
    request.threadId !== undefined &&
    request.turnMessageId !== undefined ? (
      <GroupSessionWatcher
        // One watcher per turn: a continued request settles again when its next run ends.
        key={`${request.id}:${request.threadId}:${request.turnMessageId}`}
        environmentId={environmentId}
        request={{ ...request, threadId: request.threadId, turnMessageId: request.turnMessageId }}
        agentName={agentNames.get(request.agentId) ?? "The agent"}
        onSettle={onSettle}
        onClaim={onClaim}
        onOrphaned={onOrphaned}
        isDelivering={isDelivering}
        onStartQueued={onStartQueued}
        onCancelQueued={onCancelQueued}
        held={heldGroupIds?.has(request.groupId) ?? false}
      />
    ) : null,
  );
}
