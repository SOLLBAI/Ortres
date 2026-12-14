/* oxlint-disable t3code/no-manual-memo -- Conversation selection derives from live workspace state. */
import { useNavigate } from "@tanstack/react-router";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useSyncExternalStore,
  type ReactNode,
} from "react";

import type { ServerProvider } from "@ortres/contracts";
import type { UnifiedSettings } from "@ortres/contracts/settings";

import { getAppModelOptionsForInstance } from "~/modelSelection";
import { useProjects } from "~/state/entities";
import { isProviderInstancePickerVisible, providerInstanceEntriesFor } from "~/providerInstances";
import { useMarketplaceCatalog } from "../marketplace/useMarketplaceCatalog";
import type { ProviderOption } from "./agentForm";
import { agentsWorkspaceProjectKey } from "./agentsProjectSelection";
import { teamRuntimeRegistry, type TeamWorkspace } from "./teamRuntimeRegistry";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";
import { teamLeader, teamMembers } from "./workspaceChat";
import { resolveWorkspaceConversation } from "./workspaceConversation";

type WorkspaceProject = ReturnType<typeof useProjects>[number];

export interface WorkspaceConversation {
  readonly kind: "agent" | "group";
  readonly id: string;
}

interface AgentsWorkspaceContextValue {
  readonly project: WorkspaceProject;
  readonly workspace: TeamWorkspace;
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

interface AgentsWorkspaceProviderProps {
  project: WorkspaceProject;
  providers: ReadonlyArray<ServerProvider>;
  settings: UnifiedSettings;
  requestedConversation?: WorkspaceConversation | null;
  children: ReactNode;
}

/**
 * The Agents page's view of its project's team. The team itself runs in the app-level
 * TeamRuntimeHost, so leaving the page drops this view while the team keeps working.
 */
export function AgentsWorkspaceProvider(props: AgentsWorkspaceProviderProps) {
  const projectKey = agentsWorkspaceProjectKey(props.project);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- keeps the app-level team runtime mounted
  useEffect(() => teamRuntimeRegistry.retain(projectKey), [projectKey]);
  const openConversationId = props.requestedConversation?.id ?? null;
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- tells the runtime which chat is on screen
  useEffect(() => {
    teamRuntimeRegistry.setOpenConversation(projectKey, openConversationId);
    return () => teamRuntimeRegistry.setOpenConversation(projectKey, null);
  }, [openConversationId, projectKey]);
  const workspace = useSyncExternalStore(teamRuntimeRegistry.subscribe, () =>
    teamRuntimeRegistry.workspace(projectKey),
  );
  // The browser copy loads first; the starter team must not flash meanwhile.
  if (workspace === null || !workspace.localReady) return null;
  return <AgentsWorkspaceView {...props} workspace={workspace} />;
}

function AgentsWorkspaceView({
  project,
  providers,
  settings,
  requestedConversation = null,
  children,
  workspace,
}: AgentsWorkspaceProviderProps & { readonly workspace: TeamWorkspace }) {
  const marketplace = useMarketplaceCatalog(project.environmentId);

  const providerOptions = useMemo(
    () =>
      providerInstanceEntriesFor(providers, settings, project.id)
        .filter(isProviderInstancePickerVisible)
        .map((entry) => ({
          id: entry.instanceId as string,
          label: entry.displayName,
          models: getAppModelOptionsForInstance(settings, entry),
          driverKind: entry.driverKind,
          accentColor: entry.accentColor,
          acpRegistryAgentId: entry.acpRegistryAgentId,
          acpRegistryIconUrl: entry.acpRegistryIconUrl,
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

  return (
    <AgentsWorkspaceContext.Provider value={value}>{children}</AgentsWorkspaceContext.Provider>
  );
}
