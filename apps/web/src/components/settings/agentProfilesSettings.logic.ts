import {
  AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
  AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH,
  AGENT_PROFILE_NAME_MAX_LENGTH,
  type AgentProfile,
  type AgentProfileFields,
  type ModelSelection,
  type ProviderInteractionMode,
  type RuntimeMode,
} from "@t3tools/contracts";

export const AGENT_PROFILE_ICON_MAX_LENGTH = 16;

export interface AgentProfileDraft {
  readonly editing: AgentProfile | null;
  readonly name: string;
  readonly icon: string;
  readonly description: string;
  readonly instructions: string;
  readonly runtimeMode: RuntimeMode | "";
  readonly interactionMode: ProviderInteractionMode | "";
}

export const EMPTY_AGENT_PROFILE_DRAFT: AgentProfileDraft = {
  editing: null,
  name: "",
  icon: "",
  description: "",
  instructions: "",
  runtimeMode: "",
  interactionMode: "",
};

export function profileToDraft(profile: AgentProfile): AgentProfileDraft {
  return {
    editing: profile,
    name: profile.name,
    icon: profile.icon ?? "",
    description: profile.description ?? "",
    instructions: profile.instructions,
    runtimeMode: profile.runtimeMode ?? "",
    interactionMode: profile.interactionMode ?? "",
  };
}

export type AgentProfileDraftProblem = "name-required" | "instructions-too-long";

export function agentProfileDraftProblem(
  draft: AgentProfileDraft,
): AgentProfileDraftProblem | null {
  if (draft.name.trim() === "") return "name-required";
  if (draft.instructions.length > AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH) {
    return "instructions-too-long";
  }
  return null;
}

/** Fields the dialog has no control for (the model, the accent color) carry over from the stored profile. */
export function draftToFields(draft: AgentProfileDraft): AgentProfileFields {
  const icon = draft.icon.trim();
  const description = draft.description.trim();
  const carried: ModelSelection | undefined = draft.editing?.modelSelection;
  const accentColor = draft.editing?.accentColor;
  return {
    name: draft.name.trim().slice(0, AGENT_PROFILE_NAME_MAX_LENGTH),
    ...(icon === "" ? {} : { icon: icon.slice(0, AGENT_PROFILE_ICON_MAX_LENGTH) }),
    ...(accentColor === undefined ? {} : { accentColor }),
    ...(description === ""
      ? {}
      : { description: description.slice(0, AGENT_PROFILE_DESCRIPTION_MAX_LENGTH) }),
    instructions: draft.instructions,
    ...(carried === undefined ? {} : { modelSelection: carried }),
    ...(draft.runtimeMode === "" ? {} : { runtimeMode: draft.runtimeMode }),
    ...(draft.interactionMode === "" ? {} : { interactionMode: draft.interactionMode }),
  };
}

export function splitAgentProfiles(profiles: ReadonlyArray<AgentProfile>) {
  const byName = (left: AgentProfile, right: AgentProfile) =>
    left.name.localeCompare(right.name, undefined, { sensitivity: "base" });
  return {
    active: profiles.filter((profile) => profile.archivedAt === null).toSorted(byName),
    archived: profiles.filter((profile) => profile.archivedAt !== null).toSorted(byName),
  };
}
