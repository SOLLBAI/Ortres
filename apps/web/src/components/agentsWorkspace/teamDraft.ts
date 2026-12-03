import { msg } from "gt-react";

import { m } from "~/i18n/messages";
import {
  ROLE_COLORS,
  type DeputyDecisionPolicy,
  type WorkspaceAgent,
  type WorkspaceGroup,
} from "./types";
import { createAgent, newId } from "./workspaceData";

/** Role label for members that have no role yet. */
const MEMBER_ROLE = "Member";
const DEPUTY_ROLE = "Deputy";

/** A member picked from the agents the user already has, like adding a contact to a chat group. */
export interface ExistingMemberDraft {
  readonly key: string;
  readonly kind: "existing";
  readonly agentId: string;
}

/**
 * A new member made from a harness: only a name (how the team addresses it), harness and model.
 * It has no role yet; the deputy is the only role a new team sets. Skills, MCP servers and roles
 * are added later from the agent's settings.
 */
export interface HarnessMemberDraft {
  readonly key: string;
  readonly kind: "harness";
  readonly name: string;
  readonly providerInstanceId: string;
  readonly providerLabel: string;
  readonly model: string;
  readonly color: string;
}

export type TeamMemberEntry = ExistingMemberDraft | HarnessMemberDraft;

export interface TeamDraft {
  readonly name: string;
  readonly description: string;
  readonly color: string;
  readonly members: ReadonlyArray<TeamMemberEntry>;
  /** The member who acts as the AI deputy. The user is always the team leader. */
  readonly deputyKey: string | null;
  /** Defaults to `balanced` when the form does not set one. */
  readonly decidePolicy?: DeputyDecisionPolicy;
}

export type TeamDraftProblem = "missing-name" | "missing-deputy";

/**
 * The deputy's decision rules: answer the team's questions and bring the user only
 * the decisions that are theirs.
 */
function deputyInstructions(policy: DeputyDecisionPolicy): string {
  const ask =
    policy === "decide"
      ? "Decide almost everything yourself and say what you chose."
      : policy === "ask"
        ? "Ask the user before answering any question that changes the plan or the result."
        : "Ask the user only when the decision is theirs; decide the rest and say what you chose.";
  return [
    "You are the deputy: you answer the team's questions, coordinate the members, and bring one batched decision to the user when it is theirs.",
    "Decide yourself: naming, implementation detail, file choice, ordering, and who covers which area.",
    "Ask the user: scope or product changes, hard-to-undo actions (deleting data, migrations, public API), pushes, pull requests, external sends, and permission requests.",
    ask,
    "Batch every pending question into one message with the child, the options, and your recommendation; record the answer in the team notes and answer the children with it.",
  ].join(" ");
}

/** Why the team cannot be created yet, in the order the form shows them. */
export function teamDraftProblems(draft: TeamDraft): ReadonlyArray<TeamDraftProblem> {
  const problems: TeamDraftProblem[] = [];
  if (draft.name.trim().length === 0) problems.push("missing-name");
  const deputyPresent =
    draft.deputyKey !== null && draft.members.some((member) => member.key === draft.deputyKey);
  if (!deputyPresent) problems.push("missing-deputy");
  return problems;
}

/** Keeps exactly one deputy: the chosen one if still a member, otherwise the first member. */
export function normalizeDeputy(
  members: ReadonlyArray<TeamMemberEntry>,
  deputyKey: string | null,
): string | null {
  if (deputyKey !== null && members.some((member) => member.key === deputyKey)) return deputyKey;
  return members[0]?.key ?? null;
}

export function newHarnessMember(input: {
  name: string;
  providerInstanceId: string;
  providerLabel: string;
  model: string;
  index: number;
}): HarnessMemberDraft {
  return {
    key: newId(),
    kind: "harness",
    name: input.name,
    providerInstanceId: input.providerInstanceId,
    providerLabel: input.providerLabel,
    model: input.model,
    color: ROLE_COLORS[input.index % ROLE_COLORS.length] ?? ROLE_COLORS[0]!,
  };
}

/**
 * One team member as an agent. Existing agents join as copies so they keep their own
 * standalone conversation (an agent belongs to one group at a time).
 */
function buildTeamMemberAgent(
  entry: TeamMemberEntry,
  existingAgents: ReadonlyArray<WorkspaceAgent>,
  parent: string | null,
): WorkspaceAgent | null {
  if (entry.kind === "existing") {
    const source = existingAgents.find((agent) => agent.id === entry.agentId);
    if (source === undefined) return null;
    return {
      ...source,
      id: newId(),
      parentId: parent,
      groupId: null,
      status: "idle",
      progress: 0,
      currentTask: "No active task",
      createdAt: new Date().toISOString(),
    };
  }
  return createAgent({
    name: entry.name.trim() || entry.providerLabel,
    // No role yet: members are addressed by name until a role is set later.
    role: MEMBER_ROLE,
    providerInstanceId: entry.providerInstanceId,
    providerLabel: entry.providerLabel,
    model: entry.model,
    harness: entry.providerLabel,
    tools: [],
    skills: [],
    mcpServers: [],
    mcpTools: [],
    integrations: [],
    parentId: parent,
    color: entry.color,
  });
}

/**
 * Builds the team. The user leads it; the deputy is the AI coordinator that receives team messages
 * and delegates to everyone else. Existing agents are copied into the team so they keep their own
 * standalone conversation too (an agent belongs to one group at a time).
 */
export function buildTeamFromDraft(
  draft: TeamDraft,
  existingAgents: ReadonlyArray<WorkspaceAgent>,
  parentId: string | null = null,
): { group: WorkspaceGroup; agents: ReadonlyArray<WorkspaceAgent>; deputyId: string } | null {
  if (teamDraftProblems(draft).length > 0) return null;
  const deputyEntry = draft.members.find((member) => member.key === draft.deputyKey)!;

  const build = (entry: TeamMemberEntry, parent: string | null) =>
    buildTeamMemberAgent(entry, existingAgents, parent);

  const deputy = build(deputyEntry, parentId);
  if (deputy === null) return null;
  // The deputy is the one role a new team sets; an existing agent keeps its own role beside it.
  const deputyAgent: WorkspaceAgent = {
    ...deputy,
    role:
      deputyEntry.kind === "harness" || deputy.role === MEMBER_ROLE
        ? DEPUTY_ROLE
        : `${DEPUTY_ROLE} · ${deputy.role}`,
    instructions: [deputy.instructions.trim(), deputyInstructions(draft.decidePolicy ?? "balanced")]
      .filter((part) => part.length > 0)
      .join("\n\n"),
  };
  const others = draft.members
    .filter((member) => member.key !== deputyEntry.key)
    .map((member) => build(member, deputyAgent.id))
    .filter((agent): agent is WorkspaceAgent => agent !== null);

  const group: WorkspaceGroup = {
    id: newId(),
    name: draft.name.trim(),
    description:
      draft.description.trim() || m(msg("A team led by you, coordinated by an AI deputy.")),
    color: draft.color,
    // The deputy receives team messages and delegates, so it stays the routing leader.
    leaderId: deputyAgent.id,
    deputyId: deputyAgent.id,
    ownerIsUser: true,
    decidePolicy: draft.decidePolicy ?? "balanced",
    favorite: false,
    collapsed: false,
  };
  return { group, agents: [deputyAgent, ...others], deputyId: deputyAgent.id };
}

/** Members added to an existing team report to its deputy (or leader). */
export function buildMembersForTeam(
  entries: ReadonlyArray<TeamMemberEntry>,
  existingAgents: ReadonlyArray<WorkspaceAgent>,
  parentId: string | null,
): ReadonlyArray<WorkspaceAgent> {
  return entries
    .map((entry) => buildTeamMemberAgent(entry, existingAgents, parentId))
    .filter((agent): agent is WorkspaceAgent => agent !== null);
}
