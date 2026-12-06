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
  /**
   * The server revision this save is based on. Omit on the first save of a new workspace. When it
   * is behind, the save is rejected and the current document is returned so the client can merge.
   */
  revision: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
});
export type TeamWorkspaceSaveInput = typeof TeamWorkspaceSaveInput.Type;

export const TeamWorkspaceResult = Schema.Struct({
  state: Schema.NullOr(Schema.String),
  updatedAt: Schema.NullOr(IsoDateTime),
  /** The stored revision; a save may only write the revision it last read. */
  revision: Schema.optional(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))),
  /** A stale save was rejected; `state` is the newer server document to merge and retry from. */
  conflict: Schema.optional(Schema.Boolean),
  /**
   * Conversations whose returned messages are a bounded tail: older messages exist on the server
   * and can be read with a `messagesWindow` request.
   */
  olderMessages: Schema.optional(Schema.Array(Schema.String)),
});
export type TeamWorkspaceResult = typeof TeamWorkspaceResult.Type;

/**
 * A lease on one group request. The lease holder is the only client that may dispatch or settle
 * the request, so two tabs or devices showing the same team cannot both run it or both answer it.
 */
export const TeamWorkspaceClaimRequestInput = Schema.Struct({
  projectId: ProjectId,
  requestId: Schema.String,
  /** A per-tab id; the same tab renews its own lease. */
  clientId: Schema.String.check(Schema.isMaxLength(200)),
  /** How long the lease lasts; omit for the default. */
  ttlMs: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 86_400_000 }))),
});
export type TeamWorkspaceClaimRequestInput = typeof TeamWorkspaceClaimRequestInput.Type;

export const TeamWorkspaceClaimRequestResult = Schema.Struct({
  claimed: Schema.Boolean,
  /** The client holding the lease after the call. */
  ownerId: Schema.optional(Schema.String),
});
export type TeamWorkspaceClaimRequestResult = typeof TeamWorkspaceClaimRequestResult.Type;

export const TeamWorkspaceReleaseRequestInput = Schema.Struct({
  projectId: ProjectId,
  requestId: Schema.String,
  clientId: Schema.String.check(Schema.isMaxLength(200)),
  /** Mark the request answered, so no other client may claim it again. */
  settled: Schema.optional(Schema.Boolean),
});
export type TeamWorkspaceReleaseRequestInput = typeof TeamWorkspaceReleaseRequestInput.Type;

export const TeamWorkspaceReleaseRequestResult = Schema.Struct({
  released: Schema.Boolean,
});
export type TeamWorkspaceReleaseRequestResult = typeof TeamWorkspaceReleaseRequestResult.Type;

export class TeamWorkspaceError extends Schema.TaggedError<TeamWorkspaceError>()(
  "TeamWorkspaceError",
  {
    message: Schema.String,
    projectId: Schema.optional(ProjectId),
    cause: Schema.optional(Schema.Defect()),
  },
) {}
