import type { EnvironmentId, MarketplaceItem, ServerProvider } from "@ortres/contracts";
import { msg, T, useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  ChevronRightIcon,
  CircleHelpIcon,
  CrownIcon,
  ImageUpIcon,
  MoreHorizontalIcon,
  PencilIcon,
  ShieldIcon,
  Undo2Icon,
  UngroupIcon,
  UserPlusIcon,
  WorkflowIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useId, useState } from "react";

import { requestConfirmDialog } from "~/confirmDialog";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { ManagerSettingsPanel } from "./ManagerSettingsPanel";
import { MemberRoleBadge } from "./MemberRoleBadge";
import { managerSettings } from "./managerPackage";
import { AgentInspector } from "./AgentInspector";
import { EditTeamDialog } from "./EditTeamDialog";
import { AgentAvatar, SegmentedTabs, StatusPill } from "./WorkspaceChrome";
import { ProviderModelLabel } from "./ProviderModelLabel";
import type { ProviderOption } from "./agentForm";
import { agentHarnessLabel, modelLabelForSlug } from "./agentModelLabels";
import { AGENT_STATUS_TONES } from "./types";
import type {
  WorkspaceAgent,
  WorkspaceEdge,
  WorkspaceEvent,
  WorkspaceGroup,
  WorkspaceTask,
} from "./types";
import type { InspectorTab } from "./useAgentsWorkspace";
import { agentRemovalBlock, type RemoveAgentFromTeamBlock } from "./teamWorkspace";
import { teamStatus } from "./workspaceChat";

type OverviewTab = "members" | "workflow" | "settings";
export type { OverviewTab };

const EDGE_KIND_MESSAGES: Record<WorkspaceEdge["kind"], string> = {
  delegation: msg("Delegation"),
  dependency: msg("Dependency"),
  communication: msg("Communication"),
  result: msg("Result"),
};

function removalBlockMessage(block: RemoveAgentFromTeamBlock, gt: (text: string) => string) {
  if (block === "is-manager") {
    return gt("Assign the team leader or manager role to another member first.");
  }
  if (block === "team-has-tasks" || block === "team-active") {
    return gt("The team is working. Stop it before removing members.");
  }
  return gt("This agent is not in the team.");
}

function MemberRow({
  member,
  provider,
  model,
  isLeader,
  isDeputy = false,
  onOpen,
  onEdit,
  onRemove,
  onMakeManager,
  removalBlock,
  disabled = false,
}: {
  member: WorkspaceAgent;
  /** The provider the member runs on, for its logo. */
  provider?: ProviderOption | undefined;
  /** The friendly model label, shortened for the row. */
  model: string;
  isLeader: boolean;
  isDeputy?: boolean;
  onOpen: () => void;
  /** Opens the agent editor; omitted in read-only mode. */
  onEdit?: (() => void) | undefined;
  /** Opens the kick confirmation; omitted outside a team. */
  onRemove?: (() => void) | undefined;
  /** Makes this member the team's manager; omitted for the manager itself. */
  onMakeManager?: (() => void) | undefined;
  removalBlock: RemoveAgentFromTeamBlock | null;
  disabled?: boolean;
}) {
  const gt = useGT();
  return (
    <div className="flex items-center gap-1 rounded-lg pe-1 transition-colors hover:bg-accent/60">
      <button
        type="button"
        disabled={disabled}
        className="flex min-w-0 flex-1 items-center gap-2 rounded-lg px-2 py-2 text-left disabled:pointer-events-none disabled:opacity-60"
        onClick={onOpen}
      >
        <AgentAvatar name={member.name} color={member.color} avatar={member.avatar} size="sm" />
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1">
            <span className="truncate text-xs font-medium">{member.name}</span>
            {isLeader ? (
              <MemberRoleBadge badge="leader" />
            ) : isDeputy ? (
              <MemberRoleBadge badge="manager" />
            ) : null}
            {member.pausedByUser === true ? (
              <span className="rounded-full bg-muted px-1.5 py-px text-4xs font-medium text-muted-foreground">
                <T>Paused</T>
              </span>
            ) : null}
          </span>
          <span className="block truncate text-3xs text-muted-foreground">
            <ProviderModelLabel provider={provider} model={model} />
          </span>
        </span>
        <StatusPill status={member.status} />
      </button>
      {onEdit === undefined && onRemove === undefined && onMakeManager === undefined ? null : (
        <Menu>
          <MenuTrigger
            aria-label={gt("Actions for {name}", { name: member.name })}
            render={<Button size="icon-sm" variant="ghost" />}
          >
            <MoreHorizontalIcon className="size-3.5" />
          </MenuTrigger>
          <MenuPopup align="end">
            {onEdit === undefined ? null : (
              <MenuItem onClick={onEdit}>
                <PencilIcon className="size-3.5" />
                <T>Edit agent</T>
              </MenuItem>
            )}
            {onMakeManager === undefined ? null : (
              <MenuItem onClick={onMakeManager}>
                <ShieldIcon className="size-3.5" />
                <T>Make manager</T>
              </MenuItem>
            )}
            {onRemove === undefined ? null : (
              <MenuItem disabled={removalBlock !== null} variant="destructive" onClick={onRemove}>
                <UngroupIcon className="size-3.5" />
                <T>Remove from team</T>
              </MenuItem>
            )}
            {removalBlock === null ? null : (
              <p className="px-2 pb-1 text-3xs text-muted-foreground">
                {removalBlockMessage(removalBlock, gt)}
              </p>
            )}
          </MenuPopup>
        </Menu>
      )}
    </div>
  );
}

export function TeamOverview({
  group,
  agent,
  members,
  leader,
  teams,
  edges,
  tasks,
  events,
  environmentId,
  projectId,
  providerOptions,
  marketplaceItems,
  marketplaceError = null,
  marketplaceLoading = false,
  onRetryMarketplace,
  inspectorTab,
  inspectorAgent,
  onClose,
  onSetInspectorTab,
  onUpdateAgent,
  onUpdateGroup,
  onAddMembers,
  onDesignWorkflow,
  workflowLockReason = null,
  onDissolveTeam,
  onRemoveFromTeam,
  providers,
  parentOptions,
  detailsRequest = null,
  onDelete,
  readOnly = false,
  onUndoDelete,
  tab: controlledTab,
  onTabChange,
}: {
  group: WorkspaceGroup | null;
  agent: WorkspaceAgent | null;
  members: ReadonlyArray<WorkspaceAgent>;
  leader: WorkspaceAgent | null;
  /** Every team in the project, including deleted ones still in the undo window. */
  teams?: ReadonlyArray<Pick<WorkspaceGroup, "id" | "name" | "deletedAt">> | undefined;
  edges: ReadonlyArray<WorkspaceEdge>;
  tasks: ReadonlyArray<WorkspaceTask>;
  events: ReadonlyArray<WorkspaceEvent>;
  environmentId?: EnvironmentId | undefined;
  /** The project whose scoped marketplace installs the inspector may offer. */
  projectId?: string | null;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  /** A failed catalog read, so the inspector can offer a retry instead of empty pickers. */
  marketplaceError?: string | null;
  marketplaceLoading?: boolean;
  onRetryMarketplace?: (() => void) | undefined;
  inspectorTab: InspectorTab;
  inspectorAgent: WorkspaceAgent | null;
  /** Which team section is open; the page controls it so the header can open Settings. */
  tab?: OverviewTab | undefined;
  onTabChange?: ((tab: OverviewTab) => void) | undefined;
  onClose: () => void;
  onSetInspectorTab: (tab: InspectorTab) => void;
  onUpdateAgent: (id: string, patch: Partial<WorkspaceAgent>) => void;
  /** Updates the team itself, such as its avatar or which member manages it. */
  onUpdateGroup?: ((id: string, patch: Partial<WorkspaceGroup>) => void) | undefined;
  /** Opens the add-agents dialog for this team. */
  onAddMembers?: (() => void) | undefined;
  /** Opens the drag-and-drop workflow designer for this team. */
  onDesignWorkflow?: (() => void) | undefined;
  /** Why the workflow cannot be edited while the team works; null when it can. */
  workflowLockReason?: string | null;
  /** Disbands this team; its agents stay in the workspace as specialists. */
  onDissolveTeam?: (() => void) | undefined;
  /** Kicks one member out of the team; the agent itself stays as a standalone agent. */
  onRemoveFromTeam?: ((id: string) => void) | undefined;
  /** Server providers, for the reasoning effort choices in Agent details. */
  providers?: ReadonlyArray<ServerProvider> | undefined;
  /** Agents a member may be nested under, for Agent details. */
  parentOptions?: ReadonlyArray<Pick<WorkspaceAgent, "id" | "name">> | undefined;
  /**
   * Opens Agent details on one agent, such as from the sidebar's Edit agent. A new object
   * opens it again for the same agent.
   */
  detailsRequest?: { readonly agentId: string } | null | undefined;
  onDelete: (id: string) => void;
  /** A soft-deleted team's snapshot is strictly read-only until it is restored. */
  readOnly?: boolean;
  onUndoDelete?: (() => void) | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const workflowLockId = useId();
  const confirmRemoveFromTeam = (member: WorkspaceAgent) => {
    const confirmation = requestConfirmDialog(
      gt(
        "Remove {name} from the team?\n{name} leaves this team but is not deleted; it becomes a standalone agent.\nIts workflow links (incoming and outgoing) are removed, and every branch after it in the workflow is removed too.\nAgents downstream may be left without a path back into the team workflow (orphaned).",
        { name: member.name },
      ),
      { variant: "destructive", initialFocus: "cancel" },
    );
    if (confirmation === undefined) return;
    void confirmation.then((confirmed) => {
      if (confirmed) onRemoveFromTeam?.(member.id);
    });
  };
  const [localTab, setLocalTab] = useState<OverviewTab>("members");
  const tab = controlledTab ?? localTab;
  const setTab = onTabChange ?? setLocalTab;
  const [teamDialog, setTeamDialog] = useState<{ readonly selectName: boolean } | null>(null);
  const [teamEditSession, setTeamEditSession] = useState(0);
  const openTeamDialog = (selectName: boolean) => {
    setTeamEditSession((session) => session + 1);
    setTeamDialog({ selectName });
  };
  const [detailsOpen, setDetailsOpen] = useState(detailsRequest !== null);
  const [detailAgentId, setDetailAgentId] = useState<string | null>(
    detailsRequest?.agentId ?? null,
  );
  /* oxlint-disable t3code/no-unreasoned-state-sync, react/set-state-in-effect -- a details request from outside opens the panel */
  useEffect(() => {
    if (detailsRequest === null) return;
    setDetailAgentId(detailsRequest.agentId);
    setDetailsOpen(true);
  }, [detailsRequest]);
  /* oxlint-enable t3code/no-unreasoned-state-sync, react/set-state-in-effect */

  const subject = group ?? agent;
  if (subject === null) return null;

  const detailAgent =
    detailAgentId === null
      ? inspectorAgent
      : (members.find((member) => member.id === detailAgentId) ?? inspectorAgent);

  if (detailsOpen && detailAgent !== null && !readOnly) {
    return (
      <aside className="flex min-h-0 flex-1 flex-col">
        <div className="flex h-11 shrink-0 items-center gap-2 border-b border-border px-2">
          <Button
            aria-label={gt("Back to overview")}
            size="icon-sm"
            variant="ghost"
            onClick={() => setDetailsOpen(false)}
          >
            <ArrowLeftIcon className="size-4" />
          </Button>
          <span className="min-w-0 flex-1 truncate text-xs font-medium">
            <T>Agent details</T>
          </span>
          <Button
            aria-label={gt("Close overview")}
            size="icon-sm"
            variant="ghost"
            onClick={onClose}
          >
            <XIcon className="size-4" />
          </Button>
        </div>
        <div className="min-h-0 flex-1 overflow-hidden">
          <AgentInspector
            agent={detailAgent}
            tab={inspectorTab}
            environmentId={environmentId}
            projectId={projectId ?? null}
            providerOptions={providerOptions}
            marketplaceItems={marketplaceItems}
            marketplaceError={marketplaceError}
            marketplaceLoading={marketplaceLoading}
            onRetryMarketplace={onRetryMarketplace}
            tasks={tasks.filter((task) => task.agentId === detailAgent.id)}
            deleteDisabledReason={
              detailAgent.groupId !== null ? gt("Remove this agent from its team first") : undefined
            }
            onDelete={() => onDelete(detailAgent.id)}
            onTabChange={onSetInspectorTab}
            onUpdate={(patch) => onUpdateAgent(detailAgent.id, patch)}
            providers={providers}
            group={group}
            parentOptions={parentOptions}
          />
        </div>
      </aside>
    );
  }

  const isTeam = group !== null;
  const canEditTeam = isTeam && group !== null && onUpdateGroup !== undefined && !readOnly;
  const status = isTeam ? teamStatus(members) : (agent?.status ?? "idle");

  return (
    <aside className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-border px-3">
        <span className="min-w-0 flex-1 truncate text-xs font-semibold">
          {isTeam ? <T>Team Overview</T> : <T>Agent Details</T>}
        </span>
        <Button aria-label={gt("Close overview")} size="icon-sm" variant="ghost" onClick={onClose}>
          <XIcon className="size-4" />
        </Button>
      </div>

      {readOnly ? (
        <div className="shrink-0 border-b border-border bg-muted/40 px-3 py-2">
          <div className="flex items-center gap-2 text-3xs text-muted-foreground">
            <Undo2Icon className="size-3.5 shrink-0" />
            <span className="min-w-0 flex-1">
              <T>This team was deleted. Undo to restore it.</T>
            </span>
            {onUndoDelete === undefined ? null : (
              <Button size="sm" variant="outline" onClick={onUndoDelete}>
                <T>Undo</T>
              </Button>
            )}
          </div>
        </div>
      ) : null}

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="border-b border-border p-3">
          <div className="flex items-start gap-2.5">
            {canEditTeam ? (
              <button
                type="button"
                aria-label={gt("Change team avatar")}
                className="group relative cursor-pointer rounded-xl focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden"
                onClick={() => openTeamDialog(false)}
              >
                <AgentAvatar
                  name={subject.name}
                  color={subject.color}
                  avatar={subject.avatar}
                  size="lg"
                  square={isTeam}
                />
                <span className="pointer-events-none absolute inset-0 grid place-items-center rounded-xl bg-background/60 opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100 pointer-coarse:opacity-100">
                  <ImageUpIcon className="size-5 text-foreground" />
                </span>
              </button>
            ) : (
              <AgentAvatar
                name={subject.name}
                color={subject.color}
                avatar={subject.avatar}
                size="lg"
                square={isTeam}
              />
            )}
            <div className="min-w-0 flex-1">
              {canEditTeam ? (
                <button
                  type="button"
                  aria-label={gt("Rename team")}
                  className="group/name flex max-w-full min-w-0 items-center gap-1.5 rounded-md text-start focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden"
                  onClick={() => openTeamDialog(true)}
                >
                  <span className="truncate text-sm font-semibold">{subject.name}</span>
                  <PencilIcon className="size-3 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover/name:opacity-100 group-focus-visible:opacity-100 pointer-coarse:opacity-100" />
                </button>
              ) : (
                <p className="truncate text-sm font-semibold">{subject.name}</p>
              )}
              <p className="mt-0.5 line-clamp-2 text-3xs leading-relaxed text-muted-foreground">
                {isTeam
                  ? group?.description || gt("A coordinated team of agents.")
                  : agent?.description || agent?.specialization || gt("Specialist agent")}
              </p>
            </div>
            <StatusPill status={status} />
            {isTeam && members.some((member) => member.status === "waiting") ? (
              <span
                className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-3xs font-medium"
                style={{
                  color: AGENT_STATUS_TONES.waiting,
                  backgroundColor: `color-mix(in srgb, ${AGENT_STATUS_TONES.waiting} 14%, transparent)`,
                }}
              >
                <CircleHelpIcon className="size-3" />
                <T>Needs your decision</T>
              </span>
            ) : null}
          </div>
          <div className="mt-3 flex items-center gap-2 text-3xs text-muted-foreground">
            {isTeam ? (
              <>
                <span>{gt("{count} members", { count: members.length })}</span>
              </>
            ) : (
              <>
                <span className="truncate">{agent?.providerLabel}</span>
                <span aria-hidden>•</span>
                <span className="truncate">
                  {agent
                    ? modelLabelForSlug(providerOptions, agent.providerInstanceId, agent.model) ||
                      agent.harness
                    : null}
                </span>
              </>
            )}
          </div>
          <Button
            className="mt-3 w-full"
            disabled={readOnly}
            size="sm"
            variant="outline"
            onClick={() => {
              setDetailAgentId(null);
              setDetailsOpen(true);
            }}
          >
            <T>Members and settings</T>
            <ChevronRightIcon className="size-3.5" />
          </Button>
        </div>

        {isTeam ? (
          <>
            <div className="p-2.5">
              <SegmentedTabs
                value={tab}
                onChange={setTab}
                tabs={[
                  { id: "members", label: gt("Members") },
                  { id: "workflow", label: gt("Workflow") },
                  // Only a team you lead has settings to change.
                  ...(group?.ownerIsUser === true
                    ? [{ id: "settings" as const, label: gt("Settings") }]
                    : []),
                ]}
              />
            </div>

            {tab === "members" ? (
              <div className="px-2 pb-3">
                {readOnly || onAddMembers === undefined ? null : (
                  <Button
                    size="sm"
                    variant="outline"
                    className="mb-1.5 w-full"
                    onClick={onAddMembers}
                  >
                    <UserPlusIcon className="size-3.5" />
                    <T>Add agent</T>
                  </Button>
                )}
                {group?.ownerIsUser === true ? (
                  // The user leads this team; the AI deputy coordinates the members.
                  <div className="flex items-center gap-2 rounded-lg px-2 py-2">
                    <span className="grid size-7 shrink-0 place-items-center rounded-full bg-primary/15 text-primary">
                      <CrownIcon className="size-3.5" />
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="flex items-center gap-1">
                        <span className="truncate text-xs font-medium">
                          <T>You</T>
                        </span>
                        <span className="inline-flex items-center gap-0.5 rounded bg-primary/10 px-1 text-4xs font-medium text-primary">
                          <CrownIcon className="size-2.5" />
                          <T>Team Leader</T>
                        </span>
                      </span>
                    </span>
                  </div>
                ) : null}
                {members.map((member) => {
                  const removalBlock =
                    group === null
                      ? null
                      : agentRemovalBlock({
                          group,
                          members,
                          tasks,
                          agentId: member.id,
                        });
                  const managerId = group?.deputyId ?? group?.leaderId ?? null;
                  return (
                    <MemberRow
                      key={member.id}
                      member={member}
                      provider={providerOptions.find(
                        (option) => option.id === member.providerInstanceId,
                      )}
                      model={
                        modelLabelForSlug(
                          providerOptions,
                          member.providerInstanceId,
                          member.model,
                        ) || agentHarnessLabel(member)
                      }
                      isLeader={group?.ownerIsUser !== true && member.id === leader?.id}
                      isDeputy={group?.ownerIsUser === true && member.id === group.deputyId}
                      onOpen={() => {
                        setDetailAgentId(member.id);
                        setDetailsOpen(true);
                      }}
                      // The same settings as a left-click, on their tab: one place to edit a member.
                      onEdit={
                        readOnly
                          ? undefined
                          : () => {
                              setDetailAgentId(member.id);
                              onSetInspectorTab("settings");
                              setDetailsOpen(true);
                            }
                      }
                      onMakeManager={
                        readOnly ||
                        onUpdateGroup === undefined ||
                        group === null ||
                        member.id === managerId
                          ? undefined
                          : () =>
                              onUpdateGroup(group.id, {
                                leaderId: member.id,
                                deputyId: member.id,
                              })
                      }
                      onRemove={
                        readOnly || onRemoveFromTeam === undefined || group === null
                          ? undefined
                          : () => confirmRemoveFromTeam(member)
                      }
                      removalBlock={removalBlock}
                      disabled={readOnly}
                    />
                  );
                })}
              </div>
            ) : tab === "settings" && group !== null ? (
              <div className="px-3 pb-3">
                <ManagerSettingsPanel
                  value={managerSettings(group)}
                  onChange={({ defaultExecutionMode, ...patch }) =>
                    // The panel's null ("members choose") is no team default on the group.
                    onUpdateGroup?.(group.id, {
                      ...patch,
                      ...(defaultExecutionMode == null ? {} : { defaultExecutionMode }),
                    })
                  }
                  disabled={readOnly || onUpdateGroup === undefined}
                  providers={providerOptions}
                  environmentId={environmentId}
                  followingMembers={
                    members.filter((member) => member.followsTeamAccess === true).length
                  }
                  onApplyAccessToAll={() => {
                    const mode = group.defaultExecutionMode;
                    if (mode === undefined) return;
                    for (const member of members) {
                      if (member.followsTeamAccess === true) {
                        onUpdateAgent(member.id, { executionMode: mode, followsTeamAccess: false });
                      }
                    }
                  }}
                />
              </div>
            ) : (
              <div className="space-y-3 px-2 pb-3">
                {readOnly || onDesignWorkflow === undefined ? null : (
                  <div className="space-y-1">
                    <Button
                      size="sm"
                      variant="outline"
                      className="w-full"
                      disabled={workflowLockReason !== null}
                      aria-describedby={workflowLockReason === null ? undefined : workflowLockId}
                      title={workflowLockReason === null ? undefined : messages(workflowLockReason)}
                      onClick={onDesignWorkflow}
                    >
                      <WorkflowIcon className="size-3.5" />
                      <T>Design workflow</T>
                    </Button>
                    {workflowLockReason === null ? null : (
                      <p
                        id={workflowLockId}
                        className="px-1 text-3xs leading-relaxed text-muted-foreground"
                      >
                        {messages(workflowLockReason)}
                      </p>
                    )}
                  </div>
                )}
                <div className="space-y-1">
                  {edges.map((edge) => {
                    const source = members.find((member) => member.id === edge.source);
                    const target = members.find((member) => member.id === edge.target);
                    if (source === undefined || target === undefined) return null;
                    return (
                      <div
                        key={edge.id}
                        className="flex items-center gap-1.5 rounded-md border border-border/60 px-2 py-1.5 text-3xs"
                      >
                        <span className="truncate">{source.name}</span>
                        <ChevronRightIcon className="size-3 shrink-0 text-muted-foreground" />
                        <span className="truncate">{target.name}</span>
                        <span className="ms-auto shrink-0 rounded bg-muted px-1.5 py-0.5 text-4xs text-muted-foreground">
                          {messages(EDGE_KIND_MESSAGES[edge.kind])}
                        </span>
                      </div>
                    );
                  })}
                </div>
              </div>
            )}
          </>
        ) : agent !== null ? (
          <div className="space-y-3 p-3">
            <div className="rounded-lg border border-border/70 bg-card/50 p-2.5">
              <p className="text-4xs uppercase tracking-widest text-muted-foreground">
                <T>Current task</T>
              </p>
              <p className="mt-1 text-xs">{agent.currentTask || gt("No active task")}</p>
              <div className="mt-2 h-1 overflow-hidden rounded-full bg-muted">
                <div
                  className="h-full rounded-full bg-primary"
                  style={{ width: `${agent.progress}%` }}
                />
              </div>
              <p className="mt-1 text-4xs text-muted-foreground">
                {agent.progress}% {gt("complete")}
              </p>
            </div>
            <div className="grid grid-cols-2 gap-2 text-3xs">
              <div className={cn("rounded-lg border border-border/70 p-2")}>
                <p className="text-4xs text-muted-foreground">
                  <T>Harness</T>
                </p>
                <p className="mt-0.5 truncate font-medium">{agentHarnessLabel(agent)}</p>
              </div>
              <div className={cn("rounded-lg border border-border/70 p-2")}>
                <p className="text-4xs text-muted-foreground">
                  <T>Delegation</T>
                </p>
                <p className="mt-0.5 font-medium">{agent.maxDelegationDepth}</p>
              </div>
            </div>
            <div>
              <p className="mb-1 text-4xs uppercase tracking-widest text-muted-foreground">
                <T>Recent activity</T>
              </p>
              {events.filter((event) => event.agentId === agent.id).length === 0 ? (
                <p className="text-3xs text-muted-foreground">
                  <T>No activity yet.</T>
                </p>
              ) : (
                events
                  .filter((event) => event.agentId === agent.id)
                  .slice(-4)
                  .reverse()
                  .map((event) => (
                    <p key={event.id} className="truncate text-3xs text-muted-foreground">
                      {event.text}
                    </p>
                  ))
              )}
            </div>
          </div>
        ) : null}
      </div>

      {isTeam && !readOnly && onDissolveTeam !== undefined ? (
        <div className="shrink-0 border-t border-border p-2.5">
          <Button
            className="w-full"
            size="sm"
            variant="destructive-outline"
            onClick={onDissolveTeam}
          >
            <UngroupIcon className="size-3.5" />
            <T>Dissolve team</T>
          </Button>
        </div>
      ) : null}

      {canEditTeam && group !== null ? (
        <EditTeamDialog
          key={teamEditSession}
          group={group}
          teams={teams ?? [group]}
          open={teamDialog !== null}
          selectName={teamDialog?.selectName ?? false}
          onClose={() => setTeamDialog(null)}
          onSave={(patch) => {
            onUpdateGroup?.(group.id, patch);
            setTeamDialog(null);
          }}
        />
      ) : null}
    </aside>
  );
}
