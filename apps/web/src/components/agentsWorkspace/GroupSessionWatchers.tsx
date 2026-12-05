import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { useGT } from "gt-react";
import { useEffect } from "react";

import { useThreadProjection } from "~/state/entities";
import { sessionTurnOutcome, type TeamHandoff } from "./groupChat";
import type { QueueOp } from "./taskQueue";
import type { WorkspaceGroupRequest } from "./types";

type Settle = (
  requestId: string,
  outcome: {
    succeeded: boolean;
    text: string;
    status?: string;
    turnMessageId?: string;
    handoffs?: ReadonlyArray<TeamHandoff>;
    silent?: boolean;
    queueOps?: ReadonlyArray<QueueOp>;
    stopRun?: boolean;
    worktreePath?: string | null;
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
}: {
  environmentId: string;
  request: WorkspaceGroupRequest & { readonly threadId: string; readonly turnMessageId: string };
  agentName: string;
  onSettle: Settle;
}) {
  const gt = useGT();
  const ref = scopeThreadRef(environmentId as EnvironmentId, request.threadId as ThreadId);
  const thread = useThreadProjection(ref);
  const outcome =
    thread === null ? null : sessionTurnOutcome(thread.projection, request.turnMessageId);
  const worktreePath = thread?.projection.thread.worktreePath ?? null;

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the session lives on the server; its end is copied into the team chat once
  useEffect(() => {
    if (outcome === null || outcome.kind === "pending") return;
    if (outcome.kind === "answered") {
      onSettle(request.id, {
        succeeded: true,
        turnMessageId: request.turnMessageId,
        handoffs: outcome.handoffs,
        silent: outcome.silent,
        queueOps: outcome.queueOps,
        ...(outcome.stopRun === true ? { stopRun: true } : {}),
        worktreePath,
        text:
          outcome.text ||
          (outcome.handoffs.length > 0
            ? gt("{name} handed out work.", { name: agentName })
            : gt("{name} finished without a written answer.", { name: agentName })),
      });
      return;
    }
    onSettle(request.id, {
      succeeded: false,
      status: outcome.status,
      turnMessageId: request.turnMessageId,
      text:
        outcome.text ||
        gt("{name}'s session ended ({status}) without an answer.", {
          name: agentName,
          status: outcome.status,
        }),
    });
  }, [agentName, gt, onSettle, outcome, request.id, request.turnMessageId, worktreePath]);

  return null;
}

/** One watcher per group request that is waiting on a harness session. */
export function GroupSessionWatchers({
  environmentId,
  requests,
  agentNames,
  onSettle,
}: {
  environmentId: string;
  requests: ReadonlyArray<WorkspaceGroupRequest>;
  agentNames: ReadonlyMap<string, string>;
  onSettle: Settle;
}) {
  return requests.map((request) =>
    request.status === "running" &&
    request.threadId !== undefined &&
    request.turnMessageId !== undefined ? (
      <GroupSessionWatcher
        key={request.id}
        environmentId={environmentId}
        request={{ ...request, threadId: request.threadId, turnMessageId: request.turnMessageId }}
        agentName={agentNames.get(request.agentId) ?? "The agent"}
        onSettle={onSettle}
      />
    ) : null,
  );
}
