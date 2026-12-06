import * as Schema from "effect/Schema";

import { IsoDateTime, ProjectId } from "./baseSchemas.ts";

/**
 * The Agents workspace document for one project. It is stored as one row so a
 * browser can hand the whole team graph to the server atomically; future team
 * tools can normalize rows out of it without changing the client contract.
 */
/**
 * A bounded page of one conversation's messages, read from the same workspace document. The
 * Agents workspace sends only the latest messages on open; older pages are fetched when read.
 */
export const TeamWorkspaceMessagesWindow = Schema.Struct({
  conversationId: Schema.String,
  /** Return the messages just before this message id; omit for the latest page. */
  before: Schema.optional(Schema.String),
  limit: Schema.Number.check(Schema.isBetween({ minimum: 1, maximum: 500 })),
});
export type TeamWorkspaceMessagesWindow = typeof TeamWorkspaceMessagesWindow.Type;

export const TeamWorkspaceGetInput = Schema.Struct({
  projectId: ProjectId,
  /**
   * Keep at most this many messages per conversation in the returned snapshot, so opening the
   * workspace does not download a long conversation's whole history. Omit for the full document
   * (the server's own team tools read it that way).
   */
  messagesPerConversation: Schema.optional(
    Schema.Number.check(Schema.isBetween({ minimum: 1, maximum: 500 })),
  ),
  /** Return only one conversation's page of messages in the snapshot (older-history paging). */
  messagesWindow: Schema.optional(TeamWorkspaceMessagesWindow),
});
export type TeamWorkspaceGetInput = typeof TeamWorkspaceGetInput.Type;

export const TeamWorkspaceSaveInput = Schema.Struct({
  projectId: ProjectId,
  /** Serialized AgentsWorkspaceState. Kept opaque to the server. */
  state: Schema.String.check(Schema.isMaxLength(2_000_000)),
});
export type TeamWorkspaceSaveInput = typeof TeamWorkspaceSaveInput.Type;

export const TeamWorkspaceResult = Schema.Struct({
  state: Schema.NullOr(Schema.String),
  updatedAt: Schema.NullOr(IsoDateTime),
  /**
   * Conversations whose returned messages are a bounded tail: older messages exist on the server
   * and can be read with a `messagesWindow` request.
   */
  olderMessages: Schema.optional(Schema.Array(Schema.String)),
  /**
   * Only for a `messagesWindow` request: that conversation's page, with no workspace document.
   */
  messages: Schema.optional(Schema.Record(Schema.String, Schema.Array(Schema.Unknown))),
});
export type TeamWorkspaceResult = typeof TeamWorkspaceResult.Type;

/** A save acknowledges its revision; the document stays on the server. */
export const TeamWorkspaceSaveResult = Schema.Struct({
  updatedAt: IsoDateTime,
  revision: Schema.String,
});
export type TeamWorkspaceSaveResult = typeof TeamWorkspaceSaveResult.Type;

export class TeamWorkspaceError extends Schema.TaggedError<TeamWorkspaceError>()(
  "TeamWorkspaceError",
  {
    message: Schema.String,
    projectId: Schema.optional(ProjectId),
    cause: Schema.optional(Schema.Defect()),
  },
) {}
