import { membersLinkedInWorkflow } from "@ortres/shared/teamPlanning";

import { agentHarnessLabel } from "./agentModelLabels";
import type { ProviderOption } from "./agentForm";
import { shownAgentStatus } from "./heldRuns";
import { latestTakeovers } from "./teamTaskBoard";
import type {
  AgentStatus,
  TeamMemberBadge,
  WorkspaceAgent,
  WorkspaceEdge,
  WorkspaceGroup,
  WorkspaceGroupRequest,
  WorkspaceTask,
} from "./types";

export type PipelineState =
  | "done"
  | "working"
  | "planning"
  | "pending"
  | "queued"
  | "blocked"
  | "paused"
  | "failed";

export interface PipelineStage {
  readonly agent: WorkspaceAgent;
  readonly state: PipelineState;
}

export function pipelineState(status: AgentStatus): PipelineState {
  switch (status) {
    case "completed":
      return "done";
    case "running":
      return "working";
    case "planning":
      return "planning";
    case "waiting":
      return "pending";
    case "blocked":
      return "blocked";
    case "failed":
    case "attention":
      return "failed";
    case "paused":
      return "paused";
    default:
      return "queued";
  }
}

function flowEdges(
  members: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): ReadonlyArray<WorkspaceEdge> {
  const ids = new Set(members.map((agent) => agent.id));
  return edges.filter(
    (edge) =>
      ids.has(edge.source) &&
      ids.has(edge.target) &&
      (edge.kind === "delegation" || edge.kind === "dependency" || edge.kind === "result"),
  );
}

/**
 * Orders team members by their workflow edges. Members in a cycle keep their
 * original order after the acyclic prefix so the strip never drops a person.
 */
export function derivePipeline(
  members: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
): ReadonlyArray<PipelineStage> {
  if (members.length === 0) return [];
  const order = new Map(members.map((agent, index) => [agent.id, index]));
  const internal = flowEdges(members, edges);
  const indegree = new Map(members.map((agent) => [agent.id, 0]));
  const outgoing = new Map<string, string[]>();
  for (const edge of internal) {
    indegree.set(edge.target, (indegree.get(edge.target) ?? 0) + 1);
    outgoing.set(edge.source, [...(outgoing.get(edge.source) ?? []), edge.target]);
  }

  const ready = members
    .filter((agent) => (indegree.get(agent.id) ?? 0) === 0)
    .map((agent) => agent.id);
  const ordered: string[] = [];
  while (ready.length > 0) {
    ready.sort((a, b) => (order.get(a) ?? 0) - (order.get(b) ?? 0));
    const id = ready.shift()!;
    ordered.push(id);
    for (const target of outgoing.get(id) ?? []) {
      const next = (indegree.get(target) ?? 0) - 1;
      indegree.set(target, next);
      if (next === 0) ready.push(target);
    }
  }
  for (const agent of members) {
    if (!ordered.includes(agent.id)) ordered.push(agent.id);
  }

  const byId = new Map(members.map((agent) => [agent.id, agent]));
  return ordered.flatMap((id) => {
    const agent = byId.get(id);
    return agent === undefined ? [] : [{ agent, state: pipelineState(agent.status) }];
  });
}

export function teamMembers(
  groupId: string | null,
  agents: ReadonlyArray<WorkspaceAgent>,
): ReadonlyArray<WorkspaceAgent> {
  if (groupId === null) return [];
  return agents.filter((agent) => agent.groupId === groupId);
}

export function teamLeader(
  group: WorkspaceGroup,
  members: ReadonlyArray<WorkspaceAgent>,
): WorkspaceAgent | null {
  const explicit =
    group.leaderId === null || group.leaderId === undefined
      ? null
      : (members.find((agent) => agent.id === group.leaderId) ?? null);
  if (explicit !== null) return explicit;
  return members.find((agent) => agent.parentId === null) ?? members[0] ?? null;
}

export function teamStatus(
  members: ReadonlyArray<WorkspaceAgent>,
  groupRequests?: ReadonlyArray<WorkspaceGroupRequest>,
  tasks?: ReadonlyArray<WorkspaceTask>,
): AgentStatus {
  if (members.length === 0) return "idle";
  // A member stopped by the user waits for Continue: it shows as paused, not running.
  if (groupRequests !== undefined) {
    return teamStatus(
      members.map((agent) => ({ ...agent, status: shownAgentStatus(agent, groupRequests) })),
      undefined,
      tasks,
    );
  }
  if (members.some((agent) => agent.status === "running" || agent.status === "planning")) {
    return "running";
  }
  // Work waits on something: a member is blocked by a dependency that did not finish.
  if (members.some((agent) => agent.status === "blocked")) {
    return "blocked";
  }
  // A failed member nothing waits on is not blocked: it needs attention, and clearing or retrying
  // it returns the team to idle.
  if (members.some((agent) => agent.status === "failed")) {
    return "attention";
  }
  if (members.some((agent) => agent.status === "waiting")) return "waiting";
  if (members.some((agent) => agent.status === "paused")) return "paused";
  if (tasks !== undefined && tasks.length > 0) {
    const memberIds = new Set(members.map((agent) => agent.id));
    const groupIds = new Set(
      members.map((agent) => agent.groupId).filter((id): id is string => id !== null),
    );
    const teamTasks = tasks.filter(
      (task) =>
        memberIds.has(task.agentId) ||
        (task.queue !== undefined && groupIds.has(task.queue.groupId)),
    );
    if (teamTasks.some((task) => task.status === "running")) return "running";
    if (teamTasks.some((task) => task.status === "queued")) return "waiting";
  }
  if (members.some((agent) => (agent.pendingReplies ?? []).length > 0)) return "waiting";
  if (members.every((agent) => agent.status === "completed")) return "completed";
  return "idle";
}

export interface MentionRoute {
  readonly targetAgentId: string | null;
  readonly mention: string | null;
}

/**
 * Off for now: the user's `@Name` no longer sends a message straight to a member; the manager gets
 * it and hands the work out. Agents still @mention each other with team_send.
 */
const USER_MENTIONS: boolean = false;

/** Whether the user's `@Name` picks who gets a message. A team without a lead has no other way. */
export const userMentionsWork = (leaderId: string | null): boolean =>
  USER_MENTIONS || leaderId === null;

/** Who the user's message goes to (see routeMention). */
export const routeUserMessage: typeof routeMention = (text, members, leaderId, preferredAgentId) =>
  userMentionsWork(leaderId)
    ? routeMention(text, members, leaderId, preferredAgentId)
    : { targetAgentId: leaderId, mention: null };

/**
 * The first valid `@Name` mention at a Unicode word boundary wins; at one `@` the longest
 * matching name wins, and identical names use `preferredAgentId` (the picker's member).
 * Plain messages go to the team leader.
 */
export function routeMention(
  text: string,
  members: ReadonlyArray<WorkspaceAgent>,
  fallbackAgentId: string | null,
  preferredAgentId: string | null = null,
): MentionRoute {
  const wordChar = /[\p{L}\p{N}\p{M}_]/u;
  const isWordAt = (index: number): boolean => {
    const codePoint = text.codePointAt(index);
    return codePoint !== undefined && wordChar.test(String.fromCodePoint(codePoint));
  };
  const isWordBefore = (index: number): boolean => {
    if (index <= 0) return false;
    let start = index - 1;
    const code = text.charCodeAt(start);
    if (code >= 0xdc00 && code <= 0xdfff && start > 0) start -= 1;
    return isWordAt(start);
  };
  const names = members
    .map((agent) => ({ agent, name: agent.name.trim() }))
    .filter((candidate) => candidate.name.length > 0);

  for (let at = text.indexOf("@"); at !== -1; at = text.indexOf("@", at + 1)) {
    if (isWordBefore(at)) continue;
    const matches = names.filter(({ name }) => {
      const end = at + 1 + name.length;
      if (end > text.length) return false;
      if (text.slice(at + 1, end).toLocaleLowerCase() !== name.toLocaleLowerCase()) return false;
      return !isWordAt(end);
    });
    if (matches.length === 0) continue;
    const longest = Math.max(...matches.map(({ name }) => name.length));
    const tied = matches.filter(({ name }) => name.length === longest);
    const chosen = tied.find(({ agent }) => agent.id === preferredAgentId) ?? tied[0]!;
    return { targetAgentId: chosen.agent.id, mention: chosen.name };
  }
  return { targetAgentId: fallbackAgentId, mention: null };
}

export function teamTaskCount(
  members: ReadonlyArray<{ readonly id: string }>,
  tasks: ReadonlyArray<
    Pick<WorkspaceTask, "id" | "supersedes" | "agentId"> & { readonly assignedBy?: string }
  >,
): number {
  const ids = new Set(members.map((agent) => agent.id));
  // The Tasks tab lists work a member was handed; the manager's own request is not a task.
  return latestTakeovers(
    tasks.filter((task) => task.assignedBy !== undefined && ids.has(task.agentId)),
  ).length;
}

/** Folds case and Vietnamese/Latin accents so "@cong" finds "Công nhân". */
function foldForSearch(value: string): string {
  return value
    .normalize("NFD")
    .replace(/\p{Diacritic}/gu, "")
    .replace(/đ/g, "d")
    .replace(/Đ/g, "D")
    .toLowerCase();
}

/**
 * The "@…" being typed right before the caret, as in a chat app: an @ at the start or after a
 * space, followed by the text typed so far (names may contain spaces). Null when not mentioning.
 */
export function activeMention(
  text: string,
  caret: number,
): { readonly start: number; readonly query: string } | null {
  const before = text.slice(0, caret);
  const at = before.lastIndexOf("@");
  if (at === -1) return null;
  if (at > 0 && !/\s/u.test(before[at - 1]!)) return null;
  const query = before.slice(at + 1);
  if (query.includes("\n") || query.length > 40) return null;
  return { start: at, query };
}

/** Members whose name, role, harness or model matches the typed mention, best matches first. */
export function mentionCandidates(
  members: ReadonlyArray<WorkspaceAgent>,
  query: string,
): ReadonlyArray<WorkspaceAgent> {
  const needle = foldForSearch(query.trim());
  if (needle.length === 0) return members;
  const scored = members.flatMap((member) => {
    const name = foldForSearch(member.name);
    const rest = foldForSearch(
      `${member.role} ${member.harness} ${member.providerLabel} ${member.model}`,
    );
    const score = name.startsWith(needle)
      ? 0
      : name.includes(needle)
        ? 1
        : rest.includes(needle)
          ? 2
          : -1;
    return score === -1 ? [] : [{ member, score }];
  });
  return scored.sort((a, b) => a.score - b.score).map((entry) => entry.member);
}

/** Replaces the "@query" being typed with "@Name " and returns the new text and caret. */
export function insertMentionAt(
  text: string,
  mention: { readonly start: number; readonly query: string },
  name: string,
): { readonly text: string; readonly caret: number } {
  const end = mention.start + 1 + mention.query.length;
  const inserted = `@${name} `;
  return {
    text: `${text.slice(0, mention.start)}${inserted}${text.slice(end).replace(/^ /, "")}`,
    caret: mention.start + inserted.length,
  };
}

/**
 * Agents only talk along the workflow: A may message B when a link joins them (either way) or
 * one manages the other. Without this, every agent in a group chat greets every other agent.
 * The user can always message anyone.
 */
export function canAgentMessage(
  fromId: string,
  toId: string,
  agents: ReadonlyArray<Pick<WorkspaceAgent, "id" | "parentId">>,
  edges: ReadonlyArray<Pick<WorkspaceEdge, "source" | "target">>,
): boolean {
  if (fromId === toId) return false;
  if (membersLinkedInWorkflow(fromId, toId, edges)) {
    return true;
  }
  const parentOf = (id: string) => agents.find((agent) => agent.id === id)?.parentId ?? null;
  return parentOf(fromId) === toId || parentOf(toId) === fromId;
}

/** One agent's live session in a team, for the sessions box under the team in the list. */
export interface TeamSession {
  readonly agentId: string;
  /** The agent's real harness session, once its first team request created one. */
  readonly threadId: string | null;
  readonly name: string;
  readonly color: string;
  /** A custom avatar: an emoji, text, or image source shown in a circle. */
  readonly avatar?: string | undefined;
  /** Harness (or provider) and model, e.g. "Codex · gpt-5". */
  readonly runtime: string;
  /** The friendly model label the row shortens, e.g. "deepseek-v4.1-flash". */
  readonly model?: string | undefined;
  /** The provider's brand, so the row shows its logo instead of its name. */
  readonly provider?: ProviderOption | null | undefined;
  /** The member's role from when it was created, e.g. "Reviewer". */
  readonly role: string;
  /** Manager for the AI deputy, leader for the leader of a team the user does not own. */
  readonly badge: TeamMemberBadge | null;
  readonly status: AgentStatus;
  readonly taskTitle: string | null;
  readonly progress: number;
  /** When the current task started, for the elapsed time. */
  readonly startedAt: string | null;
}

/**
 * Every member's session, listed under the team whether it is working or not, like the chat
 * sidebar lists a project's threads. The manager leads the box, then the order the members
 * were added to the team; status changes never reorder the list.
 */
/** A routed model id such as "Tokenrouter/deepseek/deepseek-v4" reads as its last part. */
export function shortModelLabel(label: string): string {
  return label.slice(label.lastIndexOf("/") + 1);
}

export function teamSessions(
  members: ReadonlyArray<WorkspaceAgent>,
  tasks: ReadonlyArray<WorkspaceTask>,
  modelLabel: (agent: WorkspaceAgent) => string = (agent) => agent.model,
  group?: Pick<WorkspaceGroup, "deputyId" | "leaderId" | "ownerIsUser"> | null,
  providerOf?: (agent: WorkspaceAgent) => ProviderOption | undefined,
  /** The team's requests, so a member whose stopped run waits for Continue shows as paused. */
  groupRequests?: ReadonlyArray<WorkspaceGroupRequest>,
): ReadonlyArray<TeamSession> {
  const badgeOf = (agent: WorkspaceAgent): TeamMemberBadge | null => {
    if (group === undefined || group === null) return null;
    // In a team the user leads the deputy manages; otherwise its AI leader is the manager.
    return group.ownerIsUser === true
      ? agent.id === group.deputyId
        ? "manager"
        : null
      : agent.id === group.leaderId
        ? "leader"
        : null;
  };
  return members
    .map((agent): TeamSession => {
      const task =
        [...tasks]
          .filter(
            (candidate) =>
              candidate.agentId === agent.id &&
              (candidate.status === "running" || candidate.status === "queued"),
          )
          .sort((a, b) => b.startedAt.localeCompare(a.startedAt))[0] ?? null;
      const label = modelLabel(agent);
      return {
        agentId: agent.id,
        threadId: agent.threadId ?? null,
        name: agent.name,
        color: agent.color,
        avatar: agent.avatar,
        runtime: [agentHarnessLabel(agent), shortModelLabel(label)].filter(Boolean).join(" · "),
        model: label,
        provider: providerOf?.(agent) ?? null,
        role: agent.role,
        badge: badgeOf(agent),
        status: shownAgentStatus(agent, groupRequests),
        taskTitle:
          task?.title ?? (agent.currentTask === "No active task" ? null : agent.currentTask),
        progress: agent.progress,
        startedAt: task?.startedAt ?? null,
      };
    })
    .sort((a, b) => (a.badge === null ? 1 : 0) - (b.badge === null ? 1 : 0));
}

/** "45s", "12m", "2h 5m": how long a session has been on its task. */
export function formatElapsed(startedAt: string, now: number): string {
  const seconds = Math.max(0, Math.floor((now - Date.parse(startedAt)) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}
