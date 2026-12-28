import type { EnvironmentId } from "@ortres/contracts";
import { T, useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  CheckIcon,
  ChevronDownIcon,
  FileTextIcon,
  ChevronRightIcon,
  CrownIcon,
  ImageUpIcon,
  ListChecksIcon,
  MoreHorizontalIcon,
  PencilIcon,
  RotateCcwIcon,
  SettingsIcon,
  ShieldIcon,
  Trash2Icon,
  Undo2Icon,
  UngroupIcon,
  UserPlusIcon,
  WorkflowIcon,
  XIcon,
} from "lucide-react";
import { useId, useState, type ComponentProps, type ComponentType } from "react";

import { requestConfirmDialog } from "~/confirmDialog";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { AddTeamMembers } from "./AddTeamMembers";
import { MemberRoleBadge } from "./MemberRoleBadge";
import { EditTeamDialog } from "./EditTeamDialog";
import { AgentAvatar, StatusPill } from "./WorkspaceChrome";
import { ProviderModelLabel } from "./ProviderModelLabel";
import type { ProviderOption } from "./agentForm";
import type { InspectorTab } from "./useAgentsWorkspace";
import { agentHarnessLabel, modelLabelForSlug, modelOptionLabel } from "./agentModelLabels";
import type { WorkspaceAgent, WorkspaceEvent, WorkspaceGroup, WorkspaceTask } from "./types";
import { agentRemovalBlock, type RemoveAgentFromTeamBlock } from "./teamWorkspace";
import { PanelSection } from "./TeamPanelSection";
import { TeamPanelPermissions, type TeamPanelAccess } from "./TeamPanelSettings";
import { TeamRulesPanel, type UpdateTeamRules } from "./TeamRulesPanel";

/** What the team panel shows: the team itself, or one of the pages opened from it. */
export type TeamPanelView = "team" | "add" | "rules" | { readonly editRule: string };

/** How many rules the panel lists before its Rules page has to show the rest. */
const RULE_PREVIEW_COUNT = 3;

/** Roles a new member gets by itself; the badges already say who manages. */
const DEFAULT_ROLES: ReadonlySet<string> = new Set(["", "Member", "Manager"]);

function QuickAction({
  icon: Icon,
  label,
  disabled = false,
  describedBy,
  onClick,
}: {
  icon: ComponentType<{ className?: string }>;
  label: string;
  disabled?: boolean;
  describedBy?: string | undefined;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      aria-describedby={describedBy}
      className="group flex w-16 flex-col items-center gap-1 rounded-lg py-1 text-center text-3xs text-muted-foreground hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden disabled:opacity-50"
      onClick={onClick}
    >
      <span className="grid size-8 place-items-center rounded-lg bg-muted text-foreground transition-colors group-enabled:group-hover:bg-accent">
        <Icon className="size-4" />
      </span>
      {label}
    </button>
  );
}

/** The team's first rules, opening the Rules page. */
function RulesSection({ group, onOpen }: { group: WorkspaceGroup; onOpen: () => void }) {
  const gt = useGT();
  const rules = group.rules ?? [];
  const files = group.ruleFiles ?? [];
  const count = rules.length + files.length;
  const shownRules = rules.slice(0, RULE_PREVIEW_COUNT);
  const shownFiles = files.slice(0, RULE_PREVIEW_COUNT - shownRules.length);
  return (
    <PanelSection>
      <button
        type="button"
        className="flex w-full items-center justify-between rounded-md text-start focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden"
        onClick={onOpen}
      >
        <h3 className="text-xs font-semibold">{gt("Rules ({count})", { count })}</h3>
        <ChevronRightIcon className="size-4 text-muted-foreground" />
      </button>
      {count === 0 ? (
        <p className="pt-2 text-xs text-muted-foreground">
          <T>Tell every member how you want the work done.</T>
        </p>
      ) : (
        <ul className="pt-2">
          {shownRules.map((rule, index) => (
            <li key={rule.id} className="flex min-h-8 items-center gap-2 text-xs">
              <span className="w-5 shrink-0 text-muted-foreground tabular-nums">{index + 1}</span>
              <span className="truncate">{rule.text}</span>
            </li>
          ))}
          {shownFiles.map((file) => (
            <li key={file.id} className="flex min-h-8 items-center gap-2 text-xs">
              <span className="w-5 shrink-0">
                <FileTextIcon className="size-4 text-muted-foreground" />
              </span>
              <span className="truncate">{file.name}</span>
            </li>
          ))}
        </ul>
      )}
    </PanelSection>
  );
}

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
  waitingForYou = false,
  onOpen,
  onEdit,
  onRetry,
  onChangeModel,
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
  /** The member has a question or approval open. */
  waitingForYou?: boolean;
  onOpen: () => void;
  /** Opens the agent editor; omitted in read-only mode. */
  onEdit?: (() => void) | undefined;
  /** Runs the member's failed request again; omitted unless it has one. */
  onRetry?: (() => void) | undefined;
  /** Switches the member's model, shown on a failed member next to Retry. */
  onChangeModel?: ((model: string) => void) | undefined;
  /** Opens the kick confirmation; omitted outside a team. */
  onRemove?: (() => void) | undefined;
  /** Makes this member the team's manager; omitted for the manager itself. */
  onMakeManager?: (() => void) | undefined;
  removalBlock: RemoveAgentFromTeamBlock | null;
  disabled?: boolean;
}) {
  const gt = useGT();
  const models = provider?.models ?? [];
  const failed = member.status === "failed";
  return (
    <div>
      <div className="flex items-center gap-1 rounded-lg pe-1 transition-colors hover:bg-accent/60">
        <button
          type="button"
          disabled={disabled}
          className="flex min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2 py-2 text-left disabled:pointer-events-none disabled:opacity-60"
          onClick={onOpen}
        >
          <AgentAvatar name={member.name} color={member.color} avatar={member.avatar} size="md" />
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
            <span className="flex min-w-0 items-center gap-1.5 text-3xs text-muted-foreground">
              <StatusPill status={member.status} waitingForYou={waitingForYou} />
              {DEFAULT_ROLES.has(member.role) ? null : (
                <span className="min-w-0 truncate">{member.role}</span>
              )}
            </span>
            <span className="block truncate text-4xs text-muted-foreground">
              <ProviderModelLabel provider={provider} model={model} />
            </span>
          </span>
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
      {!failed || (onRetry === undefined && onChangeModel === undefined) ? null : (
        <div className="flex gap-1.5 ps-13.5 pb-2">
          {onRetry === undefined ? null : (
            <Button size="xs" variant="outline" onClick={onRetry}>
              <RotateCcwIcon className="size-3" />
              <T>Retry</T>
            </Button>
          )}
          {onChangeModel === undefined || models.length === 0 ? null : (
            <Menu>
              <MenuTrigger render={<Button size="xs" variant="outline" />}>
                <T>Change model</T>
              </MenuTrigger>
              <MenuPopup align="start">
                {models.map((option) => (
                  <MenuItem key={option.slug} onClick={() => onChangeModel(option.slug)}>
                    {option.slug === member.model ? (
                      <CheckIcon className="size-3.5" />
                    ) : (
                      <span className="size-3.5" aria-hidden="true" />
                    )}
                    {modelOptionLabel(option)}
                  </MenuItem>
                ))}
              </MenuPopup>
            </Menu>
          )}
        </div>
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
  tasks,
  events,
  providerOptions,
  onClose,
  onOpenAgent,
  onUpdateGroup,
  addMembers,
  access,
  onOpenSettings,
  onDesignWorkflow,
  workflowLockReason = null,
  onDissolveTeam,
  onRemoveFromTeam,
  onRetryAgent,
  onChangeModel,
  retryableAgentIds,
  waitingAgentIds,
  readOnly = false,
  onUndoDelete,
  view: controlledView,
  onViewChange,
  onUpdateRules,
  failedOnly: controlledFailedOnly,
  onFailedOnlyChange,
}: {
  group: WorkspaceGroup | null;
  agent: WorkspaceAgent | null;
  members: ReadonlyArray<WorkspaceAgent>;
  leader: WorkspaceAgent | null;
  /** Every team in the project, including deleted ones still in the undo window. */
  teams?: ReadonlyArray<Pick<WorkspaceGroup, "id" | "name" | "deletedAt">> | undefined;
  tasks: ReadonlyArray<WorkspaceTask>;
  events: ReadonlyArray<WorkspaceEvent>;
  environmentId?: EnvironmentId | undefined;
  providerOptions: ReadonlyArray<ProviderOption>;
  /** Which page of the panel is open; the page controls it so the chat can open Rules. */
  view?: TeamPanelView | undefined;
  onViewChange?: ((view: TeamPanelView) => void) | undefined;
  /** Changes the team's rules; omitted when they cannot be changed. */
  onUpdateRules?: UpdateTeamRules | undefined;
  /** Show only failed members; the header chip sets it, the members list can clear it. */
  failedOnly?: boolean | undefined;
  onFailedOnlyChange?: ((failedOnly: boolean) => void) | undefined;
  onClose: () => void;
  /** Opens Agent details over the overview on one agent, on its Settings tab unless told otherwise. */
  onOpenAgent: (agentId: string, tab?: InspectorTab) => void;
  onUpdateAgent: (id: string, patch: Partial<WorkspaceAgent>) => void;
  /** Updates the team itself, such as its avatar or which member manages it. */
  onUpdateGroup?: ((id: string, patch: Partial<WorkspaceGroup>) => void) | undefined;
  /** Who can join this team, and what adding them does; omitted when members cannot be added. */
  addMembers?:
    | Pick<ComponentProps<typeof AddTeamMembers>, "agents" | "onAdd" | "onCreateNew">
    | undefined;
  /** The access level all members share, as under the team chat. */
  access?: TeamPanelAccess | undefined;
  /** Opens the window with every team setting. */
  onOpenSettings?: (() => void) | undefined;
  /** Opens the drag-and-drop workflow designer for this team. */
  onDesignWorkflow?: (() => void) | undefined;
  /** Why the workflow cannot be edited while the team works; null when it can. */
  workflowLockReason?: string | null;
  /** Disbands this team; its agents stay in the workspace as specialists. */
  onDissolveTeam?: (() => void) | undefined;
  /** Kicks one member out of the team; the agent itself stays as a standalone agent. */
  onRemoveFromTeam?: ((id: string) => void) | undefined;
  /** Runs a failed member's last request again. */
  onRetryAgent?: ((id: string) => void) | undefined;
  /** Switches a failed member's model from its actions menu. */
  onChangeModel?: ((id: string, model: string) => void) | undefined;
  /** Members whose latest request failed and can be retried. */
  retryableAgentIds?: ReadonlySet<string> | undefined;
  /** Members with a question or approval open. */
  waitingAgentIds?: ReadonlySet<string> | undefined;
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
  const [localView, setLocalView] = useState<TeamPanelView>("team");
  const view = controlledView ?? localView;
  const setView = onViewChange ?? setLocalView;
  const showsRules = view === "rules" || typeof view === "object";
  const [localFailedOnly, setLocalFailedOnly] = useState(false);
  const failedOnly = controlledFailedOnly ?? localFailedOnly;
  const setFailedOnly = onFailedOnlyChange ?? setLocalFailedOnly;
  const failedMembers = members.filter((member) => member.status === "failed");
  // What waits for the user comes first: open questions and approvals, then failures.
  const urgency = (member: WorkspaceAgent) =>
    waitingAgentIds?.has(member.id) === true ? 0 : member.status === "failed" ? 1 : 2;
  const visibleMembers = failedOnly
    ? failedMembers
    : members.toSorted((left, right) => urgency(left) - urgency(right));
  const [teamDialog, setTeamDialog] = useState<{ readonly selectName: boolean } | null>(null);
  const [teamEditSession, setTeamEditSession] = useState(0);
  const openTeamDialog = (selectName: boolean) => {
    setTeamEditSession((session) => session + 1);
    setTeamDialog({ selectName });
  };
  const subject = group ?? agent;
  if (subject === null) return null;

  const isTeam = group !== null;
  const canEditTeam = isTeam && group !== null && onUpdateGroup !== undefined && !readOnly;
  const teamAvatar = (
    <AgentAvatar
      name={subject.name}
      color={subject.color}
      avatar={subject.avatar}
      size="lg"
      square
    />
  );

  return (
    <aside className="flex min-h-0 w-[300px] shrink-0 flex-col border-s border-border bg-background">
      <div className="flex h-11 shrink-0 items-center gap-1 border-b border-border px-3">
        {isTeam && showsRules ? (
          <Button
            aria-label={gt("Back to team")}
            size="icon-sm"
            variant="ghost"
            onClick={() => setView("team")}
          >
            <ArrowLeftIcon className="size-4" />
          </Button>
        ) : null}
        <span className="min-w-0 flex-1 truncate px-1 text-sm font-semibold">
          {isTeam ? (showsRules ? gt("Rules") : gt("Team")) : gt("Agent Details")}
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
        {agent === null || isTeam ? null : (
          <div className="border-b border-border p-3">
            <div className="flex items-start gap-2.5">
              <AgentAvatar name={agent.name} color={agent.color} avatar={agent.avatar} size="lg" />
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm font-semibold">{agent.name}</p>
                <p className="mt-0.5 line-clamp-2 text-3xs leading-relaxed text-muted-foreground">
                  {agent.description || agent.specialization || gt("Specialist agent")}
                </p>
              </div>
              <StatusPill
                status={agent.status}
                waitingForYou={waitingAgentIds?.has(agent.id) === true}
              />
            </div>
            <div className="mt-3 flex items-center gap-2 text-3xs text-muted-foreground">
              <span className="truncate">{agent.providerLabel}</span>
              <span aria-hidden>•</span>
              <span className="truncate">
                {modelLabelForSlug(providerOptions, agent.providerInstanceId, agent.model) ||
                  agent.harness}
              </span>
            </div>
            <Button
              className="mt-3 w-full"
              disabled={readOnly}
              size="sm"
              variant="outline"
              onClick={() => onOpenAgent(agent.id, "settings")}
            >
              <T>Details and settings</T>
              <ChevronRightIcon className="size-3.5" />
            </Button>
          </div>
        )}

        {group !== null && view === "add" && addMembers !== undefined && !readOnly ? (
          <div className="pt-3">
            <AddTeamMembers
              {...addMembers}
              providerOptions={providerOptions}
              onClose={() => setView("team")}
            />
          </div>
        ) : group !== null && showsRules ? (
          <TeamRulesPanel
            group={group}
            editing={typeof view === "object" ? view.editRule : null}
            onEditingChange={(editRule) => setView(editRule === null ? "rules" : { editRule })}
            onUpdate={readOnly ? undefined : onUpdateRules}
          />
        ) : group !== null ? (
          <>
            <div className="flex flex-col items-center gap-2 px-3 pt-4 pb-3">
              {canEditTeam ? (
                <button
                  type="button"
                  aria-label={gt("Change team avatar")}
                  className="group relative shrink-0 cursor-pointer rounded-full focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden"
                  onClick={() => openTeamDialog(false)}
                >
                  {teamAvatar}
                  <span className="pointer-events-none absolute inset-0 grid place-items-center rounded-full bg-background/60 opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100">
                    <ImageUpIcon className="size-5 text-foreground" />
                  </span>
                </button>
              ) : (
                teamAvatar
              )}
              {canEditTeam ? (
                <button
                  type="button"
                  aria-label={gt("Rename team")}
                  className="flex max-w-full min-w-0 items-center gap-2 rounded-md px-1 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden"
                  onClick={() => openTeamDialog(true)}
                >
                  <span className="truncate text-sm font-semibold">{group.name}</span>
                  <PencilIcon className="size-3.5 shrink-0 text-muted-foreground" />
                </button>
              ) : (
                <span className="max-w-full truncate text-sm font-semibold">{group.name}</span>
              )}
              {readOnly ? null : (
                <div className="flex w-full justify-center gap-1 pt-1">
                  {addMembers === undefined ? null : (
                    <QuickAction
                      icon={UserPlusIcon}
                      label={gt("Add agent")}
                      onClick={() => setView("add")}
                    />
                  )}
                  {onDesignWorkflow === undefined ? null : (
                    <QuickAction
                      icon={WorkflowIcon}
                      label={gt("Workflow")}
                      disabled={workflowLockReason !== null}
                      describedBy={workflowLockReason === null ? undefined : workflowLockId}
                      onClick={onDesignWorkflow}
                    />
                  )}
                  <QuickAction
                    icon={ListChecksIcon}
                    label={gt("Rules")}
                    onClick={() => setView("rules")}
                  />
                  {onOpenSettings === undefined ? null : (
                    <QuickAction
                      icon={SettingsIcon}
                      label={gt("Settings")}
                      onClick={onOpenSettings}
                    />
                  )}
                </div>
              )}
              {readOnly || onDesignWorkflow === undefined || workflowLockReason === null ? null : (
                <p id={workflowLockId} className="text-center text-3xs text-muted-foreground">
                  {messages(workflowLockReason)}
                </p>
              )}
            </div>

            <PanelSection>
              <Collapsible defaultOpen>
                <CollapsibleTrigger className="group flex w-full items-center justify-between rounded-md text-start focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden">
                  <h3 className="text-xs font-semibold">
                    {gt("Members ({count})", { count: members.length })}
                  </h3>
                  <ChevronDownIcon className="size-4 text-muted-foreground group-data-panel-open:rotate-180" />
                </CollapsibleTrigger>
                <CollapsiblePanel>
                  <div className="-mx-2 pt-2">
                    {failedOnly ? (
                      <div className="mb-1.5 flex items-center gap-2 rounded-lg bg-muted/60 px-2 py-1.5">
                        <span className="min-w-0 flex-1 truncate text-3xs text-muted-foreground">
                          {gt(
                            "{count, plural, one {{count} failed member} other {{count} failed members}}",
                            {
                              count: visibleMembers.length,
                            },
                          )}
                        </span>
                        <Button size="sm" variant="outline" onClick={() => setFailedOnly(false)}>
                          <T>Show all members</T>
                        </Button>
                      </div>
                    ) : null}
                    {visibleMembers.length === 0 && failedOnly ? (
                      <p className="px-2 py-2 text-3xs text-muted-foreground">
                        <T>No failed members.</T>
                      </p>
                    ) : null}
                    {!failedOnly && group?.ownerIsUser === true ? (
                      // The user leads this team; the AI deputy coordinates the members.
                      <div className="flex items-center gap-2.5 rounded-lg px-2 py-2">
                        <span className="grid size-9 shrink-0 place-items-center rounded-full bg-primary/15 text-primary">
                          <CrownIcon className="size-4" />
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
                    {visibleMembers.map((member) => {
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
                          waitingForYou={waitingAgentIds?.has(member.id) === true}
                          onOpen={() => onOpenAgent(member.id)}
                          // The same settings as a left-click, on their tab: one place to edit a member.
                          onEdit={
                            readOnly
                              ? undefined
                              : () => {
                                  onOpenAgent(member.id, "settings");
                                }
                          }
                          onRetry={
                            readOnly ||
                            onRetryAgent === undefined ||
                            retryableAgentIds?.has(member.id) !== true
                              ? undefined
                              : () => onRetryAgent(member.id)
                          }
                          onChangeModel={
                            readOnly || onChangeModel === undefined
                              ? undefined
                              : (model) => onChangeModel(member.id, model)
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
                </CollapsiblePanel>
              </Collapsible>
            </PanelSection>

            <RulesSection group={group} onOpen={() => setView("rules")} />

            <TeamPanelPermissions
              group={group}
              access={access}
              disabled={readOnly || onUpdateGroup === undefined}
              onChange={(patch) => onUpdateGroup?.(group.id, patch)}
            />

            {readOnly || onDissolveTeam === undefined ? null : (
              <PanelSection>
                <Button size="xs" variant="destructive-outline" onClick={onDissolveTeam}>
                  <Trash2Icon className="size-3.5" />
                  <T>Delete team</T>
                </Button>
              </PanelSection>
            )}
          </>
        ) : agent !== null ? (
          <div className="space-y-3 p-3">
            <div className="rounded-lg border border-border/70 bg-card/50 p-2.5">
              <p className="text-4xs text-muted-foreground">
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
            <div>
              <p className="mb-1 text-4xs text-muted-foreground">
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
            <Collapsible>
              <CollapsibleTrigger className="group flex w-full items-center justify-between rounded-md text-start text-xs font-semibold focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden">
                <T>Advanced</T>
                <ChevronDownIcon className="size-4 text-muted-foreground group-data-panel-open:rotate-180" />
              </CollapsibleTrigger>
              <CollapsiblePanel>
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
              </CollapsiblePanel>
            </Collapsible>
          </div>
        ) : null}
      </div>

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
