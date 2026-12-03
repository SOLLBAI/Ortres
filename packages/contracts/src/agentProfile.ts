import * as Schema from "effect/Schema";

import { ForwardCompatibleArray, IsoDateTime, TrimmedNonEmptyString } from "./baseSchemas.ts";
import { ModelSelection } from "./modelSelection.ts";
import { ProviderInteractionMode, RuntimeMode } from "./providerPolicy.ts";

const AGENT_PROFILE_ID_MAX_LENGTH = 48;
export const AGENT_PROFILE_NAME_MAX_LENGTH = 64;
export const AGENT_PROFILE_DESCRIPTION_MAX_LENGTH = 280;
export const AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH = 16_000;
/** Counts every file in the profiles directory, archived and unreadable ones included. */
export const AGENT_PROFILE_MAX_COUNT = 100;

// Ids are file names, so they are lowercase (case-insensitive file systems would merge
// "Reviewer" and "reviewer") and never a Windows device name.
const AGENT_PROFILE_ID_PATTERN =
  /^(?!(?:con|prn|aux|nul|com\d|lpt\d)$)[a-z0-9](?:[a-z0-9-]{0,47})$/;

export const AgentProfileId = Schema.String.check(Schema.isPattern(AGENT_PROFILE_ID_PATTERN)).pipe(
  Schema.brand("AgentProfileId"),
);
export type AgentProfileId = typeof AgentProfileId.Type;

export const isAgentProfileId = Schema.is(AgentProfileId);

/** The slug a new profile's id starts from; the server adds a suffix when it is taken. */
export function agentProfileIdFromName(name: string): string {
  const slug = name
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .replace(/[đĐ]/g, "d")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, AGENT_PROFILE_ID_MAX_LENGTH - 4)
    .replace(/-+$/, "");
  const candidate = slug === "" ? "agent" : slug;
  return isAgentProfileId(candidate) ? candidate : `agent-${candidate}`;
}

const AgentProfileName = TrimmedNonEmptyString.check(
  Schema.isMaxLength(AGENT_PROFILE_NAME_MAX_LENGTH),
);
const AgentProfileIcon = TrimmedNonEmptyString.check(Schema.isMaxLength(16)).annotate({
  description: "An emoji shown beside the profile name.",
});
const AgentProfileAccentColor = TrimmedNonEmptyString.check(Schema.isMaxLength(32));
const AgentProfileDescription = Schema.String.check(
  Schema.isMaxLength(AGENT_PROFILE_DESCRIPTION_MAX_LENGTH),
);
export const AgentProfileInstructions = Schema.String.check(
  Schema.isMaxLength(AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH),
);

/** What a user edits. Omitted defaults fall back to the composer's own choice. */
export const AgentProfileFields = Schema.Struct({
  name: AgentProfileName,
  icon: Schema.optional(AgentProfileIcon),
  accentColor: Schema.optional(AgentProfileAccentColor),
  description: Schema.optional(AgentProfileDescription),
  instructions: AgentProfileInstructions,
  modelSelection: Schema.optional(ModelSelection),
  runtimeMode: Schema.optional(RuntimeMode),
  interactionMode: Schema.optional(ProviderInteractionMode),
});
export type AgentProfileFields = typeof AgentProfileFields.Type;

/** One profile file on disk, `<id>.json`. */
export const AgentProfileFile = Schema.Struct({
  ...AgentProfileFields.fields,
  createdAt: IsoDateTime,
  updatedAt: IsoDateTime,
  archivedAt: Schema.NullOr(IsoDateTime),
});
export type AgentProfileFile = typeof AgentProfileFile.Type;

export const AgentProfile = Schema.Struct({
  ...AgentProfileFile.fields,
  id: AgentProfileId,
  /** Changes whenever the file does, including edits made outside the app. */
  revision: TrimmedNonEmptyString,
  /** False when this client may not read instructions; `instructions` is then empty. */
  instructionsVisible: Schema.Boolean,
  instructionsLength: Schema.Int,
});
export type AgentProfile = typeof AgentProfile.Type;

export const AgentProfileIssueReason = Schema.Literals([
  "unreadable",
  "too-large",
  "invalid",
  "retired-id",
]);
export type AgentProfileIssueReason = typeof AgentProfileIssueReason.Type;

/** A file in the profiles directory that is not served as a profile. */
export const AgentProfileIssue = Schema.Struct({
  id: AgentProfileId,
  reason: AgentProfileIssueReason,
});
export type AgentProfileIssue = typeof AgentProfileIssue.Type;

export const AgentProfileListInput = Schema.Struct({});
export type AgentProfileListInput = typeof AgentProfileListInput.Type;

export const AgentProfileListResult = Schema.Struct({
  profiles: ForwardCompatibleArray(AgentProfile),
  issues: ForwardCompatibleArray(AgentProfileIssue),
  /** Where the profile files live, for users who edit or share them by hand. */
  directory: Schema.String,
});
export type AgentProfileListResult = typeof AgentProfileListResult.Type;

export const AgentProfileCreateInput = AgentProfileFields;
export type AgentProfileCreateInput = typeof AgentProfileCreateInput.Type;

export const AgentProfileUpdateInput = Schema.Struct({
  ...AgentProfileFields.fields,
  id: AgentProfileId,
  /** The revision the edit started from; a different stored revision rejects the save. */
  expectedRevision: TrimmedNonEmptyString,
});
export type AgentProfileUpdateInput = typeof AgentProfileUpdateInput.Type;

export const AgentProfileSetArchivedInput = Schema.Struct({
  id: AgentProfileId,
  archived: Schema.Boolean,
});
export type AgentProfileSetArchivedInput = typeof AgentProfileSetArchivedInput.Type;

/** Deletes an archived profile, or an unusable file, for good. Its id is never reused. */
export const AgentProfileDeleteInput = Schema.Struct({
  id: AgentProfileId,
});
export type AgentProfileDeleteInput = typeof AgentProfileDeleteInput.Type;

export const AgentProfileMutationResult = Schema.Struct({
  profile: AgentProfile,
});
export type AgentProfileMutationResult = typeof AgentProfileMutationResult.Type;

export const AgentProfileDeleteResult = Schema.Struct({
  id: AgentProfileId,
});
export type AgentProfileDeleteResult = typeof AgentProfileDeleteResult.Type;

export const AgentProfileErrorReason = Schema.Literals([
  "not-found",
  "stale-revision",
  "limit-reached",
  "not-archived",
  "unavailable",
]);
export type AgentProfileErrorReason = typeof AgentProfileErrorReason.Type;

const AGENT_PROFILE_ERROR_MESSAGES: Record<AgentProfileErrorReason, string> = {
  "not-found": "The agent profile does not exist.",
  "stale-revision": "The agent profile was changed elsewhere. Reload it and try again.",
  "limit-reached": `There are already ${AGENT_PROFILE_MAX_COUNT} agent profile files. Delete some first.`,
  "not-archived": "Archive the agent profile before deleting it.",
  unavailable: "The agent profiles could not be read or saved.",
};

export class AgentProfileError extends Schema.TaggedError<AgentProfileError>()(
  "AgentProfileError",
  {
    reason: AgentProfileErrorReason,
    profileId: Schema.optional(AgentProfileId),
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return AGENT_PROFILE_ERROR_MESSAGES[this.reason];
  }
}
