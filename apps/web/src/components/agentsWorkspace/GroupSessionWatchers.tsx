import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { useGT } from "gt-react";
import { useEffect, useRef } from "react";

import { useThreadProjection } from "~/state/entities";
import { sessionTurnOutcome, type TeamHandoff } from "./groupChat";
import type { RunFailure } from "./stoppedRecovery";
import type { QueueOp } from "./taskQueue";
import type { TeamCancel } from "./teamCancel";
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
  onStartQueued,
  onCancelQueued,
}: {
  environmentId: string;
  request: WorkspaceGroupRequest & { readonly threadId: string; readonly turnMessageId: string };
  agentName: string;
  onSettle: Settle;
  /** Takes the server lease; false when another client already owns this request. */
  onClaim: (requestId: string) => Promise<boolean>;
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
  const thread = useThreadProjection(ref);
  const outcome =
    thread === null
      ? null
      : sessionTurnOutcome(thread.projection, request.turnMessageId, {
          takeover: request.takeover === true,
        });
  const worktreePath = thread?.projection.thread.worktreePath ?? null;
  const worktreeBranch = thread?.projection.thread.branch ?? null;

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
      // team's, so the team starts it once the session is free.
      if (outcome.held && !outcome.busy && startedQueued.current !== outcome.runId) {
        startedQueued.current = outcome.runId;
        onStartQueued(request.threadId, outcome.runId);
      }
      return;
    }
    if (outcome.kind === "pending") return;
    if (outcome.kind === "answered") {
      gateSettle({
        succeeded: true,
        turnMessageId: request.turnMessageId,
        handoffs: outcome.handoffs,
        refusedHandoffs: outcome.refusedHandoffs,
        silent: outcome.silent,
        queueOps: outcome.queueOps,
        cancels: outcome.cancels,
        ...(outcome.overstepped === true ? { overstepped: true } : {}),
        ...(outcome.stopRun === true ? { stopRun: true } : {}),
        ...(outcome.stopReason === undefined ? {} : { stopReason: outcome.stopReason }),
        worktreePath,
        worktreeBranch,
        text:
          outcome.text ||
          (outcome.handoffs.length > 0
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
    gateSettle,
    gt,
    onCancelQueued,
    onStartQueued,
    outcome,
    request.stopRequested,
    request.threadId,
    request.turnMessageId,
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
  onStartQueued,
  onCancelQueued,
}: {
  environmentId: string;
  requests: ReadonlyArray<WorkspaceGroupRequest>;
  agentNames: ReadonlyMap<string, string>;
  onSettle: Settle;
  /** Takes the server lease; false when another client already owns this request. */
  onClaim: (requestId: string) => Promise<boolean>;
  onStartQueued: QueuedRunAction;
  onCancelQueued: QueuedRunAction;
}) {
  return requests.map((request) =>
    // A failed request keeps its watcher: the same run can still answer late (a restart
    // continuation or a run that only looked finished), and that answer must move it to done.
    (request.status === "running" || request.status === "failed") &&
    request.threadId !== undefined &&
    request.turnMessageId !== undefined ? (
      <GroupSessionWatcher
        key={request.id}
        environmentId={environmentId}
        request={{ ...request, threadId: request.threadId, turnMessageId: request.turnMessageId }}
        agentName={agentNames.get(request.agentId) ?? "The agent"}
        onSettle={onSettle}
        onClaim={onClaim}
        onStartQueued={onStartQueued}
        onCancelQueued={onCancelQueued}
      />
    ) : null,
  );
}
