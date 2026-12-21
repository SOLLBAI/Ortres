import { scopeThreadRef } from "@ortres/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@ortres/contracts";
import { useGT } from "gt-react";
import { useEffect, useRef } from "react";

import { useThreadRunDetails } from "~/state/entities";
import {
  handoffCalls,
  isOrphanedRunningRequest,
  sessionTurnOutcome,
  undispatchedHandoffs,
  undispatchedRefused,
  type HandoffCall,
  type TeamHandoff,
} from "./groupChat";
import type { RunFailure } from "./stoppedRecovery";
import type { QueueOp } from "./taskQueue";
import type { TeamCancel } from "./teamCancel";
import type { TeamReturn } from "./teamReturn";
import type { TeamSend } from "./teamSend";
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
    handoffs?: ReadonlyArray<TeamHandoff>;
    refusedHandoffs?: ReadonlyArray<TeamHandoff>;
    silent?: boolean;
    queueOps?: ReadonlyArray<QueueOp>;
    cancels?: ReadonlyArray<TeamCancel>;
    returns?: ReadonlyArray<TeamReturn>;
    sends?: ReadonlyArray<TeamSend>;
    overstepped?: boolean;
    stopRun?: boolean;
    /** Why the team chat ended the run, for the session's interrupt label. */
    stopReason?: string;
    worktreePath?: string | null;
    worktreeBranch?: string | null;
    /** The provider error that stopped the run. */
    failure?: RunFailure;
  },
) => void;

/** Starts (or drops) a message waiting in a session's queue. */
type QueuedRunAction = (threadId: string, runId: string) => void;

/** Hands out the team_handoff calls whose tool items just completed, before the turn ends. */
type EarlyHandoffs = (
  requestId: string,
  calls: {
    readonly accepted: ReadonlyArray<HandoffCall>;
    readonly refused: ReadonlyArray<HandoffCall>;
  },
) => void;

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
  onEarlyHandoffs,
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
  onEarlyHandoffs: EarlyHandoffs;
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
  const calls = runDetails.runs.length === 0 ? [] : handoffCalls(runDetails, request.turnMessageId);
  /** The early path takes the same lease as settling, so two tabs do not both hand out. */
  const earlyClaiming = useRef(false);
  const earlyClaimed = useRef(false);
  const earlyTried = useRef(false);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- a hand-off leaves the server; the team chat copies it as soon as its tool item completes
  useEffect(() => {
    // While the turn runs; also on a failed turn, where the settle path sends no hand-off and a
    // completed call has already been accepted. An answered turn lets settle send the rest once.
    if (outcome === null || outcome.kind === "answered" || outcome.kind === "queued") return;
    // The user stopped this run: nothing new goes out, as the stop path has always behaved.
    if (request.stopRequested === true) return;
    // Held since the app started: hand-offs wait for Continue all (the turn's end sends the rest).
    if (held) return;
    const dispatched = new Set(request.dispatchedHandoffs ?? []);
    const accepted = calls.filter(
      (call) => call.status === "completed" && !dispatched.has(call.key),
    );
    const refused = calls.filter((call) => call.status === "failed" && !dispatched.has(call.key));
    if (accepted.length === 0 && refused.length === 0) return;
    const send = () => onEarlyHandoffs(request.id, { accepted, refused });
    if (earlyClaimed.current) {
      send();
      return;
    }
    // Another tab holds the lease; it hands out and this one leaves the rest to the turn's end.
    if (earlyTried.current || earlyClaiming.current) return;
    earlyTried.current = true;
    earlyClaiming.current = true;
    void onClaim(request.id).then((claimed) => {
      earlyClaiming.current = false;
      if (!claimed) return;
      earlyClaimed.current = true;
      send();
    });
  }, [
    calls,
    held,
    onClaim,
    onEarlyHandoffs,
    outcome,
    request.dispatchedHandoffs,
    request.id,
    request.stopRequested,
  ]);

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
    const dispatched = new Set(request.dispatchedHandoffs ?? []);
    if (outcome.kind === "answered") {
      // A member that wrote and sent nothing about a task handed to it still answers whoever
      // asked, so the result is not lost; any other empty turn stays out of the chat.
      const unanswered =
        request.handoffTaskId !== undefined &&
        outcome.sends.length === 0 &&
        outcome.handoffs.length === 0;
      // Anything already handed out early is left out; only the rest goes with the turn's end.
      gateSettle({
        succeeded: true,
        turnMessageId: request.turnMessageId,
        handoffs: undispatchedHandoffs(calls, dispatched),
        refusedHandoffs: undispatchedRefused(calls, dispatched),
        silent: outcome.silent && !unanswered,
        queueOps: outcome.queueOps,
        cancels: outcome.cancels,
        returns: outcome.returns,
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
            : outcome.handoffs.length > 0
              ? gt("{name} handed out work.", { name: agentName })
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
    });
  }, [
    agentName,
    calls,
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
  onEarlyHandoffs,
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
  onEarlyHandoffs: EarlyHandoffs;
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
        onEarlyHandoffs={onEarlyHandoffs}
        onStartQueued={onStartQueued}
        onCancelQueued={onCancelQueued}
        held={heldGroupIds?.has(request.groupId) ?? false}
      />
    ) : null,
  );
}
