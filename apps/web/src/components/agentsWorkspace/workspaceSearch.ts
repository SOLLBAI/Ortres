import { foldSearchQuery } from "@ortres/shared/paletteSearch";

import { visibleWorkspaceState } from "./teamDeletion";
import { shownAgentStatus } from "./heldRuns";
import type { AgentStatus, AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";
import { teamStatus } from "./workspaceChat";

/** A project's synced team workspace, as the command palette reads it. */
export interface WorkspaceSearchSource<TProject> {
  readonly project: TProject;
  readonly state: AgentsWorkspaceState;
}

export interface WorkspaceSearchProject {
  readonly id: string;
  readonly environmentId: string;
}

export interface WorkspaceSearchLimits {
  readonly teams: number;
  readonly agents: number;
}

export const RECENT_TEAM_LIMIT = 3;
export const RECENT_AGENT_LIMIT = 5;

export interface WorkspaceTeamResult<TProject> {
  readonly kind: "team";
  readonly project: TProject;
  readonly group: WorkspaceGroup;
  readonly memberCount: number;
  /** The same status the Agents page header shows for this team. */
  readonly status: AgentStatus;
  /** Members that failed, shown beside the attention status in the header. */
  readonly failedCount: number;
  readonly pinned: boolean;
  readonly lastUsedAt: number;
}

export interface WorkspaceAgentResult<TProject> {
  readonly kind: "agent";
  readonly project: TProject;
  readonly agent: WorkspaceAgent;
  /** Its team when the agent is a member; null for a standalone agent. */
  readonly team: WorkspaceGroup | null;
  readonly manager: boolean;
  readonly pinned: boolean;
  readonly lastUsedAt: number;
}

export interface WorkspaceSearchResults<TProject> {
  readonly teams: ReadonlyArray<WorkspaceTeamResult<TProject>>;
  readonly agents: ReadonlyArray<WorkspaceAgentResult<TProject>>;
}

/** The latest message or request on an agent or team chat, used to order recent items. */
function workspaceLastUsedAt(state: AgentsWorkspaceState, id: string): number {
  let latest = 0;
  const consider = (value: string | undefined | null) => {
    if (value === undefined || value === null) return;
    const time = Date.parse(value);
    if (Number.isFinite(time) && time > latest) latest = time;
  };
  for (const message of state.messages[id] ?? []) consider(message.at);
  for (const request of state.groupRequests ?? []) {
    if (request.agentId === id || request.groupId === id) consider(request.createdAt);
  }
  for (const task of state.tasks) {
    if (task.agentId === id) consider(task.finishedAt ?? task.startedAt);
  }
  return latest;
}

function compareRecent<
  T extends { readonly lastUsedAt: number; readonly pinned: boolean; readonly name: string },
>(left: T, right: T): number {
  if (left.lastUsedAt !== right.lastUsedAt) return right.lastUsedAt - left.lastUsedAt;
  if (left.pinned !== right.pinned) return left.pinned ? -1 : 1;
  return left.name.localeCompare(right.name);
}

function projectTeams<TProject>(
  source: WorkspaceSearchSource<TProject>,
): ReadonlyArray<WorkspaceTeamResult<TProject> & { readonly name: string }> {
  const state = visibleWorkspaceState(source.state);
  return state.groups.map((group) => {
    const members = state.agents.filter((agent) => agent.groupId === group.id);
    return {
      kind: "team" as const,
      project: source.project,
      group,
      memberCount: members.length,
      status: teamStatus(members, state.groupRequests, state.tasks),
      failedCount: members.filter(
        (agent) => shownAgentStatus(agent, state.groupRequests) === "failed",
      ).length,
      pinned: group.favorite === true,
      lastUsedAt: workspaceLastUsedAt(state, group.id),
      name: group.name,
    };
  });
}

function projectAgents<TProject>(
  source: WorkspaceSearchSource<TProject>,
): ReadonlyArray<WorkspaceAgentResult<TProject> & { readonly name: string }> {
  const state = visibleWorkspaceState(source.state);
  const groups = new Map(state.groups.map((group) => [group.id, group]));
  return state.agents.map((agent) => {
    const team = agent.groupId === null ? null : (groups.get(agent.groupId) ?? null);
    return {
      kind: "agent" as const,
      project: source.project,
      agent,
      team,
      manager: team !== null && (agent.id === team.deputyId || agent.id === team.leaderId),
      pinned: agent.favorite === true,
      lastUsedAt: workspaceLastUsedAt(state, agent.id),
      name: agent.name,
    };
  });
}

/** Recent teams and agents, most recently used first, then pinned, for an empty query. */
export function recentWorkspaceItems<TProject>(
  sources: ReadonlyArray<WorkspaceSearchSource<TProject>>,
  limits: WorkspaceSearchLimits = { teams: RECENT_TEAM_LIMIT, agents: RECENT_AGENT_LIMIT },
): WorkspaceSearchResults<TProject> {
  const teams = sources.flatMap(projectTeams).toSorted(compareRecent).slice(0, limits.teams);
  const agents = sources.flatMap(projectAgents).toSorted(compareRecent).slice(0, limits.agents);
  return { teams, agents };
}

const WORD_SPLIT = /[^\p{L}\p{N}]+/u;

function wordStarts(text: string, query: string): boolean {
  return text.split(WORD_SPLIT).some((word) => word.length > 0 && word.startsWith(query));
}

/** Name matches before role/description matches; lower is better. */
function matchTier(
  query: string,
  name: string,
  others: ReadonlyArray<string | undefined>,
): number | null {
  const foldedName = foldSearchQuery(name);
  if (foldedName === query) return 0;
  if (foldedName.startsWith(query)) return 1;
  if (wordStarts(foldedName, query)) return 2;
  if (foldedName.includes(query)) return 3;
  for (const other of others) {
    if (other === undefined) continue;
    const folded = foldSearchQuery(other);
    if (folded.length === 0) continue;
    if (folded.startsWith(query)) return 4;
    if (wordStarts(folded, query)) return 5;
    if (folded.includes(query)) return 6;
  }
  return null;
}

function teamTier(query: string, team: WorkspaceTeamResult<unknown>): number | null {
  return matchTier(query, team.group.name, [team.group.description]);
}

function agentTier(query: string, result: WorkspaceAgentResult<unknown>): number | null {
  const agent = result.agent;
  return matchTier(query, agent.name, [
    agent.role,
    agent.description,
    `${agent.providerLabel} ${agent.model}`,
  ]);
}

/** Teams and agents matching `query`, best match first. Empty returns nothing. */
export function searchWorkspace<TProject>(
  sources: ReadonlyArray<WorkspaceSearchSource<TProject>>,
  query: string,
): WorkspaceSearchResults<TProject> {
  const folded = foldSearchQuery(query);
  if (folded.length === 0) return { teams: [], agents: [] };
  const teams = sources
    .flatMap(projectTeams)
    .flatMap((team) => {
      const tier = teamTier(folded, team);
      return tier === null ? [] : [{ team, tier }];
    })
    .toSorted((left, right) => left.tier - right.tier || compareRecent(left.team, right.team))
    .map(({ team }) => team);
  const agents = sources
    .flatMap(projectAgents)
    .flatMap((agent) => {
      const tier = agentTier(folded, agent);
      return tier === null ? [] : [{ agent, tier }];
    })
    .toSorted((left, right) => left.tier - right.tier || compareRecent(left.agent, right.agent))
    .map(({ agent }) => agent);
  return { teams, agents };
}

/** Rows a "Show all" toggle reveals; the palette shows a few per group at first. */
export const WORKSPACE_PREVIEW_LIMIT = 5;
