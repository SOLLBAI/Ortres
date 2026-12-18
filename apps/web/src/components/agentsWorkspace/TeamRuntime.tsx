import { useEffect, useSyncExternalStore } from "react";

import type { ServerProvider } from "@ortres/contracts";

import { useEnvironmentSettings } from "~/hooks/useSettings";
import { getAppModelOptionsForInstance } from "~/modelSelection";
import { isProviderInstancePickerVisible, providerInstanceEntriesFor } from "~/providerInstances";
import { useProjects } from "~/state/entities";
import { useEnvironmentProviders } from "~/state/environments";
import { useEnvironmentQuery } from "~/state/query";
import { vcsEnvironment } from "~/state/vcs";
import { agentsWorkspaceProjectKey } from "./agentsProjectSelection";
import { GroupSessionWatchers } from "./GroupSessionWatchers";
import { hasActiveTeamWork } from "./teamActivity";
import { teamRuntimeRegistry } from "./teamRuntimeRegistry";
import { useAgentsWorkspace } from "./useAgentsWorkspace";

type WorkspaceProject = ReturnType<typeof useProjects>[number];

const NO_PROVIDERS: ReadonlyArray<ServerProvider> = [];

/** One project's headless team runtime; mounted by TeamRuntimeHost. */
export default function TeamRuntime({ projectKey }: { readonly projectKey: string }) {
  const projects = useProjects();
  const project = projects.find((candidate) => agentsWorkspaceProjectKey(candidate) === projectKey);
  // A removed project has no team to run.
  if (project === undefined) return null;
  return <ProjectTeamRuntime projectKey={projectKey} project={project} />;
}

function ProjectTeamRuntime({
  projectKey,
  project,
}: {
  readonly projectKey: string;
  readonly project: WorkspaceProject;
}) {
  const providers = useEnvironmentProviders().get(project.environmentId) ?? NO_PROVIDERS;
  const settings = useEnvironmentSettings(project.environmentId);
  // Team sessions start in their own worktree only where Git can make one.
  const gitStatus = useEnvironmentQuery(
    vcsEnvironment.status({
      environmentId: project.environmentId as never,
      input: { cwd: project.workspaceRoot },
    }),
  );
  const entries = providerInstanceEntriesFor(providers, settings, project.id);
  // Providers whose harness offers `/compact`, as the composer reads it.
  const compactingInstances = new Set(
    entries
      .filter((entry) => entry.snapshot.slashCommands.some((command) => command.name === "compact"))
      .map((entry) => entry.instanceId as string),
  );
  const openConversationId = useSyncExternalStore(teamRuntimeRegistry.subscribe, () =>
    teamRuntimeRegistry.openConversation(projectKey),
  );
  const workspace = useAgentsWorkspace({
    environmentId: project.environmentId,
    projectId: project.id,
    workspaceRoot: project.workspaceRoot,
    isGitRepo: gitStatus.data?.isRepo === true,
    gitStatusResolved: gitStatus.data !== null || gitStatus.failure !== null,
    canCompact: (instanceId) => compactingInstances.has(instanceId),
    providers,
    openConversationId,
  });
  // Follow-ups a held team keeps for Continue all live in this runtime, so they keep it mounted.
  const active = hasActiveTeamWork(
    workspace.state,
    workspace.pendingManagerWakes > 0 || workspace.heldFollowUpCounts.size > 0,
  );
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- hands the runtime to the page's view
  useEffect(() => {
    teamRuntimeRegistry.publish(projectKey, workspace);
  });
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- active work keeps the runtime mounted
  useEffect(() => {
    teamRuntimeRegistry.setActive(projectKey, active);
  }, [active, projectKey]);

  // Members a deputy's workflow adds get the first harness, like the Apply button does.
  const harness = entries.find(isProviderInstancePickerVisible);
  const harnessModel =
    harness === undefined ? undefined : getAppModelOptionsForInstance(settings, harness)[0];
  const agentNames = new Map(workspace.state.agents.map((agent) => [agent.id, agent.name]));
  return (
    <GroupSessionWatchers
      environmentId={project.environmentId}
      requests={workspace.state.groupRequests ?? []}
      agentNames={agentNames}
      onSettle={(requestId, outcome) => {
        workspace.settleGroupSessionRequest(
          requestId,
          outcome,
          harness === undefined
            ? null
            : {
                id: harness.instanceId as string,
                label: harness.displayName,
                model: harnessModel?.slug ?? "",
              },
        );
      }}
      onClaim={workspace.claimGroupRequest}
      onOrphaned={workspace.retireOrphanedGroupRequest}
      isDelivering={workspace.isDeliveringRequest}
      onEarlyHandoffs={workspace.dispatchEarlyHandoffs}
      onStartQueued={workspace.startQueuedTurn}
      onCancelQueued={workspace.cancelQueuedTurn}
      heldGroupIds={workspace.heldTeamIds}
    />
  );
}
