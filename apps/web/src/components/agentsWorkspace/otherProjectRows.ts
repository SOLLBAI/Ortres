import { useEffect, useRef, useState, useSyncExternalStore } from "react";

import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";
import type { ConversationRow } from "./AgentsConversationList";
import { teamRuntimeRegistry } from "./teamRuntimeRegistry";
import { visibleWorkspaceState } from "./teamDeletion";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";
import { parseWorkspaceState } from "./workspaceData";
import { teamStatus, teamTaskCount, type TeamSession } from "./workspaceChat";

/** How often the list re-reads the other folders' teams, so their status does not go stale. */
const OTHER_PROJECTS_REFRESH_MS = 60_000;

export interface ListedProject {
  readonly key: string;
  readonly title: string;
  readonly project: { readonly id: string; readonly environmentId: string };
}

export interface OtherProjectWorkspace {
  readonly choice: ListedProject;
  readonly state: AgentsWorkspaceState;
}

/** Appends the row's folder, so teams of the same name in two folders can be told apart. */
export function withProjectName(subtitle: string, projectTitle: string): string {
  return subtitle === "" ? projectTitle : `${subtitle} · ${projectTitle}`;
}

/**
 * The rows of a project the page is not working in. Opening one switches the page to that
 * project, so the rows carry only what the list shows, with the project key to switch to.
 */
export function otherProjectRows(
  { choice, state }: OtherProjectWorkspace,
  teamSubtitle: (memberCount: number, taskCount: number) => string,
  /** The sessions box under a row, so a team left open stays open when the page switches away. */
  sessionsFor?: (
    members: ReadonlyArray<WorkspaceAgent>,
    state: AgentsWorkspaceState,
    group: WorkspaceGroup | undefined,
  ) => ReadonlyArray<TeamSession>,
): ReadonlyArray<ConversationRow> {
  const visible = visibleWorkspaceState(state);
  const lastMessage = (id: string) => {
    const log = state.messages[id] ?? [];
    const message = log[log.length - 1];
    return message === undefined
      ? {}
      : { lastMessageAt: message.at, lastMessageRole: message.role };
  };
  const groupRows = visible.groups.map((group): ConversationRow => {
    const members = visible.agents.filter((agent) => agent.groupId === group.id);
    return {
      ...lastMessage(group.id),
      key: `${choice.key}|group:${group.id}`,
      kind: "group",
      id: group.id,
      name: group.name,
      avatar: group.avatar,
      subtitle: withProjectName(
        teamSubtitle(members.length, teamTaskCount(members, visible.tasks)),
        choice.title,
      ),
      color: group.color,
      status: teamStatus(members, state.groupRequests, visible.tasks),
      favorite: group.favorite ?? false,
      groupId: null,
      projectKey: choice.key,
      ...(sessionsFor === undefined ? {} : { sessions: sessionsFor(members, state, group) }),
    };
  });
  const agentRows = visible.agents
    .filter((agent) => agent.groupId === null)
    .map((agent): ConversationRow => ({
      ...lastMessage(agent.id),
      key: `${choice.key}|agent:${agent.id}`,
      kind: "agent",
      id: agent.id,
      name: agent.name,
      avatar: agent.avatar,
      subtitle: withProjectName(
        [agent.role, agent.providerLabel].filter(Boolean).join(" • "),
        choice.title,
      ),
      color: agent.color,
      status: agent.status,
      favorite: agent.favorite ?? false,
      groupId: null,
      projectKey: choice.key,
      ...(sessionsFor === undefined ? {} : { sessions: sessionsFor([agent], state, undefined) }),
    }));
  return [...groupRows, ...agentRows];
}

/**
 * The whole list in the folders' own order, the page's project in its place. Opening a row of
 * another folder switches the page to it; the rows must stay where they are, as in a chat app,
 * instead of the opened folder's rows jumping to the top.
 */
export function orderRowsByProject(
  choices: ReadonlyArray<{ readonly key: string }>,
  currentKey: string,
  ownRows: ReadonlyArray<ConversationRow>,
  others: ReadonlyArray<OtherProjectWorkspace>,
  rowsOf: (entry: OtherProjectWorkspace) => ReadonlyArray<ConversationRow>,
): ReadonlyArray<ConversationRow> {
  const byKey = new Map(others.map((entry) => [entry.choice.key, entry]));
  const placed = new Set<string>();
  const result: ConversationRow[] = [];
  for (const choice of choices) {
    if (placed.has(choice.key)) continue;
    placed.add(choice.key);
    if (choice.key === currentKey) {
      result.push(...ownRows);
      continue;
    }
    const entry = byKey.get(choice.key);
    if (entry !== undefined) result.push(...rowsOf(entry));
  }
  // The page's project is always listed, even before the folder list knows it.
  if (!placed.has(currentKey)) result.unshift(...ownRows);
  return result;
}

/**
 * The last state seen of each folder's team, kept across the page's remount on a folder switch:
 * without it every other folder's rows vanished until the next read, and the list jumped.
 */
const knownStates = new Map<string, AgentsWorkspaceState>();

/** The page records its own folder's state, for the moment it becomes another folder. */
export function rememberProjectState(key: string, state: AgentsWorkspaceState): void {
  knownStates.set(key, state);
}

/** A folder's team as its running runtime holds it (live), else as last read or seen. */
function liveOrKnownState(key: string): AgentsWorkspaceState | undefined {
  const workspace = teamRuntimeRegistry.workspace(key);
  if (workspace !== null && workspace.localReady) return workspace.state;
  return knownStates.get(key);
}

/**
 * Reads the team workspaces of every listed project except the one the page works in, so the
 * agents list shows all folders' teams at once. Only the last message of each chat is fetched.
 */
export function useOtherProjectWorkspaces(
  choices: ReadonlyArray<ListedProject>,
  currentKey: string,
): ReadonlyArray<OtherProjectWorkspace> {
  const getTeamWorkspace = useAtomCommand(serverEnvironment.getTeamWorkspace, {
    reportFailure: false,
  });
  const getRef = useRef(getTeamWorkspace);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the effect below reads the latest command without re-running
  useEffect(() => {
    getRef.current = getTeamWorkspace;
  }, [getTeamWorkspace]);
  // The folder list as one string, so the effect re-reads only when the folders change.
  const othersJson = JSON.stringify(
    choices
      .filter((choice) => choice.key !== currentKey)
      .map(({ key, title, project }) => ({
        key,
        title,
        project: { id: project.id, environmentId: project.environmentId },
      })),
  );
  // Re-render when a folder's runtime changes, so its rows show its live status and sessions.
  useSyncExternalStore(teamRuntimeRegistry.subscribe, () => teamRuntimeRegistry.mountedKeys());
  const [, setReads] = useState(0);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- other folders' teams live on the server; read them when the folder set changes and on a timer
  useEffect(() => {
    const others = JSON.parse(othersJson) as ReadonlyArray<ListedProject>;
    let cancelled = false;
    const load = async () => {
      const results = await Promise.all(
        others.map(async (choice) => {
          const result = await getRef.current({
            environmentId: choice.project.environmentId as never,
            input: { projectId: choice.project.id as never, messagesPerConversation: 1 },
          });
          if (result._tag !== "Success" || result.value.state === null) return null;
          const state = parseWorkspaceState(result.value.state, choice.project.id);
          return state === null ? null : { key: choice.key, state };
        }),
      );
      if (cancelled) return;
      for (const entry of results) {
        if (entry !== null) knownStates.set(entry.key, entry.state);
      }
      setReads((count) => count + 1);
    };
    void load();
    const timer = window.setInterval(() => void load(), OTHER_PROJECTS_REFRESH_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [othersJson]);

  const others = JSON.parse(othersJson) as ReadonlyArray<ListedProject>;
  return others.flatMap((choice) => {
    const state = liveOrKnownState(choice.key);
    return state === undefined ? [] : [{ choice, state }];
  });
}
