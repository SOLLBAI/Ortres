import {
  type ProjectId,
  TeamWorkspaceError,
  type TeamWorkspaceClaimRequestInput,
  type TeamWorkspaceClaimRequestResult,
  type TeamWorkspaceGetInput,
  type TeamWorkspaceMessagesWindow,
  type TeamWorkspaceMoveTeamInput,
  type TeamWorkspaceMoveTeamResult,
  type TeamWorkspaceReleaseRequestInput,
  type TeamWorkspaceReleaseRequestResult,
  type TeamWorkspaceResult,
  type TeamWorkspaceSaveInput,
  type TeamWorkspaceSaveResult,
} from "@ortres/contracts";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";

import { moveTeamBetweenDocuments } from "./teamMove.ts";

type TeamWorkspaceRow = {
  state_json: string;
  updated_at: string;
};

type RequestClaimRow = {
  owner_id: string;
  lease_expires_at: number;
  settled_at: number | null;
};

/** Short enough that a closed tab's request can be taken over, long enough for a long run. */
const DEFAULT_REQUEST_LEASE_MS = 60_000;

type WorkspaceDocument = Record<string, unknown> & {
  messages?: Record<string, ReadonlyArray<WorkspaceMessage>>;
};

type WorkspaceMessage = {
  id?: unknown;
  at?: unknown;
};

const nowIso = Effect.map(DateTime.now, DateTime.formatIso);

/**
 * A revision must differ from the one it replaces even when the clock did not advance, or two
 * saves in the same millisecond would share a revision and a stale writer could pass the check.
 */
function nextRevision(previous: string | undefined, timestamp: string): string {
  if (previous === undefined) return timestamp;
  const previousMs = Date.parse(previous);
  const timestampMs = Date.parse(timestamp);
  if (!Number.isFinite(previousMs)) return timestamp;
  if (Number.isFinite(timestampMs) && timestampMs > previousMs) return timestamp;
  return DateTime.formatIso(DateTime.makeUnsafe(previousMs + 1));
}

const isTeamWorkspaceError = Schema.is(TeamWorkspaceError);

const failure = (message: string, projectId: ProjectId, cause: unknown) =>
  TeamWorkspaceError.make({
    message,
    projectId,
    ...(cause === undefined ? {} : { cause }),
  });

/** Parses the opaque workspace document, or null when a row does not hold JSON. */
function parseDocument(state: string): WorkspaceDocument | null {
  try {
    const parsed: unknown = JSON.parse(state);
    return typeof parsed === "object" && parsed !== null ? (parsed as WorkspaceDocument) : null;
  } catch {
    return null;
  }
}

const messageArray = (value: unknown): ReadonlyArray<WorkspaceMessage> | null =>
  Array.isArray(value) ? (value as ReadonlyArray<WorkspaceMessage>) : null;

/** The latest `limit` messages of one conversation, and whether older messages remain. */
function latestMessages(
  list: ReadonlyArray<WorkspaceMessage>,
  limit: number,
): { page: ReadonlyArray<WorkspaceMessage>; hasOlder: boolean } {
  if (list.length <= limit) return { page: list, hasOlder: false };
  return { page: list.slice(list.length - limit), hasOlder: true };
}

/** The page just before `before` (or the latest page when it is absent), and whether more remain. */
function earlierMessages(
  list: ReadonlyArray<WorkspaceMessage>,
  window: TeamWorkspaceMessagesWindow,
): { page: ReadonlyArray<WorkspaceMessage>; hasOlder: boolean } {
  const beforeIndex =
    window.before === undefined
      ? list.length
      : list.findIndex((message) => message.id === window.before);
  const end = beforeIndex < 0 ? list.length : beforeIndex;
  const start = Math.max(0, end - window.limit);
  return { page: list.slice(start, end), hasOlder: start > 0 };
}

/**
 * Trims every conversation in a returned snapshot. The stored document still has the whole
 * history; a reader fetches older pages on demand.
 */
function boundedDocument(
  doc: WorkspaceDocument,
  limit: number,
): { doc: WorkspaceDocument; older: ReadonlyArray<string> } {
  if (doc.messages === undefined) return { doc, older: [] };
  const older: string[] = [];
  const messages: Record<string, ReadonlyArray<WorkspaceMessage>> = {};
  for (const [conversationId, value] of Object.entries(doc.messages)) {
    const list = messageArray(value);
    if (list === null) {
      messages[conversationId] = value;
      continue;
    }
    const bounded = latestMessages(list, limit);
    if (bounded.hasOlder) older.push(conversationId);
    messages[conversationId] = bounded.page;
  }
  return { doc: { ...doc, messages }, older };
}

/** A snapshot holding only one conversation's page, for older-history requests. */
function pagedMessages(
  doc: WorkspaceDocument,
  window: TeamWorkspaceMessagesWindow,
): { messages: Record<string, ReadonlyArray<WorkspaceMessage>>; older: ReadonlyArray<string> } {
  const list = messageArray(doc.messages?.[window.conversationId]) ?? [];
  const page = earlierMessages(list, window);
  return {
    messages: { [window.conversationId]: page.page },
    older: page.hasOlder ? [window.conversationId] : [],
  };
}

// The stored document is retained, not unbounded: a long-lived team must stay small enough for a
// page load and the save contract. Recent work is what the UI shows and the tools act on.
const MESSAGE_RETENTION = 2_000;
const TASK_RETENTION = 1_000;
const REQUEST_RETENTION = 500;
const EVENT_RETENTION = 200;

/** Trims a stored document to its recent history, so a team's size stops growing forever. */
function retainedDocument(doc: WorkspaceDocument): WorkspaceDocument {
  let changed = false;
  const next: WorkspaceDocument = { ...doc };
  if (doc.messages !== undefined) {
    const messages: Record<string, ReadonlyArray<WorkspaceMessage>> = {};
    for (const [conversationId, value] of Object.entries(doc.messages)) {
      const list = messageArray(value);
      if (list !== null && list.length > MESSAGE_RETENTION) {
        messages[conversationId] = list.slice(-MESSAGE_RETENTION);
        changed = true;
      } else {
        messages[conversationId] = value;
      }
    }
    next.messages = messages;
  }
  for (const [key, limit] of [
    ["tasks", TASK_RETENTION],
    ["groupRequests", REQUEST_RETENTION],
    ["events", EVENT_RETENTION],
  ] as const) {
    const value = doc[key];
    if (Array.isArray(value) && value.length > limit) {
      next[key] = value.slice(-limit);
      changed = true;
    }
  }
  return changed ? next : doc;
}

function retainedState(state: string): string {
  const doc = parseDocument(state);
  if (doc === null) return state;
  const retained = retainedDocument(doc);
  return retained === doc ? state : JSON.stringify(retained);
}

const messageId = (message: WorkspaceMessage): string | null =>
  typeof message.id === "string" ? message.id : null;

const messageAt = (message: WorkspaceMessage): number => {
  const at = typeof message.at === "string" ? Date.parse(message.at) : Number.NaN;
  return Number.isFinite(at) ? at : 0;
};

/**
 * Combines a saved tail with the messages the server already has. The browser only holds the
 * latest page, so a save must not drop the older history it never loaded.
 */
function mergeMessages(
  existing: ReadonlyArray<WorkspaceMessage>,
  incoming: ReadonlyArray<WorkspaceMessage>,
): ReadonlyArray<WorkspaceMessage> {
  if (incoming.length === 0) return [];
  const incomingIds = new Set(
    incoming.flatMap((message) => {
      const id = messageId(message);
      return id === null ? [] : [id];
    }),
  );
  const firstIncoming = incoming[0];
  const firstId = firstIncoming === undefined ? null : messageId(firstIncoming);
  const firstIndex =
    firstId === null ? -1 : existing.findIndex((message) => messageId(message) === firstId);
  const older =
    firstIndex >= 0
      ? existing.slice(0, firstIndex)
      : existing.filter(
          (message) =>
            !incomingIds.has(messageId(message) ?? "") &&
            messageAt(message) < messageAt(firstIncoming ?? {}),
        );
  return [...older.filter((message) => !incomingIds.has(messageId(message) ?? "")), ...incoming];
}

/** Merges the incoming document's messages with the stored history, keeping every conversation. */
export function mergedState(existingState: string, incomingState: string): string {
  const existing = parseDocument(existingState);
  const incoming = parseDocument(incomingState);
  if (existing?.messages === undefined || incoming?.messages === undefined) return incomingState;
  const messages: Record<string, ReadonlyArray<WorkspaceMessage>> = {
    ...existing.messages,
  };
  for (const [conversationId, value] of Object.entries(incoming.messages)) {
    const stored = messageArray(existing.messages[conversationId]);
    const saved = messageArray(value);
    messages[conversationId] =
      stored === null || saved === null ? value : mergeMessages(stored, saved);
  }
  return JSON.stringify({ ...incoming, messages });
}

export interface TeamWorkspaceSaveOptions {
  /**
   * Runs inside the save, after the revision check and merge, on the stored copy and the merged
   * result. A message refuses the save as `workflowLocked` and nothing is written.
   */
  readonly refuseWorkflowEdit?: (stored: string, merged: string) => Effect.Effect<string | null>;
}

export class TeamWorkspaceService extends Context.Service<
  TeamWorkspaceService,
  {
    readonly get: (
      input: TeamWorkspaceGetInput,
    ) => Effect.Effect<TeamWorkspaceResult, TeamWorkspaceError>;
    readonly save: (
      input: TeamWorkspaceSaveInput,
      options?: TeamWorkspaceSaveOptions,
    ) => Effect.Effect<TeamWorkspaceSaveResult, TeamWorkspaceError>;
    readonly claimRequest: (
      input: TeamWorkspaceClaimRequestInput,
    ) => Effect.Effect<TeamWorkspaceClaimRequestResult, TeamWorkspaceError>;
    readonly releaseRequest: (
      input: TeamWorkspaceReleaseRequestInput,
    ) => Effect.Effect<TeamWorkspaceReleaseRequestResult, TeamWorkspaceError>;
    readonly moveTeam: (
      input: TeamWorkspaceMoveTeamInput,
    ) => Effect.Effect<TeamWorkspaceMoveTeamResult, TeamWorkspaceError>;
  }
>()("ortres/team/TeamWorkspaceService") {}

export const layer = Layer.effect(
  TeamWorkspaceService,
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;

    const get = Effect.fn("TeamWorkspaceService.get")(function* (input: TeamWorkspaceGetInput) {
      const rows = yield* sql<TeamWorkspaceRow>`
        SELECT state_json, updated_at
        FROM agent_team_workspaces
        WHERE project_id = ${input.projectId}
      `.pipe(
        Effect.mapError((cause) =>
          failure("The team workspace could not be read.", input.projectId, cause),
        ),
      );
      const row = rows[0];
      if (row === undefined) return { state: null, updatedAt: null, revision: null };
      if (input.messagesWindow !== undefined) {
        const doc = parseDocument(row.state_json);
        if (doc === null) {
          return { state: null, updatedAt: row.updated_at, revision: row.updated_at, messages: {} };
        }
        const page = pagedMessages(doc, input.messagesWindow);
        return {
          state: null,
          updatedAt: row.updated_at,
          messages: page.messages,
          olderMessages: [...page.older],
        };
      }
      if (input.messagesPerConversation === undefined) {
        return { state: row.state_json, updatedAt: row.updated_at, revision: row.updated_at };
      }
      const doc = parseDocument(row.state_json);
      if (doc === null)
        return { state: row.state_json, updatedAt: row.updated_at, revision: row.updated_at };
      const bounded = boundedDocument(doc, input.messagesPerConversation);
      return {
        // @effect-diagnostics-next-line globalJsonInEffect:off - the workspace document stays opaque JSON.
        state: JSON.stringify(bounded.doc),
        updatedAt: row.updated_at,
        revision: row.updated_at,
        olderMessages: [...bounded.older],
      };
    });

    const save = Effect.fn("TeamWorkspaceService.save")(function* (
      input: TeamWorkspaceSaveInput,
      options?: TeamWorkspaceSaveOptions,
    ) {
      return yield* sql
        .withTransaction(
          Effect.gen(function* () {
            const timestamp = yield* nowIso;
            const rows = yield* sql<TeamWorkspaceRow>`
              SELECT state_json, updated_at
              FROM agent_team_workspaces
              WHERE project_id = ${input.projectId}
            `.pipe(
              Effect.mapError((cause) =>
                failure("The team workspace could not be read.", input.projectId, cause),
              ),
            );
            const existing = rows[0];
            // No revision means this writer creates the document, so there is nothing to lose.
            // With one, any other committed save must be read and merged before this one runs.
            if (input.revision !== undefined && existing?.updated_at !== input.revision) {
              return yield* failure(
                "The team workspace changed since this revision was read; refetch and retry. (revision)",
                input.projectId,
                undefined,
              );
            }
            const merged =
              existing === undefined ? input.state : mergedState(existing.state_json, input.state);
            const refusal =
              existing === undefined || options?.refuseWorkflowEdit === undefined
                ? null
                : yield* options.refuseWorkflowEdit(existing.state_json, merged);
            if (refusal !== null) {
              return yield* TeamWorkspaceError.make({
                message: refusal,
                projectId: input.projectId,
                reason: "workflowLocked",
              });
            }
            const state = retainedState(merged);
            const revision = nextRevision(existing?.updated_at, timestamp);
            yield* sql`
              INSERT INTO agent_team_workspaces (project_id, state_json, updated_at)
              VALUES (${input.projectId}, ${state}, ${revision})
              ON CONFLICT(project_id) DO UPDATE SET
                state_json = excluded.state_json,
                updated_at = excluded.updated_at
            `.pipe(
              Effect.mapError((cause) =>
                failure("The team workspace could not be saved.", input.projectId, cause),
              ),
            );
            return { updatedAt: revision, revision };
          }),
        )
        .pipe(
          Effect.mapError((cause) =>
            isTeamWorkspaceError(cause)
              ? cause
              : failure("The team workspace could not be saved.", input.projectId, cause),
          ),
        );
    });

    const claimRequest = Effect.fn("TeamWorkspaceService.claimRequest")(function* (
      input: TeamWorkspaceClaimRequestInput,
    ) {
      const now = yield* Clock.currentTimeMillis;
      const ttl = input.ttlMs ?? DEFAULT_REQUEST_LEASE_MS;
      return yield* sql
        .withTransaction(
          Effect.gen(function* () {
            const rows = yield* sql<RequestClaimRow>`
              SELECT owner_id, lease_expires_at, settled_at
              FROM agent_team_request_claims
              WHERE project_id = ${input.projectId} AND request_id = ${input.requestId}
            `;
            const row = rows[0];
            if (row === undefined) {
              yield* sql`
                INSERT INTO agent_team_request_claims
                  (project_id, request_id, owner_id, lease_expires_at, settled_at)
                VALUES (${input.projectId}, ${input.requestId}, ${input.clientId}, ${now + ttl}, NULL)
              `;
              return { claimed: true, ownerId: input.clientId };
            }
            // An answered request has exactly one final answer already: never claim it again.
            if (row.settled_at !== null) return { claimed: false, ownerId: row.owner_id };
            if (row.owner_id === input.clientId || row.lease_expires_at <= now) {
              yield* sql`
                UPDATE agent_team_request_claims
                SET owner_id = ${input.clientId}, lease_expires_at = ${now + ttl}
                WHERE project_id = ${input.projectId} AND request_id = ${input.requestId}
              `;
              return { claimed: true, ownerId: input.clientId };
            }
            return { claimed: false, ownerId: row.owner_id };
          }),
        )
        .pipe(
          Effect.mapError((cause) =>
            failure("The team request could not be claimed.", input.projectId, cause),
          ),
        );
    });

    const releaseRequest = Effect.fn("TeamWorkspaceService.releaseRequest")(function* (
      input: TeamWorkspaceReleaseRequestInput,
    ) {
      const now = yield* Clock.currentTimeMillis;
      return yield* sql
        .withTransaction(
          Effect.gen(function* () {
            const rows = yield* sql<RequestClaimRow>`
              SELECT owner_id, lease_expires_at, settled_at
              FROM agent_team_request_claims
              WHERE project_id = ${input.projectId} AND request_id = ${input.requestId}
            `;
            const row = rows[0];
            // Only the holder may release; a settle explains why a later claim is refused.
            if (row === undefined || row.owner_id !== input.clientId) return { released: false };
            if (input.settled === true) {
              yield* sql`
                UPDATE agent_team_request_claims
                SET settled_at = ${now}, lease_expires_at = 0
                WHERE project_id = ${input.projectId} AND request_id = ${input.requestId}
              `;
            } else {
              yield* sql`
                DELETE FROM agent_team_request_claims
                WHERE project_id = ${input.projectId} AND request_id = ${input.requestId}
              `;
            }
            return { released: true };
          }),
        )
        .pipe(
          Effect.mapError((cause) =>
            failure("The team request could not be released.", input.projectId, cause),
          ),
        );
    });

    const moveTeam = Effect.fn("TeamWorkspaceService.moveTeam")(function* (
      input: TeamWorkspaceMoveTeamInput,
    ) {
      if (input.fromProjectId === input.toProjectId) return { moved: true };
      return yield* sql
        .withTransaction(
          Effect.gen(function* () {
            const timestamp = yield* nowIso;
            const read = (projectId: ProjectId) =>
              sql<TeamWorkspaceRow>`
                SELECT state_json, updated_at
                FROM agent_team_workspaces
                WHERE project_id = ${projectId}
              `.pipe(
                Effect.map((rows) => rows[0]),
                Effect.mapError((cause) =>
                  failure("The team workspace could not be read.", projectId, cause),
                ),
              );
            const fromRow = yield* read(input.fromProjectId);
            const fromDoc = fromRow === undefined ? null : parseDocument(fromRow.state_json);
            if (fromDoc === null) return { moved: false, reason: "missing-team" as const };
            const toRow = yield* read(input.toProjectId);
            const toDoc = toRow === undefined ? null : parseDocument(toRow.state_json);
            if (toRow !== undefined && toDoc === null) {
              return yield* failure(
                "The target project's team workspace could not be read.",
                input.toProjectId,
                undefined,
              );
            }
            const result = moveTeamBetweenDocuments({
              from: fromDoc,
              to: toDoc,
              groupId: input.groupId,
              toProjectId: input.toProjectId,
              now: timestamp,
            });
            if ("failure" in result) return { moved: false, reason: result.failure };
            const write = (projectId: ProjectId, doc: object, previous: string | undefined) => {
              const state = retainedState(JSON.stringify(doc));
              return sql`
                INSERT INTO agent_team_workspaces (project_id, state_json, updated_at)
                VALUES (
                  ${projectId},
                  ${state},
                  ${nextRevision(previous, timestamp)}
                )
                ON CONFLICT(project_id) DO UPDATE SET
                  state_json = excluded.state_json,
                  updated_at = excluded.updated_at
              `.pipe(
                Effect.mapError((cause) =>
                  failure("The team workspace could not be saved.", projectId, cause),
                ),
              );
            };
            yield* write(input.fromProjectId, result.from, fromRow?.updated_at);
            yield* write(input.toProjectId, result.to, toRow?.updated_at);
            return { moved: true };
          }),
        )
        .pipe(
          Effect.mapError((cause) =>
            isTeamWorkspaceError(cause)
              ? cause
              : failure("The team could not be moved.", input.fromProjectId, cause),
          ),
        );
    });

    return { get, save, claimRequest, releaseRequest, moveTeam };
  }),
);
