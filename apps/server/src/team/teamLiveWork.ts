import { ThreadId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";

import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import {
  parseTeamDocument,
  teamWorkflowLockReason,
  type TeamDocument,
  type TeamDocumentAgent,
  type TeamDocumentEdge,
} from "./teamDocument.ts";

/** Thread states where a run is still live: it works, waits for the user, or is starting. */
const LIVE_THREAD_STATUSES: ReadonlySet<string> = new Set([
  "queued",
  "preparing",
  "starting",
  "running",
  "waiting",
]);

/**
 * Members of one team whose real harness session still works: a live run, or a pending approval
 * or question. The team document's member status can lag behind the session, so every workflow
 * write asks this as well.
 */
export const liveWorkingMemberIds = Effect.fn("team.liveWorkingMemberIds")(function* (
  doc: TeamDocument,
  groupId: string,
  exceptThreadId?: string,
) {
  const threads = yield* Effect.serviceOption(ThreadManagementService.ThreadManagementService);
  if (Option.isNone(threads)) return new Set<string>();
  const members = doc.agents.filter(
    (agent) => agent.groupId === groupId && agent.threadId !== undefined,
  );
  const working = new Set<string>();
  for (const member of members) {
    const threadId = member.threadId;
    // The call itself runs inside the caller's turn, so that one run cannot lock its own tool.
    if (threadId === undefined || threadId === exceptThreadId) continue;
    const shell = yield* threads.value
      .getThreadShell(ThreadId.make(threadId))
      .pipe(Effect.orElseSucceed(() => null));
    if (shell === null) continue;
    if (
      shell.activeRunId !== null ||
      shell.pendingRuntimeRequest !== null ||
      (shell.activityRunStatus ?? null) !== null ||
      LIVE_THREAD_STATUSES.has(shell.status)
    ) {
      working.add(member.id);
    }
  }
  return working;
});

/** The workflow-carrying part of a member: its place, its parent and its system prompt. */
function memberWorkflowKey(member: TeamDocumentAgent): string {
  return [member.id, member.parentId ?? "", member.x, member.y, member.instructions].join("\u0001");
}

function edgeWorkflowKey(edge: TeamDocumentEdge): string {
  return [edge.source, edge.target, edge.kind, edge.condition, edge.maxLoops ?? ""].join("\u0001");
}

function sortedKeys(keys: Iterable<string>): string {
  return [...keys].toSorted().join("\u0002");
}

const edgesWithin = (doc: TeamDocument, groupId: string) => {
  const groupOf = new Map(doc.agents.map((agent) => [agent.id, agent.groupId]));
  return doc.edges.filter(
    (edge) => groupOf.get(edge.source) === groupId && groupOf.get(edge.target) === groupId,
  );
};

/**
 * Teams whose workflow the incoming document changes: links, a member's parent, canvas position
 * or system prompt. Other edits (statuses, tasks, messages) are not a workflow change and stay
 * allowed while a run goes on.
 */
export function changedWorkflowGroupIds(
  previous: TeamDocument | null,
  next: TeamDocument,
): ReadonlyArray<string> {
  if (previous === null) return [];
  const knownMembers = new Set(previous.agents.map((agent) => agent.id));
  const groupIds = new Set([...previous.groups, ...next.groups].map((group) => group.id));
  return [...groupIds].filter((groupId) => {
    const beforeMembers = previous.agents
      .filter((agent) => agent.groupId === groupId)
      .map(memberWorkflowKey);
    // A member added after the last save is not a workflow edit: its links would be.
    const nextMembers = next.agents
      .filter((agent) => agent.groupId === groupId && knownMembers.has(agent.id))
      .map(memberWorkflowKey);
    if (sortedKeys(beforeMembers) !== sortedKeys(nextMembers)) return true;
    return (
      sortedKeys(edgesWithin(previous, groupId).map(edgeWorkflowKey)) !==
      sortedKeys(edgesWithin(next, groupId).map(edgeWorkflowKey))
    );
  });
}

/**
 * The refusal a save must return when it edits the workflow of a team that still works, or null
 * when it may be saved. Who works is read from the stored copy, never the incoming document, and
 * `ThreadManagementService` adds live sessions the document does not mark.
 */
export const workflowWriteRefusal = Effect.fn("team.workflowWriteRefusal")(function* (
  storedState: string,
  nextState: string,
) {
  const stored = parseTeamDocument(storedState);
  const next = parseTeamDocument(nextState);
  if (stored === null || next === null) return null;
  for (const groupId of changedWorkflowGroupIds(stored, next)) {
    const live = yield* liveWorkingMemberIds(stored, groupId);
    const reason = teamWorkflowLockReason(stored, groupId, live);
    if (reason !== null) return reason;
  }
  return null;
});
