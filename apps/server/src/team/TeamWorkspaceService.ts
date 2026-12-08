import {
  type ProjectId,
  TeamWorkspaceError,
  type TeamWorkspaceGetInput,
  type TeamWorkspaceMessagesWindow,
  type TeamWorkspaceResult,
  type TeamWorkspaceSaveInput,
  type TeamWorkspaceSaveResult,
} from "@t3tools/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as SqlClient from "effect/sql/SqlClient";

type TeamWorkspaceRow = {
  state_json: string;
  updated_at: string;
};

type WorkspaceDocument = Record<string, unknown> & {
  messages?: Record<string, ReadonlyArray<WorkspaceMessage>>;
};

type WorkspaceMessage = {
  id?: unknown;
  at?: unknown;
};

const nowIso = Effect.map(DateTime.now, DateTime.formatIso);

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

export class TeamWorkspaceService extends Context.Service<
  TeamWorkspaceService,
  {
    readonly get: (
      input: TeamWorkspaceGetInput,
    ) => Effect.Effect<TeamWorkspaceResult, TeamWorkspaceError>;
    readonly save: (
      input: TeamWorkspaceSaveInput,
    ) => Effect.Effect<TeamWorkspaceSaveResult, TeamWorkspaceError>;
  }
>()("t3/team/TeamWorkspaceService") {}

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
      if (row === undefined) return { state: null, updatedAt: null };
      if (input.messagesWindow !== undefined) {
        const doc = parseDocument(row.state_json);
        if (doc === null) {
          return { state: null, updatedAt: row.updated_at, messages: {} };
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
        return { state: row.state_json, updatedAt: row.updated_at };
      }
      const doc = parseDocument(row.state_json);
      if (doc === null) return { state: row.state_json, updatedAt: row.updated_at };
      const bounded = boundedDocument(doc, input.messagesPerConversation);
      return {
        // @effect-diagnostics-next-line globalJsonInEffect:off - the workspace document stays opaque JSON.
        state: JSON.stringify(bounded.doc),
        updatedAt: row.updated_at,
        olderMessages: [...bounded.older],
      };
    });

    const save = Effect.fn("TeamWorkspaceService.save")(function* (input: TeamWorkspaceSaveInput) {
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
      const merged =
        rows[0] === undefined ? input.state : mergedState(rows[0].state_json, input.state);
      const state = retainedState(merged);
      yield* sql`
        INSERT INTO agent_team_workspaces (project_id, state_json, updated_at)
        VALUES (${input.projectId}, ${state}, ${timestamp})
        ON CONFLICT(project_id) DO UPDATE SET
          state_json = excluded.state_json,
          updated_at = excluded.updated_at
      `.pipe(
        Effect.mapError((cause) =>
          failure("The team workspace could not be saved.", input.projectId, cause),
        ),
      );
      return { updatedAt: timestamp, revision: timestamp };
    });

    return { get, save };
  }),
);
