/* oxlint-disable t3code/no-manual-memo -- Conversation selection derives from live workspace state. */
import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from "react";

import { useProjects } from "~/state/entities";
import { useMarketplaceCatalog } from "../marketplace/useMarketplaceCatalog";
import type { ProviderOption } from "./agentForm";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";
import { useAgentsWorkspace } from "./useAgentsWorkspace";
import { teamLeader, teamMembers } from "./workspaceChat";

type WorkspaceProject = ReturnType<typeof useProjects>[number];

export interface WorkspaceConversation {
  readonly kind: "agent" | "group";
  readonly id: string;
}

interface AgentsWorkspaceContextValue {
  readonly project: WorkspaceProject;
  readonly workspace: ReturnType<typeof useAgentsWorkspace>;
  readonly providerOptions: ReadonlyArray<ProviderOption>;
  readonly marketplace: ReturnType<typeof useMarketplaceCatalog>;
  readonly conversation: WorkspaceConversation | null;
  readonly activeGroup: WorkspaceGroup | null;
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly leader: WorkspaceAgent | null;
  readonly selectConversation: (conversation: WorkspaceConversation | null) => void;
}

const AgentsWorkspaceContext = createContext<AgentsWorkspaceContextValue | null>(null);

export function useAgentsWorkspaceContext(): AgentsWorkspaceContextValue {
  const value = useContext(AgentsWorkspaceContext);
  if (value === null) {
    throw new Error("useAgentsWorkspaceContext must be used inside AgentsWorkspaceProvider");
  }
  return value;
}

export function AgentsWorkspaceProvider({
  project,
  providers,
  children,
}: {
  project: WorkspaceProject;
  providers: ReadonlyArray<{
    instanceId: string;
    displayName?: string | undefined;
    enabled: boolean;
    models: ReadonlyArray<{ slug: string }>;
  }>;
  children: ReactNode;
}) {
  const workspace = useAgentsWorkspace({
    environmentId: project.environmentId,
    projectId: project.id,
    workspaceRoot: project.workspaceRoot,
  });
  const marketplace = useMarketplaceCatalog(project.environmentId);
  const [conversation, setConversation] = useState<WorkspaceConversation | null>(null);

  const providerOptions = useMemo(
    () =>
      providers
        .filter((provider) => provider.enabled)
        .map((provider) => ({
          id: provider.instanceId,
          label: provider.displayName ?? provider.instanceId,
          models: provider.models.map((model) => model.slug),
        })),
    [providers],
  );

  const resolvedConversation = useMemo<WorkspaceConversation | null>(() => {
    if (conversation !== null) {
      if (conversation.kind === "group") {
        if (workspace.state.groups.some((group) => group.id === conversation.id))
          return conversation;
      } else if (workspace.state.agents.some((agent) => agent.id === conversation.id)) {
        return conversation;
      }
    }
    const firstGroup = workspace.state.groups[0];
    if (firstGroup !== undefined) return { kind: "group", id: firstGroup.id };
    const firstAgent = workspace.state.agents[0];
    return firstAgent === undefined ? null : { kind: "agent", id: firstAgent.id };
  }, [conversation, workspace.state.agents, workspace.state.groups]);

  const activeGroup = useMemo(
    () =>
      resolvedConversation?.kind === "group"
        ? (workspace.state.groups.find((group) => group.id === resolvedConversation.id) ?? null)
        : null,
    [resolvedConversation, workspace.state.groups],
  );

  const members = useMemo(
    () => teamMembers(activeGroup?.id ?? null, workspace.state.agents),
    [activeGroup, workspace.state.agents],
  );

  const leader = useMemo(
    () => (activeGroup === null ? workspace.activeAgent : teamLeader(activeGroup, members)),
    [activeGroup, members, workspace.activeAgent],
  );

  const selectOnly = workspace.selectOnly;
  const selectConversation = useCallback(
    (next: WorkspaceConversation | null) => {
      setConversation(next);
      if (next === null) {
        selectOnly(null);
        return;
      }
      if (next.kind === "agent") {
        selectOnly(next.id);
        return;
      }
      const group = workspace.state.groups.find((candidate) => candidate.id === next.id);
      if (group === undefined) return;
      const groupMembers = teamMembers(group.id, workspace.state.agents);
      selectOnly(teamLeader(group, groupMembers)?.id ?? null);
    },
    [selectOnly, workspace.state.agents, workspace.state.groups],
  );

  const value = useMemo<AgentsWorkspaceContextValue>(
    () => ({
      project,
      workspace,
      providerOptions,
      marketplace,
      conversation: resolvedConversation,
      activeGroup,
      members,
      leader,
      selectConversation,
    }),
    [
      activeGroup,
      leader,
      marketplace,
      members,
      project,
      providerOptions,
      resolvedConversation,
      selectConversation,
      workspace,
    ],
  );

  return (
    <AgentsWorkspaceContext.Provider value={value}>{children}</AgentsWorkspaceContext.Provider>
  );
}
