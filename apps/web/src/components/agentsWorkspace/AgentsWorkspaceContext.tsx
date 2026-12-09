/* oxlint-disable t3code/no-manual-memo -- Conversation selection derives from live workspace state. */
import { useNavigate } from "@tanstack/react-router";
import { createContext, useCallback, useContext, useMemo, type ReactNode } from "react";

import type { ServerProvider } from "@t3tools/contracts";
import type { UnifiedSettings } from "@t3tools/contracts/settings";

import { getAppModelOptionsForInstance } from "~/modelSelection";
import { useProjects } from "~/state/entities";
import { useEnvironmentQuery } from "~/state/query";
import { vcsEnvironment } from "~/state/vcs";
import { isProviderInstancePickerVisible, providerInstanceEntriesFor } from "~/providerInstances";
import { useMarketplaceCatalog } from "../marketplace/useMarketplaceCatalog";
import { GroupSessionWatchers } from "./GroupSessionWatchers";
import type { ProviderOption } from "./agentForm";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";
import { useAgentsWorkspace } from "./useAgentsWorkspace";
import { teamLeader, teamMembers } from "./workspaceChat";
import { resolveWorkspaceConversation } from "./workspaceConversation";

type WorkspaceProject = ReturnType<typeof useProjects>[number];

export interface WorkspaceConversation {
  readonly kind: "agent" | "group";
  readonly id: string;
}

interface AgentsWorkspaceContextValue {
  readonly project: WorkspaceProject;
  readonly workspace: ReturnType<typeof useAgentsWorkspace>;
  readonly providerOptions: ReadonlyArray<ProviderOption>;
  readonly providers: ReadonlyArray<ServerProvider>;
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
  settings,
  requestedConversation = null,
  children,
}: {
  project: WorkspaceProject;
  providers: ReadonlyArray<ServerProvider>;
  settings: UnifiedSettings;
  requestedConversation?: WorkspaceConversation | null;
  children: ReactNode;
}) {
  // Team sessions start in their own worktree only where Git can make one.
  const gitStatus = useEnvironmentQuery(
    vcsEnvironment.status({
      environmentId: project.environmentId as never,
      input: { cwd: project.workspaceRoot },
    }),
  );
  // Providers whose harness offers `/compact`, as the composer reads it.
  const compactingInstances = useMemo(
    () =>
      new Set(
        providerInstanceEntriesFor(providers, settings, project.id)
          .filter((entry) =>
            entry.snapshot.slashCommands.some((command) => command.name === "compact"),
          )
          .map((entry) => entry.instanceId as string),
      ),
    [providers, project.id, settings],
  );
  const canCompact = useCallback(
    (instanceId: string) => compactingInstances.has(instanceId),
    [compactingInstances],
  );
  const workspace = useAgentsWorkspace({
    environmentId: project.environmentId,
    projectId: project.id,
    workspaceRoot: project.workspaceRoot,
    isGitRepo: gitStatus.data?.isRepo === true,
    gitStatusResolved: gitStatus.data !== null || gitStatus.failure !== null,
    canCompact,
    providers,
    openConversationId: requestedConversation?.id ?? null,
  });
  const marketplace = useMarketplaceCatalog(project.environmentId);

  const providerOptions = useMemo(
    () =>
      providerInstanceEntriesFor(providers, settings, project.id)
        .filter(isProviderInstancePickerVisible)
        .map((entry) => ({
          id: entry.instanceId as string,
          label: entry.displayName,
          models: getAppModelOptionsForInstance(settings, entry),
        })),
    [providers, project.id, settings],
  );

  const resolvedConversation = useMemo<WorkspaceConversation | null>(
    () =>
      resolveWorkspaceConversation({
        requested: requestedConversation ?? null,
        groups: workspace.state.groups,
        agents: workspace.state.agents,
      }),
    [requestedConversation, workspace.state.agents, workspace.state.groups],
  );

  const activeGroup = useMemo(
    () =>
      resolvedConversation?.kind === "group"
        ? (workspace.state.groups.find(
            (group) => group.id === resolvedConversation.id && group.deletedAt === undefined,
          ) ?? null)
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

  const navigate = useNavigate();
  const selectOnly = workspace.selectOnly;
  const selectConversation = useCallback(
    (next: WorkspaceConversation | null) => {
      void navigate({
        to: "/agents",
        search: next === null ? {} : next.kind === "agent" ? { agent: next.id } : { team: next.id },
        replace: true,
      });
      if (next === null) {
        selectOnly(null);
        return;
      }
      if (next.kind === "agent") {
        selectOnly(next.id);
        return;
      }
      const group = workspace.state.groups.find(
        (candidate) => candidate.id === next.id && candidate.deletedAt === undefined,
      );
      if (group === undefined) return;
      const groupMembers = teamMembers(group.id, workspace.state.agents);
      selectOnly(teamLeader(group, groupMembers)?.id ?? null);
    },
    [navigate, selectOnly, workspace.state.agents, workspace.state.groups],
  );

  const value = useMemo<AgentsWorkspaceContextValue>(
    () => ({
      project,
      workspace,
      providerOptions,
      providers,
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
      providers,
      resolvedConversation,
      selectConversation,
      workspace,
    ],
  );

  const agentNames = useMemo(
    () => new Map(workspace.state.agents.map((agent) => [agent.id, agent.name])),
    [workspace.state.agents],
  );

  return (
    <AgentsWorkspaceContext.Provider value={value}>
      <GroupSessionWatchers
        environmentId={project.environmentId}
        requests={workspace.state.groupRequests ?? []}
        agentNames={agentNames}
        onSettle={(requestId, outcome) => {
          // Members a deputy's workflow adds get the first harness, like the Apply button does.
          const harness = providerOptions[0];
          workspace.settleGroupSessionRequest(
            requestId,
            outcome,
            harness === undefined
              ? null
              : { id: harness.id, label: harness.label, model: harness.models[0]?.slug ?? "" },
          );
        }}
        onClaim={workspace.claimGroupRequest}
        onEarlyHandoffs={workspace.dispatchEarlyHandoffs}
        onStartQueued={workspace.startQueuedTurn}
        onCancelQueued={workspace.cancelQueuedTurn}
      />
      {/* The browser copy loads from IndexedDB first; the starter team must not flash meanwhile. */}
      {workspace.localReady ? children : null}
    </AgentsWorkspaceContext.Provider>
  );
}
