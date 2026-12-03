import * as Schema from "effect/Schema";

import { IsoDateTime, ProjectId } from "./baseSchemas.ts";

/**
 * The Agents workspace document for one project. It is stored as one row so a
 * browser can hand the whole team graph to the server atomically; future team
 * tools can normalize rows out of it without changing the client contract.
 */
export const TeamWorkspaceGetInput = Schema.Struct({
  projectId: ProjectId,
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
});
export type TeamWorkspaceResult = typeof TeamWorkspaceResult.Type;

export class TeamWorkspaceError extends Schema.TaggedError<TeamWorkspaceError>()(
  "TeamWorkspaceError",
  {
    message: Schema.String,
    projectId: Schema.optional(ProjectId),
    cause: Schema.optional(Schema.Defect()),
  },
) {}
