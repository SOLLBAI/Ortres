import type { EnvironmentId, MarketplaceItem } from "@t3tools/contracts";
import { msg, T, useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  ChevronRightIcon,
  CircleHelpIcon,
  CrownIcon,
  MoreHorizontalIcon,
  ShieldIcon,
  Undo2Icon,
  UngroupIcon,
  UserPlusIcon,
  WorkflowIcon,
  XIcon,
} from "lucide-react";
import { useState } from "react";

import { requestConfirmDialog } from "~/confirmDialog";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { AgentInspector } from "./AgentInspector";
import { AvatarPicker } from "./AvatarPicker";
import { DeputyPolicyPicker } from "./DeputyPolicyPicker";
import { AgentAvatar, SegmentedTabs, StatusPill } from "./WorkspaceChrome";
import type { ProviderOption } from "./agentForm";
import { AGENT_STATUS_TONES } from "./types";
import type {
  WorkspaceAgent,
  WorkspaceEdge,
  WorkspaceEvent,
  WorkspaceGroup,
  WorkspaceMessage,
  WorkspaceTask,
} from "./types";
import type { InspectorTab } from "./useAgentsWorkspace";
import { agentRemovalBlock, type RemoveAgentFromTeamBlock } from "./teamWorkspace";
import { teamStatus } from "./workspaceChat";

type OverviewTab = "members" | "workflow" | "tasks";

const TASK_STATUS_MESSAGES: Record<WorkspaceTask["status"], string> = {
  queued: msg("Queued"),
  running: msg("In progress"),
  completed: msg("Completed"),
  failed: msg("Failed"),
};

const EDGE_KIND_MESSAGES: Record<WorkspaceEdge["kind"], string> = {
  delegation: msg("Delegation"),
  dependency: msg("Dependency"),
  communication: msg("Communication"),
  result: msg("Result"),
};

function removalBlockMessage(block: RemoveAgentFromTeamBlock, gt: (text: string) => string) {
  if (block === "is-manager") {
    return gt("Assign the team leader or deputy role to another member first.");
  }
  if (block === "team-has-tasks" || block === "team-active") {
    return gt("The team is working. Stop it before removing members.");
  }
  return gt("This agent is not in the team.");
}

function MemberRow({
  member,
  isLeader,
  isDeputy = false,
  onOpen,
  onRemove,
  removalBlock,
  disabled = false,
}: {
  member: WorkspaceAgent;
  isLeader: boolean;
  isDeputy?: boolean;
  onOpen: () => void;
  /** Opens the kick confirmation; omitted outside a team. */
  onRemove?: (() => void) | undefined;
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
              <span className="inline-flex items-center gap-0.5 rounded bg-primary/10 px-1 text-4xs font-medium text-primary">
                <CrownIcon className="size-2.5" />
                <T>Team Leader</T>
              </span>
            ) : isDeputy ? (
              <span className="inline-flex items-center gap-0.5 rounded bg-primary/10 px-1 text-4xs font-medium text-primary">
                <ShieldIcon className="size-2.5" />
                <T>Deputy</T>
              </span>
            ) : null}
          </span>
          <span className="block truncate text-3xs text-muted-foreground">
            {member.role} ({member.harness || member.providerLabel})
          </span>
        </span>
        <StatusPill status={member.status} />
      </button>
      {onRemove === undefined ? null : (
        <Menu>
          <MenuTrigger
            aria-label={gt("Actions for {name}", { name: member.name })}
            render={<Button size="icon-sm" variant="ghost" />}
          >
            <MoreHorizontalIcon className="size-3.5" />
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem disabled={removalBlock !== null} variant="destructive" onClick={onRemove}>
              <UngroupIcon className="size-3.5" />
              <T>Remove from team</T>
            </MenuItem>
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
  edges,
  tasks,
  events,
  messageLog,
  projectTitle,
  environmentId,
  workspaceRoot,
  providerOptions,
  marketplaceItems,
  inspectorTab,
  inspectorAgent,
  onClose,
  onSetInspectorTab,
  onUpdateAgent,
  onUpdateGroup,
  onAddMessage,
  onAddChild,
  onAddMembers,
  onDesignWorkflow,
  onDissolveTeam,
  onRemoveFromTeam,
  onDelete,
  onPause,
  onRun,
  readOnly = false,
  onUndoDelete,
}: {
  group: WorkspaceGroup | null;
  agent: WorkspaceAgent | null;
  members: ReadonlyArray<WorkspaceAgent>;
  leader: WorkspaceAgent | null;
  edges: ReadonlyArray<WorkspaceEdge>;
  tasks: ReadonlyArray<WorkspaceTask>;
  events: ReadonlyArray<WorkspaceEvent>;
  messageLog: Readonly<Record<string, ReadonlyArray<WorkspaceMessage>>>;
  projectTitle: string;
  environmentId?: EnvironmentId | undefined;
  workspaceRoot: string;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  inspectorTab: InspectorTab;
  inspectorAgent: WorkspaceAgent | null;
  onClose: () => void;
  onSetInspectorTab: (tab: InspectorTab) => void;
  onUpdateAgent: (id: string, patch: Partial<WorkspaceAgent>) => void;
  /** Updates the team itself, such as its avatar. */
  onUpdateGroup?: ((id: string, patch: Partial<WorkspaceGroup>) => void) | undefined;
  onAddMessage: (id: string, text: string) => void;
  onAddChild: (id: string) => void;
  /** Opens the add-agents dialog for this team. */
  onAddMembers?: (() => void) | undefined;
  /** Opens the drag-and-drop workflow designer for this team. */
  onDesignWorkflow?: (() => void) | undefined;
  /** Disbands this team; its agents stay in the workspace as specialists. */
  onDissolveTeam?: (() => void) | undefined;
  /** Kicks one member out of the team; the agent itself stays as a standalone agent. */
  onRemoveFromTeam?: ((id: string) => void) | undefined;
  onDelete: (id: string) => void;
  onPause: (id: string) => void;
  onRun: (id: string) => void;
  /** A soft-deleted team's snapshot is strictly read-only until it is restored. */
  readOnly?: boolean;
  onUndoDelete?: (() => void) | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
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
  const [tab, setTab] = useState<OverviewTab>("members");
  const [avatarOpen, setAvatarOpen] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [detailAgentId, setDetailAgentId] = useState<string | null>(null);

  const subject = group ?? agent;
  if (subject === null) return null;

  const detailAgent =
    detailAgentId === null
      ? inspectorAgent
      : (members.find((member) => member.id === detailAgentId) ?? inspectorAgent);

  if (detailsOpen && detailAgent !== null && !readOnly) {
    return (
      <aside className="flex min-h-0 w-[340px] shrink-0 flex-col border-s border-border bg-background">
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
            projectTitle={projectTitle}
            environmentId={environmentId}
            workspaceRoot={workspaceRoot}
            providerOptions={providerOptions}
            marketplaceItems={marketplaceItems}
            messages={messageLog[detailAgent.id] ?? []}
            tasks={tasks.filter((task) => task.agentId === detailAgent.id)}
            onAddMessage={(text) => onAddMessage(detailAgent.id, text)}
            onAddChild={() => onAddChild(detailAgent.id)}
            deleteDisabledReason={
              detailAgent.groupId !== null ? gt("Remove this agent from its team first") : undefined
            }
            onDelete={() => onDelete(detailAgent.id)}
            onPause={() => onPause(detailAgent.id)}
            onRun={() => onRun(detailAgent.id)}
            onTabChange={onSetInspectorTab}
            onUpdate={(patch) => onUpdateAgent(detailAgent.id, patch)}
          />
        </div>
      </aside>
    );
  }

  const isTeam = group !== null;
  const status = isTeam ? teamStatus(members) : (agent?.status ?? "idle");
  const teamTasks = tasks;

  return (
    <aside className="flex min-h-0 w-[340px] shrink-0 flex-col border-s border-border bg-background">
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
            {isTeam && group !== null && onUpdateGroup !== undefined && !readOnly ? (
              <button
                type="button"
                aria-label={gt("Change team avatar")}
                className="cursor-pointer rounded-full focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-hidden"
                onClick={() => setAvatarOpen(true)}
              >
                <AgentAvatar
                  name={subject.name}
                  color={subject.color}
                  avatar={subject.avatar}
                  size="lg"
                  square={isTeam}
                />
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
              <p className="truncate text-sm font-semibold">{subject.name}</p>
              <p className="mt-0.5 line-clamp-2 text-3xs leading-relaxed text-muted-foreground">
                {isTeam
                  ? (group?.description ?? gt("A coordinated team of agents."))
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
                <span aria-hidden>•</span>
                <span>{gt("{count} tasks", { count: teamTasks.length })}</span>
              </>
            ) : (
              <>
                <span className="truncate">{agent?.providerLabel}</span>
                <span aria-hidden>•</span>
                <span className="truncate">{agent?.model || agent?.harness}</span>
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
            <T>View Details</T>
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
                  { id: "tasks", label: gt("Tasks"), badge: teamTasks.length },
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
                  return (
                    <MemberRow
                      key={member.id}
                      member={member}
                      isLeader={group?.ownerIsUser !== true && member.id === leader?.id}
                      isDeputy={group?.ownerIsUser === true && member.id === group.deputyId}
                      onOpen={() => {
                        setDetailAgentId(member.id);
                        setDetailsOpen(true);
                      }}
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
                {group?.ownerIsUser === true && onUpdateGroup !== undefined && !readOnly ? (
                  <section className="mt-3 grid gap-1.5 px-1">
                    <span className="text-4xs uppercase tracking-widest text-muted-foreground">
                      <T>Deputy questions</T>
                    </span>
                    <DeputyPolicyPicker
                      stacked
                      value={group.decidePolicy ?? "balanced"}
                      onChange={(decidePolicy) => onUpdateGroup(group.id, { decidePolicy })}
                    />
                    <p className="text-4xs leading-relaxed text-muted-foreground">
                      <T>The deputy follows the new choice from its next message.</T>
                    </p>
                  </section>
                ) : null}
              </div>
            ) : tab === "workflow" ? (
              <div className="space-y-3 px-2 pb-3">
                {readOnly || onDesignWorkflow === undefined ? null : (
                  <Button size="sm" variant="outline" className="w-full" onClick={onDesignWorkflow}>
                    <WorkflowIcon className="size-3.5" />
                    <T>Design workflow</T>
                  </Button>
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
            ) : (
              <div className="px-2 pb-3">
                {teamTasks.length === 0 ? (
                  <p className="px-2 py-6 text-center text-3xs text-muted-foreground">
                    <T>No tasks yet. Start the team to create work.</T>
                  </p>
                ) : (
                  teamTasks.map((task) => (
                    <div key={task.id} className="rounded-lg border border-border/60 px-2 py-1.5">
                      <p className="truncate text-3xs font-medium">{task.title}</p>
                      <p className="mt-0.5 text-4xs text-muted-foreground">
                        {members.find((member) => member.id === task.agentId)?.name ?? task.agentId}{" "}
                        · {messages(TASK_STATUS_MESSAGES[task.status])} · {task.progress}%
                      </p>
                    </div>
                  ))
                )}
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
                <p className="mt-0.5 truncate font-medium">{agent.harness}</p>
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

      {isTeam && group !== null && onUpdateGroup !== undefined && !readOnly ? (
        <Dialog open={avatarOpen} onOpenChange={setAvatarOpen}>
          <DialogPopup className="max-w-md">
            <DialogHeader>
              <DialogTitle>{gt("Team avatar")}</DialogTitle>
              <DialogDescription>
                <T>Pick an emoji or upload an image for this team.</T>
              </DialogDescription>
            </DialogHeader>
            <DialogPanel>
              <AvatarPicker
                name={group.name}
                color={group.color}
                value={group.avatar}
                onChange={(avatar) => onUpdateGroup(group.id, { avatar })}
              />
            </DialogPanel>
            <DialogFooter>
              <Button size="sm" onClick={() => setAvatarOpen(false)}>
                <T>Done</T>
              </Button>
            </DialogFooter>
          </DialogPopup>
        </Dialog>
      ) : null}
    </aside>
  );
}
