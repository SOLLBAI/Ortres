import { MANAGER_DEFAULTS, type ManagerSettings } from "./managerPackage";
import { msg } from "gt-react";

import { layoutWorkflowNodes, WORKFLOW_MAX_ROWS_PER_COLUMN } from "@ortres/shared/teamWorkflow";

import { m } from "~/i18n/messages";
import {
  ROLE_COLORS,
  type DeputyDecisionPolicy,
  type WorkspaceAgent,
  type WorkspaceGroup,
} from "./types";
import { normalizedName } from "./nameUniqueness";
import { isGroupDeletionExpired } from "./teamDeletion";
import { createAgent, newId } from "./workspaceData";

/** Role label for members that have no role yet. */
const MEMBER_ROLE = "Member";
const MANAGER_ROLE = "Manager";

/** The agent fields a member can set before the team exists; applied to the copied agent. */
export interface TeamMemberSettings {
  readonly name?: string | undefined;
  readonly role?: string | undefined;
  readonly specialization?: string | undefined;
  readonly description?: string | undefined;
  readonly avatar?: string | undefined;
  readonly color?: string | undefined;
  readonly providerInstanceId?: string | undefined;
  readonly providerLabel?: string | undefined;
  readonly model?: string | undefined;
  readonly harness?: string | undefined;
  readonly instructions?: string | undefined;
  readonly tools?: ReadonlyArray<string> | undefined;
  readonly skills?: ReadonlyArray<string> | undefined;
  readonly mcpServers?: ReadonlyArray<string> | undefined;
  readonly mcpTools?: ReadonlyArray<string> | undefined;
  readonly integrations?: ReadonlyArray<string> | undefined;
  readonly memory?: WorkspaceAgent["memory"] | undefined;
  readonly executionMode?: WorkspaceAgent["executionMode"] | undefined;
  readonly followsTeamAccess?: boolean | undefined;
}

/** A member picked from the agents the user already has, like adding a contact to a chat group. */
export interface ExistingMemberDraft {
  readonly key: string;
  readonly kind: "existing";
  readonly agentId: string;
  /** Changes applied when the agent is copied into the team. */
  readonly settings?: TeamMemberSettings;
}

/**
 * A new member made from a harness: a name (how the team addresses it), harness and model, plus
 * any of the agent fields set in the member editor. Skills, MCP servers and roles are optional.
 */
export interface HarnessMemberDraft {
  readonly key: string;
  readonly kind: "harness";
  readonly name: string;
  readonly providerInstanceId: string;
  readonly providerLabel: string;
  readonly model: string;
  readonly color: string;
  readonly settings?: TeamMemberSettings;
}

export type TeamMemberEntry = ExistingMemberDraft | HarnessMemberDraft;

type AppliedMemberSettings = {
  readonly [K in keyof TeamMemberSettings]?: NonNullable<TeamMemberSettings[K]>;
};

/** Drops unset settings so spreading them never erases a required field with undefined. */
function definedSettings(settings: TeamMemberSettings | undefined): AppliedMemberSettings {
  const defined: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(settings ?? {})) {
    if (value !== undefined) defined[key] = value;
  }
  return defined as AppliedMemberSettings;
}

export interface TeamDraft {
  readonly name: string;
  readonly description: string;
  readonly color: string;
  readonly members: ReadonlyArray<TeamMemberEntry>;
  /** The member who acts as the AI manager. The user is always the team leader. */
  readonly deputyKey: string | null;
  /** Defaults to `balanced` when the form does not set one. */
  readonly decidePolicy?: DeputyDecisionPolicy;
  /** The manager's other settings; the package defaults fill in what the form leaves out. */
  readonly manager?: Partial<Omit<ManagerSettings, "decidePolicy">>;
}

export type TeamDraftProblem =
  | "missing-name"
  | "missing-deputy"
  | "duplicate-name"
  | "deleted-name";

/** Longest team name the edit and create forms accept. */
export const TEAM_NAME_MAX_LENGTH = 80;

export type NamedTeam = Pick<WorkspaceGroup, "id" | "name" | "deletedAt">;

/**
 * Why a team name cannot be used, or null. Names are trimmed and compared case-insensitively,
 * so two teams in one project never differ only by case or padding. A deleted team still inside
 * its undo window holds its name too: Undo would otherwise bring back a duplicate.
 */
export function teamNameProblem(
  name: string,
  teams: ReadonlyArray<NamedTeam>,
  exceptTeamId?: string,
  nowMs = Date.now(),
): "missing-name" | "duplicate-name" | "deleted-name" | null {
  const trimmed = name.trim();
  if (trimmed.length === 0) return "missing-name";
  const key = normalizedName(trimmed);
  const matches = teams.filter(
    (team) => team.id !== exceptTeamId && normalizedName(team.name) === key,
  );
  if (matches.some((team) => team.deletedAt === undefined)) return "duplicate-name";
  if (matches.some((team) => !isGroupDeletionExpired(team, nowMs))) return "deleted-name";
  return null;
}

/** Members are compared by name ignoring padding and case, so two never look alike. */
function normalizeMemberName(name: string): string {
  return name.trim().toLowerCase();
}

/** True when `name` already belongs to one of `taken`. */
export function memberNameTaken(name: string, taken: Iterable<string>): boolean {
  const key = normalizeMemberName(name);
  if (key.length === 0) return false;
  for (const other of taken) {
    if (normalizeMemberName(other) === key) return true;
  }
  return false;
}

/**
 * First `Label N` the team is free to use. A gap is filled: with 1 and 3 taken it returns
 * `Label 2`, and with 1..3 taken it returns `Label 4`.
 */
export function nextFreeMemberName(label: string, taken: Iterable<string>): string {
  const base = label.trim();
  const used = new Set([...taken].map(normalizeMemberName));
  let number = 1;
  while (used.has(normalizeMemberName(`${base} ${number}`))) number += 1;
  return `${base} ${number}`;
}

/** Short names that are easy to tell apart and to type after "@". */
const SUGGESTED_MEMBER_NAMES = [
  "Alex",
  "Sam",
  "Robin",
  "Kim",
  "Jordan",
  "Casey",
  "Morgan",
  "Riley",
  "Taylor",
  "Jamie",
  "Avery",
  "Quinn",
];

/** A first name nobody holds; once they run out, the harness label with a number. */
export function suggestMemberName(label: string, taken: Iterable<string>): string {
  const used = [...taken];
  return (
    SUGGESTED_MEMBER_NAMES.find((name) => !memberNameTaken(name, used)) ??
    nextFreeMemberName(label, used)
  );
}

/** `name` when it is free, otherwise `name 2`, `name 3`, ... so a typed name never clashes. */
export function uniqueMemberName(name: string, taken: Iterable<string>): string {
  const trimmed = name.trim();
  const used = [...taken];
  if (!memberNameTaken(trimmed, used)) return trimmed;
  let number = 2;
  while (memberNameTaken(`${trimmed} ${number}`, used)) number += 1;
  return `${trimmed} ${number}`;
}

/** Why the team cannot be created yet, in the order the form shows them. */
export function teamDraftProblems(
  draft: TeamDraft,
  teams: ReadonlyArray<NamedTeam> = [],
): ReadonlyArray<TeamDraftProblem> {
  const problems: TeamDraftProblem[] = [];
  const nameProblem = teamNameProblem(draft.name, teams);
  if (nameProblem !== null) problems.push(nameProblem);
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
  settings?: TeamMemberSettings;
}): HarnessMemberDraft {
  return {
    key: newId(),
    kind: "harness",
    name: input.name,
    providerInstanceId: input.providerInstanceId,
    providerLabel: input.providerLabel,
    model: input.model,
    color: ROLE_COLORS[input.index % ROLE_COLORS.length] ?? ROLE_COLORS[0]!,
    ...(input.settings === undefined ? {} : { settings: input.settings }),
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
    const {
      threadId: _threadId,
      sessionRosterKey: _sessionRosterKey,
      sessionTagged: _sessionTagged,
      pastSessions: _pastSessions,
      worktreeRemoved: _worktreeRemoved,
      pendingReplies: _pendingReplies,
      profileId: _profileId,
      worktree: _worktree,
      artifacts: _artifacts,
      ...configuration
    } = source;
    // A copy keeps the standalone agent's configuration and skills, never its live session,
    // saved profile, worktree or queued messages.
    void _threadId;
    void _sessionRosterKey;
    void _sessionTagged;
    void _pastSessions;
    void _worktreeRemoved;
    void _pendingReplies;
    void _profileId;
    void _worktree;
    void _artifacts;
    return {
      ...configuration,
      ...definedSettings(entry.settings),
      id: newId(),
      parentId: parent,
      groupId: null,
      status: "idle",
      progress: 0,
      currentTask: "No active task",
      createdAt: new Date().toISOString(),
      worktree: "",
      artifacts: [],
    };
  }
  const settings = definedSettings(entry.settings);
  return createAgent({
    // A new member with no access chosen follows the team's default.
    ...(settings.executionMode === undefined && settings.followsTeamAccess === undefined
      ? { followsTeamAccess: true }
      : {}),
    name: settings.name?.trim() || entry.name.trim() || entry.providerLabel,
    // Members are addressed by name until a role is set.
    role: settings.role?.trim() || MEMBER_ROLE,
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
    ...settings,
  });
}

/**
 * Builds the team. The user leads it; the manager is the AI coordinator that receives team messages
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
  // The manager may keep a role set in the member editor; otherwise it is named as the manager.
  const configuredRole = deputyEntry.settings?.role?.trim();
  const deputyAgent: WorkspaceAgent = {
    ...deputy,
    role:
      configuredRole ||
      (deputy.role === MEMBER_ROLE ? MANAGER_ROLE : `${MANAGER_ROLE} · ${deputy.role}`),
    // The decision policy stays out of the instructions: the team context sends the team's
    // current policy to the deputy's session, so changing it later reaches a running session.
  };
  const others = draft.members
    .filter((member) => member.key !== deputyEntry.key)
    .map((member) => build(member, deputyAgent.id))
    .filter((agent): agent is WorkspaceAgent => agent !== null);

  const group: WorkspaceGroup = {
    id: newId(),
    name: draft.name.trim(),
    description:
      draft.description.trim() || m(msg("A team led by you, coordinated by an AI manager.")),
    color: draft.color,
    // The deputy receives team messages and delegates, so it stays the routing leader.
    leaderId: deputyAgent.id,
    deputyId: deputyAgent.id,
    ownerIsUser: true,
    decidePolicy: draft.decidePolicy ?? MANAGER_DEFAULTS.decidePolicy,
    requireApproval: draft.manager?.requireApproval ?? MANAGER_DEFAULTS.requireApproval,
    replyDelaySeconds: draft.manager?.replyDelaySeconds ?? MANAGER_DEFAULTS.replyDelaySeconds,
    managerWakeDelaySeconds:
      draft.manager?.managerWakeDelaySeconds ?? MANAGER_DEFAULTS.managerWakeDelaySeconds,
    handoffLimit: draft.manager?.handoffLimit ?? MANAGER_DEFAULTS.handoffLimit,
    takeOverStopped: draft.manager?.takeOverStopped ?? MANAGER_DEFAULTS.takeOverStopped,
    managerInvolvement: draft.manager?.managerInvolvement ?? MANAGER_DEFAULTS.managerInvolvement,
    memberWorktrees: draft.manager?.memberWorktrees ?? MANAGER_DEFAULTS.memberWorktrees,
    newSessionPerTask: draft.manager?.newSessionPerTask ?? MANAGER_DEFAULTS.newSessionPerTask,
    retryStopped: draft.manager?.retryStopped ?? MANAGER_DEFAULTS.retryStopped,
    backupModels: draft.manager?.backupModels ?? MANAGER_DEFAULTS.backupModels,
    favorite: false,
    collapsed: false,
  };
  // The manager sits in the first column and each member in the next, so a fresh team never
  // stacks every card at the same canvas position. New teams start below existing work.
  const members = [deputyAgent, ...others];
  const origin = {
    x: 80,
    y: existingAgents.length === 0 ? 60 : Math.max(...existingAgents.map((agent) => agent.y)) + 220,
  };
  const positions = layoutWorkflowNodes(
    members.map((agent) => agent.id),
    others.map((agent) => ({ from: deputyAgent.id, to: agent.id })),
    origin,
  );
  const placed = members.map((agent) => ({ ...agent, ...positions.get(agent.id) }));
  return { group, agents: placed, deputyId: deputyAgent.id };
}

/** Members added to an existing team report to its deputy (or leader). */
export function buildMembersForTeam(
  entries: ReadonlyArray<TeamMemberEntry>,
  existingAgents: ReadonlyArray<WorkspaceAgent>,
  parentId: string | null,
  /** Names already used in the team, so a quick double add cannot land two members with one name. */
  takenNames: ReadonlyArray<string> = [],
): ReadonlyArray<WorkspaceAgent> {
  const taken = [...takenNames];
  return entries
    .map((entry) => buildTeamMemberAgent(entry, existingAgents, parentId))
    .filter((agent): agent is WorkspaceAgent => agent !== null)
    .map((agent) => {
      const name = uniqueMemberName(agent.name, taken);
      taken.push(name);
      return name === agent.name ? agent : { ...agent, name };
    })
    .map(placeBelowTeam(existingAgents, parentId));
}

/** Column and row spacing of the workflow canvas, as layoutWorkflowNodes lays out a new team. */
const WORKFLOW_COLUMN = 300;
const WORKFLOW_ROW = 170;

/**
 * Puts members added to an existing team in the column after the one they report to, below the
 * cards already there, wrapping into the next column once that one holds
 * `WORKFLOW_MAX_ROWS_PER_COLUMN` cards. Without this every new member sat at the canvas origin,
 * stacked on one another, and a wide fan-out grew one tall column fit-to-view could not read.
 */
function placeBelowTeam(
  existingAgents: ReadonlyArray<WorkspaceAgent>,
  parentId: string | null,
): (agent: WorkspaceAgent) => WorkspaceAgent {
  const parent = existingAgents.find((agent) => agent.id === parentId);
  if (parent === undefined) return (agent) => agent;
  const placed = existingAgents
    .filter(
      (agent) =>
        agent.groupId !== null && agent.groupId === parent.groupId && agent.id !== parent.id,
    )
    .map((agent) => ({ x: agent.x, y: agent.y }));
  return (agent) => {
    for (let step = 1; ; step += 1) {
      const column = parent.x + WORKFLOW_COLUMN * step;
      const inColumn = placed.filter((card) => Math.abs(card.x - column) < WORKFLOW_COLUMN / 2);
      if (inColumn.length >= WORKFLOW_MAX_ROWS_PER_COLUMN) continue;
      const y =
        inColumn.length === 0
          ? parent.y
          : Math.max(...inColumn.map((card) => card.y)) + WORKFLOW_ROW;
      placed.push({ x: column, y });
      return { ...agent, x: column, y };
    }
  };
}
