import { useEffect, useRef, useState } from "react";

import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";
import type { ConversationRow } from "./AgentsConversationList";
import { visibleWorkspaceState } from "./teamDeletion";
import type { AgentsWorkspaceState } from "./types";
import { parseWorkspaceState } from "./workspaceData";
import { teamStatus, teamTaskCount } from "./workspaceChat";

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
    }));
  return [...groupRows, ...agentRows];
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
  const [loaded, setLoaded] = useState<ReadonlyArray<OtherProjectWorkspace>>([]);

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
          return state === null ? null : { choice, state };
        }),
      );
      if (!cancelled) {
        setLoaded(results.filter((entry): entry is OtherProjectWorkspace => entry !== null));
      }
    };
    void load();
    const timer = window.setInterval(() => void load(), OTHER_PROJECTS_REFRESH_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [othersJson]);

  // Until the next read lands, drop rows of a folder that is now the page's own (or removed).
  return loaded.filter((entry) => othersJson.includes(JSON.stringify(entry.choice.key)));
}
